use std::collections::HashMap;
use std::sync::Arc;

use conex_proto::{CapabilityDescriptor, ConexError, ExportPolicy, Frame, NodeDescriptor};
use tokio::sync::{RwLock, mpsc, oneshot};

pub enum StreamItem {
    Chunk(serde_json::Value),
    End(Option<serde_json::Value>),
    Error(ConexError),
}

enum PendingCall {
    Unary(oneshot::Sender<Result<serde_json::Value, ConexError>>),
    Stream(mpsc::Sender<StreamItem>),
}

pub struct ConnectedNode {
    pub descriptor: NodeDescriptor,
    pub outbound_tx: mpsc::Sender<Frame>,
    pending: Arc<RwLock<HashMap<String, PendingCall>>>,
}

/// Tracks connected autonomous nodes with generation fencing and multiplexed calls.
#[derive(Default)]
pub struct NodeRegistry {
    nodes: RwLock<HashMap<String, Arc<ConnectedNode>>>,
}

impl NodeRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn register(
        &self,
        descriptor: NodeDescriptor,
        outbound_tx: mpsc::Sender<Frame>,
    ) -> Result<Arc<ConnectedNode>, ConexError> {
        let mut nodes = self.nodes.write().await;
        if let Some(existing) = nodes.get(&descriptor.node_id)
            && descriptor.generation <= existing.descriptor.generation
        {
            return Err(ConexError::stale(format!(
                "stale node generation {} <= {}",
                descriptor.generation, existing.descriptor.generation
            )));
        }
        let connected = Arc::new(ConnectedNode {
            descriptor: descriptor.clone(),
            outbound_tx,
            pending: Arc::new(RwLock::new(HashMap::new())),
        });
        nodes.insert(descriptor.node_id, Arc::clone(&connected));
        Ok(connected)
    }

    pub async fn update_presence(&self, descriptor: NodeDescriptor) {
        let mut nodes = self.nodes.write().await;
        if let Some(existing) = nodes.get(&descriptor.node_id)
            && existing.descriptor.generation == descriptor.generation
        {
            let updated = Arc::new(ConnectedNode {
                descriptor: descriptor.clone(),
                outbound_tx: existing.outbound_tx.clone(),
                pending: Arc::clone(&existing.pending),
            });
            nodes.insert(descriptor.node_id, updated);
        }
    }

    /// Removes the node if generation matches and fails all in-flight calls with `OutcomeUnknown`.
    pub async fn unregister(&self, node_id: &str, generation: u64) {
        let removed = {
            let mut nodes = self.nodes.write().await;
            let matches = nodes
                .get(node_id)
                .is_some_and(|n| n.descriptor.generation == generation);
            if matches {
                nodes.remove(node_id)
            } else {
                None
            }
        };

        if let Some(node) = removed {
            let mut pending = node.pending.write().await;
            for (_, waiter) in pending.drain() {
                let err = ConexError::outcome_unknown(
                    "node connection lost while invocation was in flight",
                );
                match waiter {
                    PendingCall::Unary(tx) => {
                        let _ = tx.send(Err(err));
                    }
                    PendingCall::Stream(tx) => {
                        let _ = tx.send(StreamItem::Error(err)).await;
                    }
                }
            }
        }
    }

    pub async fn list_nodes(&self) -> Vec<NodeDescriptor> {
        let nodes = self.nodes.read().await;
        let mut list: Vec<_> = nodes.values().map(|n| n.descriptor.clone()).collect();
        list.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        list
    }

    pub async fn find_capability(
        &self,
        node_id: &str,
        capability: &str,
    ) -> Option<CapabilityDescriptor> {
        let nodes = self.nodes.read().await;
        nodes
            .get(node_id)?
            .descriptor
            .capabilities
            .iter()
            .find(|c| c.name == capability)
            .cloned()
    }

    /// Find all `(node_id, descriptor)` pairs publishing a `RelayAllowed` capability.
    pub async fn find_relayable(&self, capability: &str) -> Vec<(String, CapabilityDescriptor)> {
        let nodes = self.nodes.read().await;
        let mut out = Vec::new();
        for (node_id, node) in nodes.iter() {
            for cap in &node.descriptor.capabilities {
                if cap.name == capability && cap.export == ExportPolicy::RelayAllowed {
                    out.push((node_id.clone(), cap.clone()));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Invoke a unary `Call` capability on a connected node.
    pub async fn call(
        &self,
        node_id: &str,
        capability: &str,
        input: serde_json::Value,
        timeout_ms: Option<u64>,
    ) -> Result<serde_json::Value, ConexError> {
        let node = self
            .nodes
            .read()
            .await
            .get(node_id)
            .cloned()
            .ok_or_else(|| ConexError::unavailable(format!("node '{node_id}' is offline")))?;

        let call_id = ulid::Ulid::new().to_string();
        let (tx, rx) = oneshot::channel();
        node.pending
            .write()
            .await
            .insert(call_id.clone(), PendingCall::Unary(tx));

        let frame = Frame::Call {
            call_id: call_id.clone(),
            capability: capability.to_string(),
            generation: Some(node.descriptor.generation),
            timeout_ms,
            idempotency_key: None,
            input,
        };

        if node.outbound_tx.send(frame).await.is_err() {
            node.pending.write().await.remove(&call_id);
            return Err(ConexError::unavailable("node outbound channel closed"));
        }

        let wait_ms = timeout_ms.unwrap_or(30_000);
        match tokio::time::timeout(std::time::Duration::from_millis(wait_ms), rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(ConexError::outcome_unknown("call response channel dropped")),
            Err(_) => {
                node.pending.write().await.remove(&call_id);
                let _ = node
                    .outbound_tx
                    .send(Frame::Cancel {
                        call_id,
                        generation: Some(node.descriptor.generation),
                    })
                    .await;
                Err(ConexError::timeout("capability call timed out"))
            }
        }
    }

    /// Invoke a native `Stream` capability on a connected node with backpressure & cancel handle.
    pub async fn stream(
        &self,
        node_id: &str,
        capability: &str,
        input: serde_json::Value,
        timeout_ms: Option<u64>,
    ) -> Result<(String, mpsc::Receiver<StreamItem>, mpsc::Sender<Frame>), ConexError> {
        let node = self
            .nodes
            .read()
            .await
            .get(node_id)
            .cloned()
            .ok_or_else(|| ConexError::unavailable(format!("node '{node_id}' is offline")))?;

        let call_id = ulid::Ulid::new().to_string();
        let (tx, rx) = mpsc::channel(64);
        node.pending
            .write()
            .await
            .insert(call_id.clone(), PendingCall::Stream(tx));

        let frame = Frame::Call {
            call_id: call_id.clone(),
            capability: capability.to_string(),
            generation: Some(node.descriptor.generation),
            timeout_ms,
            idempotency_key: None,
            input,
        };

        if node.outbound_tx.send(frame).await.is_err() {
            node.pending.write().await.remove(&call_id);
            return Err(ConexError::unavailable("node outbound channel closed"));
        }

        Ok((call_id, rx, node.outbound_tx.clone()))
    }

    pub async fn handle_node_frame(&self, node: &ConnectedNode, frame: Frame) {
        match frame {
            Frame::Presence { node: desc } => {
                self.update_presence(desc).await;
            }
            Frame::CallResult { call_id, output } => {
                if let Some(PendingCall::Unary(tx)) = node.pending.write().await.remove(&call_id) {
                    let _ = tx.send(Ok(output));
                }
            }
            Frame::StreamChunk { call_id, chunk, .. } => {
                let sender = {
                    let guard = node.pending.read().await;
                    match guard.get(&call_id) {
                        Some(PendingCall::Stream(tx)) => Some(tx.clone()),
                        _ => None,
                    }
                };
                if let Some(tx) = sender
                    && tx.send(StreamItem::Chunk(chunk)).await.is_err()
                {
                    node.pending.write().await.remove(&call_id);
                    let _ = node
                        .outbound_tx
                        .send(Frame::Cancel {
                            call_id,
                            generation: Some(node.descriptor.generation),
                        })
                        .await;
                }
            }
            Frame::StreamEnd { call_id, summary } => {
                if let Some(PendingCall::Stream(tx)) = node.pending.write().await.remove(&call_id) {
                    let _ = tx.send(StreamItem::End(summary)).await;
                }
            }
            Frame::Error { call_id, error } => {
                if let Some(pending) = node.pending.write().await.remove(&call_id) {
                    match pending {
                        PendingCall::Unary(tx) => {
                            let _ = tx.send(Err(error));
                        }
                        PendingCall::Stream(tx) => {
                            let _ = tx.send(StreamItem::Error(error)).await;
                        }
                    }
                }
            }
            Frame::Ping { ts_ms } => {
                let _ = node.outbound_tx.send(Frame::Pong { ts_ms }).await;
            }
            _ => {}
        }
    }
}
