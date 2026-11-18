//! Evaluate approved application definitions once, before spawning any worker or
//! contacting the hub. Runtime factories receive node-owned creation identity.
use crate::application::{
    ApprovedFactory, ApprovedRemoteEndpoint, ImplementationEntry, ImplementationRegistry,
    SourceStrategy, resolve_application,
};
use crate::node_config::{ApprovedCounterConfig, NodeConfig};
use crate::node_types::{PreparedApplication, PreparedLocalModule};
use conex_sdk::{Contract, Execution, Method, ModuleRef, RemoteBinding};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::sync::Arc;

/// Fixed-size, unambiguous persistent identity for the (app, module) pair.
pub fn module_key(app: &str, module: &str) -> String {
    let mut digest = Sha256::new();
    digest.update((app.len() as u64).to_be_bytes());
    digest.update(app.as_bytes());
    digest.update(module.as_bytes());
    hex::encode(digest.finalize())
}

pub fn counter_metadata() -> Result<Arc<Contract>, String> {
    Contract::new(
        "conex.counter",
        BTreeMap::from([
            (
                "counter/read".into(),
                Method::new(
                    "conex.CounterReadInput",
                    "conex.CounterResult",
                    Execution::ReadOnly,
                ),
            ),
            (
                "counter/add".into(),
                Method::new(
                    "conex.CounterAddInput",
                    "conex.CounterResult",
                    Execution::NonReplayable,
                ),
            ),
        ]),
        BTreeMap::new(),
    )
    .map(Arc::new)
    .map_err(|error| error.to_string())
}

