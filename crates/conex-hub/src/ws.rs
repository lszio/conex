use std::sync::Arc;

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::IntoResponse;
use conex_proto::{ConexError, Frame};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::HubState;

pub async fn node_ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<HubState>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_node_socket(socket, state))
}

async fn handle_node_socket(socket: WebSocket, state: Arc<HubState>) {
    let (mut ws_tx, mut ws_rx) = socket.split();

    // First frame must be Frame::Hello with a valid node token.
    let hello = match ws_rx.next().await {
        Some(Ok(Message::Text(text))) => serde_json::from_str::<Frame>(&text).ok(),
        _ => None,
    };

    let (node_desc, token) = match hello {
        Some(Frame::Hello { node, token }) => (node, token),
        _ => {
            let err = Frame::Error {
                call_id: "handshake".into(),
                error: ConexError::unauthorized("expected hello frame"),
            };
            if let Ok(json) = serde_json::to_string(&err) {
                let _ = ws_tx.send(Message::Text(json.into())).await;
            }
            return;
        }
    };

    if !state.config.node_tokens.contains(&token) {
        let err = Frame::Error {
            call_id: "handshake".into(),
            error: ConexError::unauthorized("invalid node token"),
        };
        if let Ok(json) = serde_json::to_string(&err) {
            let _ = ws_tx.send(Message::Text(json.into())).await;
        }
        return;
    }

    let (out_tx, mut out_rx) = mpsc::channel::<Frame>(128);
    let connected = match state.registry.register(node_desc.clone(), out_tx).await {
        Ok(c) => c,
        Err(error) => {
            let err = Frame::Error {
                call_id: "handshake".into(),
                error,
            };
            if let Ok(json) = serde_json::to_string(&err) {
                let _ = ws_tx.send(Message::Text(json.into())).await;
            }
            return;
        }
    };

    let ack = Frame::HelloAck {
        hub_id: state.config.hub_id.clone(),
        accepted_generation: node_desc.generation,
    };
    if let Ok(json) = serde_json::to_string(&ack)
        && ws_tx.send(Message::Text(json.into())).await.is_err()
    {
        state
            .registry
            .unregister(&node_desc.node_id, node_desc.generation)
            .await;
        return;
    }

    info!(
        node_id = %node_desc.node_id,
        generation = node_desc.generation,
        capabilities = node_desc.capabilities.len(),
        "node connected"
    );

    let writer = tokio::spawn(async move {
        while let Some(frame) = out_rx.recv().await {
            match serde_json::to_string(&frame) {
                Ok(text) => {
                    if ws_tx.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Err(e) => warn!("failed to encode outbound frame: {e}"),
            }
        }
    });

    while let Some(Ok(msg)) = ws_rx.next().await {
        match msg {
            Message::Text(text) => match serde_json::from_str::<Frame>(&text) {
                Ok(frame) => state.registry.handle_node_frame(&connected, frame).await,
                Err(e) => warn!(node_id = %node_desc.node_id, "malformed frame: {e}"),
            },
            Message::Close(_) => break,
            _ => {}
        }
    }

    writer.abort();
    state
        .registry
        .unregister(&node_desc.node_id, node_desc.generation)
        .await;
    info!(
        node_id = %node_desc.node_id,
        generation = node_desc.generation,
        "node disconnected"
    );
}
