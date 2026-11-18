//! Axum /rpc entry: authenticate, decode, validate binding, call the one Host.
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::DefaultBodyLimit;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, head, post, put};
use conex_core::{CallError, Host, Limits};
use conex_proto;
use conex_proto::wire::{ProtocolError, decode_wire, encode_wire};
use serde_json::{Map, Value};

use axum::Extension;

use crate::agent::HostSide;
use crate::auth::{InboundAuth, InboundCaller};
use crate::binding::BindingStore;
use crate::broker::{Broker, BrokerCall};
use crate::tickets;

pub const PROFILE_ID: &str = "conex-jsonrpc2-http";
pub const MAX_BODY_BYTES: usize = 1_048_576;
pub const HELLO_METHOD: &str = "conex/hello";

/// Everything the host wires per-process. Attached to every request via
/// `Router::layer(Extension(state))`.
pub struct HttpState {
    pub host: Arc<Host>,
    pub bindings: Arc<BindingStore>,
    pub auth: Arc<dyn InboundAuth>,
    /// P1 dispatcher. When `Some`, methods prefixed with `blob/`/`session/`/
    /// `operation/`/`agent/` are routed here; other methods still go to
    /// the P0 host. The /wss, /tickets and /oidc/* routes only mount when
    /// this is set (see [`attach_p1`]).
    pub broker: Option<Arc<Broker>>,
    /// P1 sidecar state (tickets, OIDC, agent registry). Only set when
    /// `broker` is also set.
    pub host_side: Option<HostSide>,
    /// P1 capabilities to advertise through hello.
    pub p1_provides: Vec<String>,
    pub web_auth: Option<Arc<crate::web_auth::WebAuth>>,
    pub ui_links: Arc<crate::ui_links::UiLinkRegistry>,
    /// Visitor client registry. The broker lists and addresses clients; the
    /// WSS loop registers each link's writer and resolves pongs.
    pub clients: Arc<crate::clients::ClientRegistry>,
    /// Group-scoped file sharing for the landing page's file scene. Bytes
    /// live only while the owner is connected.
    pub shares: Arc<crate::share::ShareStore>,
    /// 连接生命周期累计计数单源(刀12)。在线数不在此——那仍是
    /// `clients` 的 `ClientRegistry::online_count`。
    pub connection_stats: Arc<crate::connection_stats::ConnectionStats>,
    /// Private product entry (MVP-P5). `None` keeps every `/private/*`
    /// route unavailable; the historical landing behavior is untouched.
    pub private: Option<Arc<crate::private_access::PrivateAccess>>,
    /// P10 OpenAI 兼容网关。`None` 时 `/v1/*` 显式 404（网关未配置），
    /// 不是半开的开关。
    pub llm_gateway: Option<Arc<crate::llm_gateway::LlmGateway>>,
    /// WSS 链路协商上限（默认值可被 wss_link_timeout_ms 抬高 timeout 项）。
    pub wss_limits: conex_core::Limits,
}

