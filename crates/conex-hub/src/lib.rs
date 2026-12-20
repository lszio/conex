#![forbid(unsafe_code)]

pub mod bridges;
pub mod registry;
pub mod store;
pub mod ws;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Html;
use axum::routing::{get, post};
use axum::{Json, Router};
use conex_proto::{ConexError, ExportPolicy, NodeDescriptor};
use conex_runtime::GrantAuthority;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tracing::info;

use crate::registry::NodeRegistry;
use crate::store::{Annotation, HubStore, UsageSummary};

const WORKBENCH_HTML: &str = include_str!("workbench.html");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubConfig {
    pub hub_id: String,
    pub listen_addr: SocketAddr,
    pub node_tokens: HashSet<String>,
    pub api_keys: HashSet<String>,
    pub grant_secret: String,
    /// Optional SQLite database file path. Omit for in-memory mode.
    #[serde(default)]
    pub db_path: Option<PathBuf>,
}

impl Default for HubConfig {
    fn default() -> Self {
        Self {
            hub_id: "conex-hub".to_string(),
            listen_addr: "127.0.0.1:8787".parse().expect("valid default addr"),
            node_tokens: HashSet::from(["dev-node-token".to_string()]),
            api_keys: HashSet::from(["dev-api-key".to_string()]),
            grant_secret: "dev-grant-secret".to_string(),
            db_path: None,
        }
    }
}

pub struct HubState {
    pub config: HubConfig,
    pub registry: Arc<NodeRegistry>,
    pub grants: Arc<GrantAuthority>,
    pub store: Arc<HubStore>,
}

impl HubState {
    pub fn new(config: HubConfig) -> Arc<Self> {
        let grants = Arc::new(GrantAuthority::new(config.grant_secret.as_bytes().to_vec()));
        let store = match &config.db_path {
            Some(path) => HubStore::open(path).expect("open hub sqlite"),
            None => HubStore::in_memory().expect("open in-memory hub sqlite"),
        };
        for key in &config.api_keys {
            let _ = store.upsert_api_key(key, "config", conex_runtime::auth::now_unix_secs() * 1000);
        }
        Arc::new(Self {
            config,
            registry: Arc::new(NodeRegistry::new()),
            grants,
            store: Arc::new(store),
        })
    }
}

/// Public coordination and constrained relay server.
pub struct Hub {
    state: Arc<HubState>,
}

impl Hub {
    pub fn new(config: HubConfig) -> Self {
        Self {
            state: HubState::new(config),
        }
    }

    pub fn state(&self) -> Arc<HubState> {
        Arc::clone(&self.state)
    }

    pub fn router(&self) -> Router {
        Router::new()
            .route("/", get(workbench))
            .route("/health", get(health))
            .route("/api/directory", get(directory))
            .route("/api/usage", get(usage))
            .route(
                "/api/annotations",
                get(list_annotations).post(upsert_annotation),
            )
            .route("/api/nodes/{node_id}/call/{*capability}", post(relay_call))
            .route("/ws/node", get(ws::node_ws_handler))
            .route("/v1/models", get(bridges::openai::v1_models))
            .route(
                "/v1/chat/completions",
                post(bridges::openai::v1_chat_completions),
            )
            .route("/mcp", post(bridges::mcp::mcp_handler))
            .with_state(Arc::clone(&self.state))
    }

    pub async fn serve(self) -> Result<(), std::io::Error> {
        let addr = self.state.config.listen_addr;
        let listener = TcpListener::bind(addr).await?;
        info!(%addr, hub_id = %self.state.config.hub_id, "conex-hub listening");
        axum::serve(listener, self.router()).await
    }

    pub async fn spawn_bound(
        self,
    ) -> Result<(SocketAddr, tokio::task::JoinHandle<Result<(), std::io::Error>>), std::io::Error>
    {
        let addr = self.state.config.listen_addr;
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        let router = self.router();
        let handle = tokio::spawn(async move { axum::serve(listener, router).await });
        Ok((local_addr, handle))
    }
}

async fn workbench() -> Html<&'static str> {
    Html(WORKBENCH_HTML)
}

async fn health(State(state): State<Arc<HubState>>) -> Json<serde_json::Value> {
    let nodes = state.registry.list_nodes().await;
    Json(serde_json::json!({
        "status": "ok",
        "hub_id": state.config.hub_id,
        "nodes_online": nodes.len(),
    }))
}

async fn directory(State(state): State<Arc<HubState>>) -> Json<Vec<NodeDescriptor>> {
    Json(state.registry.list_nodes().await)
}

async fn usage(
    State(state): State<Arc<HubState>>,
) -> Result<Json<Vec<UsageSummary>>, (StatusCode, Json<ConexError>)> {
    let summary = state.store.usage_summary().map_err(map_err)?;
    Ok(Json(summary))
}

#[derive(Deserialize)]
struct UpsertAnnotationRequest {
    entity_id: String,
    note: String,
}

async fn list_annotations(
    State(state): State<Arc<HubState>>,
) -> Result<Json<Vec<Annotation>>, (StatusCode, Json<ConexError>)> {
    let notes = state.store.list_annotations().map_err(map_err)?;
    Ok(Json(notes))
}

async fn upsert_annotation(
    State(state): State<Arc<HubState>>,
    Json(req): Json<UpsertAnnotationRequest>,
) -> Result<Json<Annotation>, (StatusCode, Json<ConexError>)> {
    let now_ms = conex_runtime::auth::now_unix_secs() * 1000;
    let saved = state
        .store
        .upsert_annotation(&req.entity_id, &req.note, now_ms)
        .map_err(map_err)?;
    Ok(Json(saved))
}

async fn relay_call(
    State(state): State<Arc<HubState>>,
    axum::extract::Path((node_id, capability)): axum::extract::Path<(String, String)>,
    Json(input): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ConexError>)> {
    let cap = capability.trim_start_matches('/');
    let desc = state
        .registry
        .find_capability(&node_id, cap)
        .await
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(ConexError::not_found(format!(
                    "capability '{cap}' not found on node '{node_id}'"
                ))),
            )
        })?;
    if desc.export == ExportPolicy::DirectOnly {
        return Err((
            StatusCode::FORBIDDEN,
            Json(ConexError::forbidden(format!(
                "capability '{cap}' is direct-only and cannot be relayed through hub"
            ))),
        ));
    }
    let out = state
        .registry
        .call(&node_id, cap, input, Some(30_000))
        .await
        .map_err(map_err)?;
    Ok(Json(out))
}

pub(crate) fn map_err(err: ConexError) -> (StatusCode, Json<ConexError>) {
    let status = match err.code {
        conex_proto::ErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
        conex_proto::ErrorCode::Forbidden => StatusCode::FORBIDDEN,
        conex_proto::ErrorCode::NotFound => StatusCode::NOT_FOUND,
        conex_proto::ErrorCode::InvalidInput => StatusCode::BAD_REQUEST,
        conex_proto::ErrorCode::Busy => StatusCode::CONFLICT,
        conex_proto::ErrorCode::Timeout => StatusCode::GATEWAY_TIMEOUT,
        conex_proto::ErrorCode::Unavailable
        | conex_proto::ErrorCode::Stale
        | conex_proto::ErrorCode::OutcomeUnknown => StatusCode::BAD_GATEWAY,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Json(err))
}
