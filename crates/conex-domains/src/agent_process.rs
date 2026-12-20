use std::collections::HashMap;
use std::process::Stdio;
use std::sync::Arc;

use async_trait::async_trait;
use conex_proto::domains::agent::{
    AgentEvent, AgentEventKind, ConversationSummary, ExecutionState, ResolveInteractionRequest,
    SubmitPromptRequest,
};
use conex_proto::{ConexError, ExportPolicy};
use conex_runtime::{CapabilityRegistry, Module, call_fn, stream_fn};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentBackendKind {
    /// OMP RPC subprocess (`omp --mode rpc`, newline-delimited JSON).
    Omp,
    /// Codex app-server subprocess (`codex app-server`, JSON-RPC 2.0 over stdio).
    Codex,
}

impl AgentBackendKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Omp => "omp",
            Self::Codex => "codex",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SubprocessAgentConfig {
    pub kind: AgentBackendKind,
    pub program: String,
    pub args: Vec<String>,
    pub export: ExportPolicy,
}

impl SubprocessAgentConfig {
    pub fn omp() -> Self {
        Self {
            kind: AgentBackendKind::Omp,
            program: "omp".into(),
            args: vec!["--mode".into(), "rpc".into()],
            export: ExportPolicy::RelayAllowed,
        }
    }

    pub fn codex() -> Self {
        Self {
            kind: AgentBackendKind::Codex,
            program: "codex".into(),
            args: vec!["app-server".into()],
            export: ExportPolicy::RelayAllowed,
        }
    }
}

#[derive(Default)]
struct RuntimeState {
    active_executions: HashMap<String, String>,
    resolved_interactions: HashMap<String, bool>,
}

/// Real stdio JSON-RPC subprocess adapter for OMP and Codex backends.
///
/// Spawns an isolated backend process per top-level execution, enforces single
/// active execution per conversation (`ErrorCode::Busy`), propagates cooperative
/// cancellation by terminating owned child processes, and guarantees one-shot
/// interaction resolution.
pub struct SubprocessAgentModule {
    config: SubprocessAgentConfig,
    state: Arc<Mutex<RuntimeState>>,
}

impl SubprocessAgentModule {
    pub fn new(config: SubprocessAgentConfig) -> Self {
        Self {
            config,
            state: Arc::new(Mutex::new(RuntimeState::default())),
        }
    }
}

#[async_trait]
impl Module for SubprocessAgentModule {
    fn name(&self) -> &str {
        self.config.kind.as_str()
    }

