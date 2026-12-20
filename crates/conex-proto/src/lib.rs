#![forbid(unsafe_code)]

pub mod domains;
pub mod error;
pub mod wire;

pub use error::{ConexError, ErrorCode};
pub use wire::{
    CapabilityDescriptor, CapabilityKind, ExportPolicy, Frame, Grant, NodeDescriptor, Principal,
    PrincipalKind,
};
