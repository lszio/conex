#![forbid(unsafe_code)]

pub mod store;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use conex_proto::{
    CapabilityKind, ConexError, Frame, NodeDescriptor, Principal, PrincipalKind,
};
use conex_runtime::{
    CallContext, CapabilityHandler, CapabilityRegistry, Invocation, LayerStack, Module,
    StreamSender, WatchMessage, WatchSender,
};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, mpsc, watch};
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeConfig {
    pub node_id: String,
    pub display_name: String,
    /// Optional Hub WebSocket URL, e.g. `ws://127.0.0.1:8787/ws/node`.
    #[serde(default)]
    pub hub_ws_url: Option<String>,
    /// Token used to authenticate with the Hub.
    #[serde(default)]
    pub hub_token: Option<String>,
    /// Optional local/LAN direct HTTP bind address.
    #[serde(default)]
    pub direct_listen: Option<SocketAddr>,
    /// Optional self-advertised direct origin shown in the Hub directory.
    #[serde(default)]
    pub direct_endpoint: Option<String>,
}

pub struct ConexNodeBuilder {
    config: NodeConfig,
    registry: CapabilityRegistry,
    modules: Vec<Arc<dyn Module>>,
    layers: LayerStack,
}

impl ConexNodeBuilder {
    pub fn new(config: NodeConfig) -> Self {
        Self {
            config,
            registry: CapabilityRegistry::new(),
            modules: Vec::new(),
            layers: LayerStack::with_defaults(),
        }
    }

    pub fn mount(mut self, handler: Arc<dyn CapabilityHandler>) -> Result<Self, ConexError> {
        self.registry.register(handler)?;
        Ok(self)
    }

    pub fn mount_module<M: Module + 'static>(mut self, module: M) -> Result<Self, ConexError> {
        module.register(&mut self.registry)?;
        self.modules.push(Arc::new(module));
        Ok(self)
    }

    pub fn with_layers(mut self, layers: LayerStack) -> Self {
        self.layers = layers;
        self
    }

    pub fn build(self) -> ConexNode {
        ConexNode {
            config: self.config,
            registry: Arc::new(self.registry),
            modules: self.modules,
            layers: self.layers,
            generation: Arc::new(AtomicU64::new(0)),
        }
    }
}

/// Autonomous private node runtime.
///
/// Runs mounted modules locally, optionally serves a Direct API on LAN/loopback,
/// and maintains an outbound WebSocket uplink to the Hub with automatic reconnect
/// and generation fencing. Hub outages never interrupt local or direct operation.
pub struct ConexNode {
    config: NodeConfig,
    registry: Arc<CapabilityRegistry>,
    modules: Vec<Arc<dyn Module>>,
    layers: LayerStack,
    generation: Arc<AtomicU64>,
}

impl ConexNode {
    pub fn builder(config: NodeConfig) -> ConexNodeBuilder {
        ConexNodeBuilder::new(config)
    }

    pub fn registry(&self) -> Arc<CapabilityRegistry> {
        Arc::clone(&self.registry)
    }

    pub fn descriptor(&self, generation: u64) -> NodeDescriptor {
        NodeDescriptor {
            node_id: self.config.node_id.clone(),
            display_name: self.config.display_name.clone(),
            generation,
            direct_endpoint: self.config.direct_endpoint.clone(),
            capabilities: self.registry.descriptors(),
        }
    }

    pub fn direct_router(&self) -> Router {
        let state = Arc::new(DirectState {
            node_id: self.config.node_id.clone(),
            registry: Arc::clone(&self.registry),
            layers: self.layers.clone(),
        });
        Router::new()
            .route("/health", get(direct_health))
            .route("/capabilities", get(direct_capabilities))
            .route("/call/{*capability}", post(direct_call))
            .with_state(state)
    }

