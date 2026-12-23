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

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use hallway_auth::{Config, Tokens};
use hallway_graph::GraphProvider;
use hallway_http::{Method, Request, Response, Ticket, Transport};
use hallway_model::Clock;
use hallway_provider::{Network, Provider};

pub use hallway_relay_protocol::DEFAULT_RELAY_URL;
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

/// Windows Credential Manager caps `CredentialBlob` at 2560 bytes (`CRED_MAX_CREDENTIAL_BLOB_SIZE`),
/// and `windows-native-keyring-store` encodes passwords as UTF-16LE (2 bytes per UTF-16 code unit).
/// Keeping every entry at or below 2048 UTF-16 bytes (1024 BMP characters) leaves headroom on
/// Windows. On macOS and Linux there is no such cap, and splitting one token across 6–7 separate
/// keychain items causes repeated OS keychain password prompts, so non-Windows stores a single
/// entry while remaining backwards-compatible with reading legacy chunked entries.
const MAX_KEYCHAIN_ENTRY_UTF16_BYTES: usize = 2048;

const PLATFORM_MAX_KEYCHAIN_UTF16_BYTES: Option<usize> = if cfg!(windows) { Some(MAX_KEYCHAIN_ENTRY_UTF16_BYTES) } else { None };

/// Upper bound on chunks so a corrupted manifest cannot loop indefinitely.
const MAX_KEYCHAIN_CHUNKS: usize = 64;

const CHUNK_MANIFEST_FIELD: &str = "hallway_keychain_chunks";

/// Process-local record of whether an account entry was observed to hold a legacy chunk manifest,
/// avoiding an extra keychain read before every write on non-chunked entries.
fn known_manifests() -> &'static Mutex<HashMap<String, Option<ChunkManifest>>> {
    static KNOWN: OnceLock<Mutex<HashMap<String, Option<ChunkManifest>>>> = OnceLock::new();
    KNOWN.get_or_init(|| Mutex::new(HashMap::new()))
}

trait SecretStore {
    fn get(&self, account: &str) -> Result<Option<String>, String>;
    fn set(&self, account: &str, value: &str) -> Result<(), String>;
    fn delete(&self, account: &str) -> Result<bool, String>;
}

struct OsKeyring;

impl OsKeyring {
    fn entry(account: &str) -> Result<keyring::Entry, String> {
        keyring::Entry::store_status().as_ref().map_err(|e| format!("no keychain on this system: {e}"))?;
        keyring::Entry::new(KEYCHAIN_SERVICE, account).map_err(|e| e.to_string())
    }
}

impl SecretStore for OsKeyring {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        match Self::entry(account)?.get_password() {
            Ok(text) => Ok(Some(text)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        Self::entry(account)?.set_password(value).map_err(|e| e.to_string())
    }

    fn delete(&self, account: &str) -> Result<bool, String> {
        match Self::entry(account)?.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    }
}

fn utf16_bytes(text: &str) -> usize {
    text.encode_utf16().count() * 2
}

fn chunk_account(account: &str, index: usize) -> String {
    format!("{account}:chunk:{index}")
}

fn chunk_account_gen(account: &str, gen_id: Option<u64>, index: usize) -> String {
    match gen_id {
        Some(g) => format!("{account}:g{g}:chunk:{index}"),
        None => chunk_account(account, index),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ChunkManifest {
    count: usize,
    gen_id: Option<u64>,
}

fn split_utf16_chunks(text: &str, max_utf16_bytes: usize) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut acc_bytes = 0;
    for (idx, ch) in text.char_indices() {
        let ch_bytes = ch.len_utf16() * 2;
        if acc_bytes > 0 && acc_bytes + ch_bytes > max_utf16_bytes {
            chunks.push(&text[start..idx]);
            start = idx;
            acc_bytes = 0;
        }
        acc_bytes += ch_bytes;
    }
    if start < text.len() {
        chunks.push(&text[start..]);
    }
    chunks
}

fn parse_manifest(text: &str) -> Result<Option<ChunkManifest>, String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return Ok(None);
    };
    let Some(obj) = value.as_object() else {
        return Ok(None);
    };
    if obj.contains_key("access_token") {
        return Ok(None);
    }
    let Some(raw_count) = obj.get(CHUNK_MANIFEST_FIELD) else {
        return Ok(None);
    };
    let Some(count) = raw_count.as_u64().and_then(|n| usize::try_from(n).ok()) else {
        return Err("saved sign-in is unreadable: invalid keychain chunk manifest".into());
    };
    if count == 0 || count > MAX_KEYCHAIN_CHUNKS {
        return Err(format!("saved sign-in is unreadable: invalid keychain chunk count ({count})"));
    }
    let gen_id = match obj.get("gen") {
        None => None,
        Some(v) => Some(v.as_u64().ok_or_else(|| "saved sign-in is unreadable: invalid keychain chunk generation".to_string())?),
    };
    Ok(Some(ChunkManifest { count, gen_id }))
}

