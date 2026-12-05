//! Org-wide Microsoft Graph subscription manager for `hallway-relay`.
//!
//! When configured with Entra application credentials (`RELAY_TENANT_ID`, `RELAY_CLIENT_ID`,
//! `RELAY_CLIENT_SECRET`), the relay maintains two lightweight (`includeResourceData: false`)
//! Graph subscriptions for the entire organization:
//! - `/chats/getAllMessages`
//! - `/teams/getAllMessages`
//!
//! Microsoft Graph delivers only metadata (`resource` + `changeType`); no message bodies ever
//! leave Graph to the relay. Each incoming change fans out as an SSE `event: poke` to clients
//! watching that conversation, and clients fetch the actual message directly from Graph with
//! their own delegated tokens.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, Utc};
use hallway_relay_protocol::{GraphNotification, GraphNotificationEnvelope, PokePayload, parse_graph_conversation_id};
use serde::Deserialize;
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::broker::Broker;
use crate::config::OrgGraphConfig;
use crate::metrics::Metrics;

const RESOURCES: [&str; 2] = ["/chats/getAllMessages", "/teams/getAllMessages"];
const TOKEN_REFRESH_MARGIN_SECS: i64 = 300;
const LOOP_TICK_SECS: u64 = 30;

/// Commands delivered from the HTTP webhook handler or shutdown hook to the background manager.
#[derive(Debug)]
enum TenantCmd {
    Renew { sub_id: String },
    Recreate { sub_id: String },
    Shutdown { done: tokio::sync::oneshot::Sender<()> },
}

/// Shared handle held by [`crate::server::AppState`] for validating and routing tenant webhooks.
pub struct TenantHandle {
    hook_token: String,
    client_state: String,
    cmd_tx: mpsc::UnboundedSender<TenantCmd>,
    broker: Arc<dyn Broker>,
    metrics: Arc<Metrics>,
}

impl TenantHandle {
    /// Validate the secret path segment on `POST /hook/tenant/{token}` in constant time.
    #[must_use]
    pub fn verify_hook_token(&self, candidate: &str) -> bool {
        bool::from(candidate.as_bytes().ct_eq(self.hook_token.as_bytes()))
    }

    /// Process a validated Graph change-notification / lifecycle-notification JSON payload.
    ///
    /// Returns `Some(fanned_out_pokes)` or `None` if the body is not valid notification JSON.
    pub fn ingest_webhook(&self, body: &[u8]) -> Option<usize> {
        let envelope: GraphNotificationEnvelope = serde_json::from_slice(body).ok()?;
        let mut fanned = 0usize;
        for item in envelope.value {
            if !self.verify_client_state(item.client_state.as_deref()) {
                continue;
            }
            if let Some(lifecycle) = item.lifecycle_event.as_deref() {
                self.handle_lifecycle(&item.subscription_id, lifecycle);
                continue;
            }
            fanned += self.fanout_notification(&item);
        }
        Some(fanned)
    }

    /// Best-effort cleanup of both org-wide Graph subscriptions on graceful server shutdown.
    pub async fn shutdown(&self) {
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        if self.cmd_tx.send(TenantCmd::Shutdown { done: done_tx }).is_ok() {
            let _ = tokio::time::timeout(Duration::from_secs(4), done_rx).await;
        }
    }

    fn verify_client_state(&self, candidate: Option<&str>) -> bool {
        let Some(given) = candidate else { return false };
        bool::from(given.as_bytes().ct_eq(self.client_state.as_bytes()))
    }

    fn handle_lifecycle(&self, sub_id: &str, event: &str) {
        match event {
            "reauthorizationRequired" => {
                let _ = self.cmd_tx.send(TenantCmd::Renew { sub_id: sub_id.to_string() });
            }
            "missed" => {
                warn!(sub_id, "Graph reported missed notifications on tenant subscription; broadcasting resync");
                self.broker.broadcast_resync("tenant_missed");
            }
            "subscriptionRemoved" => {
                warn!(sub_id, "Graph removed tenant subscription; recreating and broadcasting resync");
                let _ = self.cmd_tx.send(TenantCmd::Recreate { sub_id: sub_id.to_string() });
                self.broker.broadcast_resync("tenant_subscription_removed");
            }
            _ => {}
        }
    }

