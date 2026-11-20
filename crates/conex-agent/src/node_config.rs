//! Administrator-owned node environment, never supplied by an application package.
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    pub node_id: String,
    pub node_ref: String,
    pub operator_principal: String,
    pub data_dir: PathBuf,
    pub local_socket: PathBuf,
    pub applications: Vec<PathBuf>,
    pub permissions: BTreeSet<String>,
    #[serde(default)]
    pub configs: BTreeMap<String, ApprovedCounterConfig>,
    #[serde(default)]
    pub remote_endpoints: Vec<ApprovedRemoteConfig>,
    pub publication: PublicationConfig,
    /// P5 private access. Present = the node verifies hub grants and serves
    /// the direct-connection entry; absent keeps the P2 local-only behavior.
    #[serde(default)]
    pub private: Option<NodePrivateConfig>,
    /// P3 OMP adapter backend. Present = the "omp" implementation is installable.
    #[serde(default)]
    pub omp: Option<OmpAdapterConfig>,
    /// P4 Codex adapter backend. Present = the "codex" implementation is
    /// installable (owned stdio app-server form).
    #[serde(default)]
    pub codex: Option<CodexAdapterConfig>,
    /// P6 metrics module. Present = the "node-metrics" implementation is
    /// installable.
    #[serde(default)]
    pub metrics: Option<MetricsModuleConfig>,
    /// P10 LLM provider module. Present = the "node-llm" implementation is
    /// installable (OpenAI 兼容上游，首实例 omniroute)。
    #[serde(default)]
    pub llm: Option<LlmModuleConfig>,
}

/// 指标模块配置（P6.1）。采样间隔与保留上限当前为编译期常量（有界）；
/// 配置位留作批准项扩展。
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsModuleConfig {
    #[serde(default)]
    pub enabled: bool,
}

