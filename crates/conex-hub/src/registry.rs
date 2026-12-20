use std::collections::HashMap;
use std::sync::Arc;

use conex_proto::{CapabilityDescriptor, ConexError, ExportPolicy, Frame, NodeDescriptor};
use tokio::sync::{RwLock, mpsc, oneshot};

pub enum StreamItem {
    Chunk(serde_json::Value),
    End(Option<serde_json::Value>),
    Error(ConexError),
}

pub enum WatchItem {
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

enum PendingCall {
    Unary(oneshot::Sender<Result<serde_json::Value, ConexError>>),
    Stream(mpsc::Sender<StreamItem>),
    Watch(mpsc::Sender<WatchItem>),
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
                    PendingCall::Watch(tx) => {
                        let _ = tx.send(WatchItem::Error(err)).await;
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

    /// Subscribe to a `Watch` capability (snapshot + cursor-ordered deltas).
    pub async fn watch(
        &self,
        node_id: &str,
        capability: &str,
        cursor: Option<u64>,
        input: serde_json::Value,
    ) -> Result<(String, mpsc::Receiver<WatchItem>, mpsc::Sender<Frame>), ConexError> {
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
            .insert(call_id.clone(), PendingCall::Watch(tx));

        let frame = Frame::Watch {
            call_id: call_id.clone(),
            capability: capability.to_string(),
            cursor,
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
            Frame::WatchSnapshot {
                call_id,
                cursor,
                snapshot,
            } => {
                let sender = {
                    let guard = node.pending.read().await;
                    match guard.get(&call_id) {
                        Some(PendingCall::Watch(tx)) => Some(tx.clone()),
                        _ => None,
                    }
                };
                if let Some(tx) = sender
                    && tx
                        .send(WatchItem::Snapshot { cursor, snapshot })
                        .await
                        .is_err()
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
            Frame::WatchDelta {
                call_id,
                cursor,
                delta,
            } => {
                let sender = {
                    let guard = node.pending.read().await;
                    match guard.get(&call_id) {
                        Some(PendingCall::Watch(tx)) => Some(tx.clone()),
                        _ => None,
                    }
                };
                if let Some(tx) = sender
                    && tx.send(WatchItem::Delta { cursor, delta }).await.is_err()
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
            Frame::Error { call_id, error } => {
                if let Some(pending) = node.pending.write().await.remove(&call_id) {
                    match pending {
                        PendingCall::Unary(tx) => {
                            let _ = tx.send(Err(error));
                        }
                        PendingCall::Stream(tx) => {
                            let _ = tx.send(StreamItem::Error(error)).await;
                        }
                        PendingCall::Watch(tx) => {
                            let _ = tx.send(WatchItem::Error(error)).await;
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

#[cfg(test)]
mod tests {
    use super::*;
    use conex_proto::ErrorCode;

    fn sample_desc(node_id: &str, generation: u64) -> NodeDescriptor {
        NodeDescriptor {
            node_id: node_id.into(),
            display_name: node_id.into(),
            generation,
            direct_endpoint: None,
            capabilities: vec![],
        }
    }

    #[tokio::test]
    async fn generation_fencing_rejects_stale_node_and_disconnect_returns_outcome_unknown() {
        let reg = NodeRegistry::new();
        let (tx1, mut rx1) = mpsc::channel(8);
        reg.register(sample_desc("n1", 2), tx1).await.unwrap();

        // Stale generation <= 2 is rejected.
        let (tx_stale, _rx_stale) = mpsc::channel(8);
        let err = reg.register(sample_desc("n1", 2), tx_stale).await.err().unwrap();
        assert_eq!(err.code, ErrorCode::Stale);

        // Start an in-flight call, then disconnect node -> caller receives OutcomeUnknown.
        let reg = Arc::new(reg);
        let reg_clone = Arc::clone(&reg);
        let call_task = tokio::spawn(async move {
            reg_clone
                .call("n1", "ops/run", serde_json::json!({}), Some(5_000))
                .await
        });

        let frame = rx1.recv().await.unwrap();
        assert!(matches!(frame, Frame::Call { .. }));

        reg.unregister("n1", 2).await;
        let call_err = call_task.await.unwrap().unwrap_err();
        assert_eq!(call_err.code, ErrorCode::OutcomeUnknown);
    }
}
