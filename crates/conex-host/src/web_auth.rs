use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Extension;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use conex_core::CallError;
use conex_proto;
use serde_json::json;
use tokio::sync::Notify;

use crate::agent::TicketRegistry;

use crate::auth::InboundCaller;
use crate::http::HttpState;
use crate::ui_links::UiLinkRegistry;
use conex_proto::now_ms;

pub const SESSION_COOKIE: &str = "conex_web_session";
pub const CSRF_HEADER: &str = "x-csrf-token";
const SESSION_TTL_MS: u64 = 8 * 60 * 60 * 1000;
/// Authenticated users: sessions per principal (plan M1.1 keeps this
/// independent from anonymous visitor capacity).
const MAX_SESSIONS_PER_PRINCIPAL: usize = 8;
const MAX_SESSIONS_GLOBAL: usize = 1024;
/// Browser tabs one session may hold. A visitor with more than this many
/// open tabs is not a scenario worth supporting, and an unbounded set is a
/// per-request allocation someone can grow.
pub const MAX_LINKS_PER_SESSION: usize = 32;
/// How long a removed session id is remembered for the guest-cookie reissue
/// decision (guest cookies may reissue; authenticated cookies must not
/// silently downgrade).
const TOMBSTONE_TTL_MS: u64 = 60 * 60 * 1000;
const TOMBSTONE_CAPACITY: usize = 4096;

/// Anonymous visitor policy resolved from `WebGuestConfig` (M1.1): the
/// principal/tenant come from configuration, never hardcoded.
#[derive(Debug, Clone)]
pub struct GuestPolicy {
    pub principal_id: String,
    pub tenant_id: String,
    pub max_sessions: usize,
    pub idle_ttl_ms: u64,
    pub max_issue_per_minute: u32,
}

impl GuestPolicy {
    pub fn from_config(config: &crate::config::WebGuestConfig) -> Self {
        Self {
            principal_id: config.principal_id.clone(),
            tenant_id: config.tenant_id.clone(),
            max_sessions: config.max_sessions,
            idle_ttl_ms: config.idle_ttl_ms,
            max_issue_per_minute: config.max_issue_per_minute,
        }
    }
}

#[derive(Debug)]
pub struct WebSession {
    pub id: String,
    pub csrf: String,
    pub caller: conex_core::Caller,
    pub role: String,
    pub origin: String,
    expires_at_ms: std::sync::atomic::AtomicU64,
    /// Sliding idle expiry; `None` for authenticated sessions (fixed TTL).
    idle_ttl_ms: Option<u64>,
    /// Links minted for this session, one per browser socket.
    ///
    /// A tab claims one with `POST /tickets` and presents it back on every
    /// HTTP route, so two tabs sharing one cookie are two addressable clients
    /// rather than one row that flickers between them. Membership is recorded
    /// here rather than trusted from the request, so a page cannot claim
    /// another tab's link.
    links: Mutex<HashSet<String>>,
    revoked: std::sync::atomic::AtomicBool,
    pub revoked_signal: Notify,
}

impl WebSession {
    pub fn expires_at_ms(&self) -> u64 {
        self.expires_at_ms
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn is_active(&self) -> bool {
        !self.revoked.load(std::sync::atomic::Ordering::Acquire) && self.expires_at_ms() > now_ms()
    }

    /// Guest sessions slide: every authenticated use extends the expiry.
    pub fn touch(&self) {
        if let Some(idle) = self.idle_ttl_ms {
            self.expires_at_ms
                .store(now_ms() + idle, std::sync::atomic::Ordering::Release);
        }
    }

    fn revoke(&self) {
        self.revoked
            .store(true, std::sync::atomic::Ordering::Release);
        self.revoked_signal.notify_waiters();
    }
}

#[derive(Debug, Clone, Copy)]
struct Tombstone {
    was_guest: bool,
    at_ms: u64,
}

pub struct WebAuth {
    /// Every accepted browser origin. One image is served under several
    /// domains (production plus one preview domain per pull request), so this
    /// is a set rather than a single string: a request is same-origin when its
    /// Origin is *one of* these.
    origins: Vec<String>,
    secure_cookie: bool,
    tickets: Arc<TicketRegistry>,
    ui_links: Arc<UiLinkRegistry>,
    sessions: Mutex<HashMap<String, Arc<WebSession>>>,
    guest: Option<GuestPolicy>,
    /// Rolling-minute guest issuance log for the rate limit.
    guest_issued: Mutex<VecDeque<u64>>,
    /// Removed session ids: guest cookies may reissue, authenticated ones
    /// must surface the auth error instead of silently downgrading.
    tombstones: Mutex<HashMap<String, Tombstone>>,
}

impl WebAuth {
    pub fn new(
        origin: impl Into<String>,
        secure_cookie: bool,
        tickets: Arc<TicketRegistry>,
        ui_links: Arc<UiLinkRegistry>,
    ) -> Self {
        Self::with_guest(vec![origin.into()], secure_cookie, tickets, ui_links, None)
    }

