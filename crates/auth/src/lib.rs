//! Signing in to Microsoft Entra ID (the Microsoft identity platform), as data.
//!
//! Everything here builds [`Request`]s or reads [`Response`]s; the caller's transport does the
//! I/O. Two flows, both for public clients (no secret), both documented by Microsoft:
//!
//! - **Authorization code with PKCE** (RFC 7636): [`Pkce`], [`authorize_url`], then
//!   [`code_request`] with the code from the redirect ([`parse_redirect`]). The desktop app
//!   listens on a loopback address for the redirect; the web build uses its own page.
//! - **Device code** (RFC 8628): [`device_code_request`], show the person the code, then poll
//!   [`device_token_request`] until [`parse_tokens`] stops answering [`AuthError::Pending`].
//!
//! [`refresh_request`] renews tokens. [`Tokens`] never prints its secrets.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration, Utc};
use hallway_http::{Request, Response, form, parse_form};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Where sign-in happens.
pub const AUTHORITY: &str = "https://login.microsoftonline.com";

/// Work and school accounts of any organisation.
pub const DEFAULT_TENANT: &str = "organizations";

/// The app's own registration: a multi-tenant public client (no secret), so people in any
/// organisation can sign in without registering anything (docs/graph.md). A client id is not a
/// secret; `--client-id` or `HALLWAY_CLIENT_ID` names another registration instead.
pub const BUILT_IN_CLIENT_ID: Option<&str> = Some("4723e714-8e6b-4f5b-bd99-78215015d82c");

/// The delegated permissions the Graph provider asks for (docs/graph.md says what each is for).
pub const SCOPES: &[&str] = &[
    "openid",
    "offline_access",
    "User.Read",
    "User.ReadBasic.All",
    "Chat.ReadWrite",
    "ChannelMessage.Read.All",
    "ChannelMessage.Send",
    "Team.ReadBasic.All",
    "Channel.ReadBasic.All",
    "Presence.Read.All",
    "Presence.ReadWrite",
    "Files.ReadWrite.All",
    "Tasks.ReadWrite",
    "OnlineMeetings.ReadWrite",
    "Calendars.Read",
];

/// Asked for only with `login --channel-edits`: editing and deleting your own messages in
/// channels. It needs an administrator's consent, and a sign-in that asks for an admin-only
/// permission nobody has approved is refused outright, so the ordinary sign-in leaves it out.
pub const CHANNEL_EDIT_SCOPES: &[&str] = &["ChannelMessage.ReadWrite"];

/// One delegated Microsoft Graph permission, for settings UI and registration guides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScopeInfo {
    pub name: &'static str,
    pub purpose: &'static str,
    pub admin_consent: bool,
    pub optional: bool,
}

/// Every delegated Microsoft Graph permission Hallway uses, in setup order.
pub const SCOPE_DETAILS: &[ScopeInfo] = &[
    ScopeInfo { name: "openid", purpose: "Signed OpenID Connect identity token for relay verification", admin_consent: false, optional: false },
    ScopeInfo { name: "offline_access", purpose: "Stay signed in with refresh tokens", admin_consent: false, optional: false },
    ScopeInfo { name: "User.Read", purpose: "Your profile and organisation id", admin_consent: false, optional: false },
    ScopeInfo { name: "User.ReadBasic.All", purpose: "Teammates' names, photos, and directory search", admin_consent: false, optional: false },
    ScopeInfo { name: "Chat.ReadWrite", purpose: "List, read, send, react, and start chats", admin_consent: false, optional: false },
    ScopeInfo { name: "ChannelMessage.Read.All", purpose: "Read channel messages and thread replies", admin_consent: true, optional: false },
    ScopeInfo { name: "ChannelMessage.Send", purpose: "Post and react in channels", admin_consent: false, optional: false },
    ScopeInfo { name: "Team.ReadBasic.All", purpose: "List the teams you belong to", admin_consent: false, optional: false },
    ScopeInfo { name: "Channel.ReadBasic.All", purpose: "List channels in your teams", admin_consent: false, optional: false },
    ScopeInfo { name: "Presence.Read.All", purpose: "See teammates' availability and status", admin_consent: false, optional: false },
    ScopeInfo { name: "Presence.ReadWrite", purpose: "Set your own availability and status message", admin_consent: false, optional: false },
    ScopeInfo { name: "Files.ReadWrite.All", purpose: "Upload and preview shared files", admin_consent: false, optional: false },
    ScopeInfo { name: "Tasks.ReadWrite", purpose: "Create /remind tasks in To Do", admin_consent: false, optional: false },
    ScopeInfo { name: "OnlineMeetings.ReadWrite", purpose: "Create /meet links", admin_consent: false, optional: false },
    ScopeInfo { name: "Calendars.Read", purpose: "Include Teams meetings from your calendar", admin_consent: false, optional: false },
    ScopeInfo {
        name: "ChannelMessage.ReadWrite",
        purpose: "Edit and delete your own channel messages (opt-in)",
        admin_consent: true,
        optional: true,
    },
];