    fn fanout_notification(&self, item: &GraphNotification) -> usize {
        let conversation = item
            .resource
            .as_deref()
            .and_then(parse_graph_conversation_id)
            .or_else(|| item.resource_data.as_ref().and_then(|rd| rd.odata_id.as_deref()).and_then(parse_graph_conversation_id));
        let Some(conversation) = conversation else {
            return 0;
        };
        let poke = PokePayload { conversation: conversation.clone(), change_type: item.change_type.clone() };
        let Ok(json) = serde_json::to_vec(&poke) else {
            return 0;
        };
        let delivered = self.broker.publish_poke(&conversation, Bytes::from(json));
        if delivered > 0 {
            self.metrics.tenant_webhooks_accepted.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        delivered
    }
}

/// Spawn the background org-wide subscription manager and return its [`TenantHandle`].
///
/// # Errors
/// Returns an error if OS randomness cannot be obtained for the webhook secret.
pub fn spawn(
    cfg: OrgGraphConfig,
    public_url: String,
    broker: Arc<dyn Broker>,
    metrics: Arc<Metrics>,
) -> Result<(Arc<TenantHandle>, tokio::task::JoinHandle<()>), String> {
    let hook_token = random_hex_16()?;
    let client_state = random_hex_16()?;
    let hook_url = format!("{public_url}/hook/tenant/{hook_token}");
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();

    let handle = Arc::new(TenantHandle { hook_token, client_state: client_state.clone(), cmd_tx, broker: Arc::clone(&broker), metrics });

    let task = tokio::spawn(run_manager(cfg, hook_url, client_state, broker, cmd_rx));
    Ok((handle, task))
}

#[derive(Clone, Debug)]
struct ActiveTenantSub {
    id: String,
    resource: &'static str,
    expires_at: DateTime<Utc>,
}

struct CachedToken {
    access_token: String,
    expires_at: DateTime<Utc>,
}

struct ManagerState {
    cfg: OrgGraphConfig,
    hook_url: String,
    client_state: String,
    broker: Arc<dyn Broker>,
    agent: ureq::Agent,
    token: Option<CachedToken>,
    subs: Vec<ActiveTenantSub>,
    reconciled: bool,
}

async fn run_manager(
    cfg: OrgGraphConfig,
    hook_url: String,
    client_state: String,
    broker: Arc<dyn Broker>,
    mut cmd_rx: mpsc::UnboundedReceiver<TenantCmd>,
) {
    let https_only = cfg.graph_base_url.starts_with("https://") && cfg.token_url.starts_with("https://");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .https_only(https_only)
        .max_redirects(0)
        .user_agent(concat!("hallway-relay/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();

    let mut state = ManagerState { cfg, hook_url, client_state, broker, agent, token: None, subs: Vec::new(), reconciled: false };

    // Wait briefly so the HTTP listener is ready to answer Graph's `?validationToken=` probe.
    tokio::time::sleep(Duration::from_millis(200)).await;
    ensure_all(&mut state).await;

    let mut interval = tokio::time::interval(Duration::from_secs(LOOP_TICK_SECS));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = interval.tick() => {
                ensure_all(&mut state).await;
                renew_due(&mut state).await;
            }
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(TenantCmd::Renew { sub_id }) => renew_one(&mut state, &sub_id).await,
                    Some(TenantCmd::Recreate { sub_id }) => {
                        state.subs.retain(|s| s.id != sub_id);
                        ensure_all(&mut state).await;
                    }
                    Some(TenantCmd::Shutdown { done }) => {
                        delete_all(&mut state).await;
                        let _ = done.send(());
                        break;
                    }
                    None => break,
                }
            }
        }
    }
}

async fn ensure_all(state: &mut ManagerState) {
    let Some(token) = get_token(state).await else { return };

    if !state.reconciled {
        reconcile_existing(state, &token).await;
        state.reconciled = true;
    }

    for &resource in &RESOURCES {
        if state.subs.iter().any(|s| s.resource == resource) {
            continue;
        }
        let ttl_secs = state.cfg.sub_ttl.as_secs() as i64;
        let expires_at = Utc::now() + chrono::Duration::seconds(ttl_secs);
        let body = json!({
            "changeType": "created,updated,deleted",
            "notificationUrl": state.hook_url,
            "lifecycleNotificationUrl": state.hook_url,
            "resource": resource,
            "expirationDateTime": expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
            "clientState": state.client_state,
            "includeResourceData": false,
        });
        let url = format!("{}/subscriptions", state.cfg.graph_base_url.trim_end_matches('/'));
        match graph_post_json(&state.agent, &url, &token, &body).await {
            Ok(sub) => {
                let exp = sub.expiration_date_time.unwrap_or(expires_at);
                info!(sub_id = %sub.id, resource, expires_at = %exp, "created org-wide Graph subscription");
                state.subs.push(ActiveTenantSub { id: sub.id, resource, expires_at: exp });
            }
            Err(err) => {
                warn!(resource, error = %err, "failed to create org-wide Graph subscription; will retry");
            }
        }
    }
}