    pub fn with_guest(
        origins: Vec<String>,
        secure_cookie: bool,
        tickets: Arc<TicketRegistry>,
        ui_links: Arc<UiLinkRegistry>,
        guest: Option<GuestPolicy>,
    ) -> Self {
        Self {
            origins,
            secure_cookie,
            tickets,
            ui_links,
            sessions: Mutex::new(HashMap::new()),
            guest,
            guest_issued: Mutex::new(VecDeque::new()),
            tombstones: Mutex::new(HashMap::new()),
        }
    }

    pub fn guest_enabled(&self) -> bool {
        self.guest.is_some()
    }

    pub fn guest_principal(&self) -> Option<&str> {
        self.guest.as_ref().map(|guest| guest.principal_id.as_str())
    }

    /// Issue a read-only anonymous session from the configured policy.
    /// Capacity and issuance rate are independent from the authenticated
    /// per-principal cap (plan M1.1).
    ///
    /// `observed_origin` is the Origin the request actually carried. It is
    /// recorded on the session and used for later ticket binding, so a guest
    /// arriving on a preview domain is not pinned to the production one.
    pub fn login_guest(&self, observed_origin: &str) -> Result<Arc<WebSession>, CallError> {
        let guest = self
            .guest
            .as_ref()
            .ok_or_else(|| unauthorized("guest sessions are not enabled"))?;
        let now = now_ms();
        {
            let mut issued = self
                .guest_issued
                .lock()
                .expect("guest issuance log poisoned");
            issued.retain(|issued_at| now.saturating_sub(*issued_at) < 60_000);
            if issued.len() >= guest.max_issue_per_minute as usize {
                return Err(CallError::new(
                    conex_proto::ErrorCode::QuotaExceeded,
                    "guest session issuance rate exceeded",
                ));
            }
            issued.push_back(now);
        }
        let mut sessions = self.sessions.lock().expect("web session registry poisoned");
        let guest_count = sessions
            .values()
            .filter(|session| session.caller.principal_id == guest.principal_id)
            .count();
        if guest_count >= guest.max_sessions || sessions.len() >= MAX_SESSIONS_GLOBAL {
            return Err(CallError::new(
                conex_proto::ErrorCode::QuotaExceeded,
                "anonymous session capacity exceeded",
            ));
        }
        let session = Arc::new(WebSession {
            id: random_token(),
            csrf: random_token(),
            caller: conex_core::Caller {
                principal_id: guest.principal_id.clone(),
                tenant_id: guest.tenant_id.clone(),
                actor_peer_id: String::new(),
            },
            role: "ui".into(),
            // Only an accepted origin is recorded; anything else falls back to
            // the primary, and the later Origin check still refuses it.
            origin: if self.accepts_origin(observed_origin) {
                observed_origin.to_string()
            } else {
                request_origin(&self.origins).to_string()
            },
            expires_at_ms: std::sync::atomic::AtomicU64::new(now + guest.idle_ttl_ms),
            idle_ttl_ms: Some(guest.idle_ttl_ms),
            links: Mutex::new(HashSet::new()),
            revoked: std::sync::atomic::AtomicBool::new(false),
            revoked_signal: Notify::new(),
        });
        sessions.insert(session.id.clone(), session.clone());
        Ok(session)
    }

