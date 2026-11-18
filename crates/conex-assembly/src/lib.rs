//! Assembly root: the only place provider factories are registered.
//! Per-kind 描述表（kind → validate/build/attachment 投影/factory）在
//! [`provider_kinds`]；本模块的注册项由该表派生（刀9 分派单源）。
#![forbid(unsafe_code)]
use conex_core::{FactoryFn, FactoryKey, Installation, Registry, RegistryError};

pub mod provider_kinds;

pub use provider_kinds::{AgentSpec, EndpointSpec, ProviderBuild, provider_kind, provider_kinds};

pub const P0_PROTOCOL: &str = "conex";
pub const P0_VERSION: u32 = 1;

/// Registry 注册项：由 per-kind 表派生（`factory: Some` 的 kind 才进
/// Registry；source-remote 是反向 agent 路径，不走 Registry，其路由特例
/// 见 conex-host/src/serve.rs）。
pub fn factories() -> Vec<(FactoryKey, FactoryFn)> {
    provider_kinds()
        .iter()
        .filter_map(|entry| {
            entry.factory.map(|factory| {
                (
                    FactoryKey {
                        kind: entry.kind.into(),
                        protocol: P0_PROTOCOL.into(),
                        version: P0_VERSION,
                    },
                    factory,
                )
            })
        })
        .collect()
}

pub fn register_all(registry: &mut Registry) -> Result<(), RegistryError> {
    for (key, factory) in factories() {
        registry.register_factory(key, factory)?;
    }
    Ok(())
}

pub fn install_all(
    registry: &mut Registry,
    installations: Vec<Installation>,
) -> Result<(), RegistryError> {
    for installation in installations {
        registry.install(installation)?;
    }
    Ok(())
}