/// Build the P0 `/rpc` router without any shared state attached. Callers
/// must wrap it (typically with `Extension(state)`) before serving. This
/// keeps the router state-agnostic so P1 routes can be added later without
/// double-injecting extensions.
pub fn build_router() -> Router {
    Router::new()
        .route("/rpc", post(rpc))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

/// Wrap a router with the shared `HttpState` extension so every handler
/// (P0 and P1) can pull it via `Extension<Arc<HttpState>>`.
pub fn attach_state(state: Arc<HttpState>, inner: Router) -> Router {
    inner.layer(Extension(state))
}

/// Mount P1 routes (`/wss`, `/tickets`, `/oidc/*`) onto a router built by
/// [`router`]. All P1 routes pull state via `Extension<Arc<HttpState>>`;
/// the caller must wrap the final router with [`with_state`] before
/// serving.
pub fn attach_p1(base: Router) -> Router {
    base.route("/wss", get(crate::ws_transport::ws_handler_with_state))
        .route("/tickets", post(tickets::issue_ticket))
        .route("/web/login", post(crate::web_auth::login))
        .route("/web/session", get(crate::web_auth::session))
        .route("/content", get(crate::content_http::content))
        .route("/web/files", get(crate::share_http::list_files))
        .route(
            "/web/files",
            post(crate::share_http::upload_file)
                .layer(DefaultBodyLimit::max(crate::share_http::UPLOAD_BODY_LIMIT)),
        )
        .route(
            "/web/files/download",
            get(crate::share_http::downloads::download_file),
        )
        .route("/web/files/remove", post(crate::share_http::remove_file))
        // Chunked upload with resume. The whole-body route above is the small
        // convenience path; these five are the one worth resuming.
        .route(
            "/web/files/uploads",
            post(crate::share_http::uploads::begin_upload),
        )
        .route(
            "/web/files/uploads/{upload_id}/chunks/{index}",
            put(crate::share_http::uploads::put_chunk).layer(DefaultBodyLimit::max(
                crate::share_http::uploads::CHUNK_BODY_LIMIT,
            )),
        )
        .route(
            "/web/files/uploads/{upload_id}",
            head(crate::share_http::uploads::upload_status),
        )
        .route(
            "/web/files/uploads/{upload_id}/commit",
            post(crate::share_http::uploads::commit_upload),
        )
        .route(
            "/web/files/uploads/{upload_id}/cancel",
            post(crate::share_http::uploads::cancel_upload),
        )
        .route("/web/logout", post(crate::web_auth::logout))
        .route(
            "/private/session",
            post(crate::private_access::private_session),
        )
        .route(
            "/private/account/status",
            get(crate::private_access::account_status),
        )
        .route(
            "/private/account/password-session",
            post(crate::private_access::account_password_session),
        )
        .route(
            "/private/account",
            post(crate::private_access::account_provision),
        )
        .route(
            "/private/account/password",
            post(crate::private_access::account_set_password),
        )
        .route("/private/grant", post(crate::private_access::private_grant))
        .route(
            "/private/directory",
            get(crate::private_access::private_directory),
        )
        .route(
            "/private/connections",
            get(crate::private_access::private_connections),
        )
        .route(
            "/private/revoke",
            post(crate::private_access::private_revoke),
        )
        .route("/oidc/authorize", post(tickets::oidc_authorize))
        .route("/oidc/token", post(tickets::oidc_token))
        // P10 OpenAI 兼容网关（llm_gateway 未配置时处理器显式 404）。
        // 请求体上限取网关配置允许的最大值；更小的部署限额在处理器内检查。
        .route("/v1/models", get(crate::llm_gateway::v1_models))
        .route(
            "/v1/chat/completions",
            post(crate::llm_gateway::v1_chat_completions)
                .layer(DefaultBodyLimit::max(crate::llm_gateway::MAX_BODY_LIMIT)),
        )
}

async fn rpc(
    Extension(state): Extension<Arc<HttpState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !is_json(&headers) {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "expected application/json",
        )
            .into_response();
    }
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let inbound = match state.auth.authenticate(authorization) {
        Ok(inbound) if inbound.role != "ui" => inbound,
        Ok(_) => {
            return (
                StatusCode::UNAUTHORIZED,
                "UI credentials require a web session",
            )
                .into_response();
        }
        Err(_) => return (StatusCode::UNAUTHORIZED, "unauthorized").into_response(),
    };
    let message = match decode_wire(&body) {
        Ok(message) => message,
        Err(error) => return protocol_error(&error),
    };
    // S1 HTTP 语义（T03）：与方法表形状（请求形态/预算/context/客户端身份
    // 禁令）先于业务执行；HTTP 只接受 directory/invoke/cancel，register 与
    // state/* 在进入业务前显式拒绝（unsupported_capability），不建假订阅。
    if let Err(error) =
        conex_proto::capability::validate_frame(&message, conex_proto::capability::Boundary::Client)
            .and_then(|()| conex_proto::capability::validate_http_frame(&message))
    {
        return protocol_error(&error);
    }
    match message.body {
        Some(conex_proto::message::Body::Notification(notification)) => {
            handle_notification(&state, &inbound, notification).await;
            StatusCode::NO_CONTENT.into_response()
        }
        Some(conex_proto::message::Body::Request(request)) => {
            handle_request(&state, &inbound, request).await
        }
        Some(conex_proto::message::Body::DataChunk(_)) => (
            StatusCode::BAD_REQUEST,
            "data chunks require the protobuf profile",
        )
            .into_response(),
        Some(conex_proto::message::Body::Success(_))
        | Some(conex_proto::message::Body::Failure(_)) => {
            (StatusCode::BAD_REQUEST, "clients must not send responses").into_response()
        }
        None => (StatusCode::BAD_REQUEST, "empty message").into_response(),
    }
}

