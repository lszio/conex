use async_trait::async_trait;
use conex_proto::{ConexError, ExportPolicy};
use conex_runtime::{CapabilityRegistry, Module, call_fn};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PingInput {
    pub label: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct PingOutput {
    pub ok: bool,
    pub label: String,
}

pub struct MyDomainModule {
    export: ExportPolicy,
}

impl MyDomainModule {
    pub fn new(export: ExportPolicy) -> Self {
        Self { export }
    }
}

#[async_trait]
impl Module for MyDomainModule {
    fn name(&self) -> &str {
        "my-domain"
    }

    fn register(&self, registry: &mut CapabilityRegistry) -> Result<(), ConexError> {
        registry.register(call_fn(
            "my-domain/ping",
            self.export,
            "Starter capability template",
            false,
            |_ctx, input: PingInput| async move {
                Ok(PingOutput {
                    ok: true,
                    label: input.label,
                })
            },
        ))
    }
}
