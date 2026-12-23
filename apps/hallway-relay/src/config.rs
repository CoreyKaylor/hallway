//! 12-factor CLI & environment configuration for `hallway-relay`.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use clap::Parser;
use hallway_relay_protocol::wire::MAX_WEBHOOK_BYTES;
use hallway_relay_protocol::{HookSecret, KeyRing, SIGNING_KEYS_URL, parse_secret};
use sha2::{Digest, Sha256};

const MIN_CHANNEL_TTL_SECS: u64 = 60;
const MAX_CHANNEL_TTL_SECS: u64 = 7 * 24 * 3600;
const MIN_GRAPH_SUB_TTL_MINS: u64 = 15;
const MAX_GRAPH_SUB_TTL_MINS: u64 = 4200;
const DEFAULT_GRAPH_BASE_URL: &str = "https://graph.microsoft.com/v1.0";
/// Hallway's built-in multi-tenant public client ID, accepted alongside `RELAY_CLIENT_ID` when
/// `RELAY_ALLOWED_CLIENT_IDS` is not explicitly restricted.
const BUILT_IN_HALLWAY_CLIENT_ID: &str = "4723e714-8e6b-4f5b-bd99-78215015d82c";

/// CLI arguments (every option can also be supplied via `RELAY_*` environment variables).
#[derive(Parser, Debug, Clone)]
#[command(name = "hallway-relay", version, about = "Zero-knowledge Microsoft Graph webhook-to-SSE relay for Hallway")]
pub struct RelayArgs {
    /// Socket address to listen on for HTTP/SSE and Graph webhook requests.
    #[arg(long, env = "RELAY_LISTEN", default_value = "0.0.0.0:8080")]
    pub listen: SocketAddr,

    /// Public base URL Microsoft Graph can reach (e.g. `https://relay.example.com`).
    #[arg(long, env = "RELAY_PUBLIC_URL")]
    pub public_url: Option<String>,

    /// Comma-separated bearer tokens accepted by `POST /v1/channels`.
    #[arg(long, env = "RELAY_TOKENS", value_delimiter = ',')]
    pub tokens: Vec<String>,

    /// Allow unauthenticated channel creation (only safe on private networks or Tailscale).
    #[arg(long, env = "RELAY_ALLOW_UNAUTHENTICATED", default_value_t = false)]
    pub allow_unauthenticated: bool,

    /// Require a valid Microsoft Entra OpenID Connect `id_token` on `POST /v1/channels`
    /// (multi-tenant; verifies signatures against Microsoft's `common` JWKS for
    /// `RELAY_ALLOWED_CLIENT_IDS` and scopes per-user channel quotas to `(tid, oid)`).
    #[arg(long, env = "RELAY_AUTH_ENTRA_OIDC", default_value_t = false)]
    pub auth_entra_oidc: bool,

    /// 32-byte signing secret (64 hex chars or base64) for stateless HMAC hook tokens.
    /// Omit to generate an ephemeral random secret on startup.
    #[arg(long, env = "RELAY_SECRET")]
    pub secret: Option<String>,

    /// Optional previous 32-byte secret accepted during zero-downtime key rotation.
    #[arg(long, env = "RELAY_PREVIOUS_SECRET")]
    pub previous_secret: Option<String>,

    /// Active signing key id (1..=255).
    #[arg(long, env = "RELAY_KEY_ID", default_value_t = 1)]
    pub key_id: u8,

    /// Previous signing key id when `RELAY_PREVIOUS_SECRET` is set.
    #[arg(long, env = "RELAY_PREVIOUS_KEY_ID", default_value_t = 0)]
    pub previous_key_id: u8,

    /// Hard cap on simultaneously registered channels.
    #[arg(long, env = "RELAY_MAX_CHANNELS", default_value_t = 100_000)]
    pub max_channels: usize,

    /// Maximum simultaneously registered channels per bearer token.
    #[arg(long, env = "RELAY_MAX_CHANNELS_PER_TOKEN", default_value_t = 100)]
    pub max_channels_per_token: usize,

    /// Hard cap on simultaneous TCP connections accepted by the listener.
    #[arg(long, env = "RELAY_MAX_CONNECTIONS", default_value_t = 4096)]
    pub max_connections: usize,

    /// Default channel lifetime in seconds (clamped to 60..=604800).
    #[arg(long, env = "RELAY_CHANNEL_TTL_SECONDS", default_value_t = 86_400)]
    pub channel_ttl_seconds: u64,

