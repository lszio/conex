use std::convert::Infallible;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use conex_proto::ConexError;
use conex_proto::domains::llm::{ChatChunk, ChatRequest, ListProvidersResponse};
use tokio_stream::wrappers::ReceiverStream;

use crate::registry::StreamItem;
use crate::{HubState, map_err};

fn check_api_key(
    headers: &HeaderMap,
    state: &HubState,
) -> Result<(), (StatusCode, Json<ConexError>)> {
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| {
            (
                StatusCode::UNAUTHORIZED,
                Json(ConexError::unauthorized("missing Bearer API key")),
            )
        })?;
    if !state.store.verify_api_key(token) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(ConexError::unauthorized("invalid or revoked API key")),
        ));
    }
    Ok(())
}

/// OpenAI-compatible `GET /v1/models` projected from all relay-allowed `llm/providers` nodes.
pub async fn v1_models(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ConexError>)> {
    check_api_key(&headers, &state)?;
    let providers = state.registry.find_relayable("llm/providers").await;
    let mut models = Vec::new();
    for (node_id, _) in providers {
        if let Ok(raw) = state
            .registry
            .call(&node_id, "llm/providers", serde_json::json!({}), Some(5_000))
            .await
            && let Ok(resp) = serde_json::from_value::<ListProvidersResponse>(raw)
        {
            for p in resp.providers {
                for m in p.models {
                    models.push(serde_json::json!({
                        "id": m.id,
                        "object": "model",
                        "owned_by": format!("{node_id}/{}", m.provider_id),
                    }));
                }
            }
        }
    }
    Ok(Json(serde_json::json!({
        "object": "list",
        "data": models,
    })))
}

/// OpenAI-compatible `POST /v1/chat/completions` with true token-by-token SSE streaming
/// directly bridged from Conex native `Stream` frames and usage accounting in `HubStore`.
pub async fn v1_chat_completions(
    State(state): State<Arc<HubState>>,
    headers: HeaderMap,
    Json(req): Json<ChatRequest>,
) -> Result<Response, (StatusCode, Json<ConexError>)> {
    check_api_key(&headers, &state)?;

    let relayable = state.registry.find_relayable("llm/chat").await;
    let (node_id, _) = relayable.into_iter().next().ok_or_else(|| {
        (
            StatusCode::BAD_GATEWAY,
            Json(ConexError::unavailable(
                "no online relay-allowed llm/chat provider available",
            )),
        )
    })?;

    let input = serde_json::to_value(&req)
        .map_err(|e| map_err(ConexError::invalid_input(e.to_string())))?;

    let (_call_id, mut rx, _outbound) = state
        .registry
        .stream(&node_id, "llm/chat", input, Some(120_000))
        .await
        .map_err(map_err)?;

    if req.stream {
        let (sse_tx, sse_rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(32);
        let model = req.model.clone();
        let store = Arc::clone(&state.store);
        tokio::spawn(async move {
            while let Some(item) = rx.recv().await {
                match item {
                    StreamItem::Chunk(raw) => {
                        if let Ok(chunk) = serde_json::from_value::<ChatChunk>(raw) {
                            if let Some(u) = &chunk.usage {
                                let _ = store.record_usage(
                                    &chunk.model,
                                    u.prompt_tokens,
                                    u.completion_tokens,
                                    u.total_tokens,
                                    conex_runtime::auth::now_unix_secs() * 1000,
                                );
                            }
                            let payload = serde_json::json!({
                                "id": chunk.id,
                                "object": "chat.completion.chunk",
                                "model": chunk.model,
                                "choices": [{
                                    "index": 0,
                                    "delta": { "content": chunk.delta },
                                    "finish_reason": chunk.finish_reason,
                                }],
                            });
                            if sse_tx
                                .send(Ok(Event::default().data(payload.to_string())))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                    StreamItem::End(_) => {
                        let _ = sse_tx.send(Ok(Event::default().data("[DONE]"))).await;
                        break;
                    }
                    StreamItem::Error(err) => {
                        let payload = serde_json::json!({
                            "error": { "message": err.message, "code": err.code, "model": model }
                        });
                        let _ = sse_tx
                            .send(Ok(Event::default().data(payload.to_string())))
                            .await;
                        break;
                    }
                }
            }
        });

        let stream = ReceiverStream::new(sse_rx);
        return Ok(Sse::new(stream)
            .keep_alive(KeepAlive::default())
            .into_response());
    }

    let mut full_content = String::new();
    let mut last_id = ulid::Ulid::new().to_string();
    let mut last_model = req.model.clone();
    let mut finish_reason = "stop".to_string();
    let mut usage = None;

    while let Some(item) = rx.recv().await {
        match item {
            StreamItem::Chunk(raw) => {
                if let Ok(chunk) = serde_json::from_value::<ChatChunk>(raw) {
                    last_id = chunk.id;
                    last_model = chunk.model;
                    full_content.push_str(&chunk.delta);
                    if let Some(r) = chunk.finish_reason {
                        finish_reason = r;
                    }
                    if let Some(u) = chunk.usage {
                        let _ = state.store.record_usage(
                            &last_model,
                            u.prompt_tokens,
                            u.completion_tokens,
                            u.total_tokens,
                            conex_runtime::auth::now_unix_secs() * 1000,
                        );
                        usage = Some(u);
                    }
                }
            }
            StreamItem::End(_) => break,
            StreamItem::Error(err) => return Err(map_err(err)),
        }
    }

    Ok(Json(serde_json::json!({
        "id": last_id,
        "object": "chat.completion",
        "model": last_model,
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": full_content },
            "finish_reason": finish_reason,
        }],
        "usage": usage,
    }))
    .into_response())
}
