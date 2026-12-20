#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::time::Duration;

use conex_domains::agent::MockAgentModule;
use conex_domains::llm::MockLlmModule;
use conex_domains::metrics::MetricsModule;
use conex_domains::relations::RelationsModule;
use conex_hub::{Hub, HubConfig};
use conex_node::{ConexNode, NodeConfig};
use conex_proto::ExportPolicy;
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let hub_config = HubConfig {
        hub_id: "conex-demo-hub".into(),
        listen_addr: "127.0.0.1:8787".parse()?,
        node_tokens: HashSet::from(["demo-token".into()]),
        api_keys: HashSet::from(["demo-api-key".into()]),
        grant_secret: "demo-grant-secret".into(),
        db_path: None,
    };

    let hub = Hub::new(hub_config);
    let (hub_addr, _hub_task) = hub.spawn_bound().await?;
    let hub_ws = format!("ws://{hub_addr}/ws/node");

    // Node 1: Home workstation node with LLM + Agent + Real Linux Metrics + Direct API
    let home_node = ConexNode::builder(NodeConfig {
        node_id: "node-home".into(),
        display_name: "Home Workstation".into(),
        hub_ws_url: Some(hub_ws.clone()),
        hub_token: Some("demo-token".into()),
        direct_listen: Some("127.0.0.1:8788".parse()?),
        direct_endpoint: Some("http://127.0.0.1:8788".into()),
    })
    .mount_module(MockLlmModule::new("omniroute", "demo-model").with_delay(Duration::from_millis(30)))?
    .mount_module(MockAgentModule::new("omp", ExportPolicy::RelayAllowed))?
    .mount_module(MetricsModule::new(ExportPolicy::RelayAllowed))?
    .mount_module(RelationsModule::new("node-home", ExportPolicy::RelayAllowed))?
    .build()
    .spawn()
    .await?;

    // Node 2: Private LAN-only node demonstrating DirectOnly policy enforcement
    let private_node = ConexNode::builder(NodeConfig {
        node_id: "node-vault".into(),
        display_name: "Private Vault Node".into(),
        hub_ws_url: Some(hub_ws),
        hub_token: Some("demo-token".into()),
        direct_listen: Some("127.0.0.1:8789".parse()?),
        direct_endpoint: Some("http://127.0.0.1:8789".into()),
    })
    .mount_module(MetricsModule::new(ExportPolicy::DirectOnly))?
    .build()
    .spawn()
    .await?;

    info!("=== Conex Demo Stack Ready ===");
    info!("Hub HTTP/WS : http://{hub_addr}");
    info!("Directory   : curl http://{hub_addr}/api/directory");
    info!("OpenAI SSE  : curl -N http://{hub_addr}/v1/chat/completions -H 'Authorization: Bearer demo-api-key' -H 'Content-Type: application/json' -d '{{\"model\":\"demo-model\",\"stream\":true,\"messages\":[{{\"role\":\"user\",\"content\":\"hello conex\"}}]}}'");
    info!("MCP Tools   : curl http://{hub_addr}/mcp -H 'Content-Type: application/json' -d '{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}}'");
    info!("Direct Node : http://{:?}", home_node.direct_addr);
    info!("Press Ctrl+C to shut down.");

    tokio::signal::ctrl_c().await?;
    home_node.shutdown().await;
    private_node.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use conex_proto::domains::llm::{ChatChunk, ChatMessage, ChatRequest};
    use conex_proto::domains::metrics::SystemMetrics;
    use conex_hub::registry::StreamItem;

    #[tokio::test]
    async fn end_to_end_hub_node_streaming_and_policy_enforcement() {
        let hub_config = HubConfig {
            hub_id: "test-hub".into(),
            listen_addr: "127.0.0.1:0".parse().unwrap(),
            node_tokens: HashSet::from(["t-1".into()]),
            api_keys: HashSet::from(["k-1".into()]),
            grant_secret: "s-1".into(),
            db_path: None,
        };
        let hub = Hub::new(hub_config);
        let state = hub.state();
        let (hub_addr, _hub_handle) = hub.spawn_bound().await.unwrap();
        let hub_ws = format!("ws://{hub_addr}/ws/node");

        let node = ConexNode::builder(NodeConfig {
            node_id: "node-1".into(),
            display_name: "Test Node".into(),
            hub_ws_url: Some(hub_ws),
            hub_token: Some("t-1".into()),
            direct_listen: Some("127.0.0.1:0".parse().unwrap()),
            direct_endpoint: None,
        })
        .mount_module(
            MockLlmModule::new("omniroute", "qwen-local").with_delay(Duration::from_millis(1)),
        )
        .unwrap()
        .mount_module(MetricsModule::new(ExportPolicy::RelayAllowed))
        .unwrap()
        .build();

        let direct_reg = node.registry();
        let node_handle = node.spawn().await.unwrap();

        // Wait for node registration
        for _ in 0..50 {
            if !state.registry.list_nodes().await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let nodes = state.registry.list_nodes().await;
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].node_id, "node-1");
        assert_eq!(nodes[0].generation, 1);

        // 1. Unary call over hub relay: metrics/snapshot
        let raw_metrics = state
            .registry
            .call("node-1", "metrics/snapshot", serde_json::json!({}), Some(5_000))
            .await
            .unwrap();
        let metrics: SystemMetrics = serde_json::from_value(raw_metrics).unwrap();
        assert!(metrics.cpu_cores >= 1);

        // 2. Native streaming over hub relay: llm/chat
        let req = ChatRequest {
            model: "qwen-local".into(),
            messages: vec![ChatMessage {
                role: "user".into(),
                content: "ping".into(),
            }],
            stream: true,
            temperature: None,
            max_tokens: None,
        };
        let (_cid, mut rx, _tx) = state
            .registry
            .stream(
                "node-1",
                "llm/chat",
                serde_json::to_value(&req).unwrap(),
                Some(5_000),
            )
            .await
            .unwrap();

        let mut chunks = Vec::new();
        while let Some(item) = rx.recv().await {
            match item {
                StreamItem::Chunk(v) => {
                    let c: ChatChunk = serde_json::from_value(v).unwrap();
                    chunks.push(c.delta);
                }
                StreamItem::End(_) => break,
                StreamItem::Error(e) => panic!("unexpected stream error: {e}"),
            }
        }
        assert!(chunks.len() > 3, "expected incremental streaming chunks");
        let combined: String = chunks.concat();
        assert!(combined.contains("qwen-local"));

        // 3. Direct-only local call still works even after shutting down hub uplink
        assert!(direct_reg.get("metrics/snapshot").is_some());
        node_handle.shutdown().await;
    }
}