    /// Record a link this session's tab now owns, and return the session's
    /// full link set. Reclaiming a tab is this set's job, so the ticket route
    /// calls it and nothing else has to.
    pub fn claim_link(&self, session: &WebSession, link_id: &str) -> usize {
        let mut links = session.links.lock().expect("session links poisoned");
        links.insert(link_id.to_string());
        // A session's tabs are bounded so a client cannot grow the set
        // forever by asking for tickets in a loop.
        links.len().min(MAX_LINKS_PER_SESSION)
    }

    /// Whether this session owns `link_id`. Every HTTP route resolves the
    /// caller's link through here, so a link that is online but belongs to
    /// another tab of the same session is still not usable by this request.
    pub fn owns_link(&self, session: &WebSession, link_id: &str) -> bool {
        session
            .links
            .lock()
            .expect("session links poisoned")
            .contains(link_id)
    }

    pub fn ui_links(&self) -> &Arc<UiLinkRegistry> {
        &self.ui_links
    }

    /// The origin a ticket is bound to. A session created on another accepted
    /// origin must keep its own, so the caller passes it through; this is the
    /// fallback for callers that have no session context.
    pub fn origin(&self) -> &str {
        self.origins.first().map_or("", String::as_str)
    }

    pub fn accepts_origin(&self, origin: &str) -> bool {
        self.origins.iter().any(|allowed| allowed == origin)
    }

    pub fn login(
        &self,
        inbound: InboundCaller,
        observed_origin: &str,
    ) -> Result<Arc<WebSession>, CallError> {
        if inbound.role != "ui" {
            return Err(CallError::new(
                conex_proto::ErrorCode::Unauthorized,
                "UI role required",
            ));
        }
        let mut sessions = self.sessions.lock().expect("web session registry poisoned");
        let now = now_ms();
        let mut expired = Vec::new();
        sessions.retain(|id, session| {
            let keep = session.is_active() && session.expires_at_ms() > now;
            if !keep {
                expired.push((id.clone(), session.caller.principal_id.clone()));
            }
            keep
        });
        for (id, principal) in expired {
            self.record_tombstone(&id, principal);
        }
        let principal_count = sessions
            .values()
            .filter(|session| session.caller.principal_id == inbound.caller.principal_id)
            .count();
        if principal_count >= MAX_SESSIONS_PER_PRINCIPAL || sessions.len() >= MAX_SESSIONS_GLOBAL {
            return Err(CallError::new(
                conex_proto::ErrorCode::QuotaExceeded,
                "web session capacity exceeded",
            ));
        }
        let session = Arc::new(WebSession {
            id: random_token(),
            csrf: random_token(),
            caller: inbound.caller,
            role: inbound.role,
            origin: if self.accepts_origin(observed_origin) {
                observed_origin.to_string()
            } else {
                request_origin(&self.origins).to_string()
            },
            expires_at_ms: std::sync::atomic::AtomicU64::new(now + SESSION_TTL_MS),
            idle_ttl_ms: None,
            links: Mutex::new(HashSet::new()),
            revoked: std::sync::atomic::AtomicBool::new(false),
            revoked_signal: Notify::new(),
        });
        sessions.insert(session.id.clone(), session.clone());
        Ok(session)
    }

    fn record_tombstone(&self, id: &str, principal_id: String) {
        let was_guest = self
            .guest
            .as_ref()
            .is_some_and(|guest| guest.principal_id == principal_id);
        let mut tombstones = self.tombstones.lock().expect("session tombstones poisoned");
        let now = now_ms();
        tombstones.retain(|_, tombstone| now.saturating_sub(tombstone.at_ms) < TOMBSTONE_TTL_MS);
        if tombstones.len() >= TOMBSTONE_CAPACITY {
            tombstones.clear();
        }
        tombstones.insert(
            id.to_string(),
            Tombstone {
                was_guest,
                at_ms: now,
            },
        );
    }

