//! Cached Microsoft Entra OpenID Connect JWKS verifier for `hallway-relay`.
//!
//! Used both in single-tenant org fan-out mode (pinning `expected_tenant`) and in multi-tenant
//! Entra OIDC authentication mode (`RELAY_AUTH_ENTRA_OIDC`, verifying against Microsoft's `common`
//! JWKS endpoint for any Entra tenant).

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use hallway_relay_protocol::{SigningKeys, ValidationError, VerifiedIdentity};
use tokio::sync::Mutex as AsyncMutex;

const JWKS_MAX_AGE_HOURS: i64 = 24;
const JWKS_RETRY_MINUTES: i64 = 5;
const MAX_JWKS_BYTES: u64 = 256 * 1024;

#[derive(Default)]
struct JwksCache {
    keys: Option<SigningKeys>,
    fetched_at: Option<DateTime<Utc>>,
    attempted_at: Option<DateTime<Utc>>,
}

/// Thread-safe, caching Microsoft Entra OIDC `id_token` verifier.
#[derive(Clone)]
pub struct OidcVerifier {
    jwks_url: String,
    allowed_client_ids: Vec<String>,
    expected_tenant: Option<String>,
    agent: ureq::Agent,
    cache: Arc<AsyncMutex<JwksCache>>,
}

impl OidcVerifier {
    /// Build a verifier with its own hardened HTTP client (`https_only` whenever `jwks_url` is
    /// `https://`, zero redirects, bounded timeout).
    #[must_use]
    pub fn new(jwks_url: String, allowed_client_ids: Vec<String>, expected_tenant: Option<String>) -> Self {
        let https_only = jwks_url.starts_with("https://");
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(15)))
            .http_status_as_error(false)
            .https_only(https_only)
            .max_redirects(0)
            .user_agent(concat!("hallway-relay/", env!("CARGO_PKG_VERSION")))
            .build()
            .into();
        Self::with_agent(jwks_url, allowed_client_ids, expected_tenant, agent)
    }

    /// Build a verifier sharing an existing [`ureq::Agent`].
    #[must_use]
    pub fn with_agent(jwks_url: String, allowed_client_ids: Vec<String>, expected_tenant: Option<String>, agent: ureq::Agent) -> Self {
        Self { jwks_url, allowed_client_ids, expected_tenant, agent, cache: Arc::new(AsyncMutex::new(JwksCache::default())) }
    }

    /// Verify a client's Microsoft Entra OpenID Connect `id_token`, refreshing cached JWKS once on
    /// key rotation (`UnknownKey`) within the retry cooldown.
    ///
    /// # Errors
    /// Returns [`ValidationError`] if the token is invalid, expired, for an unallowed audience or
    /// tenant, or signing keys could not be fetched.
    pub async fn verify_identity(&self, token: &str) -> Result<VerifiedIdentity, ValidationError> {
        let now = Utc::now();
        let keys = self.load_jwks(false).await.ok_or(ValidationError::UnknownKey)?;
        match self.verify_with_keys(&keys, token, now) {
            Err(ValidationError::UnknownKey) => {
                let refreshed = self.load_jwks(true).await.ok_or(ValidationError::UnknownKey)?;
                self.verify_with_keys(&refreshed, token, Utc::now())
            }
            other => other,
        }
    }

    fn verify_with_keys(&self, keys: &SigningKeys, token: &str, now: DateTime<Utc>) -> Result<VerifiedIdentity, ValidationError> {
        match self.expected_tenant.as_deref() {
            Some(tenant) => keys.verify_user_identity(token, &self.allowed_client_ids, tenant, now),
            None => keys.verify_user_identity_any_tenant(token, &self.allowed_client_ids, now),
        }
    }

    async fn load_jwks(&self, force_unknown_key: bool) -> Option<SigningKeys> {
        let mut cache = self.cache.lock().await;
        let now = Utc::now();
        let stale = cache.fetched_at.is_none_or(|t| now - t >= chrono::Duration::hours(JWKS_MAX_AGE_HOURS));
        let recently_tried = cache.attempted_at.is_some_and(|t| now - t < chrono::Duration::minutes(JWKS_RETRY_MINUTES));
        if (!stale && !force_unknown_key) || (recently_tried && (cache.keys.is_some() || force_unknown_key)) {
            return cache.keys.clone();
        }
        cache.attempted_at = Some(now);
        let agent = self.agent.clone();
        let url = self.jwks_url.clone();
        let fetched = tokio::task::spawn_blocking(move || fetch_jwks(&agent, &url)).await;
        if let Ok(Ok(keys)) = fetched
            && !keys.is_empty()
        {
            cache.keys = Some(keys);
            cache.fetched_at = Some(Utc::now());
        }
        cache.keys.clone()
    }
}

fn fetch_jwks(agent: &ureq::Agent, url: &str) -> Result<SigningKeys, String> {
    let mut resp = agent.get(url).call().map_err(|e| format!("jwks GET failed: {e}"))?;
    let status = resp.status().as_u16();
    let bytes = resp.body_mut().with_config().limit(MAX_JWKS_BYTES).read_to_vec().map_err(|e| e.to_string())?;
    if !(200..300).contains(&status) {
        return Err(format!("jwks endpoint returned HTTP {status}"));
    }
    let text = std::str::from_utf8(&bytes).map_err(|e| e.to_string())?;
    SigningKeys::parse(text).map_err(|e| format!("invalid jwks: {e}"))
}
