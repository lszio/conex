//! Config-driven assembly and standalone serving (TLS or explicit loopback).
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum_server::Handle;
use conex_content::ContentStore;
use conex_core::operation::OperationStore;
use conex_core::session::SessionStore;
use conex_core::{
    AuditSink, CallError, CredentialKey, Endpoint, FactoryKey, Host, HostLimits, Installation,
    Limits, Policy, PolicyRule, Registry, RegistryError, StaticPolicy, Target, TargetPolicy,
    TlsTrust,
};
use conex_proto;
use conex_transport_http::{HttpConnector, TlsTrustConfig, TokioResolver};
use serde_json::{Value, json};

use crate::agent::{AgentAuthorization, AuthorizedEndpoint, HostSide};
use crate::audit_file::{FileAuditSink, NullAudit};
use crate::auth::{InboundAuth, StaticBearerAuth, TokenRecord};
use crate::binding::BindingStore;
use crate::broker::{Broker, BrokerDeps};
use crate::config::{EndpointConfig, HostConfig};
use crate::credentials::{CredentialBackend, CredentialBinding, EnvFileStore};
use crate::http::{
    HttpState, PROFILE_ID, attach_p1, attach_state, build_router as build_p0_router,
};

pub struct BuiltHost {
    pub host: Arc<Host>,
    pub bindings: Arc<BindingStore>,
    pub auth: Arc<dyn InboundAuth>,
    pub broker: Option<Arc<Broker>>,
    pub host_side: Option<HostSide>,
    pub catalog: Option<Arc<crate::catalog::EndpointCatalog>>,
    pub clients: Arc<crate::clients::ClientRegistry>,
    pub p1_provides: Vec<String>,
    pub private: Option<Arc<crate::private_access::PrivateAccess>>,
    pub llm_gateway: Option<Arc<crate::llm_gateway::LlmGateway>>,
    /// 连接生命周期累计计数单源(刀12)。进程生命周期累计,重启清零是明确
    /// 语义(无持久化);在线数不在此——仍在 ClientRegistry。
    pub connection_stats: Arc<crate::connection_stats::ConnectionStats>,
}

pub const P1_PROVIDES: &[&str] = &[
    "endpoint/list",
    "connection/list",
    "blob/put",
    "blob/chunk",
    "blob/commit",
    "blob/pin",
    "blob/unpin",
    "blob/have",
    "blob/get",
    "blob/cancel",
    "session/open",
    "session/resume",
    "session/renew",
    "session/close",
    "operation/get",
    "operation/cancel",
    "agent/register",
    "agent/heartbeat",
    "agent/resolve",
];

