#![forbid(unsafe_code)]

use std::path::PathBuf;

use conex_hub::{Hub, HubConfig};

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
            toml::from_str::<HubConfig>(&raw)?
        }
        None => HubConfig::default(),
        Some(other) => return Err(format!("unknown argument: {other}").into()),
    };

    Hub::new(config).serve().await?;
    Ok(())
}