    /// Seconds a channel with zero active SSE clients is kept before eviction.
    #[arg(long, env = "RELAY_IDLE_EVICT_SECONDS", default_value_t = 120)]
    pub idle_evict_seconds: u64,

    /// Maximum buffered events per channel for `Last-Event-ID` reconnect replay.
    #[arg(long, env = "RELAY_RING_CAPACITY", default_value_t = 64)]
    pub ring_capacity: usize,

    /// Maximum buffered bytes per channel across its replay ring.
    #[arg(long, env = "RELAY_RING_MAX_BYTES", default_value_t = 512 * 1024)]
    pub ring_max_bytes: usize,

    /// Maximum accepted webhook POST body size in bytes.
    #[arg(long, env = "RELAY_MAX_BODY_BYTES", default_value_t = MAX_WEBHOOK_BYTES)]
    pub max_body_bytes: usize,

    /// Sustained webhooks per minute allowed per channel before returning HTTP 429.
    #[arg(long, env = "RELAY_HOOK_RATE_PER_MIN", default_value_t = 600)]
    pub hook_rate_per_min: u32,

    /// Burst capacity for per-channel webhook rate limiting.
    #[arg(long, env = "RELAY_HOOK_BURST", default_value_t = 120)]
    pub hook_burst: u32,

    /// SSE keepalive comment interval in seconds.
    #[arg(long, env = "RELAY_KEEPALIVE_SECONDS", default_value_t = 25)]
    pub keepalive_seconds: u64,

    /// Comma-separated CORS `Access-Control-Allow-Origin` values (or `*`) for browser web clients.
    #[arg(long, env = "RELAY_CORS_ORIGINS", value_delimiter = ',')]
    pub cors_origins: Vec<String>,

    /// Optional internal bind address for Prometheus `/metrics` (e.g. `127.0.0.1:9090`).
    #[arg(long, env = "RELAY_METRICS_ADDR")]
    pub metrics_addr: Option<SocketAddr>,

    /// Optional PEM certificate chain for native TLS termination via `rustls`.
    #[arg(long, env = "RELAY_TLS_CERT")]
    pub tls_cert: Option<PathBuf>,

    /// Optional PEM private key for native TLS termination via `rustls`.
    #[arg(long, env = "RELAY_TLS_KEY")]
    pub tls_key: Option<PathBuf>,

    /// Microsoft Entra tenant ID for org-wide fan-out subscriptions (`/chats/getAllMessages` and
    /// `/teams/getAllMessages` with `includeResourceData: false`). Requires `--client-id` and
    /// `--client-secret` with admin-consented `Chat.Read.All` and `ChannelMessage.Read.All`.
    #[arg(long, env = "RELAY_TENANT_ID")]
    pub tenant_id: Option<String>,

    /// Microsoft Entra application (client) ID for org-wide fan-out subscriptions.
    #[arg(long, env = "RELAY_CLIENT_ID")]
    pub client_id: Option<String>,

    /// Microsoft Entra client secret for org-wide fan-out subscriptions (never logged).
    #[arg(long, env = "RELAY_CLIENT_SECRET")]
    pub client_secret: Option<String>,

    /// Lifetime in minutes requested for org-wide Graph subscriptions (15..=4200; use 60 for dev).
    #[arg(long, env = "RELAY_GRAPH_SUB_TTL_MINUTES", default_value_t = 1440)]
    pub graph_sub_ttl_minutes: u64,

    /// Maximum number of watched conversation IDs a single client channel may register.
    #[arg(long, env = "RELAY_MAX_WATCHED_PER_CHANNEL", default_value_t = 500)]
    pub max_watched_per_channel: usize,

    /// Comma-separated Entra client application IDs whose OIDC `id_token` audiences are accepted
    /// in org fan-out or Entra OIDC auth mode. Defaults to `RELAY_CLIENT_ID` (if set) plus
    /// Hallway's built-in client ID.
    #[arg(long, env = "RELAY_ALLOWED_CLIENT_IDS", value_delimiter = ',')]
    pub allowed_client_ids: Vec<String>,
}

/// Optional multi-tenant Microsoft Entra OpenID Connect authentication for `POST /v1/channels`.
#[derive(Clone, Debug)]
pub struct EntraOidcConfig {
    pub jwks_url: String,
    pub allowed_client_ids: Vec<String>,
}

/// Optional org-wide Microsoft Graph application credentials for tenant-level poke fan-out.
#[derive(Clone)]
pub struct OrgGraphConfig {
    pub tenant_id: String,
    pub client_id: String,
    pub client_secret: String,
    pub sub_ttl: Duration,
    pub graph_base_url: String,
    pub token_url: String,
    pub jwks_url: String,
    pub allowed_client_ids: Vec<String>,
}