pub fn build(config: &HostConfig) -> Result<BuiltHost, CallError> {
    config.validate()?;
    let mut registry = Registry::new();
    conex_assembly::register_all(&mut registry).map_err(registry_error)?;

    let mut authorizations: HashMap<String, AgentAuthorization> = HashMap::new();
    for agent in &config.agents {
        authorizations.insert(
            agent.id.clone(),
            AgentAuthorization {
                agent_id: agent.id.clone(),
                tenant_id: agent.tenant_id.clone(),
                endpoints: Vec::new(),
            },
        );
    }
    for endpoint in config
        .endpoints
        .iter()
        .filter(|endpoint| endpoint.kind == "source-remote")
    {
        if let Some(agent_id) = endpoint.agent_id.as_deref()
            && let Some(authorization) = authorizations.get_mut(agent_id)
        {
            authorization.endpoints.push(AuthorizedEndpoint {
                endpoint_id: endpoint.id.clone(),
                root: endpoint
                    .root
                    .as_deref()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                methods: endpoint.provides.clone(),
            });
        }
    }
    let route_side = HostSide::with_authorizations(authorizations.into_values().collect());
    let mut credential_bindings: Vec<CredentialBinding> = Vec::new();
    let mut capabilities: HashMap<String, Vec<String>> = HashMap::new();
    for endpoint in &config.endpoints {
        let (installation, credential_binding) = build_installation(endpoint)?;
        capabilities
            .entry(endpoint.tenant_id.clone())
            .or_default()
            .extend(endpoint.provides.clone());
        if let Some(binding) = credential_binding {
            credential_bindings.push(binding);
        }
        if endpoint.kind == "source-remote" {
            let agent_id = endpoint
                .agent_id
                .as_deref()
                .ok_or_else(|| invalid("source-remote requires agent_id"))?;
            let root = endpoint
                .root
                .as_deref()
                .ok_or_else(|| invalid("source-remote requires root"))?
                .to_string_lossy();
            let routes = crate::remote::routes(
                &installation,
                agent_id,
                &root,
                route_side.connections.clone(),
            )?;
            registry
                .install_routes(installation, routes)
                .map_err(registry_error)?;
        } else {
            registry.install(installation).map_err(registry_error)?;
        }
    }
    for values in capabilities.values_mut() {
        values.sort();
        values.dedup();
    }

    let rules: Vec<PolicyRule> = config
        .policy
        .iter()
        .map(|rule| PolicyRule {
            principal_id: rule.principal_id.clone(),
            tenant_id: rule.tenant_id.clone(),
            endpoint_id: rule.endpoint_id.clone(),
            actions: rule.actions.clone(),
            root: rule.root.clone(),
            subtree: rule.subtree,
        })
        .collect();
    let policy = Arc::new(StaticPolicy::new(rules));

    let mut ca_pem: Vec<u8> = Vec::new();
    for endpoint in &config.endpoints {
        if let Some(path) = &endpoint.ca_pem
            && let Ok(bytes) = std::fs::read(path)
        {
            ca_pem.extend_from_slice(&bytes);
        }
    }
    let trust = TlsTrustConfig {
        ca_pem: if ca_pem.is_empty() {
            None
        } else {
            Some(ca_pem)
        },
        expected_server_name: None,
        pinned_cert: None,
        use_webpki_roots: false,
    };
    let connector = Arc::new(HttpConnector::new(trust, 1024 * 1024)?);
    let credentials = Arc::new(EnvFileStore::new(credential_bindings)?);
    // One audit sink serves both planes: the P0 Host and the P1 broker
    // share capacity and the same file.
    let audit: Arc<dyn AuditSink> = match &config.audit_file {
        Some(path) => Arc::new(FileAuditSink::open(
            path,
            config.audit_capacity.unwrap_or(1024),
        )?),
        None => Arc::new(NullAudit),
    };
    let broker_audit = audit.clone();

    let host = Arc::new(Host::new(
        registry,
        policy.clone() as Arc<dyn Policy>,
        Arc::new(TargetPolicy::new()),
        Arc::new(TokioResolver),
        connector,
        credentials,
        audit,
        HostLimits::default(),
    )?);

    // P1 backends. The host runs as P0-only when `content_root/session_root/
    // operation_root` are all `None`; any one configured is a contract
    // error (operators must wire all three or none so cross-store references
    // stay consistent).
    let backends = config.p1_backends();
    let p1_active = backends.is_complete();
    let (content_store, session_store, operation_store) = if p1_active {
        let content_root = backends.content.expect("p1_backends complete");
        let session_root = backends.session.expect("p1_backends complete");
        let operation_root = backends.operation.expect("p1_backends complete");
        if !content_root.exists() {
            std::fs::create_dir_all(&content_root).map_err(invalid)?;
        }
        if !session_root.exists() {
            std::fs::create_dir_all(&session_root).map_err(invalid)?;
        }
        if !operation_root.exists() {
            std::fs::create_dir_all(&operation_root).map_err(invalid)?;
        }
        let content = Arc::new(
            ContentStore::open(&content_root, conex_content::DEFAULT_LEASE_MS).map_err(invalid)?,
        );
        let session = Arc::new(SessionStore::open(&session_root).map_err(invalid)?);
        let operation = Arc::new(OperationStore::open(&operation_root).map_err(invalid)?);
        (Some(content), Some(session), Some(operation))
    } else {
        (None, None, None)
    };
    let mut host_side = if p1_active { Some(route_side) } else { None };
    if let Some(oidc_cfg) = &config.oidc {
        let jwks_json = match (&oidc_cfg.jwks_json, &oidc_cfg.jwks_path) {
            (Some(json), None) => json.clone(),
            (None, Some(path)) => std::fs::read_to_string(path).map_err(invalid)?,
            _ => {
                return Err(invalid(
                    "oidc requires exactly one of jwks_json or jwks_path",
                ));
            }
        };
        let jwks = crate::oidc_jwt::Jwks::parse(&jwks_json)
            .map_err(|e| invalid(format!("invalid JWKS: {e}")))?;
        let verifier = crate::oidc_jwt::OidcVerifier::new(
            &oidc_cfg.id_token_issuer,
            vec![oidc_cfg.client_id.clone()],
            oidc_cfg.nonce.clone(),
            jwks,
        );
        if let Some(side) = host_side.as_mut() {
            *side = side.clone().with_verifier(Arc::new(verifier));
        }
    }
    let host_side = host_side;
    let catalog = if p1_active {
        Some(Arc::new(crate::catalog::EndpointCatalog::from_config(
            config,
            &host,
            policy,
            host_side.as_ref(),
        )?))
    } else {
        None
    };
    // One client registry per process: the broker lists and addresses, the
    // WSS loop registers writers and reads pongs, both hold the same Arc.
    // 刀12:连接累计计数单源与 registry 同进程共建;registry 只承载在线数,
    // 累计值(accepted/closed/hello/共享)经 ConnectionStats 单源读出。
    let connection_stats = Arc::new(crate::connection_stats::ConnectionStats::new());
    let clients =
        Arc::new(crate::clients::ClientRegistry::new().with_stats(connection_stats.clone()));
    // S1 static approvals validate at config load against the preinstalled
    // contract registry; unknown/undeclared approvals are denied. The broker
    // (and thus module dispatch) only exists with P1 backends, so a
    // capabilities table without them is a config error instead of a dead
    // section.
    let capability_registry = match config.capabilities.as_ref() {
        Some(cap) if p1_active => Some(crate::capability::from_config(cap)?),
        Some(_) => {
            return Err(invalid(
                "capabilities require content_root/session_root/operation_root",
            ));
        }
        None => None,
    };
    // S1 调用路由（T03）：与注册表共享同一授权/契约实例；提供端链由每个
    // WSS 连接在建立/断开时登记（ws_transport）。
    let call_router = capability_registry
        .as_ref()
        .map(|registry| crate::capability::CallRouter::new(registry.clone()));
    // S1 状态中继（T04）：订阅表/交付链同样按连接登记（ws_transport）。
    let state_relay = capability_registry
        .as_ref()
        .map(|registry| crate::capability::StateRelay::new(registry.clone()));
    // Private entry (MVP-P5): built only when [private] is configured; the
    // historical anonymous paths keep running exactly as before.
    let private = match config.private.as_ref() {
        Some(private_config) if p1_active => Some(Arc::new(
            crate::private_access::PrivateAccess::new(crate::private_access::PrivateSettings {
                issuer: private_config.issuer.clone(),
                kid: private_config.kid.clone(),
                tenant: private_config.tenant.clone(),
                signing_key_backend: private_config.signing_key_backend.clone(),
                store_path: private_config.store_path.clone(),
                principal: private_config.principal.clone(),
                admin_principals: private_config.admin_principals.iter().cloned().collect(),
                node_principals: private_config.node_principals.iter().cloned().collect(),
            })?,
        )),
        Some(_) => {
            return Err(invalid(
                "private entry requires content_root/session_root/operation_root",
            ));
        }
        None => None,
    };
    // P10 OpenAI 兼容网关：依赖 S1 能力后端（注册表 + 调用路由）。配置存在
    // 而后端缺失是装载错误，不是静默不挂载。
    let llm_gateway = match config.llm_gateway.as_ref() {
        Some(gateway_config) if p1_active => {
            let registry = capability_registry
                .clone()
                .ok_or_else(|| invalid("llm_gateway requires the capability registry"))?;
            let calls = call_router
                .clone()
                .ok_or_else(|| invalid("llm_gateway requires the S1 call router"))?;
            Some(Arc::new(crate::llm_gateway::LlmGateway::new(
                gateway_config,
                registry,
                calls,
            )))
        }
        Some(_) => {
            return Err(invalid(
                "llm_gateway requires content_root/session_root/operation_root",
            ));
        }
        None => None,
    };

    let broker = if p1_active {
        let deps = BrokerDeps {
            audit: broker_audit,
            content: content_store.clone(),
            session: session_store.clone(),
            operation: operation_store.clone(),
            agents: host_side.as_ref().map(|side| side.agents.clone()),
            catalog: catalog.clone(),
            host_origin: Some(config.host_origin()),
            guest_principal: config
                .web_guest
                .as_ref()
                .map(|guest| guest.principal_id.clone()),
            clients: Some(clients.clone()),
            remote: host_side.as_ref().map(|side| side.connections.clone()),
            capabilities: capability_registry.clone(),
            calls: call_router.clone(),
            state: state_relay.clone(),
            private: private.clone(),
            connection_stats: Some(connection_stats.clone()),
        };
        Some(Arc::new(Broker::new(host.clone(), deps)))
    } else {
        None
    };

    let mut p1_provides: Vec<String> = if broker.is_some() {
        let mut provides: Vec<String> = P1_PROVIDES.iter().map(|s| s.to_string()).collect();
        if private.is_some() {
            provides.push(conex_proto::capability::ACCESS_NODE_IDENTITY.into());
            provides.push(conex_proto::capability::ACCESS_REVOCATIONS_SYNC.into());
        }
        provides.sort();
        provides.dedup();
        provides
    } else {
        Vec::new()
    };
    // S1 SDK 协商要求中心在 hello.provides 中声明全部七个 S1 请求方法
    // （docs/contracts/s1-capabilities.md §4.2）；只有配置了能力注册表才
    // 声明，避免对没有 S1 的主机撒谎。
    if capability_registry.is_some() {
        p1_provides.extend(
            conex_proto::capability::S1_METHODS
                .iter()
                .filter(|method| conex_proto::capability::is_s1_request(method))
                .map(|method| method.to_string()),
        );
        p1_provides.sort();
        p1_provides.dedup();
    }
    if broker.is_some() {
        // S1 nodes need no legacy endpoint installation. Bootstrap advertises
        // protocol support for every authenticated static-token tenant;
        // capability approvals still authorize each business operation.
        for token in &config.tokens {
            capabilities.entry(token.tenant_id.clone()).or_default();
        }
        for values in capabilities.values_mut() {
            values.extend(
                p1_provides
                    .iter()
                    .filter(|method| {
                        !conex_proto::capability::is_s1_method(method)
                            || matches!(
                                method.as_str(),
                                "module/list" | "module/invoke" | "module/cancel"
                            )
                    })
                    .cloned(),
            );
            values.sort();
            values.dedup();
        }
    }
    let bindings = Arc::new(BindingStore::new(
        PROFILE_ID,
        config.audience(),
        capabilities,
        Limits::default(),
    ));
    let tokens = config
        .tokens
        .iter()
        .map(token_record)
        .collect::<Result<Vec<_>, _>>()?;
    let auth: Arc<dyn InboundAuth> = Arc::new(StaticBearerAuth::new_for_audience(
        tokens,
        config.audience(),
    ));
    Ok(BuiltHost {
        host,
        bindings,
        auth,
        broker,
        host_side,
        catalog,
        clients,
        p1_provides,
        private,
        llm_gateway,
        connection_stats,
    })
}

