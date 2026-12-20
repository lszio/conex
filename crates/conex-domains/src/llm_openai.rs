use std::collections::HashSet;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use conex_proto::domains::llm::{
    ChatChunk, ChatRequest, ChatUsage, ListProvidersResponse, LlmModelInfo, LlmProviderInfo,
};
use conex_proto::{ConexError, ExportPolicy};
use conex_runtime::{CapabilityRegistry, Module, call_fn, stream_fn};
use futures_util::StreamExt;
use serde::Deserialize;

#[derive(Debug, Clone)]
pub struct OpenAiUpstreamConfig {
    pub provider_id: String,
    /// Base URL ending with `/v1` or root, e.g. `http://127.0.0.1:11434/v1` or omniroute endpoint.
    pub base_url: String,
    /// Optional Bearer API key. Stays strictly on the node and never leaves node memory/config.
    pub api_key: Option<String>,
    /// Optional allowlist of model IDs to publish. Empty means publish all upstream models.
    pub model_allowlist: Vec<String>,
    pub export: ExportPolicy,
    pub timeout_secs: u64,
}

/// Real OpenAI-compatible upstream adapter (omniroute, Ollama `/v1`, vLLM, LM Studio).
///
/// Streams tokens incrementally over Conex native `Stream` and cancels the upstream HTTP
/// request immediately if the caller disconnects or sends `Frame::Cancel`.
pub struct OpenAiUpstreamModule {
    config: OpenAiUpstreamConfig,
    client: reqwest::Client,
}

impl OpenAiUpstreamModule {
    pub fn new(config: OpenAiUpstreamConfig) -> Result<Self, ConexError> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(config.timeout_secs.max(30)))
            .build()
            .map_err(|e| ConexError::internal(format!("build http client: {e}")))?;
        Ok(Self { config, client })
    }
}

#[derive(Deserialize)]
struct UpstreamModelsResp {
    #[serde(default)]
    data: Vec<UpstreamModelEntry>,
}

#[derive(Deserialize)]
struct UpstreamModelEntry {
    id: String,
}

#[derive(Deserialize)]
struct SseChunk {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    choices: Vec<SseChoice>,
    #[serde(default)]
    usage: Option<ChatUsage>,
}

#[derive(Deserialize)]
struct SseChoice {
    #[serde(default)]
    delta: SseDelta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct SseDelta {
    #[serde(default)]
    content: Option<String>,
}

#[async_trait]
impl Module for OpenAiUpstreamModule {
    fn name(&self) -> &str {
        "llm-openai"
    }