async fn handle_request(
    state: &Arc<HttpState>,
    inbound: &InboundCaller,
    request: conex_proto::Request,
) -> Response {
    let request_id = request.request_id.clone();
    let params = match request.params {
        Some(params) => params,
        None => {
            return failure(
                &request_id,
                CallError::new(conex_proto::ErrorCode::BadRequest, "params are required"),
            );
        }
    };
    let context = match params.context {
        Some(context) => context,
        None => {
            return failure(
                &request_id,
                CallError::new(conex_proto::ErrorCode::BadRequest, "context is required"),
            );
        }
    };
    if context.plane != conex_proto::Plane::Broker as i32 {
        return failure(
            &request_id,
            CallError::new(
                conex_proto::ErrorCode::PlaneMismatch,
                "P0 only supports the broker plane",
            ),
        );
    }
    let input = params
        .input
        .as_ref()
        .map(pbjson_to_json)
        .unwrap_or(Value::Null);

    if request.method == HELLO_METHOD {
        let hello = match parse_hello(&input) {
            Ok(hello) => hello,
            Err(error) => return failure(&request_id, error),
        };
        return match state.bindings.issue(&inbound.caller, &hello) {
            Ok(response) => success(
                &request_id,
                serde_json::to_value(response).unwrap_or(Value::Null),
            ),
            Err(error) => failure(&request_id, error),
        };
    }

    let binding_id = match &context.binding_id {
        Some(binding_id) => binding_id.clone(),
        None => {
            return failure(
                &request_id,
                CallError::new(
                    conex_proto::ErrorCode::Unauthorized,
                    "business calls require a bindingId",
                ),
            );
        }
    };
    if let Err(error) = state.bindings.validate(&inbound.caller, &binding_id) {
        return failure(&request_id, error);
    }
    let timeout = Duration::from_millis(u64::from(params.timeout_budget_ms.max(1)));
    if request.method.starts_with("agent/") {
        return failure(
            &request_id,
            CallError::new(
                conex_proto::ErrorCode::Forbidden,
                "agent methods are only available on authenticated agent WSS links",
            ),
        );
    }
    if is_p1_method(&request.method) {
        let Some(broker) = state.broker.clone() else {
            return failure(
                &request_id,
                CallError::new(
                    conex_proto::ErrorCode::Unavailable,
                    format!(
                        "{} is not wired into this host (configure content_root/session_root/operation_root)",
                        request.method
                    ),
                ),
            );
        };
        let call = BrokerCall {
            caller: inbound.caller.clone(),
            endpoint_id: context.provider_endpoint_id.clone(),
            method: request.method.clone(),
            input,
            deadline: tokio::time::Instant::now() + timeout,
            role: inbound.role.clone(),
            link_id: None,
            // HTTP 无连接代次（S1 注册不走 HTTP）；帧上限取服务端默认，
            // T03 接入 HTTP 目录/调用时按 binding 协商覆盖。
            generation: 0,
            max_frame_bytes: conex_core::Limits::default().max_frame_bytes,
            // T03：源关联 = bindingId + 本帧 requestId（binding 归属已在
            // 上面校验）；调用目标复制自 context，只作定位。
            request_id: request.request_id.clone(),
            binding_id: Some(binding_id.clone()),
            space_id: context.space_id.clone(),
            registration_id: context.registration_id.clone(),
            consumer_module: context.consumer_module.clone(),
        };
        return match broker.invoke(call).await {
            Ok(value) => success(&request_id, value),
            Err(error) => failure(&request_id, error),
        };
    }
    match state
        .host
        .invoke(
            &inbound.caller,
            &context.provider_endpoint_id,
            &request.method,
            input,
            timeout,
        )
        .await
    {
        Ok(value) => success(&request_id, value),
        Err(error) => failure(&request_id, error),
    }
}

/// Admission to the broker from the HTTP binding. Routing knowledge lives
/// in [`crate::broker::method_family`]; this function only states the HTTP
/// exposure policy: every broker-owned family except the node-control ones
/// (client/*, access/*), which stay WSS-only. No wildcard arm — a new
/// family must be classified here explicitly. The per-method wire gates
/// upstream still narrow S1 families further (module/list|invoke|cancel
/// only; register/unregister and state/* are refused there). `agent/*` has
/// no broker family: the gate above refuses it before this check runs, and
/// its only live path is the WSS agent link (`ws_transport::dispatch_agent`).
fn is_p1_method(method: &str) -> bool {
    matches!(
        crate::broker::method_family(method),
        crate::broker::MethodFamily::EndpointList
            | crate::broker::MethodFamily::ConnectionList
            | crate::broker::MethodFamily::Blob
            | crate::broker::MethodFamily::Session
            | crate::broker::MethodFamily::Operation
            | crate::broker::MethodFamily::Module
            | crate::broker::MethodFamily::State
    )
}

async fn handle_notification(
    state: &Arc<HttpState>,
    inbound: &InboundCaller,
    notification: conex_proto::Notification,
) {
    let Some(params) = notification.params else {
        return;
    };
    let Some(context) = params.context else {
        return;
    };
    if context.plane != conex_proto::Plane::Broker as i32 {
        return;
    }
    if let Some(binding_id) = &context.binding_id
        && state
            .bindings
            .validate(&inbound.caller, binding_id)
            .is_err()
    {
        return;
    }
    let input = params
        .input
        .as_ref()
        .map(pbjson_to_json)
        .unwrap_or(Value::Null);
    let timeout = Duration::from_millis(u64::from(params.timeout_budget_ms.max(1)));
    let _ = state
        .host
        .invoke(
            &inbound.caller,
            &context.provider_endpoint_id,
            &notification.method,
            input,
            timeout,
        )
        .await;
}