    /// Start the autonomous node (Direct API if configured + Hub uplink loop if configured).
    /// Returns a handle that shuts down the node gracefully in reverse module order when cancelled.
    pub async fn spawn(self) -> Result<NodeHandle, std::io::Error> {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let mut direct_addr = None;

        if let Some(addr) = self.config.direct_listen {
            let listener = TcpListener::bind(addr).await?;
            let local = listener.local_addr()?;
            direct_addr = Some(local);
            let router = self.direct_router();
            let mut rx = shutdown_rx.clone();
            info!(node_id = %self.config.node_id, %local, "conex-node direct API listening");
            tokio::spawn(async move {
                let _ = axum::serve(listener, router)
                    .with_graceful_shutdown(async move {
                        while !*rx.borrow() {
                            if rx.changed().await.is_err() {
                                break;
                            }
                        }
                    })
                    .await;
            });
        }

        if let Some(hub_url) = self.config.hub_ws_url.clone() {
            let token = self.config.hub_token.clone().unwrap_or_default();
            let config = self.config.clone();
            let registry = Arc::clone(&self.registry);
            let layers = self.layers.clone();
            let generation = Arc::clone(&self.generation);
            let mut rx = shutdown_rx.clone();

            tokio::spawn(async move {
                loop {
                    if *rx.borrow() {
                        break;
                    }
                    let next_gen = generation.fetch_add(1, Ordering::SeqCst) + 1;
                    let desc = NodeDescriptor {
                        node_id: config.node_id.clone(),
                        display_name: config.display_name.clone(),
                        generation: next_gen,
                        direct_endpoint: config.direct_endpoint.clone(),
                        capabilities: registry.descriptors(),
                    };
                    if let Err(err) = run_hub_session(
                        &hub_url,
                        &token,
                        desc,
                        Arc::clone(&registry),
                        layers.clone(),
                        rx.clone(),
                    )
                    .await
                    {
                        warn!(node_id = %config.node_id, "hub uplink disconnected: {err}");
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                        _ = rx.changed() => {
                            if *rx.borrow() {
                                break;
                            }
                        }
                    }
                }
            });
        }

        Ok(NodeHandle {
            direct_addr,
            shutdown_tx,
            modules: self.modules,
        })
    }
}

pub struct NodeHandle {
    pub direct_addr: Option<SocketAddr>,
    shutdown_tx: watch::Sender<bool>,
    modules: Vec<Arc<dyn Module>>,
}

impl NodeHandle {
    pub async fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        for module in self.modules.iter().rev() {
            module.shutdown().await;
        }
    }
}

async fn run_hub_session(
    hub_url: &str,
    token: &str,
    desc: NodeDescriptor,
    registry: Arc<CapabilityRegistry>,
    layers: LayerStack,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<(), String> {
    let (ws_stream, _) = tokio_tungstenite::connect_async(hub_url)
        .await
        .map_err(|e| format!("connect {hub_url}: {e}"))?;
    let (mut ws_tx, mut ws_rx) = ws_stream.split();

    let hello = Frame::Hello {
        node: desc.clone(),
        token: token.to_string(),
    };
    let hello_text = serde_json::to_string(&hello).map_err(|e| e.to_string())?;
    ws_tx
        .send(Message::Text(hello_text.into()))
        .await
        .map_err(|e| format!("send hello: {e}"))?;

    match ws_rx.next().await {
        Some(Ok(Message::Text(text))) => match serde_json::from_str::<Frame>(&text) {
            Ok(Frame::HelloAck { hub_id, .. }) => {
                info!(node_id = %desc.node_id, %hub_id, generation = desc.generation, "connected to hub");
            }
            Ok(Frame::Error { error, .. }) => return Err(format!("hub rejected hello: {error}")),
            other => return Err(format!("unexpected hello response: {other:?}")),
        },
        other => return Err(format!("handshake closed: {other:?}")),
    }

    let (out_tx, mut out_rx) = mpsc::channel::<Frame>(128);
    let writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            if let Ok(text) = serde_json::to_string(&frame)
                && ws_tx.send(Message::Text(text.into())).await.is_err()
            {
                break;
            }
        }
    });

    let active_cancels: Arc<Mutex<HashMap<String, watch::Sender<bool>>>> =
        Arc::new(Mutex::new(HashMap::new()));

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            msg = ws_rx.next() => {
                let Some(Ok(msg)) = msg else { break; };
                let Message::Text(text) = msg else { continue; };
                let Ok(frame) = serde_json::from_str::<Frame>(&text) else { continue; };
                match frame {
                    Frame::Call { call_id, capability, input, .. } => {
                        let reg = Arc::clone(&registry);
                        let layers = layers.clone();
                        let out = out_tx.clone();
                        let cancels = Arc::clone(&active_cancels);
                        let (c_tx, c_rx) = watch::channel(false);
                        cancels.lock().await.insert(call_id.clone(), c_tx);

                        tokio::spawn(async move {
                            execute_relayed_call(call_id.clone(), capability, input, reg, layers, c_rx, out).await;
                            cancels.lock().await.remove(&call_id);
                        });
                    }
                    Frame::Watch { call_id, capability, cursor, input } => {
                        let reg = Arc::clone(&registry);
                        let layers = layers.clone();
                        let out = out_tx.clone();
                        let cancels = Arc::clone(&active_cancels);
                        let (c_tx, c_rx) = watch::channel(false);
                        cancels.lock().await.insert(call_id.clone(), c_tx);

                        tokio::spawn(async move {
                            execute_relayed_watch(call_id.clone(), capability, cursor, input, reg, layers, c_rx, out).await;
                            cancels.lock().await.remove(&call_id);
                        });
                    }
                    Frame::Cancel { call_id, .. } => {
                        if let Some(c_tx) = active_cancels.lock().await.remove(&call_id) {
                            let _ = c_tx.send(true);
                        }
                    }
                    Frame::Ping { ts_ms } => {
                        let _ = out_tx.send(Frame::Pong { ts_ms }).await;
                    }
                    _ => {}
                }
            }
        }
    }

    writer.abort();
    Ok(())
}

