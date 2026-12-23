//! HTTP/1.1 + HTTP/2 router, SSE streaming, Graph webhook ingress, and optional native `rustls`
//! TLS server for `hallway-relay`.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::header::{self, HeaderMap, HeaderName, HeaderValue};
use axum::http::{Method, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use futures_util::stream::{self, Stream};
use hallway_relay_protocol::wire::{MAX_VALIDATION_TOKEN_BYTES, PROTOCOL_VERSION, ReconnectPayload, ResyncPayload};
use hallway_relay_protocol::{ChannelId, CreateChannelRequest, CreateChannelResponse, RenewChannelResponse, WatchConversationsRequest};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder as AutoHttpBuilder;
use hyper_util::service::TowerToHyperService;
use rustls::ServerConfig;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use serde::Deserialize;
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::sync::broadcast::error::RecvError;
use tokio_rustls::TlsAcceptor;
use tower_http::cors::{Any, CorsLayer};
use tracing::{info, warn};

/// Maximum JSON body accepted on `POST /v1/channels` and `POST /v1/channels/{id}/renew`.
const MAX_CONTROL_BODY_BYTES: usize = 16 * 1024;
/// Maximum JSON body accepted on `PUT /v1/channels/{id}/watch`.
const MAX_WATCH_BODY_BYTES: usize = 64 * 1024;
/// Upper bound for completing a TLS handshake before closing a stalled socket.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound for reading HTTP/1.1 request headers before closing a slowloris connection.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Upper bound for reading an authenticated POST/PUT request body.
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(10);

use crate::broker::{Broker, BrokerError, BrokerEvent, InMemoryBroker, InMemoryBrokerConfig, PublishOutcome, ReplayPlan};
use crate::config::{RelayConfig, TlsPaths, clamp_ttl, hash_token};
use crate::metrics::Metrics;
use crate::oidc::OidcVerifier;
use crate::tenant::TenantHandle;

/// Shared server state passed to axum handlers.
pub struct AppState {
    pub config: RelayConfig,
    pub broker: Arc<dyn Broker>,
    pub metrics: Arc<Metrics>,
    pub oidc: Option<Arc<OidcVerifier>>,
    pub tenant: std::sync::RwLock<Option<Arc<TenantHandle>>>,
}

impl AppState {
    pub fn with_in_memory(config: RelayConfig) -> Arc<Self> {
        let metrics = Arc::new(Metrics::default());
        let broker: Arc<dyn Broker> = Arc::new(InMemoryBroker::new(
            InMemoryBrokerConfig {
                max_channels: config.max_channels,
                max_channels_per_token: config.max_channels_per_token,
                max_watched_per_channel: config.max_watched_per_channel,
                ring_capacity: config.ring_capacity,
                ring_max_bytes: config.ring_max_bytes,
                hook_rate_per_min: config.hook_rate_per_min,
                hook_burst: config.hook_burst,
            },
            Arc::clone(&metrics),
        ));
        let oidc = config
            .entra_oidc
            .as_ref()
            .map(|c| Arc::new(OidcVerifier::new(c.jwks_url.clone(), c.allowed_client_ids.clone(), None)));
        Arc::new(Self { config, broker, metrics, oidc, tenant: std::sync::RwLock::new(None) })
    }
}

/// Build the public HTTP/SSE router.
pub fn build_router(state: Arc<AppState>) -> Router {
    let body_limit = state.config.max_body_bytes;
    let cors = build_cors(&state.config.cors_origins);

    let router = Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(healthz))
        .route("/v1/channels", post(create_channel))
        .route("/v1/channels/{id}/renew", post(renew_channel))
        .route("/v1/channels/{id}/watch", put(watch_channel))
        .route("/v1/channels/{id}", axum::routing::delete(delete_channel))
        .route("/v1/stream/{id}", get(stream_channel))
        .route("/hook/tenant/{token}", post(tenant_graph_webhook))
        .route("/hook/{token}", post(graph_webhook))
        .layer(DefaultBodyLimit::max(body_limit))
        .with_state(state);

    match cors {
        Some(layer) => router.layer(layer),
        None => router,
    }
}

