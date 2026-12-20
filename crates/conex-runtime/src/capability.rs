use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use conex_proto::{
    CapabilityDescriptor, CapabilityKind, ConexError, ExportPolicy, Principal, PrincipalKind,
};
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::{mpsc, watch};

/// Bounded sender for native capability streaming with backpressure.
#[derive(Clone)]
pub struct StreamSender {
    tx: mpsc::Sender<Result<serde_json::Value, ConexError>>,
}

impl StreamSender {
    pub fn new(capacity: usize) -> (Self, mpsc::Receiver<Result<serde_json::Value, ConexError>>) {
        let (tx, rx) = mpsc::channel(capacity);
        (Self { tx }, rx)
    }

    pub async fn send<T: Serialize>(&self, chunk: &T) -> Result<(), ConexError> {
        let value = serde_json::to_value(chunk)
            .map_err(|e| ConexError::internal(format!("serialize stream chunk: {e}")))?;
        self.tx
            .send(Ok(value))
            .await
            .map_err(|_| ConexError::cancelled("stream consumer closed"))
    }

    pub async fn send_raw(&self, chunk: serde_json::Value) -> Result<(), ConexError> {
        self.tx
            .send(Ok(chunk))
            .await
            .map_err(|_| ConexError::cancelled("stream consumer closed"))
    }

    pub async fn fail(&self, error: ConexError) {
        let _ = self.tx.send(Err(error)).await;
    }
}

/// Wire-ready messages emitted by a `Watch` capability (snapshot + cursor-ordered deltas).
#[derive(Debug, Clone)]
pub enum WatchMessage {
    Snapshot {
        cursor: u64,
        snapshot: serde_json::Value,
    },
    Delta {
        cursor: u64,
        delta: serde_json::Value,
    },
    Error(ConexError),
}

/// Bounded sender for cursor-based `Watch` capabilities.
#[derive(Clone)]
pub struct WatchSender {
    tx: mpsc::Sender<WatchMessage>,
}

impl WatchSender {
    pub fn new(capacity: usize) -> (Self, mpsc::Receiver<WatchMessage>) {
        let (tx, rx) = mpsc::channel(capacity);
        (Self { tx }, rx)
    }

    pub async fn send_snapshot<T: Serialize>(
        &self,
        cursor: u64,
        snapshot: &T,
    ) -> Result<(), ConexError> {
        let value = serde_json::to_value(snapshot)
            .map_err(|e| ConexError::internal(format!("serialize watch snapshot: {e}")))?;
        self.tx
            .send(WatchMessage::Snapshot {
                cursor,
                snapshot: value,
            })
            .await
            .map_err(|_| ConexError::cancelled("watch consumer closed"))
    }

    pub async fn send_delta<T: Serialize>(
        &self,
        cursor: u64,
        delta: &T,
    ) -> Result<(), ConexError> {
        let value = serde_json::to_value(delta)
            .map_err(|e| ConexError::internal(format!("serialize watch delta: {e}")))?;
        self.tx
            .send(WatchMessage::Delta {
                cursor,
                delta: value,
            })
            .await
            .map_err(|_| ConexError::cancelled("watch consumer closed"))
    }

    pub async fn fail(&self, error: ConexError) {
        let _ = self.tx.send(WatchMessage::Error(error)).await;
    }
}

/// Execution context passed into every capability invocation.
#[derive(Clone)]
pub struct CallContext {
    pub call_id: String,
    pub caller: Principal,
    pub is_relayed: bool,
    cancel_rx: watch::Receiver<bool>,
    registry: Arc<CapabilityRegistry>,
}

impl CallContext {
    pub fn new(
        call_id: impl Into<String>,
        caller: Principal,
        is_relayed: bool,
        cancel_rx: watch::Receiver<bool>,
        registry: Arc<CapabilityRegistry>,
    ) -> Self {
        Self {
            call_id: call_id.into(),
            caller,
            is_relayed,
            cancel_rx,
            registry,
        }
    }

    pub fn is_cancelled(&self) -> bool {
        *self.cancel_rx.borrow()
    }

    pub async fn cancelled(&mut self) {
        while !*self.cancel_rx.borrow() {
            if self.cancel_rx.changed().await.is_err() {
                return;
            }
        }
    }

    /// Invoke another locally mounted capability (SICP module composition).
    ///
    /// Preserves `is_relayed` so a composed `RelayAllowed` capability cannot
    /// accidentally launder a `DirectOnly` dependency over the hub relay.
    pub async fn call_local<Req, Res>(
        &self,
        capability: &str,
        input: &Req,
    ) -> Result<Res, ConexError>
    where
        Req: Serialize,
        Res: DeserializeOwned,
    {
        let raw_in = serde_json::to_value(input)
            .map_err(|e| ConexError::invalid_input(format!("encode local input: {e}")))?;
        let raw_out = self
            .registry
            .dispatch_call(
                capability,
                raw_in,
                self.caller.clone(),
                self.is_relayed,
                self.cancel_rx.clone(),
            )
            .await?;
        serde_json::from_value(raw_out)
            .map_err(|e| ConexError::internal(format!("decode local output: {e}")))
    }
}