async fn execute_relayed_call(
    call_id: String,
    capability: String,
    input: serde_json::Value,
    registry: Arc<CapabilityRegistry>,
    layers: LayerStack,
    cancel_rx: watch::Receiver<bool>,
    out_tx: mpsc::Sender<Frame>,
) {
    let Some(handler) = registry.get(&capability) else {
        let _ = out_tx
            .send(Frame::Error {
                call_id,
                error: ConexError::not_found(format!("capability not found: {capability}")),
            })
            .await;
        return;
    };

    let desc = handler.descriptor();
    let caller = Principal {
        id: "hub-relay".to_string(),
        kind: PrincipalKind::User,
    };
    let inv = Invocation {
        call_id: call_id.clone(),
        capability: desc.clone(),
        caller: caller.clone(),
        is_relayed: true,
    };

    if let Err(error) = layers.run_before(&inv) {
        let _ = out_tx.send(Frame::Error { call_id, error }).await;
        return;
    }

    let started = Instant::now();
    let ctx = CallContext::new(call_id.clone(), caller, true, cancel_rx, registry);

    match desc.kind {
        CapabilityKind::Call => match handler.call(ctx, input).await {
            Ok(output) => {
                layers.run_after(&inv, started.elapsed(), true);
                let _ = out_tx.send(Frame::CallResult { call_id, output }).await;
            }
            Err(error) => {
                layers.run_after(&inv, started.elapsed(), false);
                let _ = out_tx.send(Frame::Error { call_id, error }).await;
            }
        },
        CapabilityKind::Stream => {
            let (stream_tx, mut stream_rx) = StreamSender::new(32);
            let out_clone = out_tx.clone();
            let cid = call_id.clone();
            let forwarder = tokio::spawn(async move {
                let mut seq = 0u64;
                while let Some(item) = stream_rx.recv().await {
                    match item {
                        Ok(chunk) => {
                            if out_clone
                                .send(Frame::StreamChunk {
                                    call_id: cid.clone(),
                                    seq,
                                    chunk,
                                })
                                .await
                                .is_err()
                            {
                                break;
                            }
                            seq += 1;
                        }
                        Err(error) => {
                            let _ = out_clone
                                .send(Frame::Error {
                                    call_id: cid.clone(),
                                    error,
                                })
                                .await;
                            return false;
                        }
                    }
                }
                true
            });

            let result = handler.stream(ctx, input, stream_tx).await;
            let forwarded_ok = forwarder.await.unwrap_or(false);
            match result {
                Ok(summary) if forwarded_ok => {
                    layers.run_after(&inv, started.elapsed(), true);
                    let _ = out_tx.send(Frame::StreamEnd { call_id, summary }).await;
                }
                Ok(_) => {
                    layers.run_after(&inv, started.elapsed(), false);
                }
                Err(error) => {
                    layers.run_after(&inv, started.elapsed(), false);
                    let _ = out_tx.send(Frame::Error { call_id, error }).await;
                }
            }
        }
        CapabilityKind::Watch => {
            let _ = out_tx
                .send(Frame::Error {
                    call_id,
                    error: ConexError::invalid_input("watch capabilities require Frame::Watch"),
                })
                .await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_relayed_watch(
    call_id: String,
    capability: String,
    cursor: Option<u64>,
    input: serde_json::Value,
    registry: Arc<CapabilityRegistry>,
    layers: LayerStack,
    cancel_rx: watch::Receiver<bool>,
    out_tx: mpsc::Sender<Frame>,
) {
    let Some(handler) = registry.get(&capability) else {
        let _ = out_tx
            .send(Frame::Error {
                call_id,
                error: ConexError::not_found(format!("capability not found: {capability}")),
            })
            .await;
        return;
    };

    let desc = handler.descriptor();
    if desc.kind != CapabilityKind::Watch {
        let _ = out_tx
            .send(Frame::Error {
                call_id,
                error: ConexError::invalid_input(format!(
                    "capability '{capability}' is not a watch capability"
                )),
            })
            .await;
        return;
    }

    let caller = Principal {
        id: "hub-relay".to_string(),
        kind: PrincipalKind::User,
    };
    let inv = Invocation {
        call_id: call_id.clone(),
        capability: desc,
        caller: caller.clone(),
        is_relayed: true,
    };
    if let Err(error) = layers.run_before(&inv) {
        let _ = out_tx.send(Frame::Error { call_id, error }).await;
        return;
    }

    let started = Instant::now();
    let ctx = CallContext::new(call_id.clone(), caller, true, cancel_rx, registry);
    let (watch_tx, mut watch_rx) = WatchSender::new(32);
    let out_clone = out_tx.clone();
    let cid = call_id.clone();

    let forwarder = tokio::spawn(async move {
        while let Some(msg) = watch_rx.recv().await {
            let frame = match msg {
                WatchMessage::Snapshot { cursor, snapshot } => Frame::WatchSnapshot {
                    call_id: cid.clone(),
                    cursor,
                    snapshot,
                },
                WatchMessage::Delta { cursor, delta } => Frame::WatchDelta {
                    call_id: cid.clone(),
                    cursor,
                    delta,
                },
                WatchMessage::Error(error) => Frame::Error {
                    call_id: cid.clone(),
                    error,
                },
            };
            if out_clone.send(frame).await.is_err() {
                break;
            }
        }
    });

    let res = handler.watch(ctx, cursor, input, watch_tx).await;
    let _ = forwarder.await;
    match res {
        Ok(()) => layers.run_after(&inv, started.elapsed(), true),
        Err(error) => {
            layers.run_after(&inv, started.elapsed(), false);
            let _ = out_tx.send(Frame::Error { call_id, error }).await;
        }
    }
}

struct DirectState {
    node_id: String,
    registry: Arc<CapabilityRegistry>,
    layers: LayerStack,
}

async fn direct_health(State(state): State<Arc<DirectState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "node_id": state.node_id,
        "mode": "direct",
    }))
}