    /// Whether a dead session id may become a fresh anonymous session.
    ///
    /// True for a recorded guest tombstone, and also for an id this process
    /// never issued at all: after a restart or a redeploy the in-memory
    /// registry is empty while every visitor's cookie is still in their jar, and
    /// refusing those would lock out every returning visitor permanently. The
    /// id cannot belong to an authenticated principal here, because the only
    /// path that mints a `ui` session for a real principal is
    /// [`WebAuth::login`], which records a tombstone when that session dies.
    pub fn can_reissue_guest(&self, id: &str) -> bool {
        if self.guest.is_none() {
            return false;
        }
        if self
            .tombstones
            .lock()
            .expect("session tombstones poisoned")
            .get(id)
            .is_some_and(|tombstone| tombstone.was_guest)
        {
            return true;
        }
        // A tombstone that says "not a guest" is an authenticated session, and
        // must keep surfacing the auth error. Anything with no tombstone at all
        // predates this process, so it cannot be classified either way.
        !self
            .tombstones
            .lock()
            .expect("session tombstones poisoned")
            .contains_key(id)
    }

    pub fn get(&self, id: &str) -> Option<Arc<WebSession>> {
        let mut sessions = self.sessions.lock().expect("web session registry poisoned");
        let session = sessions.get(id).cloned();
        if session.as_ref().is_some_and(|session| !session.is_active()) {
            sessions.remove(id);
            if let Some(session) = session.as_ref() {
                let principal = session.caller.principal_id.clone();
                drop(sessions);
                self.record_tombstone(id, principal);
            }
            return None;
        }
        session
    }

    /// Revocation signals existing UI WS loops, which close before accepting
    /// another business frame, and removes all unconsumed tickets.
    pub fn revoke(&self, id: &str) -> bool {
        let session = self
            .sessions
            .lock()
            .expect("web session registry poisoned")
            .remove(id);
        if let Some(session) = session {
            let principal = session.caller.principal_id.clone();
            session.revoke();
            self.tickets.revoke_session(id);
            // Revoking the session ends every tab it opened, so every link it
            // claimed goes with it. Each tab's own socket cleanup path would
            // otherwise still be holding a live, addressable client.
            for link_id in session.links.lock().expect("session links poisoned").iter() {
                self.ui_links.remove(link_id);
            }
            self.record_tombstone(id, principal);
            true
        } else {
            self.tickets.revoke_session(id);
            false
        }
    }

    /// Private-entry session: the caller already authenticated with a
    /// one-time bootstrap code, so the principal/tenant come from the
    /// resolved private configuration, never from the request. Guest and
    /// private entries are mutually exclusive at config load.
    pub fn login_private(
        &self,
        principal: String,
        tenant: String,
        observed_origin: &str,
    ) -> Result<Arc<WebSession>, CallError> {
        self.login_private_with(principal, tenant, observed_origin, "private-bootstrap")
    }

    /// Same session shape with the authentication path recorded on the
    /// caller: the audit-visible difference between a bootstrap-code login
    /// and an account-password login.
    pub fn login_private_with(
        &self,
        principal: String,
        tenant: String,
        observed_origin: &str,
        actor_peer_id: &str,
    ) -> Result<Arc<WebSession>, CallError> {
        let mut sessions = self.sessions.lock().expect("web session registry poisoned");
        let now = now_ms();
        sessions.retain(|_, session| session.is_active());
        let principal_count = sessions
            .values()
            .filter(|session| session.caller.principal_id == principal)
            .count();
        if principal_count >= MAX_SESSIONS_PER_PRINCIPAL || sessions.len() >= MAX_SESSIONS_GLOBAL {
            return Err(CallError::new(
                conex_proto::ErrorCode::QuotaExceeded,
                "web session capacity exceeded",
            ));
        }
        let session = Arc::new(WebSession {
            id: random_token(),
            csrf: random_token(),
            caller: conex_core::Caller {
                principal_id: principal,
                tenant_id: tenant,
                actor_peer_id: actor_peer_id.to_owned(),
            },
            role: "ui".into(),
            origin: if self.accepts_origin(observed_origin) {
                observed_origin.to_string()
            } else {
                request_origin(&self.origins).to_string()
            },
            expires_at_ms: std::sync::atomic::AtomicU64::new(now + SESSION_TTL_MS),
            idle_ttl_ms: None,
            links: Mutex::new(HashSet::new()),
            revoked: std::sync::atomic::AtomicBool::new(false),
            revoked_signal: Notify::new(),
        });
        sessions.insert(session.id.clone(), session.clone());
        Ok(session)
    }

