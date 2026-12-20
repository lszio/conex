use std::sync::Arc;
use std::time::Duration;

use conex_domains::agent_process::{AgentBackendKind, SubprocessAgentConfig, SubprocessAgentModule};
use conex_proto::domains::agent::{
    AgentEvent, AgentEventKind, ExecutionState, ResolveInteractionRequest, SubmitPromptRequest,
};
use conex_proto::{ErrorCode, ExportPolicy};
use conex_runtime::{CallContext, CapabilityRegistry, Module, StreamSender};
use tokio::sync::watch;

#[tokio::test]
async fn subprocess_agent_enforces_busy_cancellation_and_oneshot_interaction() {
    let module = SubprocessAgentModule::new(SubprocessAgentConfig {
        kind: AgentBackendKind::Omp,
        program: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            r#"read line; printf '{"delta":"started"}\n'; sleep 5; printf '{"delta":"done"}\n'"#
                .into(),
        ],
        export: ExportPolicy::RelayAllowed,
    });

    let mut reg = CapabilityRegistry::new();
    module.register(&mut reg).unwrap();
    let reg = Arc::new(reg);
    let submit = reg.get("agent/submit").unwrap();

    // 1. Start a long-running execution on conv-busy-1
    let (tx1, mut rx1) = StreamSender::new(16);
    let (c_tx1, c_rx1) = watch::channel(false);
    let ctx1 = CallContext::new(
        "call-1",
        CapabilityRegistry::local_principal(),
        false,
        c_rx1,
        Arc::clone(&reg),
    );
    let submit_clone = Arc::clone(&submit);
    let task1 = tokio::spawn(async move {
        let input = serde_json::to_value(SubmitPromptRequest {
            conversation_id: "conv-busy-1".into(),
            prompt: "work".into(),
        })
        .unwrap();
        submit_clone.stream(ctx1, input, tx1).await
    });

    // Wait until Started + first delta arrive
    let first = rx1.recv().await.unwrap().unwrap();
    let first_ev: AgentEvent = serde_json::from_value(first).unwrap();
    assert!(matches!(first_ev.kind, AgentEventKind::Started));

    // 2. Concurrent prompt on same conversation MUST fail with Busy
    let (tx2, _rx2) = StreamSender::new(8);
    let (_c_tx2, c_rx2) = watch::channel(false);
    let ctx2 = CallContext::new(
        "call-2",
        CapabilityRegistry::local_principal(),
        false,
        c_rx2,
        Arc::clone(&reg),
    );
    let busy_err = submit
        .stream(
            ctx2,
            serde_json::to_value(SubmitPromptRequest {
                conversation_id: "conv-busy-1".into(),
                prompt: "second".into(),
            })
            .unwrap(),
            tx2,
        )
        .await
        .unwrap_err();
    assert_eq!(busy_err.code, ErrorCode::Busy);

    // 3. Cancel active execution -> child killed promptly and Finished(Cancelled) emitted
    c_tx1.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task1)
        .await
        .expect("cancelled subprocess should terminate quickly")
        .unwrap()
        .unwrap();

    let mut saw_cancelled = false;
    while let Some(Ok(v)) = rx1.recv().await {
        let ev: AgentEvent = serde_json::from_value(v).unwrap();
        if matches!(
            ev.kind,
            AgentEventKind::Finished {
                state: ExecutionState::Cancelled
            }
        ) {
            saw_cancelled = true;
        }
    }
    assert!(saw_cancelled, "expected Finished(Cancelled) event");

    // 4. Interaction resolution is strictly one-shot (second attempt -> Stale)
    let (_ic_tx, ic_rx) = watch::channel(false);
    let resolve_req = serde_json::to_value(ResolveInteractionRequest {
        conversation_id: "conv-busy-1".into(),
        request_id: "req-1".into(),
        approved: true,
    })
    .unwrap();
    let ok = reg
        .dispatch_call(
            "agent/resolve-interaction",
            resolve_req.clone(),
            CapabilityRegistry::local_principal(),
            false,
            ic_rx.clone(),
        )
        .await
        .unwrap();
    assert_eq!(ok["resolved"], true);

    let stale = reg
        .dispatch_call(
            "agent/resolve-interaction",
            resolve_req,
            CapabilityRegistry::local_principal(),
            false,
            ic_rx,
        )
        .await
        .unwrap_err();
    assert_eq!(stale.code, ErrorCode::Stale);
}
