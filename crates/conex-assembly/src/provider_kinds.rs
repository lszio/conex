//! Per-kind provider 描述表（刀9 分派单源）。此前按 kind 的知识分叉在
//! conex-host 三处手写 match（config 校验必填字段、serve build_installation
//! 的 provider JSON/target/凭据绑定、catalog attachment_kind 投影）；本表
//! 收敛为唯一权威：
//!
//! - [`provider_kind`]：按 kind 查描述项（校验、构建、attachment 投影、
//!   是否接受 agent_id）。
//! - `crate::factories`（lib.rs）：由本表的 `factory` 字段派生 Registry
//!   注册项。
//!
//! wire 硬边界：`build` 产出的 provider JSON 与迁移前逐字节一致；host 既有
//! 安装相关测试原样作钉。
//!
//! 反向 agent 路径（`source-remote`）不走 Registry：`factory` 与 `build`
//! 为 `None`，路由特例与空 provider JSON 的构造保留在 conex-host/src/serve.rs
//! （需要 host 私有的 crate::remote）；`validate` 仍在表内（agent_id/同租户/
//! root/方法白名单是纯 config 知识）。
#![forbid(unsafe_code)]

use std::path::PathBuf;

use conex_core::{
    CredentialBackend, CredentialBinding, CredentialKey, FactoryFn, Target, TlsTrust,
};
use conex_proto::AttachmentKind;
use serde_json::{Value, json};

pub(crate) const P0_KIND_FS: &str = "source-fs";
pub(crate) const P0_KIND_HTTP_CATALOG: &str = "source-http-catalog";
pub(crate) const P0_KIND_REMOTE: &str = "source-remote";

/// source-remote 端点 `provides` 允许的方法（自 host config.rs 迁入；
/// 白名单是 per-kind 知识，随表走）。
pub const REMOTE_METHODS: [&str; 3] = ["source/list", "source/read", "source/search"];

/// host `EndpointConfig` 的装配侧视图：仅含 per-kind 校验与构建所需字段
/// （host 无法反向依赖装配，装配也不依赖 host 的 serde config 类型，故
/// 由 host 在校验/构建入口各构造一次）。
#[derive(Debug, Clone, Default)]
pub struct EndpointSpec {
    pub id: String,
    pub tenant_id: String,
    pub provider_id: String,
    pub root: Option<PathBuf>,
    pub origin: Option<String>,
    pub fixed_path: Option<String>,
    pub expected_server_name: Option<String>,
    pub ca_pem: Option<PathBuf>,
    pub allow_loopback_http: bool,
    pub max_response_bytes: Option<u64>,
    pub credential_name: Option<String>,
    pub credential_backend: Option<String>,
    pub agent_id: Option<String>,
    pub provides: Vec<String>,
}

/// `validate` 所需的预授权 agent 视图（host `AgentConfig` 的 id/tenant）。
#[derive(Debug, Clone)]
pub struct AgentSpec {
    pub id: String,
    pub tenant_id: String,
}

/// per-kind 构建产物：provider JSON（逐字节不变）+ 出站 Target + 凭据绑定。
#[derive(Debug, Clone, Default)]
pub struct ProviderBuild {
    pub provider: Value,
    pub target: Option<Target>,
    pub credential: Option<CredentialBinding>,
}

pub type ValidateFn = fn(&EndpointSpec, &[AgentSpec]) -> Result<(), String>;
pub type BuildFn = fn(&EndpointSpec) -> Result<ProviderBuild, String>;

/// 单个 provider kind 的完整描述。新增 kind = 本静态表加一项并在 host
/// 侧补 build（若为反向路径）——漏改任何 host 调用点即编译/查表失败。
pub struct ProviderKindEntry {
    pub kind: &'static str,
    /// 端点目录 attachment_kind 投影（catalog.rs 消费）。
    pub attachment_kind: AttachmentKind,
    /// Registry 工厂（Installation → Routes）。`None` = 不走 Registry
    /// （当前唯一实例：source-remote 反向 agent 路径）。
    pub factory: Option<FactoryFn>,
    /// config 校验（必填字段、同租户、方法白名单）。
    pub validate: ValidateFn,
    /// provider JSON + Target + 凭据绑定。`None` = 构建保留 host 侧
    /// （反向路径，见模块注释）。
    pub build: Option<BuildFn>,
    /// `agent_id` 是否为该 kind 的合法字段（仅 source-remote）。
    pub accepts_agent_id: bool,
}