    /// Drop every live session belonging to `principal`: the hub-side half of
    /// a principal revocation. Node-side effects go through revision sync.
    pub fn revoke_all_for_principal(&self, principal: &str) {
        let dead: Vec<String> = {
            let mut sessions = self.sessions.lock().expect("web session registry poisoned");
            let ids: Vec<String> = sessions
                .iter()
                .filter(|(_, session)| session.caller.principal_id == principal)
                .map(|(id, _)| id.clone())
                .collect();
            for id in &ids {
                sessions.remove(id);
            }
            ids
        };
        for id in dead {
            self.tickets.revoke_session(&id);
        }
    }

    pub fn session_from_headers(&self, headers: &HeaderMap) -> Result<Arc<WebSession>, CallError> {
        let id = cookie_value(headers, SESSION_COOKIE)
            .ok_or_else(|| unauthorized("web session cookie required"))?;
        let session = self
            .get(id)
            .ok_or_else(|| unauthorized("web session is invalid or expired"))?;
        session.touch();
        Ok(session)
    }

    pub fn check_origin(&self, headers: &HeaderMap) -> Result<(), CallError> {
        let origin = headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok());
        if !origin.is_some_and(|origin| self.accepts_origin(origin)) {
            return Err(unauthorized(
                "Origin does not match a configured web origin",
            ));
        }
        Ok(())
    }

    pub fn check_mutation(&self, headers: &HeaderMap) -> Result<Arc<WebSession>, CallError> {
        self.check_origin(headers)?;
        let session = self.session_from_headers(headers)?;
        let csrf = headers
            .get(CSRF_HEADER)
            .and_then(|value| value.to_str().ok());
        if csrf != Some(session.csrf.as_str()) {
            return Err(unauthorized("CSRF token is invalid"));
        }
        Ok(session)
    }

    pub fn set_cookie(&self, session: &WebSession) -> HeaderValue {
        let secure = if self.secure_cookie { "; Secure" } else { "" };
        HeaderValue::from_str(&format!(
            "{}={}; Path=/; HttpOnly; SameSite=Strict{}",
            SESSION_COOKIE, session.id, secure
        ))
        .expect("valid cookie")
    }

    pub fn clear_cookie(&self) -> HeaderValue {
        HeaderValue::from_static("conex_web_session=; Path=/; Max-Age=0; HttpOnly; SameSite=Strict")
    }
}

pub async fn login(Extension(state): Extension<Arc<HttpState>>, headers: HeaderMap) -> Response {
    let Some(web) = state.web_auth.as_ref() else {
        return error_response(unavailable("web auth is not configured"));
    };
    if let Err(error) = web.check_origin(&headers) {
        return error_response(error);
    }
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let inbound = match state.auth.authenticate(authorization) {
        Ok(inbound) => inbound,
        Err(error) => return error_response(error),
    };
    let observed = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let session = match web.login(inbound, observed) {
        Ok(session) => session,
        Err(error) => return error_response(error),
    };
    let mut response = (
        StatusCode::OK,
        axum::Json(json!({
            "principalId": session.caller.principal_id,
            "tenantId": session.caller.tenant_id,
            "role": session.role,
            "expiresAtMs": session.expires_at_ms().to_string(),
        })),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, web.set_cookie(&session));
    response
}