    fn register(&self, registry: &mut CapabilityRegistry) -> Result<(), ConexError> {
        let cfg = self.config.clone();
        let client = self.client.clone();
        registry.register(call_fn(
            "llm/providers",
            self.config.export,
            "Probe OpenAI-compatible upstream and list available models",
            false,
            move |_ctx, _input: serde_json::Value| {
                let cfg = cfg.clone();
                let client = client.clone();
                async move {
                    let url = format!("{}/models", cfg.base_url.trim_end_matches('/'));
                    let started = Instant::now();
                    let mut req = client.get(&url);
                    if let Some(key) = &cfg.api_key {
                        req = req.bearer_auth(key);
                    }
                    let allow: HashSet<&str> =
                        cfg.model_allowlist.iter().map(String::as_str).collect();

                    let provider = match req.send().await {
                        Ok(resp) if resp.status().is_success() => {
                            let latency_ms = started.elapsed().as_millis() as u64;
                            let parsed = resp
                                .json::<UpstreamModelsResp>()
                                .await
                                .unwrap_or(UpstreamModelsResp { data: vec![] });
                            let models = parsed
                                .data
                                .into_iter()
                                .filter(|m| allow.is_empty() || allow.contains(m.id.as_str()))
                                .map(|m| LlmModelInfo {
                                    id: m.id,
                                    provider_id: cfg.provider_id.clone(),
                                    context_window: None,
                                    supports_tools: None,
                                })
                                .collect();
                            LlmProviderInfo {
                                id: cfg.provider_id.clone(),
                                healthy: true,
                                latency_ms: Some(latency_ms),
                                models,
                            }
                        }
                        _ => LlmProviderInfo {
                            id: cfg.provider_id.clone(),
                            healthy: false,
                            latency_ms: None,
                            models: vec![],
                        },
                    };

                    Ok(ListProvidersResponse {
                        providers: vec![provider],
                    })
                }
            },
        ))?;

        let cfg = self.config.clone();
        let client = self.client.clone();
        registry.register(stream_fn::<ChatRequest, ChatChunk, _, _>(
            "llm/chat",
            self.config.export,
            "Stream chat completions from an OpenAI-compatible upstream",
            true,
            move |ctx, req, tx| {
                let cfg = cfg.clone();
                let client = client.clone();
                async move {
                    if !cfg.model_allowlist.is_empty()
                        && !cfg.model_allowlist.iter().any(|m| m == &req.model)
                    {
                        return Err(ConexError::forbidden(format!(
                            "model '{}' is not in provider '{}' allowlist",
                            req.model, cfg.provider_id
                        )));
                    }

                    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
                    let mut body = serde_json::json!({
                        "model": req.model,
                        "messages": req.messages,
                        "stream": true,
                        "stream_options": { "include_usage": true },
                    });
                    if let Some(t) = req.temperature {
                        body["temperature"] = serde_json::json!(t);
                    }
                    if let Some(max) = req.max_tokens {
                        body["max_tokens"] = serde_json::json!(max);
                    }

                    let mut http_req = client.post(&url).json(&body);
                    if let Some(key) = &cfg.api_key {
                        http_req = http_req.bearer_auth(key);
                    }

                    let resp = http_req
                        .send()
                        .await
                        .map_err(|e| ConexError::unavailable(format!("upstream connect: {e}")))?;

                    if !resp.status().is_success() {
                        let status = resp.status();
                        let err_text = resp.text().await.unwrap_or_default();
                        return Err(ConexError::unavailable(format!(
                            "upstream returned {status}: {}",
                            err_text.chars().take(240).collect::<String>()
                        )));
                    }

                    let mut byte_stream = resp.bytes_stream();
                    let mut buf = String::new();
                    let fallback_id = format!("chatcmpl-{}", ulid::Ulid::new());

                    while let Some(next) = byte_stream.next().await {
                        if ctx.is_cancelled() {
                            return Err(ConexError::cancelled("upstream stream cancelled"));
                        }
                        let bytes = next.map_err(|e| {
                            ConexError::outcome_unknown(format!("upstream stream interrupted: {e}"))
                        })?;
                        buf.push_str(&String::from_utf8_lossy(&bytes));

                        while let Some(pos) = buf.find('\n') {
                            let line = buf[..pos].trim().to_string();
                            buf.drain(..=pos);

                            let Some(data) = line.strip_prefix("data:") else {
                                continue;
                            };
                            let data = data.trim();
                            if data.is_empty() {
                                continue;
                            }
                            if data == "[DONE]" {
                                return Ok(None);
                            }
                            if let Ok(parsed) = serde_json::from_str::<SseChunk>(data) {
                                let choice = parsed.choices.into_iter().next();
                                let delta = choice
                                    .as_ref()
                                    .and_then(|c| c.delta.content.clone())
                                    .unwrap_or_default();
                                let finish_reason =
                                    choice.and_then(|c| c.finish_reason);
                                if !delta.is_empty()
                                    || finish_reason.is_some()
                                    || parsed.usage.is_some()
                                {
                                    let chunk = ChatChunk {
                                        id: parsed.id.unwrap_or_else(|| fallback_id.clone()),
                                        model: parsed.model.unwrap_or_else(|| req.model.clone()),
                                        delta,
                                        finish_reason,
                                        usage: parsed.usage,
                                    };
                                    tx.send(&chunk).await?;
                                }
                            }
                        }
                    }

                    Ok(None)
                }
            },
        ))
    }
}