/// Low-level untyped capability handler registered in a node.
#[async_trait]
pub trait CapabilityHandler: Send + Sync {
    fn descriptor(&self) -> CapabilityDescriptor;

    async fn call(
        &self,
        _ctx: CallContext,
        _input: serde_json::Value,
    ) -> Result<serde_json::Value, ConexError> {
        Err(ConexError::invalid_input(format!(
            "capability '{}' does not support unary call",
            self.descriptor().name
        )))
    }

    async fn stream(
        &self,
        _ctx: CallContext,
        _input: serde_json::Value,
        _tx: StreamSender,
    ) -> Result<Option<serde_json::Value>, ConexError> {
        Err(ConexError::invalid_input(format!(
            "capability '{}' does not support streaming",
            self.descriptor().name
        )))
    }

    async fn watch(
        &self,
        _ctx: CallContext,
        _cursor: Option<u64>,
        _input: serde_json::Value,
        _tx: WatchSender,
    ) -> Result<(), ConexError> {
        Err(ConexError::invalid_input(format!(
            "capability '{}' does not support watch subscriptions",
            self.descriptor().name
        )))
    }
}

/// A composable domain module that mounts one or more capabilities on a node.
#[async_trait]
pub trait Module: Send + Sync {
    fn name(&self) -> &str;
    fn register(&self, registry: &mut CapabilityRegistry) -> Result<(), ConexError>;
    async fn shutdown(&self) {}
}

/// Typed builder for unary `Call` capabilities with automatic JSON Schema generation.
pub fn call_fn<Req, Res, F, Fut>(
    name: impl Into<String>,
    export: ExportPolicy,
    description: impl Into<String>,
    sensitive: bool,
    func: F,
) -> Arc<dyn CapabilityHandler>
where
    Req: DeserializeOwned + JsonSchema + Send + Sync + 'static,
    Res: Serialize + JsonSchema + Send + Sync + 'static,
    F: Fn(CallContext, Req) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Res, ConexError>> + Send + 'static,
{
    let input_schema = serde_json::to_value(schemars::schema_for!(Req)).ok();
    let output_schema = serde_json::to_value(schemars::schema_for!(Res)).ok();
    let descriptor = CapabilityDescriptor {
        name: name.into(),
        kind: CapabilityKind::Call,
        export,
        description: description.into(),
        sensitive,
        input_schema,
        output_schema,
    };

    struct TypedCall<Req, Res, F, Fut> {
        descriptor: CapabilityDescriptor,
        func: F,
        _marker: std::marker::PhantomData<fn(Req) -> (Res, Fut)>,
    }

    #[async_trait]
    impl<Req, Res, F, Fut> CapabilityHandler for TypedCall<Req, Res, F, Fut>
    where
        Req: DeserializeOwned + Send + Sync + 'static,
        Res: Serialize + Send + Sync + 'static,
        F: Fn(CallContext, Req) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Res, ConexError>> + Send + 'static,
    {
        fn descriptor(&self) -> CapabilityDescriptor {
            self.descriptor.clone()
        }

        async fn call(
            &self,
            ctx: CallContext,
            input: serde_json::Value,
        ) -> Result<serde_json::Value, ConexError> {
            let typed: Req = serde_json::from_value(input)
                .map_err(|e| ConexError::invalid_input(format!("invalid input: {e}")))?;
            let out = (self.func)(ctx, typed).await?;
            serde_json::to_value(out)
                .map_err(|e| ConexError::internal(format!("serialize output: {e}")))
        }
    }

    Arc::new(TypedCall {
        descriptor,
        func,
        _marker: std::marker::PhantomData,
    })
}

