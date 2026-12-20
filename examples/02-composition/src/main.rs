use conex_domains::metrics::MetricsModule;
use conex_node::{ConexNode, NodeConfig};
use conex_proto::ExportPolicy;
use conex_proto::domains::metrics::SystemMetrics;
use conex_runtime::call_fn;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Serialize, JsonSchema)]
struct HostHealthSummary {
    hostname: String,
    status: String,
    cpu_cores: u32,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Compose `metrics/snapshot` into a higher-level `summary/health` capability.
    // The composed capability is exported and consumed identically to primitive ones.
    let node = ConexNode::builder(NodeConfig {
        node_id: "example-composed".into(),
        display_name: "Composed Example Node".into(),
        hub_ws_url: None,
        hub_token: None,
        direct_listen: None,
        direct_endpoint: None,
    })
    .mount_module(MetricsModule::new(ExportPolicy::RelayAllowed))?
    .mount(call_fn(
        "summary/health",
        ExportPolicy::RelayAllowed,
        "Derived health summary composed from metrics/snapshot",
        false,
        |ctx, _input: serde_json::Value| async move {
            let m: SystemMetrics = ctx
                .call_local("metrics/snapshot", &serde_json::json!({}))
                .await?;
            let status = if m.load_avg_1m < m.cpu_cores as f64 {
                "healthy"
            } else {
                "loaded"
            };
            Ok(HostHealthSummary {
                hostname: m.hostname,
                status: status.into(),
                cpu_cores: m.cpu_cores,
            })
        },
    ))?
    .build();

    let (_c_tx, c_rx) = tokio::sync::watch::channel(false);
    let out = node
        .registry()
        .dispatch_call(
            "summary/health",
            serde_json::json!({}),
            conex_runtime::CapabilityRegistry::local_principal(),
            false,
            c_rx,
        )
        .await?;
    println!("Composed summary: {out}");
    Ok(())
}