/// LLM 提供者模块配置（P10.2）。上游地址与凭据由管理员固定；凭据经
/// secret backend 读取（env:/file:），不进配置明文、不投影给任何调用方。
/// 模型白名单为空 = 发布上游全量列表（omniroute 模型面是动态的）。
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmModuleConfig {
    #[serde(default)]
    pub providers: Vec<LlmProviderConfig>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LlmProviderConfig {
    /// 管理员命名的稳定 provider id；调用方经它消歧。
    pub id: String,
    /// OpenAI 兼容根（含 `/v1`），http(s)，无 query/fragment。
    pub base_url: String,
    /// 可选凭据 secret backend；omniroute 等需要，本地 ollama 可省。
    #[serde(default)]
    pub api_key_backend: Option<String>,
    /// 发布/可调用的模型白名单；空 = 上游列表全量。
    #[serde(default)]
    pub models_allowlist: Vec<String>,
    /// 单次补全上游预算；缺省 120s，允许 1s..=600s。
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Codex 适配器批准配置（docs/plans/2026-10-31-conex-mvp-p4.md §1）。
/// approvalPolicy/sandbox 全部来自批准配置（契约 §4 禁止客户端覆盖审批策略）。
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodexAdapterConfig {
    pub backend_binary: String,
    /// e.g. "untrusted" / "on-request"; forwarded to thread/start.
    #[serde(default)]
    pub approval_policy: Option<String>,
    /// e.g. "read-only" / "workspace-write".
    #[serde(default)]
    pub sandbox: Option<String>,
    #[serde(default)]
    pub workspaces: Vec<ApprovedWorkspace>,
}

/// OMP 适配器批准配置（docs/plans/2026-10-31-conex-mvp-p3.md §1）。二进制路径、
/// Workspace 真实根目录与并发上限全部由管理员固定；客户端 payload 不传任何
/// 启动参数（契约 §4）。
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OmpAdapterConfig {
    /// Approved binary (absolute path, or a name resolved via PATH at spawn).
    pub backend_binary: String,
    /// Approved model ("provider/model", exact). Ambient OMP auth is used;
    /// clients cannot select or override models.
    #[serde(default)]
    pub model: Option<String>,
    /// Optional tool allowlist passed as --tools (comma-separated). Absent =
    /// OMP default toolset; client payloads never choose tools.
    #[serde(default)]
    pub tools: Option<String>,
    /// Session approval mode. yolo and auto-approve are refused by validation:
    /// the adapter never runs an auto-approving backend.
    #[serde(default)]
    pub approval_mode: Option<String>,
    /// Concurrent owned OMP processes; new sessions beyond this fail
    /// unavailable instead of preempting an active session.
    #[serde(default)]
    pub max_concurrent_sessions: usize,
    /// rootRef key -> real root path. Real paths never leave the node.
    #[serde(default)]
    pub workspaces: Vec<ApprovedWorkspace>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedWorkspace {
    /// rootRef key clients reference; not a path.
    pub id: String,
    pub display_name: String,
    pub root: PathBuf,
}

/// 节点私有访问配置（docs/plans/2026-10-29-conex-mvp-p5.md §3/P5.3）：
/// 中心公钥允许表、直连地址与批准 Origin 都由管理员固定，不来自中心下发。
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodePrivateConfig {
    /// Grant issuer the node pins; grants from any other issuer are refused.
    pub hub_issuer: String,
    /// The private instance tenant; a valid grant with another tenant is a
    /// mismatch, rejected before any resource check.
    pub tenant: String,
    /// kid -> raw Ed25519 public key (hex). Installed by the administrator;
    /// nothing here is fetched from the network.
    pub approved_public_keys: BTreeMap<String, String>,
    /// Direct-entry listen addresses. A single string or a list both parse
    /// (one config key, no dual track). Every non-loopback address still
    /// requires `allow_remote_direct` and TLS.
    #[serde(default, deserialize_with = "string_or_vec")]
    pub direct_listen: Vec<String>,
    /// Exact web origins allowed to fetch direct tickets (CORS + Origin).
    #[serde(default)]
    pub approved_web_origins: Vec<String>,
    /// Explicit acknowledgement that the direct entry may leave this machine.
    #[serde(default)]
    pub allow_remote_direct: bool,
    /// Browser-reachable origin of this node's direct entry (e.g.
    /// `https://conex-node.lszio.space`), TLS terminated by the reverse
    /// proxy in front of a non-loopback `direct_listen`. Optional: when set
    /// it rides the inventory announcement so the workbench can default its
    /// address field instead of asking the user to retype what the node
    /// already knows. The node never advertises an entry it did not
    /// configure; loopback-only deployments simply leave this unset. Same
    /// shape rules as `approved_web_origins`.
    #[serde(default)]
    pub browser_endpoint: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedCounterConfig {
    /// An external controller is a reference, never owned or terminated by Node.
    pub external_socket: Option<PathBuf>,
    pub external_token_backend: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedRemoteConfig {
    pub node_ref: String,
    pub provider_endpoint_ref: String,
    pub contract_id: String,
    pub space_id: String,
    pub provider_endpoint_id: String,
    pub registration_id: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicationConfig {
    pub url: String,
    /// Private nodes keep the publication link even with nothing to publish:
    /// the link is how the hub learns the runtime epoch and how revocations
    /// propagate. Set by Node::boot when [private] is configured.
    #[serde(default)]
    pub always_link: bool,
    pub token_backend: String,
    pub space_id: String,
    pub integration_id: String,
    pub endpoint_prefix: String,
    #[serde(default)]
    pub allow_loopback_ws: bool,
    pub exposure_principals: BTreeSet<String>,
    pub exposure_tenants: BTreeSet<String>,
    /// 发布链路协商超时上限（毫秒）。默认 8s；LLM 中继等长调用需要显式
    /// 抬高（允许 1000..=600000），与 hub 的 wss_link_timeout_ms 共同决定
    /// 协商值（取小）。逐调用预算仍受转发侧约束。
    #[serde(default)]
    pub link_timeout_ms: Option<u64>,
}

impl NodeConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|error| format!("node config read: {error}"))?;
        if bytes.len() > 256 * 1024 {
            return Err("node config too large".into());
        }
        let text = std::str::from_utf8(&bytes).map_err(|error| error.to_string())?;
        let config: Self = toml::from_str(text).map_err(|error: toml::de::Error| {
            format!("node config TOML parse failed at bytes {:?}", error.span())
        })?;
        for id in [&config.node_id, &config.operator_principal] {
            if !conex_proto::wire::is_ulid(id) {
                return Err("node_id and operator_principal require canonical ULIDs".into());
            }
        }
        if config.node_ref.is_empty()
            || config.applications.is_empty()
            || config.applications.len() > 64
        {
            return Err("node requires node_ref and 1..64 approved applications".into());
        }
        if config.data_dir.as_os_str().is_empty()
            || !config.local_socket.starts_with(&config.data_dir)
        {
            return Err("local socket must be inside the private data directory".into());
        }
        // Reuse the deployed transport's ws/wss and approved secret-source checks.
        let transport = crate::config::AgentConfig {
            agent_id: config.node_id.clone(),
            tenant_id: "node".into(),
            host_url: config.publication.url.clone(),
            token_name: "node-publication".into(),
            token_backend: config.publication.token_backend.clone(),
            ca_pem: None,
            expected_server_name: None,
            host_origin: None,
            allow_loopback_ws: config.publication.allow_loopback_ws,
            endpoints: Vec::new(),
        };
        transport.validate()?;
        if let Some(timeout) = config.publication.link_timeout_ms
            && !(1_000..=600_000).contains(&timeout)
        {
            return Err("publication link_timeout_ms must be 1000..=600000".into());
        }
        for value in config.configs.values() {
            if value.external_socket.is_some() != value.external_token_backend.is_some() {
                return Err("external counter needs both approved socket and token backend".into());
            }
        }
        if let Some(private) = &config.private {
            if private.hub_issuer.trim().is_empty() || private.tenant.trim().is_empty() {
                return Err("node private entry requires hub issuer and tenant".into());
            }
            if private.approved_public_keys.is_empty() {
                return Err("node private entry requires at least one approved public key".into());
            }
            for (kid, key) in &private.approved_public_keys {
                if kid.is_empty() {
                    return Err("approved public key kid must not be empty".into());
                }
                if key.len() != 64 || !key.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(format!(
                        "approved public key {kid} must be 64 hex characters (raw Ed25519)"
                    ));
                }
            }
            if private.direct_listen.is_empty() {
                return Err("node direct_listen requires at least one socket address".into());
            }
            let mut seen_listens = BTreeSet::new();
            for entry in &private.direct_listen {
                let listen: std::net::SocketAddr = entry.parse().map_err(|_| {
                    format!("node direct_listen entry {entry} must be a socket address")
                })?;
                if !seen_listens.insert(entry.as_str()) {
                    return Err(format!("node direct_listen entry {entry} is duplicated"));
                }
                if !listen.ip().is_loopback() && !private.allow_remote_direct {
                    return Err(
                        "non-loopback direct_listen requires allow_remote_direct and TLS".into(),
                    );
                }
            }
            for origin in &private.approved_web_origins {
                if !is_valid_origin(origin) {
                    return Err(format!(
                        "approved_web_origins entry {origin} must be a bare http:// or https:// origin"
                    ));
                }
            }
            if let Some(endpoint) = &private.browser_endpoint
                && !is_valid_origin(endpoint)
            {
                return Err(format!(
                    "browser_endpoint {endpoint} must be a bare http:// or https:// origin"
                ));
            }
        }
        if let Some(codex) = &config.codex {
            if codex.backend_binary.trim().is_empty() {
                return Err("codex backend_binary must not be empty".into());
            }
            let mut seen = std::collections::BTreeSet::new();
            for workspace in &codex.workspaces {
                if workspace.id.is_empty()
                    || workspace.display_name.is_empty()
                    || !seen.insert(workspace.id.clone())
                {
                    return Err("codex workspace ids must be non-empty and unique".into());
                }
                if !workspace.root.is_absolute() {
                    return Err("codex workspace root must be an absolute path".into());
                }
            }
        }
        if let Some(omp) = &config.omp {
            if omp.backend_binary.trim().is_empty() {
                return Err("omp backend_binary must not be empty".into());
            }
            if omp.max_concurrent_sessions == 0 || omp.max_concurrent_sessions > 16 {
                return Err("omp max_concurrent_sessions must be 1..=16".into());
            }
            if let Some(model) = &omp.model
                && (!model.contains('/') || model.trim() != model || model.is_empty())
            {
                return Err("omp model must be an exact \"provider/model\" string".into());
            }
            if let Some(mode) = &omp.approval_mode
                && !matches!(mode.as_str(), "always-ask" | "always-ask-cached" | "write")
            {
                return Err(
                    "omp approval_mode must be always-ask, always-ask-cached or write; \
                     auto-approving modes are refused"
                        .into(),
                );
            }
            let mut seen = std::collections::BTreeSet::new();
            for workspace in &omp.workspaces {
                if workspace.id.is_empty()
                    || workspace.display_name.is_empty()
                    || !seen.insert(workspace.id.clone())
                {
                    return Err("omp workspace ids must be non-empty and unique".into());
                }
                if !workspace.root.is_absolute() {
                    return Err("omp workspace root must be an absolute path".into());
                }
            }
        }
        if let Some(llm) = &config.llm {
            if llm.providers.is_empty() {
                return Err("llm section requires at least one provider".into());
            }
            let mut seen = std::collections::BTreeSet::new();
            for provider in &llm.providers {
                if provider.id.is_empty() || !seen.insert(provider.id.clone()) {
                    return Err("llm provider ids must be non-empty and unique".into());
                }
                if !provider.base_url.starts_with("http://")
                    && !provider.base_url.starts_with("https://")
                {
                    return Err(format!(
                        "llm provider {} base_url must start with http:// or https://",
                        provider.id
                    ));
                }
                if provider.base_url.contains(['?', '#', ' ', '\t']) {
                    return Err(format!(
                        "llm provider {} base_url must be a bare origin path without query or fragment",
                        provider.id
                    ));
                }
                if let Some(backend) = &provider.api_key_backend
                    && backend.trim().is_empty()
                {
                    return Err(format!(
                        "llm provider {} api_key_backend must not be empty",
                        provider.id
                    ));
                }
                for model in &provider.models_allowlist {
                    if model.trim().is_empty() {
                        return Err(format!(
                            "llm provider {} models_allowlist entries must be non-empty",
                            provider.id
                        ));
                    }
                }
                if let Some(timeout) = provider.timeout_ms
                    && !(1_000..=600_000).contains(&timeout)
                {
                    return Err(format!(
                        "llm provider {} timeout_ms must be 1000..=600000",
                        provider.id
                    ));
                }
            }
        }
        Ok(config)
    }
}

/// `direct_listen` accepts one socket-address string or a list of them; the
/// single-value form keeps older configs valid (one config key, no dual track).
fn string_or_vec<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct StringOrVec;
    impl<'de> serde::de::Visitor<'de> for StringOrVec {
        type Value = Vec<String>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a socket address string or a list of them")
        }
        fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
            Ok(vec![value.to_string()])
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> Result<Self::Value, A::Error> {
            let mut entries = Vec::new();
            while let Some(entry) = seq.next_element::<String>()? {
                entries.push(entry);
            }
            Ok(entries)
        }
    }
    deserializer.deserialize_any(StringOrVec)
}