    fn register(&self, registry: &mut CapabilityRegistry) -> Result<(), ConexError> {
        let adapter = self.config.kind.as_str().to_string();
        let state = Arc::clone(&self.state);
        registry.register(call_fn(
            "agent/conversations",
            self.config.export,
            "List active conversations tracked by this subprocess agent adapter",
            false,
            move |_ctx, _input: serde_json::Value| {
                let adapter = adapter.clone();
                let state = Arc::clone(&state);
                async move {
                    let guard = state.lock().await;
                    let list: Vec<ConversationSummary> = guard
                        .active_executions
                        .keys()
                        .map(|cid| ConversationSummary {
                            conversation_id: cid.clone(),
                            adapter: adapter.clone(),
                            title: cid.clone(),
                            state: ExecutionState::Running,
                            updated_at_ms: 0,
                        })
                        .collect();
                    Ok(list)
                }
            },
        ))?;

        let cfg = self.config.clone();
        let state = Arc::clone(&self.state);
        registry.register(stream_fn::<SubmitPromptRequest, AgentEvent, _, _>(
            "agent/submit",
            self.config.export,
            "Submit a prompt to the OMP/Codex subprocess and stream structured events",
            true,
            move |mut ctx, req, tx| {
                let cfg = cfg.clone();
                let state = Arc::clone(&state);
                async move {
                    let exec_id = format!("exec-{}", ulid::Ulid::new());
                    {
                        let mut guard = state.lock().await;
                        if guard.active_executions.contains_key(&req.conversation_id) {
                            return Err(ConexError::busy(format!(
                                "conversation '{}' already has an active execution",
                                req.conversation_id
                            )));
                        }
                        guard
                            .active_executions
                            .insert(req.conversation_id.clone(), exec_id.clone());
                    }

                    let result = run_subprocess(&cfg, &req, &exec_id, &mut ctx, &tx).await;
                    state
                        .lock()
                        .await
                        .active_executions
                        .remove(&req.conversation_id);
                    result
                }
            },
        ))?;

        let state = Arc::clone(&self.state);
        registry.register(call_fn(
            "agent/resolve-interaction",
            self.config.export,
            "Resolve a pending tool approval or user input request exactly once",
            false,
            move |_ctx, req: ResolveInteractionRequest| {
                let state = Arc::clone(&state);
                async move {
                    let mut guard = state.lock().await;
                    if guard.resolved_interactions.contains_key(&req.request_id) {
                        return Err(ConexError::stale(format!(
                            "interaction '{}' already resolved",
                            req.request_id
                        )));
                    }
                    guard
                        .resolved_interactions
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

async fn run_subprocess(
    cfg: &SubprocessAgentConfig,
    req: &SubmitPromptRequest,
    exec_id: &str,
    ctx: &mut conex_runtime::CallContext,
    tx: &conex_runtime::StreamSender,
) -> Result<Option<serde_json::Value>, ConexError> {
    let mut child = Command::new(&cfg.program)
        .args(&cfg.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| ConexError::unavailable(format!("spawn '{}': {e}", cfg.program)))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| ConexError::internal("missing child stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ConexError::internal("missing child stdout"))?;

    let request_line = match cfg.kind {
        AgentBackendKind::Omp => serde_json::json!({
            "type": "prompt",
            "conversation_id": req.conversation_id,
            "prompt": req.prompt,
        }),
        AgentBackendKind::Codex => serde_json::json!({
            "jsonrpc": "2.0",
            "id": exec_id,
            "method": "turn/start",
            "params": {
                "threadId": req.conversation_id,
                "input": [{ "type": "text", "text": req.prompt }],
            }
        }),
    };

    let mut wire = serde_json::to_string(&request_line)
        .map_err(|e| ConexError::internal(format!("encode rpc request: {e}")))?;
    wire.push('\n');
    stdin
        .write_all(wire.as_bytes())
        .await
        .map_err(|e| ConexError::unavailable(format!("write child stdin: {e}")))?;
    let _ = stdin.shutdown().await;

    tx.send(&AgentEvent {
        conversation_id: req.conversation_id.clone(),
        execution_id: exec_id.to_string(),
        kind: AgentEventKind::Started,
    })
    .await?;

    let mut lines = BufReader::new(stdout).lines();
    let mut final_state = ExecutionState::Completed;

    loop {
        tokio::select! {
            _ = ctx.cancelled() => {
                let _ = child.kill().await;
                final_state = ExecutionState::Cancelled;
                break;
            }
            next = lines.next_line() => {
                match next {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let text = extract_text_delta(trimmed);
                        tx.send(&AgentEvent {
                            conversation_id: req.conversation_id.clone(),
                            execution_id: exec_id.to_string(),
                            kind: AgentEventKind::TextDelta { text },
                        })
                        .await?;
                    }
                    Ok(None) => break,
                    Err(e) => {
                        let _ = child.kill().await;
                        return Err(ConexError::outcome_unknown(format!("read child stdout: {e}")));
                    }
                }
            }
        }
    }

    let status = child
        .wait()
        .await
        .map_err(|e| ConexError::outcome_unknown(format!("wait child: {e}")))?;
    if !status.success() && final_state == ExecutionState::Completed {
        final_state = ExecutionState::Failed;
    }

    tx.send(&AgentEvent {
        conversation_id: req.conversation_id.clone(),
        execution_id: exec_id.to_string(),
        kind: AgentEventKind::Finished { state: final_state },
    })
    .await?;

    Ok(None)
}

fn extract_text_delta(line: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(line) {
        if let Some(t) = val.get("delta").and_then(|v| v.as_str()) {
            return t.to_string();
        }
        if let Some(t) = val.get("text").and_then(|v| v.as_str()) {
            return t.to_string();
        }
    }
    line.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use conex_runtime::{CallContext, CapabilityRegistry, StreamSender};
    use tokio::sync::watch;

    #[tokio::test]
    async fn subprocess_agent_streams_real_child_stdout() {
        let module = SubprocessAgentModule::new(SubprocessAgentConfig {
            kind: AgentBackendKind::Omp,
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                r#"read line; printf '{"delta":"hello from subprocess"}\n'"#.into(),
            ],
            export: ExportPolicy::RelayAllowed,
        });

        let mut reg = CapabilityRegistry::new();
        module.register(&mut reg).unwrap();
        let reg = Arc::new(reg);
        let handler = reg.get("agent/submit").unwrap();

        let (tx, mut rx) = StreamSender::new(16);
        let (_c_tx, c_rx) = watch::channel(false);
        let ctx = CallContext::new(
            "call-1",
            CapabilityRegistry::local_principal(),
            false,
            c_rx,
            Arc::clone(&reg),
        );

        let input = serde_json::to_value(SubmitPromptRequest {
            conversation_id: "conv-sub-1".into(),
            prompt: "hi".into(),
        })
        .unwrap();

        handler.stream(ctx, input, tx).await.unwrap();

        let mut events = Vec::new();
        while let Some(Ok(v)) = rx.recv().await {
            events.push(serde_json::from_value::<AgentEvent>(v).unwrap());
        }
        assert_eq!(events.len(), 3);
        assert!(matches!(events[0].kind, AgentEventKind::Started));
        assert!(matches!(
            &events[1].kind,
            AgentEventKind::TextDelta { text } if text == "hello from subprocess"
        ));
        assert!(matches!(
            events[2].kind,
            AgentEventKind::Finished {
                state: ExecutionState::Completed
            }
        ));
    }
}