static PROVIDER_KINDS: [ProviderKindEntry; 3] = [
    ProviderKindEntry {
        kind: P0_KIND_FS,
        attachment_kind: AttachmentKind::Embedded,
        factory: Some(conex_provider_fs::factory),
        validate: validate_fs,
        build: Some(build_fs),
        accepts_agent_id: false,
    },
    ProviderKindEntry {
        kind: P0_KIND_HTTP_CATALOG,
        attachment_kind: AttachmentKind::OutboundHttp,
        factory: Some(conex_provider_http_catalog::factory),
        validate: validate_http_catalog,
        build: Some(build_http_catalog),
        accepts_agent_id: false,
    },
    ProviderKindEntry {
        kind: P0_KIND_REMOTE,
        attachment_kind: AttachmentKind::ReverseAgent,
        factory: None,
        validate: validate_remote,
        build: None,
        accepts_agent_id: true,
    },
];

/// 按 kind 查描述项；`None` 即配置里的 "unknown factory kind"。
pub fn provider_kind(kind: &str) -> Option<&'static ProviderKindEntry> {
    PROVIDER_KINDS.iter().find(|entry| entry.kind == kind)
}

/// 全部 kind（顺序稳定：fs、http-catalog、remote）。
pub fn provider_kinds() -> &'static [ProviderKindEntry] {
    &PROVIDER_KINDS
}

fn validate_fs(spec: &EndpointSpec, _agents: &[AgentSpec]) -> Result<(), String> {
    if spec.root.is_none() {
        return Err(format!("source-fs endpoint {} requires root", spec.id));
    }
    Ok(())
}

fn validate_http_catalog(spec: &EndpointSpec, _agents: &[AgentSpec]) -> Result<(), String> {
    if spec.origin.is_none() {
        return Err(format!(
            "source-http-catalog endpoint {} requires origin",
            spec.id
        ));
    }
    Ok(())
}

/// source-remote 必填 agent_id（须为预授权 agent 且同租户）与 root；
/// `provides` 限定反向方法白名单。路由与 build 特例保留 host 侧（见模块注释）。
fn validate_remote(spec: &EndpointSpec, agents: &[AgentSpec]) -> Result<(), String> {
    let agent_id = spec
        .agent_id
        .as_ref()
        .ok_or_else(|| format!("source-remote endpoint {} requires agent_id", spec.id))?;
    let agent = agents
        .iter()
        .find(|agent| agent.id == *agent_id)
        .ok_or_else(|| format!("endpoint {} references unknown agent {}", spec.id, agent_id))?;
    if agent.tenant_id != spec.tenant_id {
        return Err(format!(
            "endpoint {} and agent {} must use the same tenant",
            spec.id, agent_id
        ));
    }
    if spec.root.is_none() {
        return Err(format!("source-remote endpoint {} requires root", spec.id));
    }
    if spec
        .provides
        .iter()
        .any(|method| !REMOTE_METHODS.contains(&method.as_str()))
    {
        return Err(format!("unsupported remote method on endpoint {}", spec.id));
    }
    Ok(())
}

fn build_fs(spec: &EndpointSpec) -> Result<ProviderBuild, String> {
    let root = spec
        .root
        .clone()
        .ok_or_else(|| "source-fs requires root".to_string())?;
    Ok(ProviderBuild {
        provider: json!({ "root": root }),
        target: None,
        credential: None,
    })
}

fn build_http_catalog(spec: &EndpointSpec) -> Result<ProviderBuild, String> {
    let origin = spec
        .origin
        .clone()
        .ok_or_else(|| "source-http-catalog requires origin".to_string())?;
    let fixed_path = spec
        .fixed_path
        .clone()
        .unwrap_or_else(|| conex_provider_http_catalog::DEFAULT_FIXED_PATH.into());
    let audience = spec
        .expected_server_name
        .clone()
        .unwrap_or_else(|| host_of(&origin));
    let ca_pem = match &spec.ca_pem {
        Some(path) => Some(std::fs::read(path).map_err(|error| error.to_string())?),
        None => None,
    };
    let target = Target {
        id: spec.id.clone(),
        origin,
        fixed_path,
        allowed_addresses: vec![],
        tls_trust: TlsTrust {
            ca_pem,
            expected_server_name: Some(audience.clone()),
            pinned_cert: None,
        },
        allow_loopback_http: spec.allow_loopback_http,
    };
    let credential = match (&spec.credential_name, &spec.credential_backend) {
        (Some(name), Some(backend)) => {
            let key = CredentialKey {
                tenant_id: spec.tenant_id.clone(),
                holder: "host".into(),
                provider_id: spec.provider_id.clone(),
                audience,
                name: name.clone(),
                principal_id: None,
            };
            // Text credentials only: an unknown scheme must be an
            // install error, never a silently misread file path
            // (env64: used to fall through to the file arm here).
            let backend = match backend.strip_prefix("env:") {
                Some(variable) => CredentialBackend::Env(variable.to_string()),
                None => match backend.strip_prefix("file:") {
                    Some(path) => CredentialBackend::File(PathBuf::from(path)),
                    None => {
                        return Err("credential_backend must be env:NAME or file:PATH".into());
                    }
                },
            };
            Some(CredentialBinding { key, backend })
        }
        (None, None) => None,
        _ => {
            return Err("credential_name and credential_backend must be provided together".into());
        }
    };
    let mut provider = serde_json::Map::new();
    if let Some(max) = spec.max_response_bytes {
        provider.insert("maxResponseBytes".into(), json!(max));
    }
    Ok(ProviderBuild {
        provider: Value::Object(provider),
        target: Some(target),
        credential,
    })
}

