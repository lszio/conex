#![forbid(unsafe_code)]

pub mod auth;
pub mod capability;
pub mod layer;

pub use auth::GrantAuthority;
pub use capability::{
    CallContext, CapabilityHandler, CapabilityRegistry, Invocation, Module, StreamSender,
    WatchMessage, WatchSender, call_fn, stream_fn, watch_fn,
};
pub use layer::{Layer, LayerStack, PolicyLayer, RedactingAuditLayer};