/// Whether `id` looks like a Microsoft Entra application (client) UUID (`8-4-4-4-12` hex).
pub fn is_valid_client_id(id: &str) -> bool {
    let s = id.trim();
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && [8, 4, 4, 4, 12].into_iter().zip(parts.iter()).all(|(len, part)| part.len() == len && part.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Who signs in, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub client_id: String,
    /// A tenant id or domain, or `organizations`.
    pub tenant: String,
    pub authority: String,
    pub scopes: Vec<String>,
}

impl Config {
    pub fn new(client_id: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            tenant: DEFAULT_TENANT.into(),
            authority: AUTHORITY.into(),
            scopes: SCOPES.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    /// Also ask for the permission to edit and delete in channels (`CHANNEL_EDIT_SCOPES`), once an
    /// administrator has consented to it.
    #[must_use]
    pub fn with_channel_edits(mut self) -> Self {
        for s in CHANNEL_EDIT_SCOPES {
            if !self.scopes.iter().any(|x| x == s) {
                self.scopes.push((*s).to_string());
            }
        }
        self
    }

    /// The client id given at run time, else the built-in one.
    ///
    /// # Errors
    /// When there is neither, with what to do about it.
    pub fn resolve(client_id: Option<String>, tenant: Option<String>) -> Result<Self, String> {
        let id = client_id.filter(|s| !s.trim().is_empty()).or_else(|| BUILT_IN_CLIENT_ID.map(str::to_string)).ok_or_else(|| {
            "no client id: this build has no built-in app registration. Register a public client app in your \
             tenant (docs/graph.md) and pass --client-id ID or set HALLWAY_CLIENT_ID"
                .to_string()
        })?;
        let mut c = Self::new(id.trim());
        if let Some(t) = tenant.filter(|t| !t.trim().is_empty()) {
            c.tenant = t.trim().to_string();
        }
        Ok(c)
    }

    fn endpoint(&self, name: &str) -> String {
        format!("{}/{}/oauth2/v2.0/{name}", self.authority.trim_end_matches('/'), hallway_http::percent(&self.tenant))
    }

    fn scope(&self) -> String {
        self.scopes.join(" ")
    }
}

/// A PKCE verifier and its S256 challenge.
#[derive(Clone, PartialEq, Eq)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    /// From 32 random bytes the caller drew from the operating system.
    pub fn from_random(bytes: &[u8; 32]) -> Self {
        let verifier = URL_SAFE_NO_PAD.encode(bytes);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Self { verifier, challenge }
    }
}

impl std::fmt::Debug for Pkce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pkce { .. }")
    }
}