/// Origin 的默认 TLS SNI：去 scheme 后取 host 段（自 serve.rs 迁入，
/// 仅 http-catalog build 使用）。
fn host_of(origin: &str) -> String {
    origin
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(origin)
        .split([':', '/'])
        .next()
        .unwrap_or("")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_covers_every_supported_kind() {
        let kinds: Vec<&str> = provider_kinds().iter().map(|entry| entry.kind).collect();
        assert_eq!(kinds, ["source-fs", "source-http-catalog", "source-remote"]);
        // 只有注册进 Registry 的 kind 才有工厂；反向路径两者皆无。
        for entry in provider_kinds() {
            assert_eq!(entry.factory.is_some(), entry.build.is_some());
        }
        let remote = provider_kind("source-remote").unwrap();
        assert!(remote.accepts_agent_id);
        assert!(remote.factory.is_none() && remote.build.is_none());
    }

    #[test]
    fn fs_build_json_is_byte_stable() {
        let spec = EndpointSpec {
            id: "e1".into(),
            root: Some(PathBuf::from("/tmp/ws")),
            ..Default::default()
        };
        let built = build_fs(&spec).unwrap();
        assert_eq!(built.provider, serde_json::json!({"root": "/tmp/ws"}));
        assert!(built.target.is_none() && built.credential.is_none());
    }

    #[test]
    fn remote_validate_enforces_agent_tenant_root_and_methods() {
        let agents = [AgentSpec {
            id: "agent-1".into(),
            tenant_id: "t1".into(),
        }];
        let base = EndpointSpec {
            id: "e2".into(),
            tenant_id: "t1".into(),
            agent_id: Some("agent-1".into()),
            root: Some(PathBuf::from("/tmp/ws")),
            provides: vec!["source/list".into(), "source/read".into()],
            ..Default::default()
        };
        validate_remote(&base, &agents).unwrap();
        let missing_agent = EndpointSpec {
            agent_id: None,
            ..base.clone()
        };
        assert_eq!(
            validate_remote(&missing_agent, &agents).unwrap_err(),
            "source-remote endpoint e2 requires agent_id"
        );
        let unknown_agent = EndpointSpec {
            agent_id: Some("agent-9".into()),
            ..base.clone()
        };
        assert_eq!(
            validate_remote(&unknown_agent, &agents).unwrap_err(),
            "endpoint e2 references unknown agent agent-9"
        );
        let tenant_mismatch = EndpointSpec {
            tenant_id: "t2".into(),
            ..base.clone()
        };
        assert_eq!(
            validate_remote(&tenant_mismatch, &agents).unwrap_err(),
            "endpoint e2 and agent agent-1 must use the same tenant"
        );
        let missing_root = EndpointSpec {
            root: None,
            ..base.clone()
        };
        assert_eq!(
            validate_remote(&missing_root, &agents).unwrap_err(),
            "source-remote endpoint e2 requires root"
        );
        let bad_method = EndpointSpec {
            provides: vec!["blob/put".into()],
            ..base.clone()
        };
        assert_eq!(
            validate_remote(&bad_method, &agents).unwrap_err(),
            "unsupported remote method on endpoint e2"
        );
    }

    #[test]
    fn host_of_defaults_sni_to_origin_host() {
        assert_eq!(host_of("https://cat.example.com:8443/x"), "cat.example.com");
        assert_eq!(host_of("http://loopback.local"), "loopback.local");
    }
}