async fn direct_capabilities(State(state): State<Arc<DirectState>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "node_id": state.node_id,
        "capabilities": state.registry.descriptors(),
    }))
}

async fn direct_call(
    State(state): State<Arc<DirectState>>,
    Path(capability): Path<String>,
    Json(input): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ConexError>)> {
    let cap = capability.trim_start_matches('/');
    let handler = state.registry.get(cap).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            Json(ConexError::not_found(format!("capability not found: {cap}"))),
        )
    })?;

    let caller = Principal {
        id: "direct-client".to_string(),
        kind: PrincipalKind::User,
    };
    let call_id = ulid::Ulid::new().to_string();
    let inv = Invocation {
        call_id: call_id.clone(),
        capability: handler.descriptor(),
        caller: caller.clone(),
        is_relayed: false,
    };
    state
        .layers
        .run_before(&inv)
        .map_err(|e| (StatusCode::FORBIDDEN, Json(e)))?;

    let started = Instant::now();
    let (_c_tx, c_rx) = watch::channel(false);
    let ctx = CallContext::new(call_id, caller, false, c_rx, Arc::clone(&state.registry));
    match handler.call(ctx, input).await {
        Ok(out) => {
            state.layers.run_after(&inv, started.elapsed(), true);
            Ok(Json(out))
        }
        Err(err) => {
            state.layers.run_after(&inv, started.elapsed(), false);
            Err((StatusCode::BAD_REQUEST, Json(err)))
        }
    }
}