fn build_cors(origins: &[String]) -> Option<CorsLayer> {
    if origins.is_empty() {
        return None;
    }
    let layer = CorsLayer::new().allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS]).allow_headers([
        header::AUTHORIZATION,
        header::CONTENT_TYPE,
        header::ACCEPT,
        HeaderName::from_static("last-event-id"),
    ]);
    if origins.iter().any(|o| o == "*") {
        return Some(layer.allow_origin(Any));
    }
    let parsed: Vec<HeaderValue> = origins.iter().filter_map(|o| HeaderValue::from_str(o).ok()).collect();
    if parsed.is_empty() { None } else { Some(layer.allow_origin(parsed)) }
}

/// Start the relay (and optional internal Prometheus metrics server) until `shutdown` resolves.
///
/// # Errors
/// Returns an error if binding the listener or loading TLS credentials fails.
pub async fn run<F>(config: RelayConfig, shutdown: F) -> Result<(), String>
where
    F: Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind(config.listen).await.map_err(|e| format!("bind {}: {e}", config.listen))?;
    let local_addr = listener.local_addr().map_err(|e| e.to_string())?;
    let state = AppState::with_in_memory(config);
    run_with_listener(state, listener, local_addr, shutdown).await
}

/// Run with a pre-bound listener (used by both production startup and integration tests).
///
/// # Errors
/// Returns an error if TLS loading or the metrics listener fails.
pub async fn run_with_listener<F>(state: Arc<AppState>, listener: TcpListener, local_addr: SocketAddr, shutdown: F) -> Result<(), String>
where
    F: Future<Output = ()> + Send + 'static,
{
    if state.config.ephemeral_secret {
        warn!("RELAY_SECRET not set: generated ephemeral startup secret (clients will re-register after restarts)");
    }
    let tls_acceptor = match &state.config.tls {
        Some(paths) => Some(load_tls(paths)?),
        None => None,
    };
    if let Some(metrics_addr) = state.config.metrics_addr {
        spawn_metrics_listener(metrics_addr, Arc::clone(&state.metrics)).await?;
    }

    let tenant_task = if let Some(org_cfg) = state.config.org_graph.clone() {
        let (handle, task) = crate::tenant::spawn(org_cfg, state.config.public_url.clone(), Arc::clone(&state.broker), Arc::clone(&state.metrics))?;
        if let Ok(mut guard) = state.tenant.write() {
            *guard = Some(handle);
        }
        Some(task)
    } else {
        None
    };

    let reaper = spawn_reaper(Arc::clone(&state.broker), state.config.idle_evict);
    let app = build_router(Arc::clone(&state));
    let protocol = if tls_acceptor.is_some() { "https" } else { "http" };
    let org_fanout = state.config.org_graph.is_some();
    let auth_entra_oidc = state.oidc.is_some();
    info!(%local_addr, public_url = %state.config.public_url, protocol, org_fanout, auth_entra_oidc, "hallway-relay listening");

    let shutdown_rx = spawn_shutdown_watcher(Arc::clone(&state.broker), shutdown);
    accept_loop(listener, app, tls_acceptor, state.config.max_connections, shutdown_rx).await;

    let tenant_handle = state.tenant.read().ok().and_then(|g| g.clone());
    if let Some(handle) = tenant_handle {
        handle.shutdown().await;
    }
    if let Some(task) = tenant_task {
        task.abort();
    }
    reaper.abort();
    Ok(())
}

async fn spawn_metrics_listener(metrics_addr: SocketAddr, metrics: Arc<Metrics>) -> Result<(), String> {
    let listener = TcpListener::bind(metrics_addr).await.map_err(|e| format!("bind metrics {metrics_addr}: {e}"))?;
    info!(%metrics_addr, "metrics listener started");
    tokio::spawn(async move {
        let app = Router::new().route("/metrics", get(move || async move { metrics.render_prometheus() }));
        let _ = axum::serve(listener, app).await;
    });
    Ok(())
}

fn spawn_reaper(broker: Arc<dyn Broker>, idle_evict: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        loop {
            interval.tick().await;
            let evicted = broker.sweep(Utc::now(), idle_evict);
            if evicted > 0 {
                info!(evicted, "reaped idle or expired channels");
            }
        }
    })
}

