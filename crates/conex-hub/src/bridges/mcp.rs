use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use conex_proto::{CapabilityKind, ExportPolicy};
use serde::Deserialize;

use crate::HubState;

#[derive(Debug, Deserialize)]
pub struct McpRequest {
    pub jsonrpc: String,
    pub id: Option<serde_json::Value>,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

/// Model Context Protocol (MCP) JSON-RPC bridge.
///
/// Automatically exposes all online `RelayAllowed` unary capabilities as MCP tools
/// using their `schemars`-generated JSON Schema.
pub async fn mcp_handler(
    State(state): State<Arc<HubState>>,
    Json(req): Json<McpRequest>,
) -> Json<serde_json::Value> {
    let id = req.id.clone().unwrap_or(serde_json::Value::Null);
    match req.method.as_str() {
        "initialize" => Json(serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2025-03-26",
                "serverInfo": {
                    "name": state.config.hub_id,
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": { "tools": {} }
            }
        })),
        "tools/list" => {
            let nodes = state.registry.list_nodes().await;
            let mut tools = Vec::new();
            for node in nodes {
                for cap in node.capabilities {
                    if cap.export == ExportPolicy::RelayAllowed && cap.kind == CapabilityKind::Call
                    {
                        let tool_name =
                            format!("{}__{}", node.node_id, cap.name.replace('/', "_"));
                        tools.push(serde_json::json!({
                            "name": tool_name,
                            "description": format!("[{}] {}", node.display_name, cap.description),
                            "inputSchema": cap.input_schema.unwrap_or_else(|| serde_json::json!({
                                "type": "object",
                                "properties": {}
                            })),
                        }));
                    }
                }
            }
            Json(serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tools }
            }))
        }
        "tools/call" => {
            let tool_name = req
                .params
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let arguments = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));

            let Some((node_id, cap_slug)) = tool_name.split_once("__") else {
                return Json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32602, "message": "invalid tool name format" }
                }));
            };
            let capability = cap_slug.replace('_', "/");
            match state
                .registry
                .call(node_id, &capability, arguments, Some(30_000))
                .await
            {
                Ok(out) => Json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": out.to_string() }]
                    }
                })),
                Err(err) => Json(serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32000, "message": err.message }
                })),
            }
        }
        _ => Json(serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("method not found: {}", req.method) }
        })),
    }
}