pub fn build_router(config: &HostConfig) -> Result<Router, CallError> {
    let built = build(config)?;
    let ui_links = Arc::new(crate::ui_links::UiLinkRegistry::new());
    let web_auth = built.host_side.as_ref().and_then(|side| {
        // The accepted-origin set: the primary plus any additional configured
        // ones, so one image works under production and preview domains.
        let mut origins: Vec<String> = config.web_origin.iter().cloned().collect();
        origins.extend(config.web_origins.iter().cloned());
        origins.dedup();
        (!origins.is_empty()).then(|| {
            Arc::new(crate::web_auth::WebAuth::with_guest(
                origins,
                !config.allow_loopback_http,
                side.tickets.clone(),
                ui_links.clone(),
                config
                    .web_guest
                    .as_ref()
                    .map(crate::web_auth::GuestPolicy::from_config),
            ))
        })
    });
    if let Some(broker) = built.broker.as_ref() {
        broker.attach_ui_links(ui_links.clone());
    }
    if let Some(private) = built.private.as_ref() {
        private.set_web_auth(web_auth.clone());
    }
    // The share scene: bytes on disk under its own root, metadata in memory.
    // A host with no share root still serves the page, but every share route
    // answers `unavailable` instead of falling back to a second engine.
    let shares = match config.share_storage() {
        Some((root, lease_ms)) => {
            if !root.exists() {
                std::fs::create_dir_all(&root).map_err(invalid)?;
            }
            let blocks =
                crate::share_blocks::ShareBlocks::open(&root, lease_ms).map_err(invalid)?;
            // A restart ends every connection, so nothing that survived holds
            // the scene's bytes any more. Reclaiming here is what keeps a host
            // from accumulating the previous run's files forever.
            let reclaimed = blocks.reclaim_all();
            if reclaimed > 0 {
                tracing::info!(
                    blocks = reclaimed,
                    root = %root.display(),
                    "share scene reclaimed blocks left by a previous run"
                );
            }
            Arc::new(
                crate::share::ShareStore::backed(blocks, config.share_limits())
                    .with_stats(built.connection_stats.clone()),
            )
        }
        None => {
            Arc::new(crate::share::ShareStore::new().with_stats(built.connection_stats.clone()))
        }
    };
    let sweep_shares = shares.clone();
    let sweep_clients = built.clients.clone();
    tokio::spawn(async move {
        // An expired clip is reclaimed even when nobody opens the scene again:
        // waiting for a read would keep the bytes alive as long as the tab is.
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let now = conex_proto::now_ms();
            for dropped in sweep_shares.sweep_expired(now) {
                sweep_shares.release(&dropped.root_cid);
                // The group the clip belonged to learns it went away, so a page
                // showing it does not wait for its next poll to drop the row.
                sweep_clients.notify_group(
                    &dropped.group_key,
                    &dropped.owner_link_id,
                    "conex/share-changed",
                    &serde_json::json!({ "by": "" }),
                );
            }
            sweep_shares.storage().map(|blocks| blocks.purge_expired());
        }
    });

    let http_state = Arc::new(HttpState {
        host: built.host.clone(),
        bindings: built.bindings.clone(),
        auth: built.auth.clone(),
        broker: built.broker.clone(),
        host_side: built.host_side.clone(),
        p1_provides: built.p1_provides.clone(),
        web_auth,
        ui_links,
        clients: built.clients.clone(),
        shares,
        connection_stats: built.connection_stats.clone(),
        private: built.private.clone(),
        llm_gateway: built.llm_gateway.clone(),
        wss_limits: conex_core::Limits {
            timeout_ms: u32::try_from(config.wss_link_timeout_ms.unwrap_or(8_000))
                .unwrap_or(u32::MAX),
            ..conex_core::Limits::default()
        },
    });
    let mut base = build_p0_router();
    if built.broker.is_some() && built.host_side.is_some() {
        base = attach_p1(base);
    }
    if let Some(root) = config.web_root.as_deref() {
        // 私有部署放宽页面 CSP 的 connect-src：工作台必须直连节点地址。
        let assets = crate::web::WebAssets::load(root)?;
        let assets = if config.private.is_some() {
            assets.with_private_csp()
        } else {
            assets
        };
        base = assets.router().merge(base);
    }
    Ok(attach_state(http_state, base))
}

