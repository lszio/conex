use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::ConexError;

/// Export visibility policy enforced at both node and hub boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "kebab-case")]
pub enum ExportPolicy {
    /// May only be invoked directly on the node; hub relay is forbidden.
    DirectOnly,
    /// May be relayed through an authorized hub or invoked directly.
    RelayAllowed,
}

/// The three orthogonal interaction primitives supported by Conex.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKind {
    Call,
    Stream,
    Watch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    User,
    Node,
    ApiKey,
}

/// Verified caller or node identity. Never trusted from raw user payload.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, TS)]
pub struct Principal {
    pub id: String,
    pub kind: PrincipalKind,
}

/// Scoped, time-bounded capability grant verified by Hub and Node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
pub struct Grant {
    pub grant_id: String,
    pub subject: Principal,
    /// Capability patterns permitted by this grant (e.g. "llm/*", "metrics/snapshot", "*").
    pub scopes: Vec<String>,
    /// Optional target node restriction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    /// Whether this grant permits relay through the hub.
    pub allow_relay: bool,
    /// Unix timestamp in seconds when this grant expires.
    pub expires_at: u64,
}

/// Machine-readable descriptor advertised by a node for each mounted capability.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct CapabilityDescriptor {
    /// Canonical capability name, e.g. `llm/chat`, `metrics/snapshot`, `agent/run`.
    pub name: String,
    pub kind: CapabilityKind,
    pub export: ExportPolicy,
    pub description: String,
    /// Whether input/output may contain sensitive user content (never logged or persisted by hub).
    #[serde(default)]
    pub sensitive: bool,
    /// JSON Schema for the capability input (generated via `schemars`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<serde_json::Value>,
    /// JSON Schema for the capability output or chunk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<serde_json::Value>,
}

/// Live presence and capability inventory announced by an autonomous node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
pub struct NodeDescriptor {
    pub node_id: String,
    pub display_name: String,
    /// Monotonic generation incremented on every process start or reconnect.
    pub generation: u64,
    /// Optional self-advertised direct origin (e.g. `https://home-node.lan:8443`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_endpoint: Option<String>,
    pub capabilities: Vec<CapabilityDescriptor>,
}

/// Multiplexed wire frame exchanged over WebSocket between Hub, Nodes, and Clients.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Frame {
    /// Node -> Hub initial registration handshake.
    Hello {
        node: NodeDescriptor,
        token: String,
    },
    /// Hub -> Node handshake acknowledgement.
    HelloAck {
        hub_id: String,
        accepted_generation: u64,
    },
    /// Node -> Hub periodic or on-change inventory update.
    Presence {
        node: NodeDescriptor,
    },
    /// Invoke a `Call` or `Stream` capability on a target node.
    Call {
        call_id: String,
        capability: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generation: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
        input: serde_json::Value,
    },
    /// Single response for a `Call`, or terminal payload for a `Stream`.
    CallResult {
        call_id: String,
        output: serde_json::Value,
    },
    /// Incremental chunk emitted by a `Stream` capability.
    StreamChunk {
        call_id: String,
        seq: u64,
        chunk: serde_json::Value,
    },
    /// Normal completion of a `Stream` capability.
    StreamEnd {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<serde_json::Value>,
    },
    /// Cooperative cancellation for an in-flight `Call`, `Stream`, or `Watch`.
    Cancel {
        call_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generation: Option<u64>,
    },
    /// Subscribe to a `Watch` capability (snapshot + cursor-based deltas).
    Watch {
        call_id: String,
        capability: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u64>,
        input: serde_json::Value,
    },
    /// Authoritative snapshot establishing the baseline cursor for a `Watch`.
    WatchSnapshot {
        call_id: String,
        cursor: u64,
        snapshot: serde_json::Value,
    },
    /// Incremental delta strictly ordered after `WatchSnapshot`.
    WatchDelta {
        call_id: String,
        cursor: u64,
        delta: serde_json::Value,
    },
    /// Terminal error for any `call_id`.
    Error {
        call_id: String,
        error: ConexError,
    },
    Ping {
        ts_ms: u64,
    },
    Pong {
        ts_ms: u64,
    },
}
