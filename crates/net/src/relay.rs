//! Native SSE client for the Hallway Graph webhook relay (`docs/relay.md`).
//!
//! Runs on a single lightweight background OS thread using `ureq` (no `tokio` dependency in the
//! desktop or terminal apps). Strictly isolated from Microsoft OAuth tokens and `MicrosoftOnly`.

use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use hallway_graph::{RelayFeed, RelayInput};
use hallway_relay_protocol::{CreateChannelResponse, PokePayload, SseFrame, SseParser, WatchConversationsRequest};

/// Optional UI wakeup callback fired when a relay SSE event arrives (e.g. `egui::Context::request_repaint`).
pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

use crate::KEYCHAIN_SERVICE;

const RELAY_KEYCHAIN_ACCOUNT: &str = "relay:token";

/// Configuration for connecting to a self-hosted `hallway-relay`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayClientConfig {
    /// Base URL of the relay (`https://relay.example.com`, or `http://127.0.0.1:...` for local dev).
    pub url: String,
    /// Optional bearer token accepted by `POST /v1/channels` (never a Microsoft Graph token).
    pub token: Option<String>,
}

/// Validate and normalize a relay base URL.
///
/// Requires `https://`, except loopback `http://localhost`, `http://127.0.0.1`, or `http://[::1]`
/// for local development and tests.
///
/// # Errors
/// Returns an operator-facing message if the URL scheme or host is invalid.
pub fn validate_relay_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("relay URL cannot be empty".into());
    }
    if trimmed.starts_with("https://") {
        let host = trimmed.trim_start_matches("https://").split('/').next().unwrap_or("");
        if host.is_empty() || host.contains(char::is_whitespace) {
            return Err("relay URL must include a valid host".into());
        }
        return Ok(trimmed.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix("http://") {
        let authority = rest.split('/').next().unwrap_or("");
        let is_loopback = authority == "localhost"
            || authority.starts_with("localhost:")
            || authority == "127.0.0.1"
            || authority.starts_with("127.0.0.1:")
            || authority == "[::1]"
            || authority.starts_with("[::1]:");
        if is_loopback {
            return Ok(trimmed.to_string());
        }
        return Err("relay URL must use https:// (plain http:// is allowed only for localhost/127.0.0.1)".into());
    }
    Err("relay URL must start with https://".into())
}

/// OS keychain entry for the relay bearer token (never written to logs or views).
#[derive(Clone, Copy, Debug, Default)]
pub struct RelayKeychain;

impl RelayKeychain {
    fn entry() -> Result<keyring::Entry, String> {
        keyring::Entry::store_status().as_ref().map_err(|e| format!("no keychain on this system: {e}"))?;
        keyring::Entry::new(KEYCHAIN_SERVICE, RELAY_KEYCHAIN_ACCOUNT).map_err(|e| e.to_string())
    }

    /// Load the saved relay bearer token, if any.
    ///
    /// # Errors
    /// When the OS keychain cannot be accessed.
    pub fn load() -> Result<Option<String>, String> {
        match Self::entry()?.get_password() {
            Ok(tok) => {
                let t = tok.trim().to_string();
                Ok((!t.is_empty()).then_some(t))
            }
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Save the relay bearer token in the OS keychain.
    ///
    /// # Errors
    /// When the OS keychain cannot be written.
    pub fn save(token: &str) -> Result<(), String> {
        Self::entry()?.set_password(token.trim()).map_err(|e| e.to_string())
    }

    /// Remove any saved relay bearer token. Already absent is success.
    ///
    /// # Errors
    /// When the OS keychain cannot be updated.
    pub fn forget() -> Result<(), String> {
        match Self::entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

enum WatchMsg {
    ChannelReady { base_url: String, channel_id: String, stream_token: String },
    Conversations(Vec<String>),
}

/// Native background SSE client implementing [`RelayFeed`].
pub struct NativeRelayFeed {
    rx: Receiver<RelayInput>,
    watch_tx: Sender<WatchMsg>,
    stop: Arc<AtomicBool>,
}

impl NativeRelayFeed {
    /// Start connecting to `config` on a dedicated background thread.
    pub fn connect(config: RelayClientConfig) -> Self {
        Self::connect_with_wake(config, None)
    }

    /// Start connecting to `config`, invoking `wake` whenever a live relay event arrives so the
    /// UI can repaint immediately instead of waiting for an idle timer.
    pub fn connect_with_wake(config: RelayClientConfig, wake: Option<WakeCallback>) -> Self {
        let (tx, rx) = channel::<RelayInput>();
        let (watch_tx, watch_rx) = channel::<WatchMsg>();
        let stop = Arc::new(AtomicBool::new(false));
        let https_only = config.url.trim().starts_with("https://");
        let thread_stop = Arc::clone(&stop);
        let loop_watch_tx = watch_tx.clone();
        let _ = std::thread::Builder::new().name("hallway-relay-sse".into()).spawn(move || {
            run_relay_loop(config, tx, loop_watch_tx, wake, thread_stop);
        });
        let watch_stop = Arc::clone(&stop);
        let _ = std::thread::Builder::new().name("hallway-relay-watch".into()).spawn(move || {
            run_watch_loop(https_only, watch_rx, watch_stop);
        });
        Self { rx, watch_tx, stop }
    }
}

impl Drop for NativeRelayFeed {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl RelayFeed for NativeRelayFeed {
    fn poll(&mut self) -> Vec<RelayInput> {
        self.rx.try_iter().collect()
    }

    fn set_watched(&mut self, conversations: Vec<String>) {
        let _ = self.watch_tx.send(WatchMsg::Conversations(conversations));
    }
}

fn notify_wake(wake: &Option<WakeCallback>) {
    if let Some(cb) = wake {
        cb();
    }
}

fn run_watch_loop(https_only: bool, rx: Receiver<WatchMsg>, stop: Arc<AtomicBool>) {
    let agent = control_agent(https_only);
    let mut target: Option<(String, String, String)> = None;
    let mut conversations: Vec<String> = Vec::new();
    while let Ok(msg) = rx.recv() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match msg {
            WatchMsg::ChannelReady { base_url, channel_id, stream_token } => {
                target = Some((base_url, channel_id, stream_token));
            }
            WatchMsg::Conversations(list) => {
                conversations = list;
            }
        }
        // Coalesce any queued updates before issuing the PUT.
        while let Ok(more) = rx.try_recv() {
            match more {
                WatchMsg::ChannelReady { base_url, channel_id, stream_token } => {
                    target = Some((base_url, channel_id, stream_token));
                }
                WatchMsg::Conversations(list) => {
                    conversations = list;
                }
            }
        }
        if let Some((base_url, channel_id, stream_token)) = &target
            && !conversations.is_empty()
        {
            let url = format!("{base_url}/v1/channels/{channel_id}/watch");
            let body = WatchConversationsRequest { conversations: conversations.clone() };
            if let Ok(json) = serde_json::to_string(&body) {
                let _ = agent
                    .put(&url)
                    .header("Authorization", format!("Bearer {stream_token}"))
                    .header("Content-Type", "application/json")
                    .send(json.as_bytes());
            }
        }
    }
}

fn control_agent(https_only: bool) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .https_only(https_only)
        .max_redirects(0)
        .user_agent(concat!("hallway/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn stream_agent(https_only: bool) -> ureq::Agent {
    // No global or whole-body timeout on SSE streams; per-read timeout (40s) detects dead or
    // half-open TCP sockets (e.g. after host sleep) since hallway-relay sends `: keepalive`
    // every 25s, while keeping healthy long-lived streams open indefinitely.
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(20)))
        .timeout_per_read(Some(Duration::from_secs(40)))
        .http_status_as_error(false)
        .https_only(https_only)
        .max_redirects(0)
        .user_agent(concat!("hallway/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn run_relay_loop(config: RelayClientConfig, tx: Sender<RelayInput>, watch_tx: Sender<WatchMsg>, wake: Option<WakeCallback>, stop: Arc<AtomicBool>) {
    let base_url = match validate_relay_url(&config.url) {
        Ok(u) => u,
        Err(reason) => {
            let _ = tx.send(RelayInput::Reconnecting { reason });
            let _ = tx.send(RelayInput::Disconnected);
            notify_wake(&wake);
            return;
        }
    };
    let https_only = base_url.starts_with("https://");
    let ctrl = control_agent(https_only);
    let sse_client = stream_agent(https_only);
    let mut backoff_secs: u64 = 1;
    let mut active_channel: Option<CreateChannelResponse> = None;
    let mut last_event_id: Option<String> = None;

    while !stop.load(Ordering::Relaxed) {
        let channel = match active_channel.as_ref() {
            Some(c) => c.clone(),
            None => match register_channel(&ctrl, &base_url, config.token.as_deref()) {
                Ok(created) => {
                    last_event_id = None;
                    if created.org_fanout {
                        let _ = watch_tx.send(WatchMsg::ChannelReady {
                            base_url: base_url.clone(),
                            channel_id: created.channel_id.to_string(),
                            stream_token: created.stream_token.clone(),
                        });
                    }
                    let _ = tx.send(RelayInput::Ready { hook_url: created.hook_url.clone(), org_fanout: created.org_fanout });
                    notify_wake(&wake);
                    active_channel = Some(created.clone());
                    created
                }
                Err(reason) => {
                    let _ = tx.send(RelayInput::Reconnecting { reason });
                    notify_wake(&wake);
                    sleep_with_stop(&stop, Duration::from_secs(backoff_secs));
                    backoff_secs = (backoff_secs * 2).min(30);
                    continue;
                }
            },
        };

        let stream_url = resolve_stream_url(&base_url, &channel.stream_url);
        let outcome = run_sse_stream(&sse_client, &stream_url, &channel.stream_token, last_event_id.as_deref(), &tx, &wake, &stop);
        match outcome {
            StreamOutcome::Stopped => break,
            StreamOutcome::Reconnect => {
                backoff_secs = 1;
            }
            StreamOutcome::ChannelGone { reason } => {
                active_channel = None;
                last_event_id = None;
                let _ = tx.send(RelayInput::Reconnecting { reason });
                notify_wake(&wake);
                sleep_with_stop(&stop, Duration::from_secs(backoff_secs));
                backoff_secs = (backoff_secs * 2).min(30);
            }
            StreamOutcome::Error { reason, seen_id } => {
                if let Some(id) = seen_id {
                    last_event_id = Some(id);
                }
                let _ = tx.send(RelayInput::Reconnecting { reason });
                notify_wake(&wake);
                sleep_with_stop(&stop, Duration::from_secs(backoff_secs));
                backoff_secs = (backoff_secs * 2).min(30);
            }
        }
    }

    // Best-effort cleanup of our registered channel on exit.
    if let Some(ch) = active_channel {
        let del_url = format!("{base_url}/v1/channels/{}", ch.channel_id);
        let _ = ctrl.delete(&del_url).header("Authorization", format!("Bearer {}", ch.stream_token)).call();
    }
    let _ = tx.send(RelayInput::Disconnected);
}

fn register_channel(agent: &ureq::Agent, base_url: &str, token: Option<&str>) -> Result<CreateChannelResponse, String> {
    let url = format!("{base_url}/v1/channels");
    let mut req = agent.post(&url).header("Content-Type", "application/json");
    if let Some(tok) = token.map(str::trim).filter(|s| !s.is_empty()) {
        req = req.header("Authorization", format!("Bearer {tok}"));
    }
    let mut resp = req.send("{}").map_err(|e| format!("relay unreachable: {e}"))?;
    let status = resp.status().as_u16();
    if status == 401 || status == 403 {
        return Err("relay rejected bearer token (HTTP 401)".into());
    }
    if !(200..300).contains(&status) {
        return Err(format!("relay returned HTTP {status} when registering channel"));
    }
    let body = resp.body_mut().with_config().limit(64 * 1024).read_to_vec().map_err(|e| e.to_string())?;
    serde_json::from_slice(&body).map_err(|e| format!("unexpected relay answer: {e}"))
}

enum StreamOutcome {
    Stopped,
    Reconnect,
    ChannelGone { reason: String },
    Error { reason: String, seen_id: Option<String> },
}

fn run_sse_stream(
    agent: &ureq::Agent,
    stream_url: &str,
    stream_token: &str,
    last_event_id: Option<&str>,
    tx: &Sender<RelayInput>,
    wake: &Option<WakeCallback>,
    stop: &Arc<AtomicBool>,
) -> StreamOutcome {
    let mut req = agent.get(stream_url).header("Authorization", format!("Bearer {stream_token}")).header("Accept", "text/event-stream");
    if let Some(id) = last_event_id {
        req = req.header("Last-Event-ID", id);
    }
    let mut resp = match req.call() {
        Ok(r) => r,
        Err(e) => return StreamOutcome::Error { reason: format!("SSE connect failed: {e}"), seen_id: last_event_id.map(str::to_string) },
    };
    let status = resp.status().as_u16();
    if status == 404 || status == 401 {
        return StreamOutcome::ChannelGone { reason: format!("relay channel expired (HTTP {status})") };
    }
    if !(200..300).contains(&status) {
        return StreamOutcome::Error { reason: format!("relay stream returned HTTP {status}"), seen_id: last_event_id.map(str::to_string) };
    }

    let mut reader = resp.body_mut().as_reader();
    let mut parser = SseParser::default();
    let mut buf = [0u8; 8192];
    let mut seen_id = last_event_id.map(str::to_string);

    loop {
        if stop.load(Ordering::Relaxed) {
            return StreamOutcome::Stopped;
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => return StreamOutcome::Error { reason: "relay closed SSE stream".into(), seen_id },
            Ok(n) => n,
            Err(e) => return StreamOutcome::Error { reason: format!("SSE read error: {e}"), seen_id },
        };
        let frames = match parser.feed(&buf[..n]) {
            Ok(f) => f,
            Err(e) => return StreamOutcome::Error { reason: e.to_string(), seen_id },
        };
        for frame in frames {
            if let Some(outcome) = dispatch_frame(frame, tx, wake, &mut seen_id) {
                return outcome;
            }
        }
    }
}

fn dispatch_frame(frame: SseFrame, tx: &Sender<RelayInput>, wake: &Option<WakeCallback>, seen_id: &mut Option<String>) -> Option<StreamOutcome> {
    if let Some(id) = frame.id {
        *seen_id = Some(id);
    }
    match frame.event.as_deref().unwrap_or("notification") {
        "notification" => {
            if tx.send(RelayInput::Notification { payload: frame.data }).is_err() {
                return Some(StreamOutcome::Stopped);
            }
            notify_wake(wake);
        }
        "poke" => {
            if let Ok(poke) = serde_json::from_str::<PokePayload>(&frame.data) {
                if tx.send(RelayInput::Poke { conversation: poke.conversation, change_type: poke.change_type }).is_err() {
                    return Some(StreamOutcome::Stopped);
                }
                notify_wake(wake);
            }
        }
        "resync" => {
            let reason =
                serde_json::from_str::<hallway_relay_protocol::ResyncPayload>(&frame.data).map(|r| r.reason).unwrap_or_else(|_| "resync".into());
            if tx.send(RelayInput::Resync { reason }).is_err() {
                return Some(StreamOutcome::Stopped);
            }
            notify_wake(wake);
        }
        "reconnect" => return Some(StreamOutcome::Reconnect),
        _ => {}
    }
    None
}

fn resolve_stream_url(base_url: &str, stream_url: &str) -> String {
    if stream_url.starts_with("https://") || stream_url.starts_with("http://") { stream_url.to_string() } else { format!("{base_url}{stream_url}") }
}

fn sleep_with_stop(stop: &AtomicBool, total: Duration) {
    let step = Duration::from_millis(200);
    let mut remaining = total;
    while !remaining.is_zero() && !stop.load(Ordering::Relaxed) {
        let nap = remaining.min(step);
        std::thread::sleep(nap);
        remaining = remaining.saturating_sub(nap);
    }
}

#[cfg(test)]
mod tests {
    use super::validate_relay_url;

    #[test]
    fn relay_url_validation_requires_https_except_loopback() {
        assert_eq!(validate_relay_url("https://relay.example.com/"), Ok("https://relay.example.com".into()));
        assert_eq!(validate_relay_url("http://127.0.0.1:8080/"), Ok("http://127.0.0.1:8080".into()));
        assert_eq!(validate_relay_url("http://localhost:8080"), Ok("http://localhost:8080".into()));
        assert!(validate_relay_url("http://relay.example.com").is_err());
        assert!(validate_relay_url("ftp://relay.example.com").is_err());
        assert!(validate_relay_url("").is_err());
    }
}
