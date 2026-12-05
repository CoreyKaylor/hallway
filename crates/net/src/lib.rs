//! The desktop side of the network.
//!
//! - [`Https`]: a [`Transport`] that runs requests on worker threads, so the app's loop never
//!   waits on the network.
//! - [`SystemClock`], [`local_offset_minutes`].
//! - [`MicrosoftOnly`]: the [`Network`] that lets requests reach Microsoft's sign-in and
//!   Graph hosts and nothing else.
//! - [`Keychain`]: tokens in the operating system's keychain. Never in a file.
//! - [`sign_in_device_code`] and [`sign_in_browser`]: the two sign-in flows, run to the end.
//! - [`graph_provider`]: a signed-in [`GraphProvider`] with all of the above.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod previews;
mod relay;
mod signin;

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use hallway_auth::{Config, Tokens};
use hallway_graph::GraphProvider;
use hallway_http::{Method, Request, Response, Ticket, Transport};
use hallway_model::Clock;
use hallway_provider::{Network, Provider};

pub use previews::{WEB_IMAGE_PREFIX, WebPreviewProvider, check_public_url, is_public_ip, parse_html, resolve_url};
pub use relay::{NativeRelayFeed, RelayClientConfig, RelayKeychain, WakeCallback, validate_relay_url};
pub use signin::{SignIn, SignInHandle, SignInUpdate, open_browser, open_url, sign_in_browser, sign_in_device_code};

/// Longest answer read, in bytes.
const MAX_BODY: u64 = 32 << 20;
/// Requests at once.
const WORKERS: usize = 4;

/// The time now, from the operating system.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// The local time zone's offset from UTC now, in minutes.
pub fn local_offset_minutes() -> i32 {
    chrono::Local::now().offset().local_minus_utc() / 60
}

/// The allowlist lives with the Graph provider, so the web build uses the same one.
pub use hallway_graph::{ALLOWED_HOSTS, MicrosoftOnly};

type Job = (Ticket, Request);
type Answer = (Ticket, Result<Response, String>);

/// HTTPS on worker threads. Requests queue; answers wait in a channel for [`Transport::poll`].
pub struct Https {
    jobs: Sender<Job>,
    answers: Receiver<Answer>,
}

impl Https {
    pub fn new() -> Self {
        let (jobs, job_rx) = channel::<Job>();
        let (answer_tx, answers) = channel::<Answer>();
        let job_rx = Arc::new(Mutex::new(job_rx));
        let agent = agent();
        for _ in 0..WORKERS {
            let rx = Arc::clone(&job_rx);
            let tx = answer_tx.clone();
            let agent = agent.clone();
            std::thread::spawn(move || {
                loop {
                    let job = match rx.lock() {
                        Ok(r) => r.recv(),
                        Err(_) => return,
                    };
                    let Ok((ticket, request)) = job else { return };
                    if tx.send((ticket, fetch_with(&agent, &request))).is_err() {
                        return;
                    }
                }
            });
        }
        Self { jobs, answers }
    }
}

impl Default for Https {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for Https {
    fn send(&mut self, ticket: Ticket, request: Request) {
        // The workers only stop when this transport is dropped.
        let _ = self.jobs.send((ticket, request));
    }

    fn poll(&mut self) -> Vec<(Ticket, Result<Response, String>)> {
        self.answers.try_iter().collect()
    }
}

/// One request, waited for. For sign-in, before there is a loop to poll from.
///
/// # Errors
/// When the server could not be reached; an HTTP error status is an answer, not an error.
pub fn fetch(request: &Request) -> Result<Response, String> {
    MicrosoftOnly.allow(request.host()).map_err(|e| e.to_string())?;
    fetch_with(&agent(), request)
}

/// The HTTP client: HTTPS only, and no redirects followed, so an answer can only come from the
/// host the allowlist checked.
fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .http_status_as_error(false)
        .https_only(true)
        .max_redirects(0)
        .user_agent(concat!("hallway/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn fetch_with(agent: &ureq::Agent, request: &Request) -> Result<Response, String> {
    if !request.url.starts_with("https://") {
        return Err(format!("refused: {} is not an https address", request.host()));
    }
    let answer = match request.method {
        Method::Get | Method::Delete => {
            let mut b = if request.method == Method::Get { agent.get(&request.url) } else { agent.delete(&request.url) };
            for (n, v) in &request.headers {
                b = b.header(n.as_str(), v.as_str());
            }
            b.call()
        }
        Method::Post | Method::Patch | Method::Put => {
            let mut b = match request.method {
                Method::Post => agent.post(&request.url),
                Method::Put => agent.put(&request.url),
                _ => agent.patch(&request.url),
            };
            for (n, v) in &request.headers {
                b = b.header(n.as_str(), v.as_str());
            }
            b.send(request.body.as_deref().unwrap_or_default())
        }
    };
    let mut response = answer.map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let headers = response.headers().iter().map(|(n, v)| (n.as_str().to_string(), v.to_str().unwrap_or_default().to_string())).collect();
    let body = response.body_mut().with_config().limit(MAX_BODY).read_to_vec().map_err(|e| e.to_string())?;
    Ok(Response { status, headers, body })
}

/// 32 bytes from the operating system's random source.
///
/// # Errors
/// When the operating system has none to give.
pub fn random32() -> Result<[u8; 32], String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| e.to_string())?;
    Ok(b)
}