async fn reconcile_existing(state: &ManagerState, token: &str) {
    let base = state.cfg.graph_base_url.trim_end_matches('/');
    let url = format!("{base}/subscriptions");
    let existing = match graph_list_subscriptions(&state.agent, &url, token).await {
        Ok(list) => list,
        Err(err) => {
            warn!(error = %err, "couldn't list existing Graph subscriptions for startup reconciliation");
            return;
        }
    };
    for sub in existing {
        let Some(res) = sub.resource.as_deref() else { continue };
        let normalized = res.trim_start_matches('/');
        if normalized == "chats/getAllMessages" || normalized == "teams/getAllMessages" {
            let del_url = format!("{base}/subscriptions/{}", sub.id);
            match graph_delete(&state.agent, &del_url, token).await {
                Ok(()) => info!(sub_id = %sub.id, resource = res, "removed stale org-wide Graph subscription on startup"),
                Err(err) => warn!(sub_id = %sub.id, resource = res, error = %err, "couldn't remove stale Graph subscription"),
            }
        }
    }
}

async fn renew_due(state: &mut ManagerState) {
    let ttl_secs = state.cfg.sub_ttl.as_secs() as i64;
    let margin = (ttl_secs / 3).clamp(300, 1800);
    let threshold = Utc::now() + chrono::Duration::seconds(margin);
    let due: Vec<String> = state.subs.iter().filter(|s| s.expires_at <= threshold).map(|s| s.id.clone()).collect();
    for id in due {
        renew_one(state, &id).await;
    }
}

async fn renew_one(state: &mut ManagerState, sub_id: &str) {
    let Some(token) = get_token(state).await else { return };
    let ttl_secs = state.cfg.sub_ttl.as_secs() as i64;
    let new_expiry = Utc::now() + chrono::Duration::seconds(ttl_secs);
    let body = json!({
        "expirationDateTime": new_expiry.to_rfc3339_opts(SecondsFormat::Secs, true),
    });
    let url = format!("{}/subscriptions/{sub_id}", state.cfg.graph_base_url.trim_end_matches('/'));
    match graph_patch_json(&state.agent, &url, &token, &body).await {
        Ok(sub) => {
            let exp = sub.expiration_date_time.unwrap_or(new_expiry);
            if let Some(entry) = state.subs.iter_mut().find(|s| s.id == sub_id) {
                entry.expires_at = exp;
            }
            info!(sub_id, expires_at = %exp, "renewed org-wide Graph subscription");
        }
        Err(err) => {
            warn!(sub_id, error = %err, "failed to renew org-wide Graph subscription; recreating");
            state.subs.retain(|s| s.id != sub_id);
            state.broker.broadcast_resync("tenant_renew_failed");
            ensure_all(state).await;
        }
    }
}

async fn delete_all(state: &mut ManagerState) {
    if state.subs.is_empty() {
        return;
    }
    let Some(token) = get_token(state).await else { return };
    let base = state.cfg.graph_base_url.trim_end_matches('/');
    for sub in state.subs.drain(..) {
        let url = format!("{base}/subscriptions/{}", sub.id);
        match graph_delete(&state.agent, &url, &token).await {
            Ok(()) => info!(sub_id = %sub.id, resource = sub.resource, "deleted org-wide Graph subscription on shutdown"),
            Err(err) => warn!(sub_id = %sub.id, resource = sub.resource, error = %err, "couldn't delete Graph subscription on shutdown"),
        }
    }
}

async fn get_token(state: &mut ManagerState) -> Option<String> {
    let now = Utc::now();
    if let Some(cached) = &state.token
        && cached.expires_at > now + chrono::Duration::seconds(TOKEN_REFRESH_MARGIN_SECS)
    {
        return Some(cached.access_token.clone());
    }
    let agent = state.agent.clone();
    let token_url = state.cfg.token_url.clone();
    let client_id = state.cfg.client_id.clone();
    let client_secret = state.cfg.client_secret.clone();

    let fetched = tokio::task::spawn_blocking(move || fetch_client_credentials_token(&agent, &token_url, &client_id, &client_secret)).await;
    match fetched {
        Ok(Ok(tok)) => {
            let access = tok.access_token.clone();
            state.token = Some(tok);
            Some(access)
        }
        Ok(Err(err)) => {
            warn!(error = %err, "failed to acquire Microsoft Graph app token");
            None
        }
        Err(err) => {
            warn!(error = %err, "token fetch task panicked");
            None
        }
    }
}

