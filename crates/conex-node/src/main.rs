#![forbid(unsafe_code)]

use std::path::PathBuf;

use conex_node::{ConexNode, NodeConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut args = std::env::args().skip(1);
    let config = match args.next().as_deref() {
        Some("--config") | Some("-c") => {
            let path = PathBuf::from(args.next().ok_or("--config requires a file path")?);
            let raw = std::fs::read_to_string(&path)?;
            toml::from_str::<NodeConfig>(&raw)?
        }
        _ => {
            return Err("usage: conex-node --config <node.toml>".into());
        }
    };

    let handle = ConexNode::builder(config).build().spawn().await?;
    tokio::signal::ctrl_c().await?;
    handle.shutdown().await;
    Ok(())
}