/// Wire P1 HTTP routes (`/wss`, `/tickets`, `/oidc/*`) onto the base router.
/// Kept as a thin wrapper for backwards compatibility; the single-layer
/// `with_state` wrap is applied by `build_router` once at the top.
pub fn attach_p1_routes(base: Router) -> Router {
    attach_p1(base)
}

pub async fn serve(config: HostConfig) -> Result<(), CallError> {
    config.validate()?;
    // axum-server may enable aws-lc-rs; pin the process provider to ring explicitly.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let app_router = build_router(&config)?;
    let address: SocketAddr = config.listen.parse().map_err(invalid)?;

    let handle = Handle::new();
    let shutdown_handle = handle.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        shutdown_handle.graceful_shutdown(Some(Duration::from_secs(10)));
    });

    let result = if let Some(tls) = &config.tls {
        let rustls = axum_server::tls_rustls::RustlsConfig::from_pem_file(&tls.cert, &tls.key)
            .await
            .map_err(invalid)?;
        axum_server::bind_rustls(address, rustls)
            .handle(handle)
            .serve(app_router.into_make_service())
            .await
    } else {
        // validate() already enforced allow_loopback_http + loopback.
        axum_server::bind(address)
            .handle(handle)
            .serve(app_router.into_make_service())
            .await
    };
    result.map_err(invalid)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