fn parse_hello(input: &Value) -> Result<conex_proto::HelloRequest, CallError> {
    let map = input.as_object().ok_or_else(|| {
        CallError::new(
            conex_proto::ErrorCode::BadRequest,
            "hello input must be an object",
        )
    })?;
    let profile_id = map
        .get("profileId")
        .and_then(Value::as_str)
        .unwrap_or(PROFILE_ID)
        .to_string();
    let plane = match map.get("plane").and_then(Value::as_str) {
        None | Some("broker") | Some("PLANE_BROKER") => conex_proto::Plane::Broker as i32,
        Some("relay") | Some("PLANE_RELAY") => conex_proto::Plane::Relay as i32,
        Some(_) => {
            return Err(CallError::new(
                conex_proto::ErrorCode::BadRequest,
                "unknown plane",
            ));
        }
    };
    Ok(conex_proto::HelloRequest {
        profile_id,
        plane,
        provides: string_array(map, "provides"),
        requires: string_array(map, "requires"),
    })
}

fn string_array(map: &Map<String, Value>, key: &str) -> Vec<String> {
    map.get(key)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.starts_with("application/json"))
        .unwrap_or(false)
}

fn success(request_id: &str, value: Value) -> Response {
    let message = conex_proto::Message {
        body: Some(conex_proto::message::Body::Success(conex_proto::Success {
            request_id: request_id.to_string(),
            result: Some(json_to_pbjson(value)),
        })),
    };
    encode_response(&message)
}

fn failure(request_id: &str, error: CallError) -> Response {
    let message = conex_proto::Message {
        body: Some(conex_proto::message::Body::Failure(conex_proto::Failure {
            request_id: Some(request_id.to_string()),
            error: Some(error.into_wire()),
        })),
    };
    encode_response(&message)
}

fn protocol_error(error: &ProtocolError) -> Response {
    let body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": error.request_id,
        "error": {"code": error.rpc_code, "message": error.message},
    });
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

fn encode_response(message: &conex_proto::Message) -> Response {
    match encode_wire(message) {
        Ok(bytes) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            bytes,
        )
            .into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "encode error").into_response(),
    }
}

pub fn pbjson_to_json(value: &pbjson_types::Value) -> Value {
    // pbjson carries every number as f64; JSON integers must stay integers or
    // prost's strict `uint32` decode rejects `100.0` for a `limit` field.
    normalize_numbers(serde_json::to_value(value).unwrap_or(Value::Null))
}

/// Re-tag whole-number floats as integers (the pbjson → JSON round trip).
pub fn normalize_numbers(value: Value) -> Value {
    match value {
        Value::Number(number) => match number.as_f64() {
            Some(float) if float.fract() == 0.0 && float.abs() < 9.007_199_254_740_992e15 => {
                Value::Number(serde_json::Number::from(float as i64))
            }
            _ => Value::Number(number),
        },
        Value::Array(items) => Value::Array(items.into_iter().map(normalize_numbers).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key, normalize_numbers(value)))
                .collect(),
        ),
        other => other,
    }
}

pub fn json_to_pbjson(value: Value) -> pbjson_types::Value {
    serde_json::from_value(value).unwrap_or_default()
}

/// Wire limits for the hello response are derived from core limits.
pub fn wire_limits(limits: Limits) -> conex_proto::Limits {
    conex_proto::Limits {
        max_frame_bytes: limits.max_frame_bytes,
        max_inflight: limits.max_inflight,
        max_queued_bytes: limits.max_queued_bytes,
        timeout_ms: limits.timeout_ms,
        // S1 订阅/注册上限由 T02+ 的配置装载填实际值；0 = 尚未协商 S1 能力。
        max_subscriptions: 0,
        max_modules: 0,
    }
}

#[cfg(test)]
mod p1_gate_tests {
    use super::*;

    #[test]
    fn http_admits_business_families_and_refuses_node_control_ones() {
        for method in [
            "endpoint/list",
            "connection/list",
            "blob/put",
            "session/open",
            "operation/get",
            "module/invoke",
            "state/subscribe",
        ] {
            assert!(is_p1_method(method), "{method}");
        }
        // Node-control families stay WSS-only; unclaimed families belong to
        // the P0 host path, which the HTTP wire gates refuse earlier.
        // agent/* additionally has no broker family (刀8b): the request gate
        // above refuses it long before this classification would matter.
        for method in [
            "client/list",
            "access/node-identity",
            "counter/add",
            "agent/submit",
        ] {
            assert!(!is_p1_method(method), "{method}");
        }
    }
}
