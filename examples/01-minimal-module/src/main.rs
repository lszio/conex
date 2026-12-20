use conex_node::{ConexNode, NodeConfig};
use conex_proto::ExportPolicy;
use conex_runtime::{call_fn, stream_fn};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Deserialize, JsonSchema)]
struct EchoInput {
    message: String,
}

#[derive(Serialize, JsonSchema)]
struct EchoOutput {
    echoed: String,
}

#[derive(Serialize, JsonSchema)]
struct Tick {
    step: u32,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let node = ConexNode::builder(NodeConfig {
        node_id: "example-minimal".into(),
        display_name: "Minimal Example Node".into(),
        hub_ws_url: None,
        hub_token: None,
        direct_listen: Some("127.0.0.1:9001".parse()?),
        direct_endpoint: Some("http://127.0.0.1:9001".into()),
    })
    .mount(call_fn(
        "demo/echo",
        ExportPolicy::RelayAllowed,
        "Echo back a message",
        false,
        |_ctx, input: EchoInput| async move {
            Ok(EchoOutput {
                echoed: input.message,
            })
        },
    ))?
    .mount(stream_fn::<EchoInput, Tick, _, _>(
        "demo/countdown",
        ExportPolicy::RelayAllowed,
        "Stream a 3-step countdown",
        false,
        |ctx, _input, tx| async move {
            for step in (1..=3).rev() {
                if ctx.is_cancelled() {
                    break;
                }
                tx.send(&Tick { step }).await?;
            }
            Ok(None)
        },
    ))?
    .build();

    println!(
        "Mounted {} capabilities on {}",
        node.registry().descriptors().len(),
        node.descriptor(1).node_id
    );
    Ok(())
}
