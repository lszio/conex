use std::time::Duration;

use async_trait::async_trait;
use conex_proto::domains::llm::{
    ChatChunk, ChatRequest, ChatUsage, ListProvidersResponse, LlmModelInfo, LlmProviderInfo,
};
use conex_proto::{ConexError, ExportPolicy};
use conex_runtime::{CapabilityRegistry, Module, call_fn, stream_fn};

/// Built-in streaming LLM provider module for local development, demos, and conformance tests.
///
/// Emits true incremental chunks over Conex native `Stream` and respects cooperative cancellation.
pub struct MockLlmModule {
    provider_id: String,
    model_id: String,
    export: ExportPolicy,
    token_delay: Duration,
}

impl MockLlmModule {
    pub fn new(provider_id: impl Into<String>, model_id: impl Into<String>) -> Self {
        Self {
            provider_id: provider_id.into(),
            model_id: model_id.into(),
            export: ExportPolicy::RelayAllowed,
            token_delay: Duration::from_millis(25),
        }
    }

    pub fn with_export(mut self, export: ExportPolicy) -> Self {
        self.export = export;
        self
    }

    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.token_delay = delay;
        self
    }
}

#[async_trait]
impl Module for MockLlmModule {
    fn name(&self) -> &str {
        "llm"
    }

    fn register(&self, registry: &mut CapabilityRegistry) -> Result<(), ConexError> {
        let provider_id = self.provider_id.clone();
        let model_id = self.model_id.clone();
        registry.register(call_fn(
            "llm/providers",
            self.export,
            "List configured LLM providers and their models",
            false,
            move |_ctx, _input: serde_json::Value| {
                let provider_id = provider_id.clone();
                let model_id = model_id.clone();
                async move {
                    Ok(ListProvidersResponse {
                        providers: vec![LlmProviderInfo {
                            id: provider_id.clone(),
                            healthy: true,
                            latency_ms: Some(1),
                            models: vec![LlmModelInfo {
                                id: model_id,
                                provider_id,
                                context_window: Some(128_000),
                                supports_tools: Some(true),
                            }],
                        }],
                    })
                }
            },
        ))?;

        let delay = self.token_delay;
        registry.register(stream_fn::<ChatRequest, ChatChunk, _, _>(
            "llm/chat",
            self.export,
            "Stream a chat completion from the configured LLM upstream",
            true,
            move |ctx, req, tx| async move {
                let prompt = req
                    .messages
                    .last()
                    .map(|m| m.content.as_str())
                    .unwrap_or("hello");
                let reply = format!(
                    "[conex-llm:{}] Received your prompt ({} chars) and streaming live tokens over Conex.",
                    req.model,
                    prompt.len()
                );
                let id = format!("chatcmpl-{}", ulid::Ulid::new());
                let words: Vec<&str> = reply.split_inclusive(' ').collect();

                for (idx, part) in words.iter().enumerate() {
                    if ctx.is_cancelled() {
                        return Err(ConexError::cancelled("llm generation cancelled by caller"));
                    }
                    let is_last = idx + 1 == words.len();
                    let chunk = ChatChunk {
                        id: id.clone(),
                        model: req.model.clone(),
                        delta: (*part).to_string(),
                        finish_reason: if is_last {
                            Some("stop".to_string())
                        } else {
                            None
                        },
                        usage: if is_last {
                            Some(ChatUsage {
                                prompt_tokens: prompt.split_whitespace().count() as u64,
                                completion_tokens: words.len() as u64,
                                total_tokens: (prompt.split_whitespace().count() + words.len())
                                    as u64,
                            })
                        } else {
                            None
                        },
                    };
                    tx.send(&chunk).await?;
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                }
                Ok(None)
            },
        ))
    }
}
