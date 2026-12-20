use std::collections::HashSet;
use std::time::Duration;

use conex_domains::agent::MockAgentModule;
use conex_domains::llm::MockLlmModule;
use conex_domains::metrics::MetricsModule;
use conex_domains::relations::RelationsModule;
use conex_hub::registry::WatchItem;
use conex_hub::{Hub, HubConfig};
use conex_node::{ConexNode, NodeConfig};
use conex_proto::{ConexError, ErrorCode, ExportPolicy};
use conex_runtime::watch_fn;

#[tokio::test]
async fn full_stack_http_openai_mcp_direct_policy_annotations_and_watch() {
    let hub_config = HubConfig {
        hub_id: "integration-hub".into(),
        listen_addr: "127.0.0.1:0".parse().unwrap(),
        node_tokens: HashSet::from(["tok-1".into()]),
        api_keys: HashSet::from(["sk-valid".into()]),
        grant_secret: "secret-1".into(),
        db_path: None,
    };
    let hub = Hub::new(hub_config);
    let hub_state = hub.state();
    let (hub_addr, _hub_handle) = hub.spawn_bound().await.unwrap();
    let hub_base = format!("http://{hub_addr}");
    let hub_ws = format!("ws://{hub_addr}/ws/node");

    // Node 1: RelayAllowed modules + Watch capability
    let node1 = ConexNode::builder(NodeConfig {
        node_id: "node-alpha".into(),
        display_name: "Alpha Node".into(),
        hub_ws_url: Some(hub_ws.clone()),
        hub_token: Some("tok-1".into()),
        direct_listen: Some("127.0.0.1:0".parse().unwrap()),
        direct_endpoint: None,
    })
    .mount_module(MockLlmModule::new("omniroute", "demo-model").with_delay(Duration::from_millis(1)))
    .unwrap()
    .mount_module(MockAgentModule::new("omp", ExportPolicy::RelayAllowed))
    .unwrap()
    .mount_module(MetricsModule::new(ExportPolicy::RelayAllowed))
    .unwrap()
    .mount_module(RelationsModule::new("node-alpha", ExportPolicy::RelayAllowed))
    .unwrap()
    .mount(watch_fn::<serde_json::Value, serde_json::Value, _, _>(
        "events/watch",
        ExportPolicy::RelayAllowed,
        "Watch bounded events",
        false,
        |_ctx, cursor, _in, tx| async move {
            if let Some(c) = cursor
                && c < 5
            {
                return Err(ConexError::resync_required("cursor too old"));
            }
            tx.send_snapshot(10, &serde_json::json!({"items": [10]}))
                .await?;
            tx.send_delta(11, &serde_json::json!({"added": 11}))
                .await?;
            Ok(())
        },
    ))
    .unwrap()
    .build()
    .spawn()
    .await
    .unwrap();

    // Node 2: DirectOnly metrics node
    let node2 = ConexNode::builder(NodeConfig {
        node_id: "node-vault".into(),
        display_name: "Vault Node".into(),
        hub_ws_url: Some(hub_ws),
        hub_token: Some("tok-1".into()),
        direct_listen: Some("127.0.0.1:0".parse().unwrap()),
        direct_endpoint: None,
    })
    .mount_module(MetricsModule::new(ExportPolicy::DirectOnly))
    .unwrap()
    .build()
    .spawn()
    .await
    .unwrap();

    // Wait for both nodes to register
    for _ in 0..50 {
        if hub_state.registry.list_nodes().await.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(hub_state.registry.list_nodes().await.len(), 2);

    let client = reqwest::Client::new();

    // 1. Health & Directory
    let health: serde_json::Value = client
        .get(format!("{hub_base}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["nodes_online"], 2);

    let dir: Vec<serde_json::Value> = client
        .get(format!("{hub_base}/api/directory"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dir.len(), 2);

    // 2. RelayAllowed succeeds over hub; DirectOnly returns 403 Forbidden over hub
    let ok_relay = client
        .post(format!("{hub_base}/api/nodes/node-alpha/call/metrics/snapshot"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_relay.status(), 200);

    let blocked_relay = client
        .post(format!("{hub_base}/api/nodes/node-vault/call/metrics/snapshot"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_relay.status(), 403);

    // 3. DirectOnly succeeds on the node's own Direct HTTP API
    let vault_direct = format!("http://{}", node2.direct_addr.unwrap());
    let ok_direct = client
        .post(format!("{vault_direct}/call/metrics/snapshot"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_direct.status(), 200);

    // 4. OpenAI bridge: /v1/models auth check & /v1/chat/completions (unary + SSE) + usage
    let unauth = client
        .get(format!("{hub_base}/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);

    let models: serde_json::Value = client
        .get(format!("{hub_base}/v1/models"))
        .bearer_auth("sk-valid")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"][0]["id"], "demo-model");

    let unary_chat: serde_json::Value = client
        .post(format!("{hub_base}/v1/chat/completions"))
        .bearer_auth("sk-valid")
        .json(&serde_json::json!({
            "model": "demo-model",
            "stream": false,
            "messages": [{"role": "user", "content": "hello unary"}]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        unary_chat["choices"][0]["message"]["content"]
            .as_str()
            .unwrap()
            .contains("demo-model")
    );

    let sse_text = client
        .post(format!("{hub_base}/v1/chat/completions"))
        .bearer_auth("sk-valid")
        .json(&serde_json::json!({
            "model": "demo-model",
            "stream": true,
            "messages": [{"role": "user", "content": "hello sse"}]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(sse_text.contains("data: [DONE]"));
    assert!(sse_text.contains("chat.completion.chunk"));

    let usage: Vec<serde_json::Value> = client
        .get(format!("{hub_base}/api/usage"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(usage.len(), 1);
    assert_eq!(usage[0]["calls"], 2);

    // 5. MCP bridge: initialize, tools/list (excludes DirectOnly), tools/call
    let mcp_list: serde_json::Value = client
        .post(format!("{hub_base}/mcp"))
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tools = mcp_list["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["name"] == "node-alpha__metrics_snapshot"));
    assert!(!tools.iter().any(|t| t["name"] == "node-vault__metrics_snapshot"));

    let mcp_call: serde_json::Value = client
        .post(format!("{hub_base}/mcp"))
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "node-alpha__metrics_snapshot", "arguments": {} }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(mcp_call["result"]["content"][0]["text"].is_string());

    // 6. Annotations API
    let saved = client
        .post(format!("{hub_base}/api/annotations"))
        .json(&serde_json::json!({
            "entity_id": "node-alpha",
            "note": "Primary dev box"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), 200);
    let notes: Vec<serde_json::Value> = client
        .get(format!("{hub_base}/api/annotations"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["note"], "Primary dev box");

    // 7. Watch over Hub <-> Node WebSocket: snapshot + delta + ResyncRequired
    let (_wid, mut wrx, _wtx) = hub_state
        .registry
        .watch("node-alpha", "events/watch", None, serde_json::json!({}))
        .await
        .unwrap();
    assert!(matches!(
        wrx.recv().await.unwrap(),
        WatchItem::Snapshot { cursor: 10, .. }
    ));
    assert!(matches!(
        wrx.recv().await.unwrap(),
        WatchItem::Delta { cursor: 11, .. }
    ));

    let (_wid2, mut wrx2, _wtx2) = hub_state
        .registry
        .watch("node-alpha", "events/watch", Some(2), serde_json::json!({}))
        .await
        .unwrap();
    match wrx2.recv().await.unwrap() {
        WatchItem::Error(e) => assert_eq!(e.code, ErrorCode::ResyncRequired),
        _ => panic!("expected ResyncRequired error"),
    }

    node1.shutdown().await;
    node2.shutdown().await;
}