/// Typed builder for native `Stream` capabilities with automatic JSON Schema generation.
pub fn stream_fn<Req, Chunk, F, Fut>(
    name: impl Into<String>,
    export: ExportPolicy,
    description: impl Into<String>,
    sensitive: bool,
    func: F,
) -> Arc<dyn CapabilityHandler>
where
    Req: DeserializeOwned + JsonSchema + Send + Sync + 'static,
    Chunk: Serialize + JsonSchema + Send + Sync + 'static,
    F: Fn(CallContext, Req, StreamSender) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Option<serde_json::Value>, ConexError>> + Send + 'static,
{
    let input_schema = serde_json::to_value(schemars::schema_for!(Req)).ok();
    let output_schema = serde_json::to_value(schemars::schema_for!(Chunk)).ok();
    let descriptor = CapabilityDescriptor {
        name: name.into(),
        kind: CapabilityKind::Stream,
        export,
        description: description.into(),
        sensitive,
        input_schema,
        output_schema,
    };

    struct TypedStream<Req, Chunk, F, Fut> {
        descriptor: CapabilityDescriptor,
        func: F,
        _marker: std::marker::PhantomData<fn(Req, Chunk) -> Fut>,
    }

    #[async_trait]
    impl<Req, Chunk, F, Fut> CapabilityHandler for TypedStream<Req, Chunk, F, Fut>
    where
        Req: DeserializeOwned + Send + Sync + 'static,
        Chunk: Serialize + Send + Sync + 'static,
        F: Fn(CallContext, Req, StreamSender) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Option<serde_json::Value>, ConexError>> + Send + 'static,
    {
        fn descriptor(&self) -> CapabilityDescriptor {
            self.descriptor.clone()
        }

        async fn stream(
            &self,
            ctx: CallContext,
            input: serde_json::Value,
            tx: StreamSender,
        ) -> Result<Option<serde_json::Value>, ConexError> {
            let typed: Req = serde_json::from_value(input)
                .map_err(|e| ConexError::invalid_input(format!("invalid input: {e}")))?;
            (self.func)(ctx, typed, tx).await
        }
    }

    Arc::new(TypedStream::<Req, Chunk, F, Fut> {
        descriptor,
        func,
        _marker: std::marker::PhantomData,
    })
}

/// Typed builder for cursor-based `Watch` capabilities (snapshot + ordered deltas).
pub fn watch_fn<Req, Snap, F, Fut>(
    name: impl Into<String>,
    export: ExportPolicy,
    description: impl Into<String>,
    sensitive: bool,
    func: F,
) -> Arc<dyn CapabilityHandler>
where
    Req: DeserializeOwned + JsonSchema + Send + Sync + 'static,
    Snap: Serialize + JsonSchema + Send + Sync + 'static,
    F: Fn(CallContext, Option<u64>, Req, WatchSender) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<(), ConexError>> + Send + 'static,
{
    let input_schema = serde_json::to_value(schemars::schema_for!(Req)).ok();
    let output_schema = serde_json::to_value(schemars::schema_for!(Snap)).ok();
    let descriptor = CapabilityDescriptor {
        name: name.into(),
        kind: CapabilityKind::Watch,
        export,
        description: description.into(),
        sensitive,
        input_schema,
        output_schema,
    };

    struct TypedWatch<Req, Snap, F, Fut> {
        descriptor: CapabilityDescriptor,
        func: F,
        _marker: std::marker::PhantomData<fn(Req, Snap) -> Fut>,
    }

    #[async_trait]
    impl<Req, Snap, F, Fut> CapabilityHandler for TypedWatch<Req, Snap, F, Fut>
    where
        Req: DeserializeOwned + Send + Sync + 'static,
        Snap: Serialize + Send + Sync + 'static,
        F: Fn(CallContext, Option<u64>, Req, WatchSender) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), ConexError>> + Send + 'static,
    {
        fn descriptor(&self) -> CapabilityDescriptor {
            self.descriptor.clone()
        }

        async fn watch(
            &self,
            ctx: CallContext,
            cursor: Option<u64>,
            input: serde_json::Value,
            tx: WatchSender,
        ) -> Result<(), ConexError> {
            let typed: Req = serde_json::from_value(input)
                .map_err(|e| ConexError::invalid_input(format!("invalid input: {e}")))?;
            (self.func)(ctx, cursor, typed, tx).await
        }
    }

    Arc::new(TypedWatch::<Req, Snap, F, Fut> {
        descriptor,
        func,
        _marker: std::marker::PhantomData,
    })
}

/// Invocation metadata exposed to middleware layers.
#[derive(Debug, Clone)]
pub struct Invocation {
    pub call_id: String,
    pub capability: CapabilityDescriptor,
    pub caller: Principal,
    pub is_relayed: bool,
}

/// Registry holding all capabilities mounted on a node.
#[derive(Default)]
pub struct CapabilityRegistry {
    handlers: HashMap<String, Arc<dyn CapabilityHandler>>,
}

impl CapabilityRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, handler: Arc<dyn CapabilityHandler>) -> Result<(), ConexError> {
        let name = handler.descriptor().name;
        if self.handlers.contains_key(&name) {
            return Err(ConexError::invalid_input(format!(
                "duplicate capability registration: {name}"
            )));
        }
        self.handlers.insert(name, handler);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn CapabilityHandler>> {
        self.handlers.get(name).cloned()
    }