fn spawn_shutdown_watcher<F>(broker: Arc<dyn Broker>, shutdown: F) -> tokio::sync::watch::Receiver<bool>
where
    F: Future<Output = ()> + Send + 'static,
{
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        shutdown.await;
        info!("shutdown requested; signaling connected streams to reconnect");
        broker.broadcast_reconnect("server_shutdown");
        tokio::time::sleep(Duration::from_millis(150)).await;
        let _ = shutdown_tx.send(true);
    });
    shutdown_rx
}

async fn accept_loop(
    listener: TcpListener,
    app: Router,
    tls_acceptor: Option<TlsAcceptor>,
    max_connections: usize,
    mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
) {
    let conn_limit = Arc::new(Semaphore::new(max_connections.max(1)));
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                let (stream, _peer) = match accepted {
                    Ok(pair) => pair,
                    Err(err) => {
                        // Brief backoff avoids a 100% CPU spin under EMFILE/ENFILE exhaustion.
                        warn!(error = %err, "TCP accept error; backing off briefly");
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let Ok(permit) = Arc::clone(&conn_limit).try_acquire_owned() else {
                    drop(stream);
                    continue;
                };
                let _ = stream.set_nodelay(true);
                let svc = app.clone();
                let tls = tls_acceptor.clone();
                let mut conn_shutdown = shutdown_rx.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    serve_connection(stream, svc, tls, &mut conn_shutdown).await;
                });
            }
        }
    }
}

async fn serve_connection(
    stream: tokio::net::TcpStream,
    router: Router,
    tls: Option<TlsAcceptor>,
    shutdown: &mut tokio::sync::watch::Receiver<bool>,
) {
    let service = TowerToHyperService::new(router);
    let mut builder = AutoHttpBuilder::new(TokioExecutor::new());
    builder.http1().timer(TokioTimer::new()).header_read_timeout(HEADER_READ_TIMEOUT);
    builder.http2().timer(TokioTimer::new()).keep_alive_interval(Some(Duration::from_secs(30))).keep_alive_timeout(Duration::from_secs(15));
    match tls {
        Some(acceptor) => {
            let Ok(Ok(tls_stream)) = tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await else {
                return;
            };
            let io = TokioIo::new(tls_stream);
            let conn = builder.serve_connection(io, service);
            tokio::pin!(conn);
            tokio::select! {
                _ = conn.as_mut() => {}
                _ = shutdown.changed() => {
                    conn.as_mut().graceful_shutdown();
                    let _ = tokio::time::timeout(Duration::from_secs(2), conn).await;
                }
            }
        }
        None => {
            let io = TokioIo::new(stream);
            let conn = builder.serve_connection(io, service);
            tokio::pin!(conn);
            tokio::select! {
                _ = conn.as_mut() => {}
                _ = shutdown.changed() => {
                    conn.as_mut().graceful_shutdown();
                    let _ = tokio::time::timeout(Duration::from_secs(2), conn).await;
                }
            }
        }
    }
}

fn load_tls(paths: &TlsPaths) -> Result<TlsAcceptor, String> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&paths.cert)
        .map_err(|e| format!("open TLS cert {}: {e}", paths.cert.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("parse TLS cert {}: {e}", paths.cert.display()))?;
    if certs.is_empty() {
        return Err(format!("no certificates found in {}", paths.cert.display()));
    }
    let key = PrivateKeyDer::from_pem_file(&paths.key).map_err(|e| format!("parse TLS key {}: {e}", paths.key.display()))?;
    let mut cfg = ServerConfig::builder().with_no_client_auth().with_single_cert(certs, key).map_err(|e| format!("TLS config: {e}"))?;
    cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}

async fn healthz() -> &'static str {
    "ok"
}

async fn read_body_limited(body: Body, limit: usize) -> Result<Bytes, StatusCode> {
    match tokio::time::timeout(BODY_READ_TIMEOUT, axum::body::to_bytes(body, limit)).await {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(_)) => Err(StatusCode::PAYLOAD_TOO_LARGE),
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT),
    }
}

