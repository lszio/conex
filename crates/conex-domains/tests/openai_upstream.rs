use std::sync::Arc;

use axum::routing::{get, post};
use axum::{Json, Router};
use conex_domains::llm_openai::{OpenAiUpstreamConfig, OpenAiUpstreamModule};
use conex_proto::domains::llm::{ChatChunk, ChatMessage, ChatRequest, ListProvidersResponse};
use conex_proto::{ErrorCode, ExportPolicy};
use conex_runtime::{CallContext, CapabilityRegistry, Module, StreamSender};
use tokio::net::TcpListener;
use tokio::sync::watch;

async fn spawn_mock_openai() -> String {
    let app = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(serde_json::json!({
                    "object": "list",
                    "data": [
                        { "id": "qwen-2.5-coder" },
                        { "id": "blocked-model" }
                    ]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|| async {
                let body = concat!(
                    "data: {\"id\":\"cmpl-1\",\"model\":\"qwen-2.5-coder\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hello \"}}]}\n\n",
                    "data: {\"id\":\"cmpl-1\",\"model\":\"qwen-2.5-coder\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Conex\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2,\"total_tokens\":6}}\n\n",
                    "data: [DONE]\n\n"
                );
                (
                    [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                    body,
                )
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}/v1")
}

#[tokio::test]
async fn openai_upstream_streams_sse_enforces_allowlist_and_probes_models() {
    let base_url = spawn_mock_openai().await;
    let module = OpenAiUpstreamModule::new(OpenAiUpstreamConfig {
        provider_id: "omniroute".into(),
        base_url,
        api_key: Some("local-secret".into()),
        model_allowlist: vec!["qwen-2.5-coder".into()],
        export: ExportPolicy::RelayAllowed,
        timeout_secs: 30,
    })
    .unwrap();

    let mut reg = CapabilityRegistry::new();
    module.register(&mut reg).unwrap();
    let reg = Arc::new(reg);
    let (_c_tx, c_rx) = watch::channel(false);

    // 1. llm/providers filters models by allowlist
    let providers_raw = reg
        .dispatch_call(
            "llm/providers",
            serde_json::json!({}),
            CapabilityRegistry::local_principal(),
            false,
            c_rx.clone(),
        )
        .await
        .unwrap();
    let providers: ListProvidersResponse = serde_json::from_value(providers_raw).unwrap();
    assert_eq!(providers.providers.len(), 1);
    assert!(providers.providers[0].healthy);
    assert_eq!(providers.providers[0].models.len(), 1);
    assert_eq!(providers.providers[0].models[0].id, "qwen-2.5-coder");

    // 2. llm/chat streams allowed model with usage
    let handler = reg.get("llm/chat").unwrap();
    let (tx, mut rx) = StreamSender::new(16);
    let ctx = CallContext::new(
        "call-openai-1",
        CapabilityRegistry::local_principal(),
        true,
        c_rx.clone(),
        Arc::clone(&reg),
    );
    let req = ChatRequest {
        model: "qwen-2.5-coder".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "hi".into(),
        }],
        stream: true,
        temperature: Some(0.2),
        max_tokens: Some(64),
    };
    handler
        .stream(ctx, serde_json::to_value(&req).unwrap(), tx)
        .await
        .unwrap();

    let mut text = String::new();
    let mut total_tokens = 0;
    while let Some(Ok(raw)) = rx.recv().await {
        let chunk: ChatChunk = serde_json::from_value(raw).unwrap();
        text.push_str(&chunk.delta);
        if let Some(u) = chunk.usage {
            total_tokens = u.total_tokens;
        }
    }
    assert_eq!(text, "Hello Conex");
    assert_eq!(total_tokens, 6);

    // 3. Disallowed model is rejected with Forbidden
    let (tx2, _rx2) = StreamSender::new(8);
    let ctx2 = CallContext::new(
        "call-openai-2",
        CapabilityRegistry::local_principal(),
        true,
        c_rx,
        Arc::clone(&reg),
    );
    let blocked_req = ChatRequest {
        model: "blocked-model".into(),
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "hi".into(),
        }],
        stream: true,
        temperature: None,
        max_tokens: None,
    };
    let err = handler
        .stream(ctx2, serde_json::to_value(&blocked_req).unwrap(), tx2)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden);
}