pub fn load_applications(config: &NodeConfig) -> Result<Vec<PreparedApplication>, String> {
    let metadata = counter_metadata()?;
    let contracts = BTreeMap::from([(
        metadata.id.clone(),
        metadata.methods.keys().cloned().collect::<BTreeSet<_>>(),
    )]);
    let configs: BTreeMap<_, _> = config.configs.iter().map(|(key, value)| {
        (key.clone(), serde_json::json!({"external_socket":value.external_socket,"external_token_backend":value.external_token_backend}))
    }).collect();
    let mut entries = Vec::new();
    for (key, external) in [("controlled-counter", false), ("external-counter", true)] {
        let factory: ApprovedFactory = Arc::new(move |value| {
            let approved = if value.is_null() {
                ApprovedCounterConfig {
                    external_socket: None,
                    external_token_backend: None,
                }
            } else {
                serde_json::from_value::<ApprovedCounterConfig>(value.clone())
                    .map_err(|_| "invalid approved counter configuration")?
            };
            if external != approved.external_socket.is_some()
                || external != approved.external_token_backend.is_some()
            {
                return Err("implementation/config_ref mismatch".into());
            }
            Ok(crate::builtins::factory(approved, external))
        });
        entries.push(ImplementationEntry::new(
            key,
            factory,
            contracts.clone(),
            configs.clone(),
            config.permissions.clone(),
            SourceStrategy::RelayAllowed,
        )?);
    }
    // 派生计数器（A14 骨架）：消费依赖名 `upstream` 的显式远程绑定并按同一
    // 契约再发布；应用包必须以 [[remote_bindings]] name="upstream" 覆盖。
    {
        let factory: ApprovedFactory = Arc::new(|value| {
            if !value.is_null() {
                return Err("derived-counter implementation does not take package config".into());
            }
            Ok(crate::builtins::derived_factory())
        });
        entries.push(
            ImplementationEntry::new(
                "derived-counter",
                factory,
                contracts.clone(),
                BTreeMap::new(),
                config.permissions.clone(),
                SourceStrategy::RelayAllowed,
            )?
            .with_remote_deps(&["upstream"]),
        );
    }
    // OMP 适配器仅在节点配置了 [omp] 后端时可用；应用包引用 "omp" 而节点
    // 未配置时 resolve 阶段即拒绝（unknown implementation），不静默降级。
    if let Some(omp) = &config.omp {
        let omp = omp.clone();
        let factory: ApprovedFactory = Arc::new(move |value| {
            if !value.is_null() {
                return Err("omp implementation does not take package config".into());
            }
            Ok(crate::adapters::omp::factory(omp.clone()))
        });
        entries.push(ImplementationEntry::new(
            // 实现名 = 端点 adapter 词表（proto 权威，刀9 分派单源）。
            crate::adapters::omp::ADAPTER,
            factory,
            crate::adapters::common::agent_registry_contracts()?,
            BTreeMap::new(),
            config.permissions.clone(),
            SourceStrategy::DirectOnly,
        )?);
    }
    // Codex 适配器：owned stdio app-server 形态（外部 WS 形态待本机接入
    // 形态核实后接线，见 adapters/codex.rs 头注）。
    if let Some(codex) = &config.codex {
        let codex = codex.clone();
        let factory: ApprovedFactory = Arc::new(move |value| {
            if !value.is_null() {
                return Err("codex implementation does not take package config".into());
            }
            Ok(crate::adapters::codex::factory(codex.clone()))
        });
        entries.push(ImplementationEntry::new(
            // 实现名 = 端点 adapter 词表（proto 权威，刀9 分派单源）。
            crate::adapters::codex::ADAPTER,
            factory,
            crate::adapters::common::agent_registry_contracts()?,
            BTreeMap::new(),
            config.permissions.clone(),
            SourceStrategy::DirectOnly,
        )?);
    }
    // P6 内置领域模块：指标与关系投影，像普通模块一样提供自身契约。
    if config.metrics.is_some() {
        let factory: ApprovedFactory = Arc::new(|value| {
            if !value.is_null() {
                return Err("node-metrics implementation does not take package config".into());
            }
            Ok(crate::modules::metrics::factory(
                crate::node_config::MetricsModuleConfig { enabled: true },
            ))
        });
        entries.push(ImplementationEntry::new(
            // 内置模块实现名单源于实现模块自身的常量（非 proto 适配器词表）。
            crate::modules::metrics::IMPLEMENTATION_ID,
            factory,
            BTreeMap::from([(
                "conex.metrics".to_string(),
                BTreeSet::from(["metrics/read".to_string()]),
            )]),
            BTreeMap::new(),
            config.permissions.clone(),
            SourceStrategy::DirectOnly,
        )?);
    }
    {
        let factory: ApprovedFactory = Arc::new(|value| {
            if !value.is_null() {
                return Err("node-relations implementation does not take package config".into());
            }
            Ok(crate::modules::relations::factory(
                crate::node_config::MetricsModuleConfig { enabled: true },
            ))
        });
        entries.push(ImplementationEntry::new(
            // 内置模块实现名单源于实现模块自身的常量（非 proto 适配器词表）。
            crate::modules::relations::IMPLEMENTATION_ID,
            factory,
            BTreeMap::from([(
                "conex.relations".to_string(),
                BTreeSet::from([
                    "relations/list".to_string(),
                    "tags/list".to_string(),
                    "tags/put".to_string(),
                    "tags/delete".to_string(),
                ]),
            )]),
            BTreeMap::new(),
            config.permissions.clone(),
            SourceStrategy::DirectOnly,
        )?);
    }
    // P10 LLM 提供者：OpenAI 兼容上游适配（首实例 omniroute）。RelayAllowed
    // 是本模块的存在目的——hub 网关经中心转发调用；应用包 permissions 需含
    // 字面点号权限 llm.providers.list / llm.chat。
    if let Some(llm) = &config.llm {
        let llm = llm.clone();
        let factory: ApprovedFactory = Arc::new(move |value| {
            if !value.is_null() {
                return Err("node-llm implementation does not take package config".into());
            }
            Ok(crate::modules::llm::factory(llm.clone()))
        });
        entries.push(ImplementationEntry::new(
            "node-llm",
            factory,
            BTreeMap::from([(
                "conex.llm".to_string(),
                BTreeSet::from(["llm/providers/list".to_string(), "llm/chat".to_string()]),
            )]),
            BTreeMap::new(),
            config.permissions.clone(),
            SourceStrategy::RelayAllowed,
        )?);
    }
    let approved_remotes = config
        .remote_endpoints
        .iter()
        .map(|endpoint| {
            ApprovedRemoteEndpoint::new(
                &endpoint.node_ref,
                &endpoint.provider_endpoint_ref,
                &endpoint.contract_id,
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let registry = ImplementationRegistry::new(entries, approved_remotes)?;
    let mut resolved = Vec::new();
    let mut ids = BTreeSet::new();
    for path in &config.applications {
        let file = std::fs::File::open(path)
            .map_err(|error| format!("application read {}: {error}", path.display()))?;
        let mut bytes = Vec::new();
        file.take((crate::application::MAX_PACKAGE_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        let application =
            resolve_application(&bytes, &registry, &config.node_ref, &config.permissions)
                .map_err(|error| format!("application {}: {error}", path.display()))?;
        if !ids.insert(application.app_id.clone()) {
            return Err(format!("duplicate installed app_id {}", application.app_id));
        }
        resolved.push(application);
    }
    // Configuration parsing and all factory preparation succeed for every app
    // before Node receives any executable start closure.
    let mut applications = Vec::new();
    let mut endpoints = BTreeSet::new();
    for application in resolved {
        let mut ordered_modules = Vec::new();
        for module in &application.ordered_modules {
            let factory = registry.instantiate(module)?;
            if module
                .exports
                .iter()
                .any(|export| export.strategy == SourceStrategy::RelayAllowed)
                && !endpoints.insert(format!(
                    "{}-{}-{}",
                    config.publication.endpoint_prefix, application.app_id, module.id
                ))
            {
                return Err("duplicate application publication endpoint".into());
            }
            ordered_modules.push(PreparedLocalModule {
                name: module.id.clone(),
                module_key: module_key(&application.app_id, &module.id),
                dependencies: module
                    .local_dependencies
                    .iter()
                    .map(|dependency| (dependency.alias.clone(), dependency.target_id.clone()))
                    .collect(),
                remote_deps: registry.remote_deps(&module.implementation),
                permissions: module.permissions.iter().cloned().collect(),
                relay_allowed: module
                    .exports
                    .iter()
                    .any(|export| export.strategy == SourceStrategy::RelayAllowed),
                exposed_methods: module
                    .exports
                    .iter()
                    .flat_map(|export| export.members.iter())
                    .filter(|method| crate::adapters::method_allowed(&module.permissions, method))
                    .cloned()
                    .collect(),
                factory,
            });
        }
        let mut bindings = Vec::new();
        for binding in application.remote_bindings {
            let approved = config
                .remote_endpoints
                .iter()
                .find(|endpoint| {
                    endpoint.node_ref == binding.node_ref
                        && endpoint.provider_endpoint_ref == binding.provider_endpoint_ref
                        && endpoint.contract_id == binding.contract_id
                })
                .ok_or("remote binding not approved")?;
            if approved.contract_id != metadata.id {
                return Err("remote contract not installed".into());
            }
            bindings.push(RemoteBinding {
                dependency: binding.name,
                target: ModuleRef {
                    space_id: approved.space_id.clone(),
                    provider_endpoint_id: approved.provider_endpoint_id.clone(),
                    registration_id: approved.registration_id.clone(),
                    contract_id: approved.contract_id.clone(),
                },
                contract: metadata.clone(),
            });
        }
        applications.push(PreparedApplication {
            app_id: application.app_id,
            ordered_modules,
            bindings,
        });
    }
    Ok(applications)
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn ambiguous_labels_do_not_share_generations_or_ownership_constraints() {
        let dir = tempfile::tempdir().unwrap();
        let store =
            conex_agent_domain::Store::open(dir.path().join("node.db"), "node", Default::default())
                .await
                .unwrap();
        let left = super::module_key("a/b", "c");
        let right = super::module_key("a", "b/c");
        assert_eq!(store.next_module_generation(&left).await.unwrap(), 1);
        assert_eq!(store.next_module_generation(&right).await.unwrap(), 1);
        assert_eq!(store.next_module_generation(&left).await.unwrap(), 2);
    }
}
