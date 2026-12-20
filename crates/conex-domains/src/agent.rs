use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use conex_proto::domains::agent::{
    AgentEvent, AgentEventKind, ConversationSummary, ExecutionState, ResolveInteractionRequest,
    SubmitPromptRequest,
};
use conex_proto::{ConexError, ExportPolicy};
use conex_runtime::{CapabilityRegistry, Module, call_fn, stream_fn};
use tokio::sync::Mutex;

#[derive(Default)]
struct AgentState {
    busy_conversations: HashMap<String, String>,
    pending_interactions: HashMap<String, bool>,
}

/// Interactive Agent domain module enforcing single top-level execution per conversation
/// (`Busy` rejection) and one-shot `InteractionRequest` resolution.
pub struct MockAgentModule {
    adapter: String,
    export: ExportPolicy,
    state: Arc<Mutex<AgentState>>,
}

impl MockAgentModule {
    pub fn new(adapter: impl Into<String>, export: ExportPolicy) -> Self {
        Self {
            adapter: adapter.into(),
            export,
            state: Arc::new(Mutex::new(AgentState::default())),
        }
    }
}

#[async_trait]
impl Module for MockAgentModule {
    fn name(&self) -> &str {
        "agent"
    }

    fn register(&self, registry: &mut CapabilityRegistry) -> Result<(), ConexError> {
        let adapter = self.adapter.clone();
        registry.register(call_fn(
            "agent/conversations",
            self.export,
            "List conversations managed by this node's agent adapter",
            false,
            move |_ctx, _input: serde_json::Value| {
                let adapter = adapter.clone();
                async move {
                    Ok(vec![ConversationSummary {
                        conversation_id: "conv-demo-1".to_string(),
                        adapter,
                        title: "Workspace diagnostics".to_string(),
                        state: ExecutionState::Completed,
                        updated_at_ms: 0,
                    }])
                }
            },
        ))?;

        let state = Arc::clone(&self.state);
        registry.register(stream_fn::<SubmitPromptRequest, AgentEvent, _, _>(
            "agent/submit",
            self.export,
            "Submit a prompt to a conversation and stream execution events",
            true,
            move |_ctx, req, tx| {
                let state = Arc::clone(&state);
                async move {
                    let exec_id = format!("exec-{}", ulid::Ulid::new());
                    {
                        let mut guard = state.lock().await;
                        if guard.busy_conversations.contains_key(&req.conversation_id) {
                            return Err(ConexError::busy(format!(
                                "conversation '{}' already has an active top-level execution",
                                req.conversation_id
                            )));
                        }
                        guard
                            .busy_conversations
                            .insert(req.conversation_id.clone(), exec_id.clone());
                    }

                    tx.send(&AgentEvent {
                        conversation_id: req.conversation_id.clone(),
                        execution_id: exec_id.clone(),
                        kind: AgentEventKind::Started,
                    })
                    .await?;

                    tx.send(&AgentEvent {
                        conversation_id: req.conversation_id.clone(),
                        execution_id: exec_id.clone(),
                        kind: AgentEventKind::TextDelta {
                            text: format!("Processed: {}", req.prompt),
                        },
                    })
                    .await?;

                    tx.send(&AgentEvent {
                        conversation_id: req.conversation_id.clone(),
                        execution_id: exec_id.clone(),
                        kind: AgentEventKind::Finished {
                            state: ExecutionState::Completed,
                        },
                    })
                    .await?;

                    state
                        .lock()
                        .await
                        .busy_conversations
                        .remove(&req.conversation_id);
                    Ok(None)
                }
            },
        ))?;

        let state = Arc::clone(&self.state);
        registry.register(call_fn(
            "agent/resolve-interaction",
            self.export,
            "Resolve a pending interaction request exactly once",
            false,
            move |_ctx, req: ResolveInteractionRequest| {
                let state = Arc::clone(&state);
                async move {
                    let mut guard = state.lock().await;
                    if guard.pending_interactions.contains_key(&req.request_id) {
                        return Err(ConexError::stale(format!(
                            "interaction '{}' was already resolved",
                            req.request_id
                        )));
                    }
                    guard
                        .pending_interactions
                        .insert(req.request_id.clone(), req.approved);
                    Ok(serde_json::json!({
                        "request_id": req.request_id,
                        "approved": req.approved,
                        "resolved": true,
                    }))
                }
            },
        ))
    }
}