/// A random `state` value from 16 random bytes.
pub fn state_from_random(bytes: &[u8; 16]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The page that asks the person to sign in and consent.
pub fn authorize_url(config: &Config, redirect_uri: &str, state: &str, pkce: &Pkce) -> String {
    authorize_url_with_prompt(config, redirect_uri, state, pkce, None)
}

/// Like [`authorize_url`], with an optional OAuth `prompt` parameter (such as `"select_account"`
/// when adding another account so the browser asks which account to use).
pub fn authorize_url_with_prompt(config: &Config, redirect_uri: &str, state: &str, pkce: &Pkce, prompt: Option<&str>) -> String {
    let scope = config.scope();
    let mut pairs: Vec<(&str, &str)> = vec![
        ("client_id", &config.client_id),
        ("response_type", "code"),
        ("redirect_uri", redirect_uri),
        ("response_mode", "query"),
        ("scope", &scope),
        ("state", state),
        ("code_challenge", &pkce.challenge),
        ("code_challenge_method", "S256"),
    ];
    if let Some(p) = prompt.filter(|s| !s.is_empty()) {
        pairs.push(("prompt", p));
    }
    let query = form(&pairs);
    format!("{}?{query}", config.endpoint("authorize"))
}

/// The code from the redirect's query string, once its `state` is the one sent.
///
/// # Errors
/// The error the identity platform sent back, or a state that does not match.
pub fn parse_redirect(query: &str, expected_state: &str) -> Result<String, AuthError> {
    let pairs = parse_form(query.trim_start_matches('?'));
    let get = |k: &str| pairs.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    if get("state").as_deref() != Some(expected_state) {
        return Err(AuthError::Other("the sign-in answer was not for this request (state does not match)".into()));
    }
    if let Some(error) = get("error") {
        return Err(AuthError::from_code(&error, get("error_description").unwrap_or_default()));
    }
    get("code").filter(|c| !c.is_empty()).ok_or_else(|| AuthError::Other("the sign-in answer has no code".into()))
}

/// Trade the redirect's code for tokens.
pub fn code_request(config: &Config, code: &str, redirect_uri: &str, pkce: &Pkce) -> Request {
    Request::post_form(
        config.endpoint("token"),
        &[
            ("client_id", &config.client_id),
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", &pkce.verifier),
            ("scope", &config.scope()),
        ],
    )
}

/// Renew tokens.
/// Renew a sign-in. It asks for the permissions the sign-in was granted (`granted`, the token
/// answer's `scope`), not the app's whole list: a permission added since then hasn't been
/// consented to, and asking for it would make Microsoft refuse the renewal. New permissions come
/// with the next sign-in.
pub fn refresh_request(config: &Config, refresh_token: &str, granted: &str) -> Request {
    let scope = renewal_scope(config, granted);
    Request::post_form(
        config.endpoint("token"),
        &[("client_id", &config.client_id), ("grant_type", "refresh_token"), ("refresh_token", refresh_token), ("scope", &scope)],
    )
}

/// What a renewal asks for: the granted permissions and `offline_access` (so a new refresh token
/// comes back); the app's list only when the sign-in never said what it was granted.
fn renewal_scope(config: &Config, granted: &str) -> String {
    let granted: Vec<&str> = granted.split_whitespace().collect();
    if granted.is_empty() {
        return config.scope();
    }
    let mut scopes: Vec<&str> = granted;
    if !scopes.iter().any(|s| s.eq_ignore_ascii_case("offline_access")) {
        scopes.push("offline_access");
    }
    if !scopes.iter().any(|s| s.eq_ignore_ascii_case("openid")) {
        scopes.push("openid");
    }
    scopes.join(" ")
}

/// Start the device code flow.
pub fn device_code_request(config: &Config) -> Request {
    Request::post_form(config.endpoint("devicecode"), &[("client_id", &config.client_id), ("scope", &config.scope())])
}

/// Ask whether the person has finished signing in with the device code.
pub fn device_token_request(config: &Config, device_code: &str) -> Request {
    Request::post_form(
        config.endpoint("token"),
        &[("client_id", &config.client_id), ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"), ("device_code", device_code)],
    )
}

/// What to show the person in the device code flow. Its `Debug` leaves out `device_code`,
/// which can be traded for tokens.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct DeviceCode {
    pub user_code: String,
    pub device_code: String,
    pub verification_uri: String,
    /// Seconds the code lasts.
    pub expires_in: u64,
    /// Seconds to wait between polls.
    #[serde(default = "default_interval")]
    pub interval: u64,
    /// The sentence the identity platform suggests showing, in the person's language.
    #[serde(default)]
    pub message: String,
}

impl std::fmt::Debug for DeviceCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceCode")
            .field("user_code", &self.user_code)
            .field("verification_uri", &self.verification_uri)
            .field("expires_in", &self.expires_in)
            .finish_non_exhaustive()
    }
}