impl std::fmt::Debug for OrgGraphConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrgGraphConfig")
            .field("tenant_id", &self.tenant_id)
            .field("client_id", &self.client_id)
            .field("client_secret", &"<redacted>")
            .field("sub_ttl", &self.sub_ttl)
            .field("graph_base_url", &self.graph_base_url)
            .field("token_url", &self.token_url)
            .field("jwks_url", &self.jwks_url)
            .field("allowed_client_ids", &self.allowed_client_ids)
            .finish()
    }
}

/// Validated runtime configuration.
#[derive(Clone, Debug)]
pub struct RelayConfig {
    pub listen: SocketAddr,
    pub public_url: String,
    pub token_hashes: Vec<[u8; 32]>,
    pub allow_unauthenticated: bool,
    pub key_ring: KeyRing,
    pub ephemeral_secret: bool,
    pub max_channels: usize,
    pub max_channels_per_token: usize,
    pub max_connections: usize,
    pub max_watched_per_channel: usize,
    pub default_channel_ttl: Duration,
    pub idle_evict: Duration,
    pub ring_capacity: usize,
    pub ring_max_bytes: usize,
    pub max_body_bytes: usize,
    pub hook_rate_per_min: u32,
    pub hook_burst: u32,
    pub keepalive: Duration,
    pub cors_origins: Vec<String>,
    pub metrics_addr: Option<SocketAddr>,
    pub tls: Option<TlsPaths>,
    pub org_graph: Option<OrgGraphConfig>,
    pub entra_oidc: Option<EntraOidcConfig>,
}

#[derive(Clone, Debug)]
pub struct TlsPaths {
    pub cert: PathBuf,
    pub key: PathBuf,
}

impl RelayArgs {
    /// Validate CLI/environment options and construct a [`RelayConfig`].
    ///
    /// # Errors
    /// Returns a clear operator-facing message if required security or TLS options are invalid.
    pub fn into_config(self) -> Result<RelayConfig, String> {
        let token_hashes: Vec<[u8; 32]> = self.tokens.iter().map(|t| t.trim()).filter(|t| !t.is_empty()).map(hash_token).collect();
        if token_hashes.is_empty() && !self.allow_unauthenticated && !self.auth_entra_oidc {
            return Err(
                "set RELAY_TOKENS (or --tokens), enable RELAY_AUTH_ENTRA_OIDC, or pass --allow-unauthenticated for private networks".to_string()
            );
        }

        let tls = match (self.tls_cert, self.tls_key) {
            (Some(cert), Some(key)) => Some(TlsPaths { cert, key }),
            (None, None) => None,
            _ => return Err("both --tls-cert and --tls-key must be provided together".to_string()),
        };

        let public_url = match self.public_url {
            Some(u) => {
                let trimmed = u.trim().trim_end_matches('/').to_string();
                if !trimmed.starts_with("https://") && !trimmed.starts_with("http://") {
                    return Err("RELAY_PUBLIC_URL must start with https:// or http://".to_string());
                }
                trimmed
            }
            None => {
                let scheme = if tls.is_some() { "https" } else { "http" };
                format!("{scheme}://{}", self.listen)
            }
        };

        let (key_ring, ephemeral_secret) =
            build_key_ring(self.secret.as_deref(), self.previous_secret.as_deref(), self.key_id, self.previous_key_id)?;

        let ttl_secs = self.channel_ttl_seconds.clamp(MIN_CHANNEL_TTL_SECS, MAX_CHANNEL_TTL_SECS);
        let cors_origins: Vec<String> = self.cors_origins.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();

        let org_graph = build_org_graph(
            self.tenant_id.as_deref(),
            self.client_id.as_deref(),
            self.client_secret.as_deref(),
            self.graph_sub_ttl_minutes,
            &self.allowed_client_ids,
        )?;
        let entra_oidc = build_entra_oidc(self.auth_entra_oidc, &self.allowed_client_ids);

        Ok(RelayConfig {
            listen: self.listen,
            public_url,
            token_hashes,
            allow_unauthenticated: self.allow_unauthenticated,
            key_ring,
            ephemeral_secret,
            max_channels: self.max_channels.max(1),
            max_channels_per_token: self.max_channels_per_token.max(1),
            max_connections: self.max_connections.max(1),
            max_watched_per_channel: self.max_watched_per_channel.clamp(1, 5000),
            default_channel_ttl: Duration::from_secs(ttl_secs),
            idle_evict: Duration::from_secs(self.idle_evict_seconds.max(5)),
            ring_capacity: self.ring_capacity.clamp(4, 4096),
            ring_max_bytes: self.ring_max_bytes.max(16 * 1024),
            max_body_bytes: self.max_body_bytes.clamp(4096, 4 * 1024 * 1024),
            hook_rate_per_min: self.hook_rate_per_min.max(1),
            hook_burst: self.hook_burst.max(1),
            keepalive: Duration::from_secs(self.keepalive_seconds.max(1)),
            cors_origins,
            metrics_addr: self.metrics_addr,
            tls,
            org_graph,
            entra_oidc,
        })
    }
}