/// Same shape as the host's origin check: a bare scheme+authority string.
fn is_valid_origin(origin: &str) -> bool {
    let authority = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"));
    let Some(authority) = authority else {
        return false;
    };
    !authority.is_empty()
        && !authority.contains(['/', '?', '#', '@'])
        && authority.chars().all(|c| !c.is_whitespace())
}

/// Approved token backends — the canonical rules live in
/// `conex_core::secrets`; the agent adds only its config-level entry point.
pub fn read_secret(backend: &str) -> Result<String, String> {
    conex_core::secrets::read_secret_string(backend)
}

#[cfg(test)]
mod tests {
    /// A minimal otherwise-valid node config; `private_block` is appended
    /// verbatim so each test exercises its own `[private]` shape.
    fn load_with_private(private_block: &str) -> Result<super::NodeConfig, String> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("node.toml");
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::write(
            &path,
            format!(
                r#"node_id = "01ARZ3NDEKTSV4RRFFQ69G5FAV"
node_ref = "test-node"
operator_principal = "01ARZ3NDEKTSV4RRFFQ69G5FAW"
data_dir = "{}"
local_socket = "{}"
applications = ["app.toml"]
permissions = ["agent.read"]

[publication]
url = "ws://127.0.0.1:1/wss"
token_backend = "env:CONEX_NODE_TOKEN"
space_id = "private"
integration_id = "local"
endpoint_prefix = "test"
allow_loopback_ws = true
exposure_principals = []
exposure_tenants = []

{private_block}
"#,
                data_dir.display(),
                data_dir.join("operator.sock").display(),
            ),
        )
        .unwrap();
        super::NodeConfig::load(&path)
    }

    #[test]
    fn invalid_node_config_does_not_echo_secret_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("invalid.toml");
        let secret = "private-node-config-canary-26aa";
        std::fs::write(&path, format!("secret='{secret}'\n")).unwrap();
        let error = super::NodeConfig::load(&path)
            .err()
            .expect("unknown field rejected");
        assert!(!error.contains(secret));
    }

    #[test]
    fn direct_listen_accepts_single_string_backward_compatible() {
        let config = load_with_private(
            r#"[private]
hub_issuer = "conex://hub.test"
tenant = "private"
direct_listen = "127.0.0.1:7451"
approved_public_keys = { test = "1111111111111111111111111111111111111111111111111111111111111111" }
approved_web_origins = []
allow_remote_direct = false
"#,
        )
        .expect("single-value direct_listen still parses");
        assert_eq!(config.private.unwrap().direct_listen, ["127.0.0.1:7451"]);
    }

    #[test]
    fn direct_listen_accepts_loopback_and_remote_list() {
        let config = load_with_private(
            r#"[private]
hub_issuer = "conex://hub.test"
tenant = "private"
direct_listen = ["127.0.0.1:7451", "192.168.8.228:7451"]
approved_public_keys = { test = "1111111111111111111111111111111111111111111111111111111111111111" }
approved_web_origins = []
allow_remote_direct = true
"#,
        )
        .expect("loopback + LAN list with remote ack parses");
        assert_eq!(
            config.private.unwrap().direct_listen,
            ["127.0.0.1:7451", "192.168.8.228:7451"]
        );
    }

    #[test]
    fn direct_listen_rejects_remote_address_without_ack() {
        let error = load_with_private(
            r#"[private]
hub_issuer = "conex://hub.test"
tenant = "private"
direct_listen = ["127.0.0.1:7451", "192.168.8.228:7451"]
approved_public_keys = { test = "1111111111111111111111111111111111111111111111111111111111111111" }
approved_web_origins = []
allow_remote_direct = false
"#,
        )
        .err()
        .expect("non-loopback entry without the ack is rejected");
        assert!(error.contains("allow_remote_direct"), "{error}");
    }

    #[test]
    fn browser_endpoint_accepts_bare_origin_and_parses() {
        let config = load_with_private(
            r#"[private]
hub_issuer = "conex://hub.test"
tenant = "private"
direct_listen = ["127.0.0.1:7451", "192.168.8.228:7451"]
approved_public_keys = { test = "1111111111111111111111111111111111111111111111111111111111111111" }
approved_web_origins = []
allow_remote_direct = true
browser_endpoint = "https://conex-node.lszio.space"
"#,
        )
        .expect("browser-endpoint advertisement parses");
        assert_eq!(
            config.private.unwrap().browser_endpoint.as_deref(),
            Some("https://conex-node.lszio.space")
        );
    }

    #[test]
    fn browser_endpoint_rejects_paths_userinfo_and_schemes() {
        for bad in [
            "https://conex-node.lszio.space/wss",
            "https://alice@conex-node.lszio.space",
            "ftp://conex-node.lszio.space",
            "https://conex-node.lszio.space?q=1",
            "conex-node.lszio.space",
            "",
        ] {
            let error = load_with_private(&format!(
                r#"[private]
hub_issuer = "conex://hub.test"
tenant = "private"
direct_listen = ["127.0.0.1:7451"]
approved_public_keys = {{ test = "1111111111111111111111111111111111111111111111111111111111111111" }}
approved_web_origins = []
allow_remote_direct = false
browser_endpoint = "{bad}"
"#,
            ))
            .err()
            .unwrap_or_else(|| panic!("browser_endpoint {bad:?} must be rejected"));
            assert!(error.contains("browser_endpoint"), "{error}");
        }
    }

    #[test]
    fn direct_listen_rejects_empty_bad_and_duplicate_entries() {
        let empty = load_with_private(
            r#"[private]
hub_issuer = "conex://hub.test"
tenant = "private"
direct_listen = []
approved_public_keys = { test = "1111111111111111111111111111111111111111111111111111111111111111" }
approved_web_origins = []
allow_remote_direct = false
"#,
        )
        .err()
        .expect("empty list rejected");
        assert!(empty.contains("at least one"), "{empty}");

        let bad = load_with_private(
            r#"[private]
hub_issuer = "conex://hub.test"
tenant = "private"
direct_listen = ["127.0.0.1:7451", "not-a-socket"]
approved_public_keys = { test = "1111111111111111111111111111111111111111111111111111111111111111" }
approved_web_origins = []
allow_remote_direct = false
"#,
        )
        .err()
        .expect("unparseable address rejected");
        assert!(bad.contains("not-a-socket"), "{bad}");

        let duplicate = load_with_private(
            r#"[private]
hub_issuer = "conex://hub.test"
tenant = "private"
direct_listen = ["127.0.0.1:7451", "127.0.0.1:7451"]
approved_public_keys = { test = "1111111111111111111111111111111111111111111111111111111111111111" }
approved_web_origins = []
allow_remote_direct = false
"#,
        )
        .err()
        .expect("duplicate entries rejected");
        assert!(duplicate.contains("duplicated"), "{duplicate}");
    }
}