#[derive(Deserialize)]
struct TokenReply {
    access_token: String,
    #[serde(default = "default_expires_in")]
    expires_in: i64,
}

const fn default_expires_in() -> i64 {
    3600
}

fn fetch_client_credentials_token(agent: &ureq::Agent, token_url: &str, client_id: &str, client_secret: &str) -> Result<CachedToken, String> {
    let form = [
        ("grant_type", "client_credentials"),
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("scope", "https://graph.microsoft.com/.default"),
    ];
    let mut resp = agent.post(token_url).send_form(form).map_err(|e| format!("token POST failed: {e}"))?;
    let status = resp.status().as_u16();
    let bytes = resp.body_mut().with_config().limit(64 * 1024).read_to_vec().map_err(|e| e.to_string())?;
    if !(200..300).contains(&status) {
        return Err(format!("token endpoint returned HTTP {status}"));
    }
    let reply: TokenReply = serde_json::from_slice(&bytes).map_err(|e| format!("unexpected token JSON: {e}"))?;
    let expires_at = Utc::now() + chrono::Duration::seconds(reply.expires_in.max(60));
    Ok(CachedToken { access_token: reply.access_token, expires_at })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphSub {
    id: String,
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    expiration_date_time: Option<DateTime<Utc>>,
}

#[derive(Deserialize)]
struct GraphSubList {
    #[serde(default)]
    value: Vec<GraphSub>,
}

async fn graph_list_subscriptions(agent: &ureq::Agent, url: &str, token: &str) -> Result<Vec<GraphSub>, String> {
    let agent = agent.clone();
    let url = url.to_string();
    let auth = format!("Bearer {token}");
    tokio::task::spawn_blocking(move || {
        let mut resp = agent.get(&url).header("Authorization", &auth).call().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let bytes = resp.body_mut().with_config().limit(256 * 1024).read_to_vec().map_err(|e| e.to_string())?;
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}"));
        }
        let parsed: GraphSubList = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        Ok(parsed.value)
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn graph_post_json(agent: &ureq::Agent, url: &str, token: &str, body: &serde_json::Value) -> Result<GraphSub, String> {
    let agent = agent.clone();
    let url = url.to_string();
    let auth = format!("Bearer {token}");
    let payload = serde_json::to_string(body).map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let mut resp = agent
            .post(&url)
            .header("Authorization", &auth)
            .header("Content-Type", "application/json")
            .send(payload.as_bytes())
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let bytes = resp.body_mut().with_config().limit(64 * 1024).read_to_vec().map_err(|e| e.to_string())?;
        if !(200..300).contains(&status) {
            let preview = String::from_utf8_lossy(&bytes);
            return Err(format!("HTTP {status}: {}", preview.chars().take(200).collect::<String>()));
        }
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn graph_patch_json(agent: &ureq::Agent, url: &str, token: &str, body: &serde_json::Value) -> Result<GraphSub, String> {
    let agent = agent.clone();
    let url = url.to_string();
    let auth = format!("Bearer {token}");
    let payload = serde_json::to_string(body).map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let mut resp = agent
            .patch(&url)
            .header("Authorization", &auth)
            .header("Content-Type", "application/json")
            .send(payload.as_bytes())
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let bytes = resp.body_mut().with_config().limit(64 * 1024).read_to_vec().map_err(|e| e.to_string())?;
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}"));
        }
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn graph_delete(agent: &ureq::Agent, url: &str, token: &str) -> Result<(), String> {
    let agent = agent.clone();
    let url = url.to_string();
    let auth = format!("Bearer {token}");
    tokio::task::spawn_blocking(move || {
        let resp = agent.delete(&url).header("Authorization", &auth).call().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if (200..300).contains(&status) || status == 404 { Ok(()) } else { Err(format!("HTTP {status}")) }
    })
    .await
    .map_err(|e| e.to_string())?
}

fn random_hex_16() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|e| format!("OS RNG failed: {e}"))?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    Ok(out)
}