/// Tokens in the operating system's keychain (macOS Keychain, Windows Credential Manager, the
/// Secret Service on Linux), scoped per profile, client id and tenant. Payloads that exceed
/// [`MAX_KEYCHAIN_ENTRY_UTF16_BYTES`] are split across numbered chunk entries with a small
/// manifest in the primary entry so they fit within Windows Credential Manager's blob limit.
/// Where there is no keychain, signing in fails: nothing is written to a file.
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

    /// The saved tokens, if any.
    ///
    /// On non-Windows platforms, legacy multi-chunk entries written by earlier versions are
    /// collapsed into a single keychain item in place (best-effort) so future launches only touch
    /// one keychain entry.
    ///
    /// # Errors
    /// When the keychain cannot be read.
    pub fn load(&self) -> Result<Option<Tokens>, String> {
        let (tokens, mut manifest) = self.load_with_manifest(&OsKeyring)?;
        if PLATFORM_MAX_KEYCHAIN_UTF16_BYTES.is_none()
            && manifest.is_some()
            && let Some(ref loaded) = tokens
            && self.save_with_limit(&OsKeyring, loaded, None, Some(manifest)).is_ok()
        {
            manifest = None;
        }
        if let Ok(mut map) = known_manifests().lock() {
            map.insert(self.account.clone(), manifest);
        }
        Ok(tokens)
    }

    /// # Errors
    /// When the keychain cannot be written.
    pub fn save(&self, tokens: &Tokens) -> Result<(), String> {
        let known_old = known_manifests().lock().ok().and_then(|map| map.get(&self.account).copied());
        let new_manifest = self.save_with_limit(&OsKeyring, tokens, PLATFORM_MAX_KEYCHAIN_UTF16_BYTES, known_old)?;
        if let Ok(mut map) = known_manifests().lock() {
            map.insert(self.account.clone(), new_manifest);
        }
        Ok(())
    }

    /// Forget the saved tokens. Already gone is success.
    ///
    /// # Errors
    /// When the keychain cannot be written.
    pub fn forget(&self) -> Result<(), String> {
        let res = self.forget_with(&OsKeyring);
        if res.is_ok()
            && let Ok(mut map) = known_manifests().lock()
        {
            map.insert(self.account.clone(), None);
        }
        res
    }

    fn existing_manifest(&self, store: &dyn SecretStore) -> Option<ChunkManifest> {
        store.get(&self.account).ok().flatten().and_then(|text| parse_manifest(&text).ok().flatten())
    }

    fn delete_chunk_range(&self, store: &dyn SecretStore, gen_id: Option<u64>, start: usize, end: usize) {
        for idx in start..end {
            let _ = store.delete(&chunk_account_gen(&self.account, gen_id, idx));
        }
    }

    #[cfg(test)]
    fn load_with(&self, store: &dyn SecretStore) -> Result<Option<Tokens>, String> {
        self.load_with_manifest(store).map(|(tokens, _)| tokens)
    }

    fn load_with_manifest(&self, store: &dyn SecretStore) -> Result<(Option<Tokens>, Option<ChunkManifest>), String> {
        let Some(primary) = store.get(&self.account)? else {
            return Ok((None, None));
        };
        let manifest = parse_manifest(&primary)?;
        let payload = match manifest {
            None => primary,
            Some(manifest) => {
                let mut combined = String::new();
                for idx in 0..manifest.count {
                    let key = chunk_account_gen(&self.account, manifest.gen_id, idx);
                    let chunk = store
                        .get(&key)?
                        .ok_or_else(|| format!("saved sign-in is incomplete: missing keychain chunk {} of {}", idx + 1, manifest.count))?;
                    combined.push_str(&chunk);
                }
                combined
            }
        };
        let tokens = serde_json::from_str(&payload).map_err(|e| format!("saved sign-in is unreadable: {e}"))?;
        Ok((Some(tokens), manifest))
    }

    fn save_with_limit(
        &self,
        store: &dyn SecretStore,
        tokens: &Tokens,
        max_utf16_bytes: Option<usize>,
        known_old: Option<Option<ChunkManifest>>,
    ) -> Result<Option<ChunkManifest>, String> {
        let text = serde_json::to_string(tokens).map_err(|e| e.to_string())?;
        let old = match known_old {
            Some(cached) => cached,
            None => self.existing_manifest(store),
        };
        if max_utf16_bytes.is_none_or(|limit| utf16_bytes(&text) <= limit) {
            store.set(&self.account, &text)?;
            if let Some(m) = old {
                self.delete_chunk_range(store, m.gen_id, 0, m.count);
            }
            return Ok(None);
        }
        let limit = max_utf16_bytes.unwrap_or(MAX_KEYCHAIN_ENTRY_UTF16_BYTES);
        let chunks = split_utf16_chunks(&text, limit);
        if chunks.len() > MAX_KEYCHAIN_CHUNKS {
            return Err("token payload is too large to store in OS keychain".into());
        }
        // Write the full new payload under a fresh generation before swapping the manifest so a
        // mid-write failure never corrupts the previously saved tokens.
        let next_gen = old.and_then(|m| m.gen_id).unwrap_or(0).wrapping_add(1);
        for (idx, chunk) in chunks.iter().enumerate() {
            if let Err(err) = store.set(&chunk_account_gen(&self.account, Some(next_gen), idx), chunk) {
                self.delete_chunk_range(store, Some(next_gen), 0, idx);
                return Err(err);
            }
        }
        let manifest = serde_json::json!({ CHUNK_MANIFEST_FIELD: chunks.len(), "gen": next_gen }).to_string();
        if let Err(err) = store.set(&self.account, &manifest) {
            self.delete_chunk_range(store, Some(next_gen), 0, chunks.len());
            return Err(err);
        }
        if let Some(m) = old {
            self.delete_chunk_range(store, m.gen_id, 0, m.count);
        }
        Ok(Some(ChunkManifest { count: chunks.len(), gen_id: Some(next_gen) }))
    }

    #[cfg(test)]
    fn save_with(&self, store: &dyn SecretStore, tokens: &Tokens) -> Result<(), String> {
        self.save_with_limit(store, tokens, Some(MAX_KEYCHAIN_ENTRY_UTF16_BYTES), None).map(|_| ())
    }

    fn forget_with(&self, store: &dyn SecretStore) -> Result<(), String> {
        let old = self.existing_manifest(store);
        let mut first_err: Option<String> = None;
        let mut note = |res: Result<bool, String>| {
            if let Err(e) = res
                && first_err.is_none()
            {
                first_err = Some(e);
            }
        };
        if let Some(m) = old {
            for idx in 0..m.count {
                note(store.delete(&chunk_account_gen(&self.account, m.gen_id, idx)));
            }
        }
        // Also sweep any legacy unversioned chunks left over from older versions.
        let legacy_start = old.filter(|m| m.gen_id.is_none()).map_or(0, |m| m.count);
        for idx in legacy_start..MAX_KEYCHAIN_CHUNKS {
            match store.delete(&chunk_account(&self.account, idx)) {
                Ok(false) => break,
                res => note(res),
            }
        }
        note(store.delete(&self.account));
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use chrono::{TimeZone, Utc};
    use hallway_auth::Tokens;

    use super::{Keychain, MAX_KEYCHAIN_CHUNKS, SecretStore, chunk_account_gen, utf16_bytes};

    /// Windows `CRED_MAX_CREDENTIAL_BLOB_SIZE` in bytes.
    const WINDOWS_CRED_MAX_BYTES: usize = 2560;

    struct MemoryStore {
        entries: RefCell<BTreeMap<String, String>>,
        max_utf16_bytes: usize,
        fail_on_set: Option<String>,
        fail_on_delete: Option<String>,
    }

    impl MemoryStore {
        fn windows_limited() -> Self {
            Self { entries: RefCell::new(BTreeMap::new()), max_utf16_bytes: WINDOWS_CRED_MAX_BYTES, fail_on_set: None, fail_on_delete: None }
        }

        fn len(&self) -> usize {
            self.entries.borrow().len()
        }

        fn is_empty(&self) -> bool {
            self.entries.borrow().is_empty()
        }

        fn max_stored_utf16_bytes(&self) -> usize {
            self.entries.borrow().values().map(|v| utf16_bytes(v)).max().unwrap_or(0)
        }
    }

    impl SecretStore for MemoryStore {
        fn get(&self, account: &str) -> Result<Option<String>, String> {
            Ok(self.entries.borrow().get(account).cloned())
        }

        fn set(&self, account: &str, value: &str) -> Result<(), String> {
            if self.fail_on_set.as_deref() == Some(account) {
                return Err("injected keychain write failure".into());
            }
            if utf16_bytes(value) > self.max_utf16_bytes {
                return Err(format!("Value of 'password encoded as UTF-16' is longer than the platform limit of {} bytes", self.max_utf16_bytes));
            }
            self.entries.borrow_mut().insert(account.to_string(), value.to_string());
            Ok(())
        }

        fn delete(&self, account: &str) -> Result<bool, String> {
            if self.fail_on_delete.as_deref() == Some(account) {
                return Err("injected keychain delete failure".into());
            }
            Ok(self.entries.borrow_mut().remove(account).is_some())
        }
    }

    fn sample_tokens(access_len: usize, refresh_len: Option<usize>, scope: &str) -> Tokens {
        let expires_at = Utc.timestamp_opt(1_800_000_000, 0).single().unwrap_or_else(Utc::now);
        Tokens {
            access_token: "a".repeat(access_len),
            refresh_token: refresh_len.map(|n| "r".repeat(n)),
            id_token: None,
            expires_at,
            scope: scope.to_string(),
        }
    }

    fn test_keychain() -> Keychain {
        Keychain { account: "graph:00000000-0000-0000-0000-000000000000:organizations".into() }
    }

    #[test]
    fn large_tokens_chunk_under_windows_limit_and_forget_cleans_all_entries() -> Result<(), String> {
        let store = MemoryStore::windows_limited();
        let keychain = test_keychain();
        let tokens = sample_tokens(2200, Some(1200), "User.Read Chat.ReadWrite ChannelMessage.Read.All offline_access");

        keychain.save_with(&store, &tokens)?;

        assert!(store.len() > 1);
        assert!(store.max_stored_utf16_bytes() <= WINDOWS_CRED_MAX_BYTES);
        assert_eq!(keychain.load_with(&store)?, Some(tokens));

        keychain.forget_with(&store)?;
        assert!(store.is_empty());
        assert_eq!(keychain.load_with(&store)?, None);
        Ok(())
    }

    #[test]
    fn small_and_legacy_entries_work_and_stale_chunks_are_removed_on_shrink() -> Result<(), String> {
        let store = MemoryStore::windows_limited();
        let keychain = test_keychain();

        // Simulate a legacy unchunked entry written directly to the primary account.
        let legacy = sample_tokens(120, Some(80), "User.Read");
        let legacy_json = serde_json::to_string(&legacy).map_err(|e| e.to_string())?;
        store.set(&keychain.account, &legacy_json)?;
        assert_eq!(keychain.load_with(&store)?, Some(legacy.clone()));

        // Grow into a large chunked payload.
        let huge = sample_tokens(3000, Some(1800), "User.Read Chat.ReadWrite");
        keychain.save_with(&store, &huge)?;
        let huge_entries = store.len();
        assert!(huge_entries > 3);
        assert_eq!(keychain.load_with(&store)?, Some(huge));

        // Shrink to a smaller chunked payload; trailing chunks must be deleted.
        let medium = sample_tokens(1200, Some(400), "User.Read");
        keychain.save_with(&store, &medium)?;
        assert!(store.len() < huge_entries);
        assert!(store.len() > 1);
        assert_eq!(keychain.load_with(&store)?, Some(medium));

        // Shrink back to a single-entry payload; all chunk entries must be deleted.
        keychain.save_with(&store, &legacy)?;
        assert_eq!(store.len(), 1);
        assert_eq!(keychain.load_with(&store)?, Some(legacy));
        Ok(())
    }

    #[test]
    fn astral_utf16_characters_split_safely_within_limit() -> Result<(), String> {
        let store = MemoryStore::windows_limited();
        let keychain = test_keychain();
        // Each emoji is 2 UTF-16 code units (4 UTF-16 bytes); 600 of them = 2400 UTF-16 bytes.
        let scope = "🔑".repeat(600);
        let tokens = sample_tokens(500, Some(300), &scope);

        keychain.save_with(&store, &tokens)?;
        assert!(store.max_stored_utf16_bytes() <= WINDOWS_CRED_MAX_BYTES);
        assert_eq!(keychain.load_with(&store)?, Some(tokens));
        Ok(())
    }

    #[test]
    fn missing_chunk_bad_manifest_and_partial_write_errors_are_reported_cleanly() -> Result<(), String> {
        let store = MemoryStore::windows_limited();
        let keychain = test_keychain();
        let large = sample_tokens(2200, Some(1200), "User.Read");

        // Fresh save failing on chunk 1 leaves no manifest or orphan chunks.
        let failing_store = MemoryStore {
            entries: RefCell::new(BTreeMap::new()),
            max_utf16_bytes: WINDOWS_CRED_MAX_BYTES,
            fail_on_set: Some(chunk_account_gen(&keychain.account, Some(1), 1)),
            fail_on_delete: None,
        };
        assert!(keychain.save_with(&failing_store, &large).is_err());
        assert!(failing_store.is_empty());

        // Overwrite failing mid-way (chunk 1 of gen 2) must leave gen 1 completely intact.
        keychain.save_with(&store, &large)?;
        let renewed = sample_tokens(2400, Some(1300), "User.Read Chat.ReadWrite");
        let mid_fail = MemoryStore {
            entries: RefCell::new(store.entries.borrow().clone()),
            max_utf16_bytes: WINDOWS_CRED_MAX_BYTES,
            fail_on_set: Some(chunk_account_gen(&keychain.account, Some(2), 1)),
            fail_on_delete: None,
        };
        assert!(keychain.save_with(&mid_fail, &renewed).is_err());
        assert_eq!(keychain.load_with(&mid_fail)?, Some(large.clone()), "existing tokens stay intact after partial overwrite");
        assert_eq!(mid_fail.len(), store.len(), "failed generation chunks were rolled back");

        // Missing chunk surfaces an error instead of pretending the user is signed out.
        store.delete(&chunk_account_gen(&keychain.account, Some(1), 1))?;
        assert!(keychain.load_with(&store).is_err());

        // forget_with continues deleting remaining chunks + primary even when one chunk delete fails.
        let forget_store = MemoryStore::windows_limited();
        keychain.save_with(&forget_store, &large)?;
        let forget_fail = MemoryStore {
            entries: RefCell::new(forget_store.entries.borrow().clone()),
            max_utf16_bytes: WINDOWS_CRED_MAX_BYTES,
            fail_on_set: None,
            fail_on_delete: Some(chunk_account_gen(&keychain.account, Some(1), 0)),
        };
        assert!(keychain.forget_with(&forget_fail).is_err());
        assert_eq!(forget_fail.len(), 1, "every entry except the one failing chunk was deleted");

        // Invalid chunk count in manifest is rejected.
        store.set(&keychain.account, &serde_json::json!({ "hallway_keychain_chunks": MAX_KEYCHAIN_CHUNKS + 1 }).to_string())?;
        assert!(keychain.load_with(&store).is_err());
        store.set(&keychain.account, r#"{"hallway_keychain_chunks":0}"#)?;
        assert!(keychain.load_with(&store).is_err());
        Ok(())
    }

    #[test]
    fn unchunked_platform_stores_large_tokens_in_one_entry_and_migrates_legacy_chunks() -> Result<(), String> {
        let store = MemoryStore { entries: RefCell::new(BTreeMap::new()), max_utf16_bytes: usize::MAX, fail_on_set: None, fail_on_delete: None };
        let keychain = test_keychain();
        let large = sample_tokens(2800, Some(1600), "User.Read Chat.ReadWrite offline_access openid");

        // Fresh save without chunk limit writes a single entry (no chunk items).
        let manifest = keychain.save_with_limit(&store, &large, None, Some(None))?;
        assert!(manifest.is_none());
        assert_eq!(store.len(), 1);
        assert_eq!(keychain.load_with(&store)?, Some(large.clone()));

        // Existing legacy chunked entries still load and collapse into 1 entry on next save.
        let legacy_store =
            MemoryStore { entries: RefCell::new(BTreeMap::new()), max_utf16_bytes: usize::MAX, fail_on_set: None, fail_on_delete: None };
        keychain.save_with(&legacy_store, &large)?;
        assert!(legacy_store.len() > 2);
        let (loaded, old_manifest) = keychain.load_with_manifest(&legacy_store)?;
        assert_eq!(loaded, Some(large.clone()));
        assert!(old_manifest.is_some());

        let migrated = keychain.save_with_limit(&legacy_store, &large, None, Some(old_manifest))?;
        assert!(migrated.is_none());
        assert_eq!(legacy_store.len(), 1, "legacy chunks cleaned up after single-entry migration");
        assert_eq!(keychain.load_with(&legacy_store)?, Some(large));
        Ok(())
    }
}