async fn verify_channel_identity(
    state: &AppState,
    token_owner: Option<[u8; 32]>,
    req: &CreateChannelRequest,
) -> Result<(Option<[u8; 32]>, Option<String>), StatusCode> {
    // In org fan-out mode, require a signed Microsoft Entra OIDC `id_token` for this tenant so
    // every channel is bound to a verified user ID before `PUT /watch` can subscribe to pokes.
    if let Some(tenant_handle) = state.tenant.read().ok().and_then(|g| g.clone()) {
        let id_tok = req.identity_token.as_deref().map(str::trim).filter(|s| !s.is_empty()).ok_or(StatusCode::UNAUTHORIZED)?;
        let identity = tenant_handle.verify_identity(id_tok).await.map_err(|_| StatusCode::UNAUTHORIZED)?;
        let owner = token_owner.or_else(|| Some(entra_owner_hash(&identity)));
        return Ok((owner, Some(identity.user_id)));
    }
    // In multi-tenant Entra OIDC mode, require a valid Microsoft Entra `id_token` from any tenant
    // and scope per-user channel quotas to `(tid, oid)`.
    if let Some(oidc) = &state.oidc {
        let id_tok = req.identity_token.as_deref().map(str::trim).filter(|s| !s.is_empty()).ok_or(StatusCode::UNAUTHORIZED)?;
        let identity = oidc.verify_identity(id_tok).await.map_err(|_| StatusCode::UNAUTHORIZED)?;
        return Ok((Some(entra_owner_hash(&identity)), None));
    }
    Ok((token_owner, None))
}

fn entra_owner_hash(identity: &hallway_relay_protocol::VerifiedIdentity) -> [u8; 32] {
    hash_token(&format!("entra:{}:{}", identity.tenant_id.to_ascii_lowercase(), identity.user_id.to_ascii_lowercase()))
}

async fn create_channel(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<CreateChannelResponse>), StatusCode> {
    let token_owner = authorize_client(&state.config, &headers)?;
    let bytes = read_body_limited(body, MAX_CONTROL_BODY_BYTES).await?;
    let req: CreateChannelRequest = if trim_ascii_whitespace(&bytes).is_empty() {
        CreateChannelRequest::default()
    } else {
        serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?
    };
    let (owner_hash, verified_user) = verify_channel_identity(&state, token_owner, &req).await?;
    let ttl = clamp_ttl(req.ttl_seconds, state.config.default_channel_ttl);
    let expires_at = Utc::now() + chrono::Duration::seconds(ttl.as_secs() as i64);

    let mut cid_bytes = [0u8; 16];
    let mut stream_secret = [0u8; 32];
    getrandom::fill(&mut cid_bytes).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    getrandom::fill(&mut stream_secret).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let channel_id = ChannelId::from_bytes(cid_bytes);
    let stream_token = URL_SAFE_NO_PAD.encode(stream_secret);
    let stream_token_hash = hash_token(&stream_token);

    state.broker.register(channel_id, owner_hash, verified_user, stream_token_hash, expires_at).map_err(map_broker_err)?;

    let hook_token = state.config.key_ring.sign(channel_id, expires_at);
    let hook_url = format!("{}/hook/{hook_token}", state.config.public_url);
    let stream_url = format!("/v1/stream/{channel_id}");
    let org_fanout = state.config.org_graph.is_some();

    Ok((
        StatusCode::CREATED,
        Json(CreateChannelResponse {
            protocol_version: PROTOCOL_VERSION,
            channel_id,
            hook_token,
            hook_url,
            stream_url,
            stream_token,
            expires_at,
            org_fanout,
        }),
    ))
}