fn default_interval() -> u64 {
    5
}

/// Read the device code answer.
///
/// # Errors
/// The identity platform's error.
pub fn parse_device_code(response: &Response) -> Result<DeviceCode, AuthError> {
    if !response.ok() {
        return Err(error_of(response));
    }
    serde_json::from_slice(&response.body).map_err(|e| AuthError::Other(format!("unexpected device code answer: {e}")))
}

/// An access token, the refresh token that renews it, an optional OIDC identity token, and when
/// the access token expires.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// OpenID Connect `id_token` JWT (signed by Microsoft Entra ID; carries no Graph API access).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    pub expires_at: DateTime<Utc>,
    #[serde(default)]
    pub scope: String,
}

impl Tokens {
    /// Still good for at least five minutes at `now`.
    pub fn fresh(&self, now: DateTime<Utc>) -> bool {
        self.expires_at - Duration::minutes(5) > now
    }
}

impl std::fmt::Debug for Tokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tokens").field("expires_at", &self.expires_at).field("scope", &self.scope).finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    expires_in: i64,
    #[serde(default)]
    scope: String,
}

/// Read a token answer received at `now`. A renewal that brings no new refresh token keeps
/// `previous_refresh`.
///
/// # Errors
/// The identity platform's error; [`AuthError::Pending`] while a device code sign-in goes on.
pub fn parse_tokens(response: &Response, now: DateTime<Utc>, previous_refresh: Option<&str>) -> Result<Tokens, AuthError> {
    if !response.ok() {
        return Err(error_of(response));
    }
    let a: TokenAnswer = serde_json::from_slice(&response.body).map_err(|e| AuthError::Other(format!("unexpected token answer: {e}")))?;
    Ok(Tokens {
        access_token: a.access_token,
        refresh_token: a.refresh_token.or_else(|| previous_refresh.map(str::to_string)),
        id_token: a.id_token.filter(|s| !s.is_empty()),
        expires_at: now + Duration::seconds(a.expires_in.max(0)),
        scope: a.scope,
    })
}

/// Why signing in did not (yet) work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthError {
    /// The person has not finished signing in yet: poll again after the interval.
    Pending,
    /// Poll less often.
    SlowDown,
    /// The device code expired: start again.
    Expired,
    /// The person declined.
    Declined,
    /// The refresh token or code is no good any more: sign in again.
    InvalidGrant(String),
    Other(String),
}

impl AuthError {
    fn from_code(code: &str, description: String) -> Self {
        match code {
            "authorization_pending" => AuthError::Pending,
            "slow_down" => AuthError::SlowDown,
            "expired_token" | "code_expired" => AuthError::Expired,
            "authorization_declined" | "access_denied" => AuthError::Declined,
            // Consent missing (AADSTS65001) says nothing about the sign-in itself: keep it.
            "invalid_grant" | "interaction_required" if description.contains("AADSTS65001") => {
                AuthError::Other(format!("Microsoft needs consent first: {}", first_line(&description)))
            }
            "invalid_grant" | "interaction_required" => AuthError::InvalidGrant(first_line(&description)),
            _ if description.is_empty() => AuthError::Other(code.to_string()),
            _ => AuthError::Other(format!("{code}: {}", first_line(&description))),
        }
    }
}