pub async fn session(Extension(state): Extension<Arc<HttpState>>, headers: HeaderMap) -> Response {
    let Some(web) = state.web_auth.as_ref() else {
        return error_response(unavailable("web auth is not configured"));
    };
    let cookie_present = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| {
            raw.split(';').any(|part| {
                part.trim_start()
                    .starts_with(&format!("{}=", SESSION_COOKIE))
            })
        });
    if !cookie_present {
        if !web.guest_enabled() {
            return error_response(CallError::new(
                conex_proto::ErrorCode::Unauthorized,
                "web session cookie required",
            ));
        }
        let observed = headers
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let session = match web.login_guest(observed) {
            Ok(session) => session,
            Err(error) => return error_response(error),
        };
        let principal_id = session.caller.principal_id.clone();
        let tenant_id = session.caller.tenant_id.clone();
        let csrf = session.csrf.clone();
        let expires_at_ms = session.expires_at_ms().to_string();
        let mut response = (
            StatusCode::OK,
            axum::Json(json!({
                "principalId": principal_id,
                "tenantId": tenant_id,
                "role": session.role,
                "csrf": csrf,
                "expiresAtMs": expires_at_ms,
            })),
        )
            .into_response();
        response
            .headers_mut()
            .insert(header::SET_COOKIE, web.set_cookie(&session));
        return response;
    }
    let session = match web.session_from_headers(&headers) {
        Ok(session) => session,
        Err(error) => {
            // A stale guest cookie silently becomes a fresh anonymous
            // session; an authenticated user's dead session surfaces the
            // auth error instead of silently downgrading (plan M1.1).
            let reissue =
                cookie_value(&headers, SESSION_COOKIE).is_some_and(|id| web.can_reissue_guest(id));
            if !reissue {
                return error_response(error);
            }
            let observed = headers
                .get(header::ORIGIN)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default();
            match web.login_guest(observed) {
                Ok(session) => session,
                Err(error) => return error_response(error),
            }
        }
    };
    let principal_id = session.caller.principal_id.clone();
    let tenant_id = session.caller.tenant_id.clone();
    let csrf = session.csrf.clone();
    let expires_at_ms = session.expires_at_ms().to_string();
    let mut response = (
        StatusCode::OK,
        axum::Json(json!({
            "principalId": principal_id,
            "tenantId": tenant_id,
            "role": session.role,
            "csrf": csrf,
            "expiresAtMs": expires_at_ms,
        })),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, web.set_cookie(&session));
    response
}

pub async fn logout(Extension(state): Extension<Arc<HttpState>>, headers: HeaderMap) -> Response {
    let Some(web) = state.web_auth.as_ref() else {
        return error_response(unavailable("web auth is not configured"));
    };
    let session = match web.check_mutation(&headers) {
        Ok(session) => session,
        Err(error) => return error_response(error),
    };
    web.revoke(&session.id);
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, web.clear_cookie());
    response
}

/// The origin to record on a session that was not issued through a checked
/// request. Guest issuance happens before the Origin header is verified, so it
/// cannot know the real one; the primary origin is the only safe answer and
/// `check_origin` still gates every later request.
fn request_origin(origins: &[String]) -> &str {
    origins.first().map_or("", String::as_str)
}

/// UI 方法集（刀9 分派单源）：guest/登录 UI 链接允许的方法，同时是 UI
/// ticket 发放的能力清单（tickets.rs 消费同一常量）。此前两处各手抄一份
/// 9 项字面量；改这里一处，新增 UI 方法两处同步。
pub const UI_METHODS: [&str; 9] = [
    "endpoint/list",
    "connection/list",
    "client/list",
    "client/profile",
    "client/status",
    "client/hello",
    "source/list",
    "source/read",
    "source/search",
];

pub fn allowed_ui_method(method: &str) -> bool {
    UI_METHODS.contains(&method)
}

pub fn error_response(error: CallError) -> Response {
    let status = match error.code() {
        code if code == conex_proto::ErrorCode::Unauthorized as i32 => StatusCode::UNAUTHORIZED,
        code if code == conex_proto::ErrorCode::Forbidden as i32 => StatusCode::FORBIDDEN,
        code if code == conex_proto::ErrorCode::QuotaExceeded as i32 => {
            StatusCode::TOO_MANY_REQUESTS
        }
        _ => StatusCode::BAD_REQUEST,
    };
    (
        status,
        axum::Json(json!({ "code": error.code(), "message": error.message() })),
    )
        .into_response()
}

fn unauthorized(message: impl Into<String>) -> CallError {
    CallError::new(conex_proto::ErrorCode::Unauthorized, message)
}
fn unavailable(message: impl Into<String>) -> CallError {
    CallError::new(conex_proto::ErrorCode::Unavailable, message)
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let value = headers.get(header::COOKIE)?.to_str().ok()?;
    value.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        (key == name).then_some(value)
    })
}

fn random_token() -> String {
    use base64::Engine as _;
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("system random source unavailable");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn session_deadline() -> Duration {
    Duration::from_millis(SESSION_TTL_MS)
}