fn build_installation(
    endpoint: &EndpointConfig,
) -> Result<(Installation, Option<CredentialBinding>), CallError> {
    let factory = FactoryKey {
        kind: endpoint.kind.clone(),
        protocol: "conex".into(),
        version: 1,
    };
    let (provider, target, credential_key, credential_backend) = match endpoint.kind.as_str() {
        "source-fs" => {
            let root = endpoint
                .root
                .clone()
                .ok_or_else(|| invalid("source-fs requires root"))?;
            (json!({"root": root}), None, None, None)
        }
        "source-http-catalog" => {
            let origin = endpoint
                .origin
                .clone()
                .ok_or_else(|| invalid("source-http-catalog requires origin"))?;
            let fixed_path = endpoint
                .fixed_path
                .clone()
                .unwrap_or_else(|| "/catalog.json".into());
            let audience = endpoint
                .expected_server_name
                .clone()
                .unwrap_or_else(|| host_of(&origin));
            let ca_pem = match &endpoint.ca_pem {
                Some(path) => Some(std::fs::read(path).map_err(invalid)?),
                None => None,
            };
            let target = Target {
                id: endpoint.id.clone(),
                origin,
                fixed_path,
                allowed_addresses: vec![],
                tls_trust: TlsTrust {
                    ca_pem,
                    expected_server_name: Some(audience.clone()),
                    pinned_cert: None,
                },
                allow_loopback_http: endpoint.allow_loopback_http,
            };
            let (key, backend) = match (&endpoint.credential_name, &endpoint.credential_backend) {
                (Some(name), Some(backend)) => {
                    let key = CredentialKey {
                        tenant_id: endpoint.tenant_id.clone(),
                        holder: "host".into(),
                        provider_id: endpoint.provider_id.clone(),
                        audience,
                        name: name.clone(),
                        principal_id: None,
                    };
                    // Text credentials only: an unknown scheme must be an
                    // install error, never a silently misread file path
                    // (env64: used to fall through to the file arm here).
                    let backend = match backend.strip_prefix("env:") {
                        Some(variable) => CredentialBackend::Env(variable.to_string()),
                        None => match backend.strip_prefix("file:") {
                            Some(path) => CredentialBackend::File(PathBuf::from(path)),
                            None => {
                                return Err(invalid(
                                    "credential_backend must be env:NAME or file:PATH",
                                ));
                            }
                        },
                    };
                    (Some(key), Some(backend))
                }
                (None, None) => (None, None),
                _ => {
                    return Err(invalid(
                        "credential_name and credential_backend must be provided together",
                    ));
                }
            };
            let mut provider = serde_json::Map::new();
            if let Some(max) = endpoint.max_response_bytes {
                provider.insert("maxResponseBytes".into(), json!(max));
            }
            (Value::Object(provider), Some(target), key, backend)
        }
        "source-remote" => (Value::Object(serde_json::Map::new()), None, None, None),
        other => return Err(invalid(format!("unknown factory kind {other}"))),
    };

    let credential_binding = credential_key
        .clone()
        .zip(credential_backend)
        .map(|(key, backend)| CredentialBinding { key, backend });

    Ok((
        Installation {
            endpoint: Endpoint {
                id: endpoint.id.clone(),
                provider_id: endpoint.provider_id.clone(),
                tenant_id: endpoint.tenant_id.clone(),
                plane: conex_proto::Plane::Broker,
                provides: endpoint.provides.clone(),
                limits: Limits::default(),
            },
            factory,
            provider,
            target,
            credential: credential_key,
        },
        credential_binding,
    ))
}

fn token_record(token: &crate::config::TokenConfig) -> Result<TokenRecord, CallError> {
    let bytes = hex::decode(token.token_hash.trim()).map_err(invalid)?;
    if bytes.len() != 32 {
        return Err(invalid("token_hash must decode to 32 bytes"));
    }
    let mut token_hash = [0u8; 32];
    token_hash.copy_from_slice(&bytes);
    Ok(TokenRecord {
        token_hash,
        principal_id: token.principal_id.clone(),
        tenant_id: token.tenant_id.clone(),
        actor_peer_id: "inbound-http".into(),
        audience: token.audience.clone(),
        role: token.role.clone(),
    })
}

fn host_of(origin: &str) -> String {
    origin
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(origin)
        .split([':', '/'])
        .next()
        .unwrap_or("")
        .to_string()
}

fn registry_error(error: RegistryError) -> CallError {
    CallError::new(conex_proto::ErrorCode::Internal, error.to_string())
}

fn invalid(message: impl std::fmt::Display) -> CallError {
    CallError::new(conex_proto::ErrorCode::Internal, message.to_string())
}
