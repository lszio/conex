use std::sync::Arc;
use std::time::Duration;

use conex_proto::{ConexError, ExportPolicy};
use tracing::info;

use crate::capability::Invocation;

/// Composable middleware hook executed around every capability invocation.
pub trait Layer: Send + Sync {
    fn before(&self, inv: &Invocation) -> Result<(), ConexError>;
    fn after(&self, _inv: &Invocation, _elapsed: Duration, _ok: bool) {}
}

/// Ordered stack of middleware layers.
#[derive(Default, Clone)]
pub struct LayerStack {
    layers: Vec<Arc<dyn Layer>>,
}

impl LayerStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_defaults() -> Self {
        Self::new()
            .push(Arc::new(PolicyLayer))
            .push(Arc::new(RedactingAuditLayer))
    }

    pub fn push(mut self, layer: Arc<dyn Layer>) -> Self {
        self.layers.push(layer);
        self
    }

    pub fn run_before(&self, inv: &Invocation) -> Result<(), ConexError> {
        for layer in &self.layers {
            layer.before(inv)?;
        }
        Ok(())
    }

    pub fn run_after(&self, inv: &Invocation, elapsed: Duration, ok: bool) {
        for layer in self.layers.iter().rev() {
            layer.after(inv, elapsed, ok);
        }
    }
}

/// Enforces `direct-only` vs `relay-allowed` export policy.
pub struct PolicyLayer;

impl Layer for PolicyLayer {
    fn before(&self, inv: &Invocation) -> Result<(), ConexError> {
        if inv.is_relayed && inv.capability.export == ExportPolicy::DirectOnly {
            return Err(ConexError::forbidden(format!(
                "capability '{}' is direct-only",
                inv.capability.name
            )));
        }
        Ok(())
    }
}

/// Structured audit layer that never logs payload bodies for sensitive capabilities.
pub struct RedactingAuditLayer;

impl Layer for RedactingAuditLayer {
    fn before(&self, _inv: &Invocation) -> Result<(), ConexError> {
        Ok(())
    }

    fn after(&self, inv: &Invocation, elapsed: Duration, ok: bool) {
        info!(
            call_id = %inv.call_id,
            capability = %inv.capability.name,
            caller = %inv.caller.id,
            relayed = inv.is_relayed,
            sensitive = inv.capability.sensitive,
            ok,
            elapsed_ms = elapsed.as_millis() as u64,
            "capability invocation completed"
        );
    }
}
