#![forbid(unsafe_code)]

use std::path::PathBuf;

use conex_domains::agent_process::{SubprocessAgentConfig, SubprocessAgentModule};
use conex_domains::llm_openai::{OpenAiUpstreamConfig, OpenAiUpstreamModule};
use conex_domains::metrics::MetricsModule;
use conex_domains::relations::RelationsModule;
use conex_node::{ConexNode, NodeConfig};
use conex_proto::ExportPolicy;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct NodeFileConfig {
    #[serde(flatten)]
    node: NodeConfig,
    #[serde(default)]
    modules: ModulesConfig,
}

#[derive(Debug, Default, Deserialize)]
struct ModulesConfig {
    #[serde(default)]
    metrics: Option<SimpleModuleConfig>,
    #[serde(default)]
    relations: Option<SimpleModuleConfig>,
    #[serde(default)]
    llm_openai: Option<OpenAiModuleFileConfig>,
    #[serde(default)]
    agent: Option<AgentModuleFileConfig>,
}

#[derive(Debug, Deserialize)]
struct SimpleModuleConfig {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default = "default_relay")]
    export: ExportPolicy,
}

#[derive(Debug, Deserialize)]
struct OpenAiModuleFileConfig {
    #[serde(default = "default_true")]
    enabled: bool,
    provider_id: String,
    base_url: String,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    model_allowlist: Vec<String>,
    #[serde(default = "default_relay")]
    export: ExportPolicy,
    #[serde(default = "default_timeout")]
    timeout_secs: u64,
}

#[derive(Debug, Deserialize)]
struct AgentModuleFileConfig {
    #[serde(default = "default_true")]
    enabled: bool,
    /// `"omp"` or `"codex"`.
    backend: String,
    #[serde(default)]
    program: Option<String>,
    #[serde(default)]
    args: Option<Vec<String>>,
    #[serde(default = "default_relay")]
    export: ExportPolicy,
}

fn default_true() -> bool {
    true
}

fn default_relay() -> ExportPolicy {
    ExportPolicy::RelayAllowed
}

fn default_timeout() -> u64 {
    120
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let mut args = std::env::args().skip(1);
    let file_cfg = match args.next().as_deref() {
        Some("--config") | Some("-c") => {
            let path = PathBuf::from(args.next().ok_or("--config requires a file path")?);
            let raw = std::fs::read_to_string(&path)?;
            toml::from_str::<NodeFileConfig>(&raw)?
        }
        _ => {
            return Err("usage: conex-node --config <node.toml>".into());
        }
    };

    let node_id = file_cfg.node.node_id.clone();
    let mut builder = ConexNode::builder(file_cfg.node);

    if let Some(m) = file_cfg.modules.metrics
        && m.enabled
    {
        builder = builder.mount_module(MetricsModule::new(m.export))?;
    }

    if let Some(r) = file_cfg.modules.relations
        && r.enabled
    {
        builder = builder.mount_module(RelationsModule::new(node_id, r.export))?;
    }

    if let Some(llm) = file_cfg.modules.llm_openai
        && llm.enabled
    {
        let module = OpenAiUpstreamModule::new(OpenAiUpstreamConfig {
            provider_id: llm.provider_id,
            base_url: llm.base_url,
            api_key: llm.api_key,
            model_allowlist: llm.model_allowlist,
            export: llm.export,
            timeout_secs: llm.timeout_secs,
        })?;
        builder = builder.mount_module(module)?;
    }

    if let Some(agent) = file_cfg.modules.agent
        && agent.enabled
    {
        let mut cfg = match agent.backend.as_str() {
            "omp" => SubprocessAgentConfig::omp(),
            "codex" => SubprocessAgentConfig::codex(),
            other => return Err(format!("unsupported agent backend: {other}").into()),
        };
        if let Some(p) = agent.program {
            cfg.program = p;
        }
        if let Some(a) = agent.args {
            cfg.args = a;
        }
        cfg.export = agent.export;
        builder = builder.mount_module(SubprocessAgentModule::new(cfg))?;
    }

    let handle = builder.build().spawn().await?;
    tokio::signal::ctrl_c().await?;
    handle.shutdown().await;
    Ok(())
}