async fn watch_channel(
    State(state): State<Arc<AppState>>,
    Path(id_str): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<StatusCode, StatusCode> {
    let channel_id: ChannelId = id_str.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    let token_hash = bearer_hash(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let channel_user = state.broker.channel_user(channel_id, &token_hash).map_err(map_broker_err)?;
    let bytes = read_body_limited(body, MAX_WATCH_BODY_BYTES).await?;
    let req: WatchConversationsRequest = serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?;
    let tenant = state.tenant.read().ok().and_then(|g| g.clone());
    let authorized = if let Some(tenant_handle) = tenant {
        let user_id = channel_user.ok_or(StatusCode::FORBIDDEN)?;
        tenant_handle.filter_authorized_conversations(&user_id, req.conversations, state.config.max_watched_per_channel).await
    } else {
        Vec::new()
    };
    state.broker.set_watched(channel_id, &token_hash, authorized).map_err(map_broker_err)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn renew_channel(
    State(state): State<Arc<AppState>>,
    Path(id_str): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Result<Json<RenewChannelResponse>, StatusCode> {
    let channel_id: ChannelId = id_str.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    let token_hash = bearer_hash(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    state.broker.authorize(channel_id, &token_hash).map_err(map_broker_err)?;
    let bytes = read_body_limited(body, MAX_CONTROL_BODY_BYTES).await?;
    let req: CreateChannelRequest = if trim_ascii_whitespace(&bytes).is_empty() {
        CreateChannelRequest::default()
    } else {
        serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_REQUEST)?
    };
    let ttl = clamp_ttl(req.ttl_seconds, state.config.default_channel_ttl);
    let expires_at = Utc::now() + chrono::Duration::seconds(ttl.as_secs() as i64);

    state.broker.renew(channel_id, &token_hash, expires_at).map_err(map_broker_err)?;

    let hook_token = state.config.key_ring.sign(channel_id, expires_at);
    let hook_url = format!("{}/hook/{hook_token}", state.config.public_url);
    Ok(Json(RenewChannelResponse { hook_token, hook_url, expires_at }))
}

async fn delete_channel(State(state): State<Arc<AppState>>, Path(id_str): Path<String>, headers: HeaderMap) -> Result<StatusCode, StatusCode> {
    let channel_id: ChannelId = id_str.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    let token_hash = bearer_hash(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    state.broker.remove(channel_id, &token_hash).map_err(map_broker_err)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn stream_channel(State(state): State<Arc<AppState>>, Path(id_str): Path<String>, headers: HeaderMap) -> Result<Response, StatusCode> {
    let channel_id: ChannelId = id_str.parse().map_err(|_| StatusCode::NOT_FOUND)?;
    let token_hash = bearer_hash(&headers).ok_or(StatusCode::UNAUTHORIZED)?;
    let last_event_id = headers.get("last-event-id").and_then(|v| v.to_str().ok()).and_then(|s| s.trim().parse::<u64>().ok());

    let sub = state.broker.subscribe(channel_id, &token_hash, last_event_id).map_err(map_broker_err)?;
    let metrics = Arc::clone(&state.metrics);
    let keepalive = state.config.keepalive;

    let sse_stream = build_sse_stream(sub, metrics);
    let sse = Sse::new(sse_stream).keep_alive(KeepAlive::new().interval(keepalive).text("keepalive"));
    let mut resp = sse.into_response();
    resp.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache, no-transform"));
    resp.headers_mut().insert(HeaderName::from_static("x-accel-buffering"), HeaderValue::from_static("no"));
    Ok(resp)
}

fn build_sse_stream(sub: crate::broker::Subscription, metrics: Arc<Metrics>) -> impl Stream<Item = Result<Event, Infallible>> + Send + 'static {
    let mut pending: VecDeque<Event> = VecDeque::new();
    let mut high_water: u64 = sub.high_water;

    match sub.replay {
        ReplayPlan::Events(events) => {
            for (id, kind, payload) in events {
                high_water = high_water.max(id);
                if let Ok(text) = std::str::from_utf8(&payload) {
                    pending.push_back(Event::default().id(id.to_string()).event(kind.sse_name()).data(text));
                }
            }
        }
        ReplayPlan::Resync { reason } => {
            metrics.resyncs_sent.fetch_add(1, Ordering::Relaxed);
            let data = serde_json::to_string(&ResyncPayload { reason: reason.to_string() }).unwrap_or_else(|_| "{}".to_string());
            pending.push_back(Event::default().event("resync").data(data));
        }
    }

    let guard = sub.guard;
    let rx = sub.receiver;
    stream::unfold((pending, rx, high_water, guard, metrics, false), |(mut pending, mut rx, mut hw, guard, metrics, done)| async move {
        if done {
            return None;
        }
        if let Some(ev) = pending.pop_front() {
            return Some((Ok(ev), (pending, rx, hw, guard, metrics, false)));
        }
        loop {
            match rx.recv().await {
                Ok(BrokerEvent::Notify { id }) => {
                    if id <= hw {
                        continue;
                    }
                    let (plan, latest) = guard.read_since(hw);
                    match plan {
                        ReplayPlan::Events(events) => {
                            for (ev_id, kind, payload) in events {
                                hw = hw.max(ev_id);
                                if let Ok(text) = std::str::from_utf8(&payload) {
                                    pending.push_back(Event::default().id(ev_id.to_string()).event(kind.sse_name()).data(text));
                                }
                            }
                            if let Some(ev) = pending.pop_front() {
                                return Some((Ok(ev), (pending, rx, hw, guard, metrics, false)));
                            }
                        }
                        ReplayPlan::Resync { reason } => {
                            hw = hw.max(latest).max(id);
                            metrics.resyncs_sent.fetch_add(1, Ordering::Relaxed);
                            let data = serde_json::to_string(&ResyncPayload { reason: reason.to_string() }).unwrap_or_else(|_| "{}".to_string());
                            let ev = Event::default().event("resync").data(data);
                            return Some((Ok(ev), (pending, rx, hw, guard, metrics, false)));
                        }
                    }
                }
                Ok(BrokerEvent::Resync { reason }) => {
                    metrics.resyncs_sent.fetch_add(1, Ordering::Relaxed);
                    let data = serde_json::to_string(&ResyncPayload { reason }).unwrap_or_else(|_| "{}".to_string());
                    let ev = Event::default().event("resync").data(data);
                    return Some((Ok(ev), (pending, rx, hw, guard, metrics, false)));
                }
                Ok(BrokerEvent::Reconnect { reason }) => {
                    let data = serde_json::to_string(&ReconnectPayload { reason }).unwrap_or_else(|_| "{}".to_string());
                    let ev = Event::default().event("reconnect").data(data);
                    return Some((Ok(ev), (pending, rx, hw, guard, metrics, true)));
                }
                Err(RecvError::Lagged(_)) => {
                    let (plan, latest) = guard.read_since(hw);
                    match plan {
                        ReplayPlan::Events(events) if !events.is_empty() => {
                            for (ev_id, kind, payload) in events {
                                hw = hw.max(ev_id);
                                if let Ok(text) = std::str::from_utf8(&payload) {
                                    pending.push_back(Event::default().id(ev_id.to_string()).event(kind.sse_name()).data(text));
                                }
                            }
                            if let Some(ev) = pending.pop_front() {
                                return Some((Ok(ev), (pending, rx, hw, guard, metrics, false)));
                            }
                        }
                        _ => {
                            hw = hw.max(latest);
                            metrics.resyncs_sent.fetch_add(1, Ordering::Relaxed);
                            let data = serde_json::to_string(&ResyncPayload { reason: "lagged".to_string() }).unwrap_or_else(|_| "{}".to_string());
                            let ev = Event::default().event("resync").data(data);
                            return Some((Ok(ev), (pending, rx, hw, guard, metrics, false)));
                        }
                    }
                }
                Err(RecvError::Closed) => return None,
            }
        }
    })
}

async fn tenant_graph_webhook(
    State(state): State<Arc<AppState>>,
    Path(hook_token): Path<String>,
    Query(query): Query<ValidationQuery>,
    body: Body,
) -> Response {
    let Some(tenant) = state.tenant.read().ok().and_then(|g| g.clone()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !tenant.verify_hook_token(&hook_token) {
        if query.validation_token.is_some() {
            state.metrics.validations_rejected.fetch_add(1, Ordering::Relaxed);
        } else {
            state.metrics.tenant_webhooks_rejected.fetch_add(1, Ordering::Relaxed);
        }
        return StatusCode::NOT_FOUND.into_response();
    }
    if let Some(val_token) = query.validation_token {
        if val_token.is_empty() || val_token.len() > MAX_VALIDATION_TOKEN_BYTES {
            state.metrics.validations_rejected.fetch_add(1, Ordering::Relaxed);
            return StatusCode::BAD_REQUEST.into_response();
        }
        state.metrics.validations_ok.fetch_add(1, Ordering::Relaxed);
        return ([(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"))], val_token).into_response();
    }
    let body = match read_body_limited(body, state.config.max_body_bytes).await {
        Ok(b) => b,
        Err(status) => {
            state.metrics.tenant_webhooks_rejected.fetch_add(1, Ordering::Relaxed);
            return status.into_response();
        }
    };
    match tenant.ingest_webhook(&body) {
        Some(_) => StatusCode::ACCEPTED.into_response(),
        None => {
            state.metrics.tenant_webhooks_rejected.fetch_add(1, Ordering::Relaxed);
            StatusCode::BAD_REQUEST.into_response()
        }
    }
}

#[derive(Deserialize)]
struct ValidationQuery {
    #[serde(rename = "validationToken")]
    validation_token: Option<String>,
}

async fn graph_webhook(
    State(state): State<Arc<AppState>>,
    Path(hook_token): Path<String>,
    Query(query): Query<ValidationQuery>,
    body: Body,
) -> Response {
    let now = Utc::now();
    let verified = match state.config.key_ring.verify(&hook_token, now) {
        Ok(v) => v,
        Err(_) => {
            if query.validation_token.is_some() {
                state.metrics.validations_rejected.fetch_add(1, Ordering::Relaxed);
            } else {
                state.metrics.webhooks_rejected.fetch_add(1, Ordering::Relaxed);
            }
            return StatusCode::NOT_FOUND.into_response();
        }
    };

    // Fast path: Microsoft Graph subscription validation handshake (no body read needed).
    if let Some(val_token) = query.validation_token {
        if val_token.is_empty() || val_token.len() > MAX_VALIDATION_TOKEN_BYTES {
            state.metrics.validations_rejected.fetch_add(1, Ordering::Relaxed);
            return StatusCode::BAD_REQUEST.into_response();
        }
        state.metrics.validations_ok.fetch_add(1, Ordering::Relaxed);
        return ([(header::CONTENT_TYPE, HeaderValue::from_static("text/plain; charset=utf-8"))], val_token).into_response();
    }

    let body = match read_body_limited(body, state.config.max_body_bytes).await {
        Ok(b) => b,
        Err(status) => {
            state.metrics.webhooks_rejected.fetch_add(1, Ordering::Relaxed);
            return status.into_response();
        }
    };

    // Minimal envelope sanity check: must be UTF-8 JSON object without deserializing inner ciphertext.
    let trimmed = trim_ascii_whitespace(&body);
    if !trimmed.starts_with(b"{") || !trimmed.ends_with(b"}") || std::str::from_utf8(trimmed).is_err() {
        state.metrics.webhooks_rejected.fetch_add(1, Ordering::Relaxed);
        return StatusCode::BAD_REQUEST.into_response();
    }

    match state.broker.publish(verified.channel_id, body) {
        PublishOutcome::Delivered { .. } => {
            state.metrics.webhooks_accepted.fetch_add(1, Ordering::Relaxed);
            StatusCode::ACCEPTED.into_response()
        }
        PublishOutcome::NotFound => {
            state.metrics.webhooks_rejected.fetch_add(1, Ordering::Relaxed);
            StatusCode::NOT_FOUND.into_response()
        }
        PublishOutcome::RateLimited { retry_after_secs } => {
            state.metrics.webhooks_rate_limited.fetch_add(1, Ordering::Relaxed);
            let mut resp = StatusCode::TOO_MANY_REQUESTS.into_response();
            if let Ok(val) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                resp.headers_mut().insert(header::RETRY_AFTER, val);
            }
            resp
        }
    }
}

fn authorize_client(config: &RelayConfig, headers: &HeaderMap) -> Result<Option<[u8; 32]>, StatusCode> {
    if config.token_hashes.is_empty() && (config.allow_unauthenticated || config.entra_oidc.is_some()) {
        return Ok(None);
    }
    let Some(candidate) = bearer_hash(headers) else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let mut matched = subtle::Choice::from(0u8);
    for allowed in &config.token_hashes {
        matched |= candidate.ct_eq(allowed);
    }
    if bool::from(matched) { Ok(Some(candidate)) } else { Err(StatusCode::UNAUTHORIZED) }
}

fn bearer_hash(headers: &HeaderMap) -> Option<[u8; 32]> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let token = raw.strip_prefix("Bearer ")?.trim();
    if token.is_empty() { None } else { Some(hash_token(token)) }
}

fn map_broker_err(err: BrokerError) -> StatusCode {
    match err {
        BrokerError::CapacityReached => StatusCode::SERVICE_UNAVAILABLE,
        BrokerError::QuotaExceeded => StatusCode::TOO_MANY_REQUESTS,
        BrokerError::NotFound => StatusCode::NOT_FOUND,
        BrokerError::Unauthorized => StatusCode::UNAUTHORIZED,
    }
}

fn trim_ascii_whitespace(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}