/// The identity platform's descriptions carry trace ids and timestamps on later lines.
fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or_default().trim().to_string()
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthError::Pending => f.write_str("waiting for the sign-in to finish"),
            AuthError::SlowDown => f.write_str("asked to poll more slowly"),
            AuthError::Expired => f.write_str("the sign-in code expired; start again"),
            AuthError::Declined => f.write_str("sign-in was declined"),
            AuthError::InvalidGrant(d) => write!(f, "sign in again ({d})"),
            AuthError::Other(d) => f.write_str(d),
        }
    }
}

impl std::error::Error for AuthError {}

#[derive(Deserialize)]
struct ErrorAnswer {
    error: String,
    #[serde(default)]
    error_description: String,
}

fn error_of(response: &Response) -> AuthError {
    match serde_json::from_slice::<ErrorAnswer>(&response.body) {
        Ok(e) => AuthError::from_code(&e.error, e.error_description),
        Err(_) => AuthError::Other(format!("the identity platform answered HTTP {}", response.status)),
    }
}

#[cfg(test)]
mod tests {
    use super::{AuthError, Config, Pkce, authorize_url, parse_redirect, parse_tokens};
    use chrono::{TimeZone, Utc};
    use hallway_http::{Response, parse_form};

    #[test]
    fn pkce_matches_the_rfc_7636_example() {
        // RFC 7636 appendix B: these 32 octets give this verifier and challenge.
        let bytes = [
            116, 24, 223, 180, 151, 153, 224, 37, 79, 250, 96, 125, 216, 173, 187, 186, 22, 212, 37, 77, 105, 214, 191, 240, 91, 88, 5, 88, 83, 132,
            141, 121,
        ];
        let p = Pkce::from_random(&bytes);
        assert_eq!(p.verifier, "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk");
        assert_eq!(p.challenge, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        assert!(!format!("{p:?}").contains(&p.verifier));
    }

    #[test]
    fn the_authorize_url_carries_the_challenge_not_the_verifier() {
        let p = Pkce::from_random(&[7; 32]);
        let url = authorize_url(&Config::new("cid"), "http://localhost:5000", "st", &p);
        let query = parse_form(url.split_once('?').map(|x| x.1).unwrap_or_default());
        assert!(query.contains(&("code_challenge".into(), p.challenge.clone())));
        assert!(!url.contains(&p.verifier));
        assert!(query.iter().any(|(k, v)| k == "scope" && v.contains("offline_access")));
    }

    #[test]
    fn redirects_with_another_state_are_refused() {
        assert_eq!(parse_redirect("code=abc&state=s1", "s1"), Ok("abc".into()));
        assert!(matches!(parse_redirect("code=abc&state=evil", "s1"), Err(AuthError::Other(_))));
        assert!(matches!(parse_redirect("error=access_denied", "s1"), Err(AuthError::Other(_))));
        assert!(matches!(parse_redirect("error=access_denied&state=evil", "s1"), Err(AuthError::Other(_))));
        assert_eq!(parse_redirect("error=access_denied&state=s1", "s1"), Err(AuthError::Declined));
    }

    #[test]
    fn device_polling_errors_say_what_to_do_next() {
        let now = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single().unwrap();
        let pending = Response::new(400, r#"{"error":"authorization_pending","error_description":"AADSTS70016: pending\r\nTrace ID: x"}"#);
        assert_eq!(parse_tokens(&pending, now, None), Err(AuthError::Pending));
        let bad = Response::new(400, r#"{"error":"invalid_grant","error_description":"AADSTS700082: expired.\r\nTrace ID: 1"}"#);
        assert!(matches!(parse_tokens(&bad, now, None), Err(AuthError::InvalidGrant(d)) if !d.contains("Trace")));
        let ok = Response::new(200, r#"{"access_token":"at","expires_in":3600,"scope":"User.Read"}"#);
        let t = parse_tokens(&ok, now, Some("old-refresh")).unwrap();
        assert_eq!(t.refresh_token.as_deref(), Some("old-refresh"));
        assert!(t.fresh(now) && !t.fresh(t.expires_at));
        assert!(!format!("{t:?}").contains("at\""));
    }

    #[test]
    fn renewal_asks_only_for_what_was_granted_so_a_new_permission_cant_lock_anyone_out() {
        let config = Config::new("client-1");
        let granted = "https://graph.microsoft.com/Chat.ReadWrite https://graph.microsoft.com/User.Read";
        let body = super::refresh_request(&config, "rt", granted).body_text();
        let scope = parse_form(&body).into_iter().find(|(k, _)| k == "scope").map(|(_, v)| v).unwrap_or_default();
        assert!(scope.contains("Chat.ReadWrite") && scope.contains("offline_access"), "{scope}");
        assert!(!scope.contains("ChannelMessage.ReadWrite"), "a permission added since sign-in isn't asked for: {scope}");
        let consent =
            Response::new(400, r#"{"error":"invalid_grant","error_description":"AADSTS65001: The user or administrator has not consented."}"#);
        assert!(
            matches!(parse_tokens(&consent, chrono::DateTime::UNIX_EPOCH, None), Err(AuthError::Other(_))),
            "consent missing doesn't forget the sign-in"
        );
    }

    #[test]
    fn the_ordinary_sign_in_leaves_out_what_only_an_admin_can_approve_beyond_what_it_already_needed() {
        let ordinary = Config::new("cid").scopes;
        assert!(!ordinary.iter().any(|s| super::CHANNEL_EDIT_SCOPES.contains(&s.as_str())), "{ordinary:?}");
        let edits = Config::new("cid").with_channel_edits().scopes;
        assert!(edits.iter().any(|s| s == "ChannelMessage.ReadWrite") && edits.len() == ordinary.len() + 1);
    }

    #[test]
    fn a_run_without_a_client_id_uses_the_apps_own_registration_and_one_given_wins() {
        let built_in = Config::resolve(None, None).map(|c| c.client_id);
        assert_eq!(built_in.ok().as_deref(), super::BUILT_IN_CLIENT_ID, "anyone can sign in without registering an app");
        assert_eq!(
            Config::resolve(Some(" id ".into()), Some("contoso.example".into())).map(|c| (c.client_id, c.tenant)),
            Ok(("id".into(), "contoso.example".into()))
        );
    }

    #[test]
    fn client_id_validation_and_prompt_and_scope_details_stay_in_sync() {
        assert!(super::is_valid_client_id("4723e714-8e6b-4f5b-bd99-78215015d82c"));
        assert!(super::is_valid_client_id("  4723E714-8E6B-4F5B-BD99-78215015D82C "));
        assert!(!super::is_valid_client_id("not-a-uuid"));
        assert!(!super::is_valid_client_id("4723e714-8e6b-4f5b-bd99-78215015d82z"));
        let p = Pkce::from_random(&[7; 32]);
        let url = super::authorize_url_with_prompt(&Config::new("cid"), "http://localhost:5000", "st", &p, Some("select_account"));
        assert!(url.contains("prompt=select_account"), "{url}");
        for scope in super::SCOPES {
            assert!(super::SCOPE_DETAILS.iter().any(|d| d.name == *scope && !d.optional), "missing {scope} in SCOPE_DETAILS");
        }
        for scope in super::CHANNEL_EDIT_SCOPES {
            assert!(super::SCOPE_DETAILS.iter().any(|d| d.name == *scope && d.optional), "missing optional {scope}");
        }
    }
}