/// The keychain entry's service name.
pub const KEYCHAIN_SERVICE: &str = "hallway";

/// Tokens in the operating system's keychain (macOS Keychain, Windows Credential Manager, the
/// Secret Service on Linux), one entry per client id and tenant. Where there is no keychain,
/// signing in fails: nothing is written to a file.
#[derive(Clone, Debug)]
pub struct Keychain {
    account: String,
}

impl Keychain {
    pub fn for_config(config: &Config) -> Self {
        Self::for_profile("default", config)
    }

    /// Keychain entry scoped to an account profile so multiple accounts can share the built-in
    /// client id without overwriting one another's tokens. The `"default"` profile uses the
    /// legacy `graph:{client_id}:{tenant}` key for backwards compatibility with existing CLI logins.
    pub fn for_profile(profile_id: &str, config: &Config) -> Self {
        let trimmed = profile_id.trim();
        let account = if trimmed.is_empty() || trimmed == "default" {
            format!("graph:{}:{}", config.client_id, config.tenant)
        } else {
            format!("graph:{trimmed}:{}:{}", config.client_id, config.tenant)
        };
        Self { account }
    }

    fn entry(&self) -> Result<keyring::Entry, String> {
        keyring::Entry::store_status().as_ref().map_err(|e| format!("no keychain on this system: {e}"))?;
        keyring::Entry::new(KEYCHAIN_SERVICE, &self.account).map_err(|e| e.to_string())
    }

    /// The saved tokens, if any.
    ///
    /// # Errors
    /// When the keychain cannot be read.
    pub fn load(&self) -> Result<Option<Tokens>, String> {
        match self.entry()?.get_password() {
            Ok(text) => serde_json::from_str(&text).map(Some).map_err(|e| format!("saved sign-in is unreadable: {e}")),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    /// # Errors
    /// When the keychain cannot be written.
    pub fn save(&self, tokens: &Tokens) -> Result<(), String> {
        let text = serde_json::to_string(tokens).map_err(|e| e.to_string())?;
        self.entry()?.set_password(&text).map_err(|e| e.to_string())
    }

    /// Forget the saved tokens. Already gone is success.
    ///
    /// # Errors
    /// When the keychain cannot be written.
    pub fn forget(&self) -> Result<(), String> {
        match self.entry()?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// A Graph provider signed in with the keychain's tokens, renewed tokens saved back.
///
/// # Errors
/// When there are no saved tokens (sign in first) or the keychain cannot be read.
pub fn graph_provider(config: Config) -> Result<GraphProvider, String> {
    graph_provider_for_profile("default", config)
}

/// Like [`graph_provider`], scoped to a named account profile.
///
/// # Errors
/// When there are no saved tokens for `profile_id` or the keychain cannot be read.
pub fn graph_provider_for_profile(profile_id: &str, config: Config) -> Result<GraphProvider, String> {
    let keychain = Keychain::for_profile(profile_id, &config);
    let tokens = keychain.load()?.ok_or("not signed in: sign in through Hallway or run `hallway-cli login`")?;
    Ok(graph_provider_with_tokens(profile_id, config, tokens))
}

/// Build a live [`GraphProvider`] from freshly acquired `tokens`, saving renewals to the OS
/// keychain entry for `(profile_id, config)`.
pub fn graph_provider_with_tokens(profile_id: &str, config: Config, tokens: Tokens) -> GraphProvider {
    graph_provider_with_relay(profile_id, config, tokens, None)
}

/// Build a live [`GraphProvider`] optionally attached to a self-hosted `hallway-relay` SSE stream
/// for sub-second push updates with client-side E2E decryption.
pub fn graph_provider_with_relay(profile_id: &str, config: Config, tokens: Tokens, relay: Option<RelayClientConfig>) -> GraphProvider {
    graph_provider_with_relay_wake(profile_id, config, tokens, relay, None)
}

/// Like [`graph_provider_with_relay`], with an optional UI wakeup callback invoked whenever a live
/// relay event arrives so the front-end can repaint immediately.
pub fn graph_provider_with_relay_wake(
    profile_id: &str,
    config: Config,
    tokens: Tokens,
    relay: Option<RelayClientConfig>,
    wake: Option<WakeCallback>,
) -> GraphProvider {
    let sink = Keychain::for_profile(profile_id, &config);
    let on_tokens = Box::new(move |t: Option<&Tokens>| {
        // A failed save costs a sign-in next time, nothing now.
        let _ = match t {
            Some(t) => sink.save(t),
            None => sink.forget(),
        };
    });
    let provider = GraphProvider::new(config, Some(tokens), on_tokens, Box::new(Https::new()), Box::new(MicrosoftOnly), Box::new(SystemClock));
    match relay {
        Some(cfg) => {
            if let Ok(seed) = random32() {
                provider.with_relay(Box::new(NativeRelayFeed::connect_with_wake(cfg, wake)), seed)
            } else {
                provider
            }
        }
        None => provider,
    }
}

/// Wrap `provider` so non-Microsoft `https://` links resolve OpenGraph previews and thumbnails
/// through a separate unauthenticated, SSRF-guarded pool (never sending Microsoft tokens outside
/// Microsoft hosts).
pub fn with_web_previews<P: Provider>(provider: P) -> WebPreviewProvider<P> {
    WebPreviewProvider::new(provider)
}
