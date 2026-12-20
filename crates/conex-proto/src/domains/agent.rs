use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionState {
    Running,
    WaitingInteraction,
    Completed,
    Cancelled,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
pub struct ConversationSummary {
    pub conversation_id: String,
    pub adapter: String,
    pub title: String,
    pub state: ExecutionState,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
pub struct SubmitPromptRequest {
    pub conversation_id: String,
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
pub struct AgentEvent {
    pub conversation_id: String,
    pub execution_id: String,
    pub kind: AgentEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AgentEventKind {
    Started,
    TextDelta { text: String },
    InteractionRequested { request_id: String, prompt: String },
    InteractionResolved { request_id: String, approved: bool },
    Finished { state: ExecutionState },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, TS)]
pub struct ResolveInteractionRequest {
    pub conversation_id: String,
    pub request_id: String,
    pub approved: bool,
}