    pub fn descriptors(&self) -> Vec<CapabilityDescriptor> {
        let mut items: Vec<_> = self.handlers.values().map(|h| h.descriptor()).collect();
        items.sort_by(|a, b| a.name.cmp(&b.name));
        items
    }

    pub fn dispatch_call(
        self: &Arc<Self>,
        capability: &str,
        input: serde_json::Value,
        caller: Principal,
        is_relayed: bool,
        cancel_rx: watch::Receiver<bool>,
    ) -> Pin<Box<dyn Future<Output = Result<serde_json::Value, ConexError>> + Send + '_>> {
        let capability = capability.to_string();
        Box::pin(async move {
            let handler = self
                .get(&capability)
                .ok_or_else(|| ConexError::not_found(format!("capability not found: {capability}")))?;
            let desc = handler.descriptor();
            if is_relayed && desc.export == ExportPolicy::DirectOnly {
                return Err(ConexError::forbidden(format!(
                    "capability '{capability}' is direct-only and cannot be relayed"
                )));
            }
            let ctx = CallContext::new(
                ulid::Ulid::new().to_string(),
                caller,
                is_relayed,
                cancel_rx,
                Arc::clone(self),
            );
            handler.call(ctx, input).await
        })
    }

    pub fn local_principal() -> Principal {
        Principal {
            id: "local".to_string(),
            kind: PrincipalKind::Node,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use conex_proto::ErrorCode;

    #[tokio::test]
    async fn call_local_preserves_is_relayed_and_blocks_direct_only_laundering() {
        let mut reg = CapabilityRegistry::new();
        reg.register(call_fn(
            "secret/read",
            ExportPolicy::DirectOnly,
            "Direct-only secret reader",
            true,
            |_ctx, _in: serde_json::Value| async move { Ok(serde_json::json!({"ok": true})) },
        ))
        .unwrap();
        reg.register(call_fn(
            "public/wrapper",
            ExportPolicy::RelayAllowed,
            "Composed wrapper attempting to call secret/read",
            false,
            |ctx, _in: serde_json::Value| async move {
                let res: serde_json::Value =
                    ctx.call_local("secret/read", &serde_json::json!({})).await?;
                Ok(res)
            },
        ))
        .unwrap();

        let reg = Arc::new(reg);
        let (_tx, rx) = watch::channel(false);

        // Direct caller succeeds through composition.
        let ok = reg
            .dispatch_call(
                "public/wrapper",
                serde_json::json!({}),
                CapabilityRegistry::local_principal(),
                false,
                rx.clone(),
            )
            .await
            .unwrap();
        assert_eq!(ok["ok"], true);

        // Relayed caller MUST be rejected when composed capability calls DirectOnly dependency.
        let err = reg
            .dispatch_call(
                "public/wrapper",
                serde_json::json!({}),
                CapabilityRegistry::local_principal(),
                true,
                rx,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Forbidden);
    }

    #[tokio::test]
    async fn watch_fn_emits_snapshot_and_ordered_deltas() {
        let mut reg = CapabilityRegistry::new();
        reg.register(watch_fn::<serde_json::Value, serde_json::Value, _, _>(
            "state/watch",
            ExportPolicy::RelayAllowed,
            "Watch state changes",
            false,
            |_ctx, cursor, _in, tx| async move {
                let base = cursor.unwrap_or(0);
                tx.send_snapshot(base + 1, &serde_json::json!({"count": 1}))
                    .await?;
                tx.send_delta(base + 2, &serde_json::json!({"count": 2}))
                    .await?;
                Ok(())
            },
        ))
        .unwrap();

        let reg = Arc::new(reg);
        let handler = reg.get("state/watch").unwrap();
        assert_eq!(handler.descriptor().kind, CapabilityKind::Watch);

        let (tx, mut rx) = WatchSender::new(8);
        let (_c_tx, c_rx) = watch::channel(false);
        let ctx = CallContext::new(
            "watch-1",
            CapabilityRegistry::local_principal(),
            false,
            c_rx,
            Arc::clone(&reg),
        );
        handler
            .watch(ctx, Some(10), serde_json::json!({}), tx)
            .await
            .unwrap();

        let first = rx.recv().await.unwrap();
        assert!(matches!(first, WatchMessage::Snapshot { cursor: 11, .. }));
        let second = rx.recv().await.unwrap();
        assert!(matches!(second, WatchMessage::Delta { cursor: 12, .. }));
    }

    #[test]
    fn duplicate_capability_registration_is_rejected() {
        let mut reg = CapabilityRegistry::new();
        let make = || {
            call_fn(
                "dup/op",
                ExportPolicy::RelayAllowed,
                "dup",
                false,
                |_ctx, _in: serde_json::Value| async move { Ok(serde_json::json!({})) },
            )
        };
        reg.register(make()).unwrap();
        let err = reg.register(make()).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput);
    }
}