fn build_entra_oidc(enabled: bool, allowed_client_ids: &[String]) -> Option<EntraOidcConfig> {
    if !enabled {
        return None;
    }
    let mut audiences: Vec<String> = allowed_client_ids.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    if audiences.is_empty() {
        audiences.push(BUILT_IN_HALLWAY_CLIENT_ID.to_string());
    }
    Some(EntraOidcConfig { jwks_url: SIGNING_KEYS_URL.to_string(), allowed_client_ids: audiences })
}

fn build_org_graph(
    tenant_id: Option<&str>,
    client_id: Option<&str>,
    client_secret: Option<&str>,
    sub_ttl_minutes: u64,
    allowed_client_ids: &[String],
) -> Result<Option<OrgGraphConfig>, String> {
    let norm = |opt: Option<&str>| opt.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    match (norm(tenant_id), norm(client_id), norm(client_secret)) {
        (None, None, None) => Ok(None),
        (Some(tenant_id), Some(client_id), Some(client_secret)) => {
            let mins = sub_ttl_minutes.clamp(MIN_GRAPH_SUB_TTL_MINS, MAX_GRAPH_SUB_TTL_MINS);
            let token_url = format!("https://login.microsoftonline.com/{tenant_id}/oauth2/v2.0/token");
            let jwks_url = format!("https://login.microsoftonline.com/{tenant_id}/discovery/v2.0/keys");
            let mut audiences: Vec<String> = allowed_client_ids.iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
            if audiences.is_empty() {
                audiences.push(client_id.clone());
                if !client_id.eq_ignore_ascii_case(BUILT_IN_HALLWAY_CLIENT_ID) {
                    audiences.push(BUILT_IN_HALLWAY_CLIENT_ID.to_string());
                }
            }
            Ok(Some(OrgGraphConfig {
                tenant_id,
                client_id,
                client_secret,
                sub_ttl: Duration::from_secs(mins * 60),
                graph_base_url: DEFAULT_GRAPH_BASE_URL.to_string(),
                token_url,
                jwks_url,
                allowed_client_ids: audiences,
            }))
        }
        _ => Err("RELAY_TENANT_ID, RELAY_CLIENT_ID, and RELAY_CLIENT_SECRET must all be set together to enable org fan-out".to_string()),
    }
}

fn build_key_ring(secret: Option<&str>, previous_secret: Option<&str>, key_id: u8, previous_key_id: u8) -> Result<(KeyRing, bool), String> {
    let (current, ephemeral) = match secret.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => (parse_secret(raw)?, false),
        None => {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).map_err(|e| format!("failed to generate random relay secret: {e}"))?;
            (HookSecret::from_bytes(bytes), true)
        }
    };
    let ring = match previous_secret.map(str::trim).filter(|s| !s.is_empty()) {
        Some(prev_raw) => {
            if key_id == previous_key_id {
                return Err("RELAY_KEY_ID and RELAY_PREVIOUS_KEY_ID must differ during secret rotation".to_string());
            }
            let prev = parse_secret(prev_raw)?;
            KeyRing::with_previous(key_id, current, previous_key_id, prev)
        }
        None => KeyRing::with_id(key_id, current),
    };
    Ok((ring, ephemeral))
}

/// SHA-256 hash of a bearer or stream token for constant-time comparison without keeping plaintext.
pub fn hash_token(token: &str) -> [u8; 32] {
    let digest = Sha256::digest(token.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Clamp a client-requested channel TTL to the relay's safe bounds.
pub fn clamp_ttl(requested: Option<u64>, default: Duration) -> Duration {
    let secs = requested.unwrap_or(default.as_secs());
    Duration::from_secs(secs.clamp(MIN_CHANNEL_TTL_SECS, MAX_CHANNEL_TTL_SECS))
}
