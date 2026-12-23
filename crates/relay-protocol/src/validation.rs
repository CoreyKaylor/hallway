//! Verification of the `validationTokens` Microsoft Graph sends with rich change notifications.
//!
//! Each is a JWT signed by the Microsoft identity platform that says who published the
//! notification, and for which app and tenant. Rules:
//! <https://learn.microsoft.com/graph/change-notifications-with-resource-data#validation-tokens-in-the-change-notification>.

use std::collections::HashMap;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, TimeZone, Utc};
use rsa::{BigUint, Pkcs1v15Sign, RsaPublicKey};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sha2::Digest as _;

/// Where the Microsoft identity platform publishes its signing keys (public, no sign-in needed).
pub const SIGNING_KEYS_URL: &str = "https://login.microsoftonline.com/common/discovery/v2.0/keys";
/// "Microsoft Graph Change Tracking", the only app that publishes change notifications.
pub const GRAPH_PUBLISHER_APP_ID: &str = "0bf30f3b-4a52-48df-9a82-234910c4a086";
/// How far this device's clock may be from Microsoft's.
const CLOCK_SKEW_SECONDS: i64 = 300;
/// Upper bound on validation tokens verified in one notification envelope.
const MAX_VALIDATION_TOKENS: usize = 16;

/// Verified claims extracted from a client's Microsoft Entra OpenID Connect `id_token`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedIdentity {
    /// Entra user object ID (`oid` claim).
    pub user_id: String,
    /// Entra tenant ID (`tid` claim).
    pub tenant_id: String,
    /// Client application ID (`aud` claim).
    pub audience: String,
    /// Token expiry time (`exp` claim).
    pub expires_at: DateTime<Utc>,
}

/// Why a validation token was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationError {
    /// The notification came with no token.
    Missing,
    Malformed,
    /// Signed with a key not in the set: Microsoft may have rotated its keys since.
    UnknownKey,
    BadSignature,
    /// Expired, or not valid yet.
    WrongTime,
    WrongAudience,
    WrongTenant,
    WrongIssuer,
    WrongPublisher,
    /// The identity token did not carry a valid Entra user object ID (`oid`).
    MissingSubject,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ValidationError::Missing => "no validation token",
            ValidationError::Malformed => "malformed validation token",
            ValidationError::UnknownKey => "validation token signed with an unknown key",
            ValidationError::BadSignature => "validation token signature is wrong",
            ValidationError::WrongTime => "validation token is expired or not valid yet",
            ValidationError::WrongAudience => "validation token is for another app",
            ValidationError::WrongTenant => "validation token is for another tenant",
            ValidationError::WrongIssuer => "validation token has the wrong issuer",
            ValidationError::WrongPublisher => "validation token is not from Microsoft Graph",
            ValidationError::MissingSubject => "identity token is missing a valid user object id",
        })
    }
}

impl std::error::Error for ValidationError {}

#[derive(Clone, Debug)]
struct SigningKey {
    public: RsaPublicKey,
    issuer: Option<String>,
}

/// The Microsoft identity platform's current signing keys, by key id.
#[derive(Clone, Debug, Default)]
pub struct SigningKeys(HashMap<String, SigningKey>);

#[derive(Deserialize)]
struct Jwks {
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct Jwk {
    kty: String,
    #[serde(rename = "use")]
    key_use: Option<String>,
    kid: Option<String>,
    n: Option<String>,
    e: Option<String>,
    issuer: Option<String>,
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: String,
}

#[derive(Deserialize)]
struct Claims {
    ver: String,
    aud: String,
    iss: String,
    tid: String,
    exp: i64,
    nbf: i64,
    /// The caller in v2.0 tokens.
    azp: Option<String>,
    /// The caller in v1.0 tokens.
    appid: Option<String>,
}

#[derive(Deserialize)]
struct IdentityClaims {
    #[serde(default)]
    ver: Option<String>,
    aud: String,
    iss: String,
    tid: String,
    exp: i64,
    #[serde(default)]
    nbf: Option<i64>,
    #[serde(default)]
    iat: Option<i64>,
    #[serde(default)]
    oid: Option<String>,
}

impl SigningKeys {
    /// Read a JSON Web Key Set, skipping keys that aren't usable RSA keys.
    ///
    /// # Errors
    /// When it isn't a key set.
    pub fn parse(json: &str) -> Result<Self, serde_json::Error> {
        let set: Jwks = serde_json::from_str(json)?;
        Ok(Self(set.keys.into_iter().filter_map(signing_key).collect()))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Check every token of a notification: each must come from Microsoft Graph, for `app_id` in
    /// `tenant`, and be valid at `now`.
    ///
    /// # Errors
    /// Why the first refused token was refused, or [`ValidationError::Missing`] without tokens.
    pub fn verify_all(&self, tokens: &[String], app_id: &str, tenant: &str, now: DateTime<Utc>) -> Result<(), ValidationError> {
        if tokens.is_empty() {
            return Err(ValidationError::Missing);
        }
        if tokens.len() > MAX_VALIDATION_TOKENS {
            return Err(ValidationError::Malformed);
        }
        tokens.iter().try_for_each(|t| self.verify(t, app_id, tenant, now))
    }

    /// Verify a client's Microsoft Entra OpenID Connect `id_token` for `tenant` and one of
    /// `allowed_audiences`, returning the verified Entra user object ID (`oid`).
    ///
    /// # Errors
    /// Returns the first validation failure if the signature, expiry, tenant, issuer, audience,
    /// or `oid` claim is invalid.
    pub fn verify_user_identity(
        &self,
        token: &str,
        allowed_audiences: &[String],
        tenant: &str,
        now: DateTime<Utc>,
    ) -> Result<VerifiedIdentity, ValidationError> {
        let (claims_b64, key) = self.verify_signature(token)?;
        let claims: IdentityClaims = part(claims_b64)?;
        check_identity_claims(&claims, key, allowed_audiences, Some(tenant), now)
    }

    /// Verify a client's Microsoft Entra OpenID Connect `id_token` from **any** Microsoft Entra
    /// tenant for one of `allowed_audiences`, returning the verified `(tid, oid)` identity.
    ///
    /// Intended for multi-tenant relays authenticating Hallway users against Microsoft's `common`
    /// JWKS endpoint ([`SIGNING_KEYS_URL`]). The token's `iss` claim must still match its own
    /// `tid` claim and the signing key's issuer template.
    ///
    /// # Errors
    /// Returns the first validation failure if the signature, expiry, tenant claim, issuer,
    /// audience, or `oid` claim is invalid.
    pub fn verify_user_identity_any_tenant(
        &self,
        token: &str,
        allowed_audiences: &[String],
        now: DateTime<Utc>,
    ) -> Result<VerifiedIdentity, ValidationError> {
        let (claims_b64, key) = self.verify_signature(token)?;
        let claims: IdentityClaims = part(claims_b64)?;
        check_identity_claims(&claims, key, allowed_audiences, None, now)
    }

    fn verify(&self, token: &str, app_id: &str, tenant: &str, now: DateTime<Utc>) -> Result<(), ValidationError> {
        let (claims_b64, key) = self.verify_signature(token)?;
        check_claims(&part(claims_b64)?, key, app_id, tenant, now)
    }

    fn verify_signature<'a>(&self, token: &'a str) -> Result<(&'a str, &SigningKey), ValidationError> {
        let (signed, signature) = token.rsplit_once('.').ok_or(ValidationError::Malformed)?;
        let (header, claims) = signed.split_once('.').ok_or(ValidationError::Malformed)?;
        if claims.contains('.') {
            return Err(ValidationError::Malformed);
        }
        let header: Header = part(header)?;
        // Only the algorithm Microsoft signs with: the token doesn't get to choose.
        if header.alg != "RS256" {
            return Err(ValidationError::Malformed);
        }
        let signature = URL_SAFE_NO_PAD.decode(signature).map_err(|_| ValidationError::Malformed)?;
        let key = self.0.get(&header.kid).ok_or(ValidationError::UnknownKey)?;
        let digest = sha2::Sha256::digest(signed.as_bytes());
        key.public.verify(Pkcs1v15Sign::new::<sha2::Sha256>(), &digest, &signature).map_err(|_| ValidationError::BadSignature)?;
        Ok((claims, key))
    }
}

fn check_identity_claims(
    c: &IdentityClaims,
    key: &SigningKey,
    allowed_audiences: &[String],
    expected_tenant: Option<&str>,
    now: DateTime<Utc>,
) -> Result<VerifiedIdentity, ValidationError> {
    let now_ts = now.timestamp();
    let not_before = c.nbf.or(c.iat).ok_or(ValidationError::Malformed)?;
    if now_ts >= c.exp.saturating_add(CLOCK_SKEW_SECONDS) || now_ts < not_before.saturating_sub(CLOCK_SKEW_SECONDS) {
        return Err(ValidationError::WrongTime);
    }
    if allowed_audiences.is_empty() || !allowed_audiences.iter().any(|a| !a.is_empty() && c.aud.eq_ignore_ascii_case(a)) {
        return Err(ValidationError::WrongAudience);
    }
    let tid = c.tid.trim();
    if tid.is_empty() || tid.len() > 128 || !tid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(ValidationError::WrongTenant);
    }
    if let Some(tenant) = expected_tenant
        && (tenant.is_empty() || !tid.eq_ignore_ascii_case(tenant))
    {
        return Err(ValidationError::WrongTenant);
    }
    let tid_lower = tid.to_ascii_lowercase();
    let expected_issuer = match c.ver.as_deref().unwrap_or("2.0") {
        "1.0" => format!("https://sts.windows.net/{tid_lower}/"),
        "2.0" => format!("https://login.microsoftonline.com/{tid_lower}/v2.0"),
        _ => return Err(ValidationError::Malformed),
    };
    let key_serves_tenant = key.issuer.as_ref().is_none_or(|i| {
        let lower = i.to_ascii_lowercase();
        lower.contains("{tenantid}") || lower.contains(&tid_lower)
    });
    if !c.iss.eq_ignore_ascii_case(&expected_issuer) || !key_serves_tenant {
        return Err(ValidationError::WrongIssuer);
    }
    let oid = c
        .oid
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    let Some(user_id) = oid else {
        return Err(ValidationError::MissingSubject);
    };
    let expires_at = Utc.timestamp_opt(c.exp, 0).single().ok_or(ValidationError::Malformed)?;
    Ok(VerifiedIdentity { user_id: user_id.to_string(), tenant_id: tid.to_string(), audience: c.aud.clone(), expires_at })
}

fn check_claims(c: &Claims, key: &SigningKey, app_id: &str, tenant: &str, now: DateTime<Utc>) -> Result<(), ValidationError> {
    let now = now.timestamp();
    if now >= c.exp.saturating_add(CLOCK_SKEW_SECONDS) || now < c.nbf.saturating_sub(CLOCK_SKEW_SECONDS) {
        return Err(ValidationError::WrongTime);
    }
    if !c.aud.eq_ignore_ascii_case(app_id) {
        return Err(ValidationError::WrongAudience);
    }
    if tenant.is_empty() || !c.tid.eq_ignore_ascii_case(tenant) {
        return Err(ValidationError::WrongTenant);
    }
    let tid_lower = c.tid.to_ascii_lowercase();
    let (issuer, caller) = match c.ver.as_str() {
        "1.0" => (format!("https://sts.windows.net/{tid_lower}/"), &c.appid),
        "2.0" => (format!("https://login.microsoftonline.com/{tid_lower}/v2.0"), &c.azp),
        _ => return Err(ValidationError::Malformed),
    };
    // A key published for one tenant can't sign for another.
    let key_serves_tenant = key.issuer.as_ref().is_none_or(|i| {
        let lower = i.to_ascii_lowercase();
        lower.contains("{tenantid}") || lower.contains(&tid_lower)
    });
    if !c.iss.eq_ignore_ascii_case(&issuer) || !key_serves_tenant {
        return Err(ValidationError::WrongIssuer);
    }
    if !caller.as_ref().is_some_and(|a| a.eq_ignore_ascii_case(GRAPH_PUBLISHER_APP_ID)) {
        return Err(ValidationError::WrongPublisher);
    }
    Ok(())
}

fn signing_key(k: Jwk) -> Option<(String, SigningKey)> {
    if k.kty != "RSA" || k.key_use.as_deref().is_some_and(|u| u != "sig") {
        return None;
    }
    let number = |s: Option<String>| URL_SAFE_NO_PAD.decode(s?).ok().map(|b| BigUint::from_bytes_be(&b));
    let public = RsaPublicKey::new(number(k.n)?, number(k.e)?).ok()?;
    Some((k.kid?, SigningKey { public, issuer: k.issuer }))
}

fn part<T: DeserializeOwned>(encoded: &str) -> Result<T, ValidationError> {
    let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| ValidationError::Malformed)?;
    serde_json::from_slice(&bytes).map_err(|_| ValidationError::Malformed)
}

/// Stands in for the Microsoft identity platform in tests: its keys and the tokens they sign.
#[cfg(any(test, feature = "test-encrypt"))]
pub struct TestIssuer {
    private: rsa::RsaPrivateKey,
    kid: String,
}

#[cfg(any(test, feature = "test-encrypt"))]
impl TestIssuer {
    /// # Errors
    /// When the key can't be made.
    pub fn new(seed: [u8; 32], kid: &str) -> Result<Self, rsa::Error> {
        use rand_chacha::rand_core::SeedableRng as _;
        let private = rsa::RsaPrivateKey::new(&mut rand_chacha::ChaCha20Rng::from_seed(seed), 2048)?;
        Ok(Self { private, kid: kid.into() })
    }

    /// The key set this issuer publishes.
    pub fn jwks(&self) -> String {
        use rsa::traits::PublicKeyParts as _;
        let number = |n: &BigUint| URL_SAFE_NO_PAD.encode(n.to_bytes_be());
        serde_json::json!({"keys": [{
            "kty": "RSA", "use": "sig", "kid": self.kid, "n": number(self.private.n()), "e": number(self.private.e()),
            "issuer": "https://login.microsoftonline.com/{tenantid}/v2.0"
        }]})
        .to_string()
    }

    /// The claims of a genuine v2.0 notification validation token, valid for a day from `now`.
    pub fn claims(app_id: &str, tenant: &str, now: DateTime<Utc>) -> serde_json::Value {
        serde_json::json!({
            "ver": "2.0", "aud": app_id, "tid": tenant, "iss": format!("https://login.microsoftonline.com/{tenant}/v2.0"),
            "azp": GRAPH_PUBLISHER_APP_ID, "nbf": now.timestamp(), "exp": now.timestamp() + 86_400
        })
    }

    /// The claims of a genuine v2.0 user OIDC `id_token`, valid for an hour from `now`.
    pub fn user_claims(app_id: &str, tenant: &str, oid: &str, now: DateTime<Utc>) -> serde_json::Value {
        serde_json::json!({
            "ver": "2.0", "aud": app_id, "tid": tenant, "iss": format!("https://login.microsoftonline.com/{tenant}/v2.0"),
            "oid": oid, "nbf": now.timestamp(), "iat": now.timestamp(), "exp": now.timestamp() + 3600
        })
    }

    /// # Errors
    /// When signing fails.
    pub fn sign(&self, claims: &serde_json::Value) -> Result<String, rsa::Error> {
        let header = serde_json::json!({"alg": "RS256", "typ": "JWT", "kid": self.kid}).to_string();
        let signed = format!("{}.{}", URL_SAFE_NO_PAD.encode(header), URL_SAFE_NO_PAD.encode(claims.to_string()));
        let digest = sha2::Sha256::digest(signed.as_bytes());
        let signature = self.private.sign(Pkcs1v15Sign::new::<sha2::Sha256>(), &digest)?;
        Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use chrono::{DateTime, Duration, TimeZone, Utc};
    use serde_json::{Value, json};

    use super::{SigningKeys, TestIssuer, URL_SAFE_NO_PAD, ValidationError};

    const APP: &str = "11111111-2222-3333-4444-555555555555";
    const TENANT: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 15, 0, 0).single().expect("valid time")
    }

    fn issuer() -> TestIssuer {
        TestIssuer::new([0x11; 32], "key-1").expect("keygen")
    }

    fn check(keys: &SigningKeys, token: String, at: DateTime<Utc>) -> Result<(), ValidationError> {
        keys.verify_all(&[token], APP, TENANT, at)
    }

    #[test]
    fn accepts_genuine_tokens_of_both_versions() {
        let ms = issuer();
        let keys = SigningKeys::parse(&ms.jwks()).expect("jwks");
        let v2 = TestIssuer::claims(APP, TENANT, now());
        assert_eq!(check(&keys, ms.sign(&v2).expect("sign"), now()), Ok(()));

        let mut v1 = v2.clone();
        v1["ver"] = json!("1.0");
        v1["iss"] = json!(format!("https://sts.windows.net/{TENANT}/"));
        v1["appid"] = v1["azp"].take();
        assert_eq!(check(&keys, ms.sign(&v1).expect("sign"), now()), Ok(()));
    }

    #[test]
    fn refuses_a_signed_token_with_any_wrong_claim() {
        let ms = issuer();
        let keys = SigningKeys::parse(&ms.jwks()).expect("jwks");
        let other = "99999999-9999-9999-9999-999999999999";
        let cases: [(&str, Value, ValidationError); 7] = [
            ("aud", json!(other), ValidationError::WrongAudience),
            ("tid", json!(other), ValidationError::WrongTenant),
            ("iss", json!(format!("https://login.microsoftonline.com/{other}/v2.0")), ValidationError::WrongIssuer),
            ("iss", json!(format!("https://sts.windows.net/{TENANT}/")), ValidationError::WrongIssuer),
            ("azp", json!(other), ValidationError::WrongPublisher),
            ("azp", Value::Null, ValidationError::WrongPublisher),
            ("ver", json!("3.0"), ValidationError::Malformed),
        ];
        for (claim, value, expected) in cases {
            let mut claims = TestIssuer::claims(APP, TENANT, now());
            claims[claim] = value;
            assert_eq!(check(&keys, ms.sign(&claims).expect("sign"), now()), Err(expected), "{claim}");
        }
        // The v1.0 caller claim doesn't count in a v2.0 token.
        let mut claims = TestIssuer::claims(APP, TENANT, now());
        claims["appid"] = claims["azp"].take();
        assert_eq!(check(&keys, ms.sign(&claims).expect("sign"), now()), Err(ValidationError::WrongPublisher));
    }

    #[test]
    fn refuses_tokens_outside_their_time_allowing_for_clock_skew() {
        let ms = issuer();
        let keys = SigningKeys::parse(&ms.jwks()).expect("jwks");
        let token = ms.sign(&TestIssuer::claims(APP, TENANT, now())).expect("sign");
        assert_eq!(check(&keys, token.clone(), now() - Duration::minutes(4)), Ok(()));
        assert_eq!(check(&keys, token.clone(), now() - Duration::minutes(6)), Err(ValidationError::WrongTime));
        assert_eq!(check(&keys, token, now() + Duration::hours(25)), Err(ValidationError::WrongTime));
    }

    #[test]
    fn refuses_forged_tampered_unsigned_and_missing_tokens() {
        let ms = issuer();
        let keys = SigningKeys::parse(&ms.jwks()).expect("jwks");
        let claims = TestIssuer::claims(APP, TENANT, now());
        let genuine = ms.sign(&claims).expect("sign");

        // Someone else's key, under Microsoft's key id and under its own.
        let impostor = TestIssuer::new([0x22; 32], "key-1").expect("keygen");
        assert_eq!(check(&keys, impostor.sign(&claims).expect("sign"), now()), Err(ValidationError::BadSignature));
        let stranger = TestIssuer::new([0x22; 32], "key-2").expect("keygen");
        assert_eq!(check(&keys, stranger.sign(&claims).expect("sign"), now()), Err(ValidationError::UnknownKey));

        // New claims under a genuine signature.
        let mut parts: Vec<&str> = genuine.split('.').collect();
        let mut later = claims.clone();
        later["exp"] = json!(now().timestamp() + 999_999);
        let later = URL_SAFE_NO_PAD.encode(later.to_string());
        parts[1] = &later;
        assert_eq!(check(&keys, parts.join("."), now()), Err(ValidationError::BadSignature));

        // `alg: none`.
        let none = URL_SAFE_NO_PAD.encode(json!({"alg": "none", "kid": "key-1"}).to_string());
        let unsigned = format!("{none}.{}.", URL_SAFE_NO_PAD.encode(claims.to_string()));
        assert_eq!(check(&keys, unsigned, now()), Err(ValidationError::Malformed));

        assert_eq!(check(&keys, "garbage".into(), now()), Err(ValidationError::Malformed));
        assert_eq!(keys.verify_all(&[], APP, TENANT, now()), Err(ValidationError::Missing));
        // One bad token spoils the notification.
        assert_eq!(keys.verify_all(&[genuine, "garbage".into()], APP, TENANT, now()), Err(ValidationError::Malformed));
    }

    #[test]
    fn a_key_published_for_another_tenant_cannot_sign_for_this_one() {
        let ms = issuer();
        let jwks = ms.jwks().replace("{tenantid}", "99999999-9999-9999-9999-999999999999");
        let keys = SigningKeys::parse(&jwks).expect("jwks");
        let token = ms.sign(&TestIssuer::claims(APP, TENANT, now())).expect("sign");
        assert_eq!(check(&keys, token, now()), Err(ValidationError::WrongIssuer));
    }

    #[test]
    fn ignores_non_signing_jwks_and_rejects_oversized_or_extra_segment_tokens() {
        let ms = issuer();
        let enc_jwks = ms.jwks().replace(r#""use":"sig""#, r#""use":"enc""#);
        let enc_keys = SigningKeys::parse(&enc_jwks).expect("jwks");
        assert!(enc_keys.is_empty(), "encryption-only JWK must not be accepted for signature verification");

        let keys = SigningKeys::parse(&ms.jwks()).expect("jwks");
        let claims = TestIssuer::claims(APP, TENANT, now());
        let genuine = ms.sign(&claims).expect("sign");

        // Four-segment JWT is rejected as malformed before signature verification.
        let four_part = format!("{genuine}.extra");
        assert_eq!(check(&keys, four_part, now()), Err(ValidationError::Malformed));

        // Excessively many tokens in one envelope are rejected without unbounded RSA work.
        let too_many = vec![genuine; super::MAX_VALIDATION_TOKENS + 1];
        assert_eq!(keys.verify_all(&too_many, APP, TENANT, now()), Err(ValidationError::Malformed));

        // Mixed-case tenant id in claims and key issuer still validates.
        let upper_tenant = TENANT.to_ascii_uppercase();
        let jwks_tenant = ms.jwks().replace("{tenantid}", TENANT);
        let keys_tenant = SigningKeys::parse(&jwks_tenant).expect("jwks");
        let mut mixed = claims;
        mixed["tid"] = json!(upper_tenant);
        mixed["iss"] = json!(format!("https://login.microsoftonline.com/{upper_tenant}/v2.0"));
        assert_eq!(check(&keys_tenant, ms.sign(&mixed).expect("sign"), now()), Ok(()));
    }

    #[test]
    fn verifies_user_identity_tokens_and_rejects_wrong_audience_tenant_or_missing_oid() {
        let ms = issuer();
        let keys = SigningKeys::parse(&ms.jwks()).expect("jwks");
        let allowed = vec![APP.to_string()];

        let genuine = ms.sign(&TestIssuer::user_claims(APP, TENANT, "user-oid-123", now())).expect("sign");
        let verified = keys.verify_user_identity(&genuine, &allowed, TENANT, now()).expect("valid id_token");
        assert_eq!(verified.user_id, "user-oid-123");
        assert_eq!(verified.tenant_id, TENANT);

        // Graph access-token audience is rejected.
        let mut graph_aud = TestIssuer::user_claims(APP, TENANT, "user-oid-123", now());
        graph_aud["aud"] = json!("00000003-0000-0000-c000-000000000000");
        assert_eq!(keys.verify_user_identity(&ms.sign(&graph_aud).expect("sign"), &allowed, TENANT, now()), Err(ValidationError::WrongAudience));

        // Wrong tenant is rejected.
        let other_tid = "99999999-9999-9999-9999-999999999999";
        let wrong_tenant = ms.sign(&TestIssuer::user_claims(APP, other_tid, "user-oid-123", now())).expect("sign");
        assert_eq!(keys.verify_user_identity(&wrong_tenant, &allowed, TENANT, now()), Err(ValidationError::WrongTenant));

        // Missing or path-traversal oid is rejected.
        let mut no_oid = TestIssuer::user_claims(APP, TENANT, "../admin", now());
        assert_eq!(keys.verify_user_identity(&ms.sign(&no_oid).expect("sign"), &allowed, TENANT, now()), Err(ValidationError::MissingSubject));
        no_oid["oid"] = Value::Null;
        assert_eq!(keys.verify_user_identity(&ms.sign(&no_oid).expect("sign"), &allowed, TENANT, now()), Err(ValidationError::MissingSubject));
    }

    #[test]
    fn verifies_multi_tenant_user_identity_and_rejects_mismatched_issuer_or_bad_tenant() {
        let ms = issuer();
        let keys = SigningKeys::parse(&ms.jwks()).expect("jwks");
        let allowed = vec![APP.to_string()];

        let tenant_a = "11111111-1111-1111-1111-111111111111";
        let tenant_b = "22222222-2222-2222-2222-222222222222";
        let tok_a = ms.sign(&TestIssuer::user_claims(APP, tenant_a, "user-a", now())).expect("sign a");
        let tok_b = ms.sign(&TestIssuer::user_claims(APP, tenant_b, "user-b", now())).expect("sign b");

        let id_a = keys.verify_user_identity_any_tenant(&tok_a, &allowed, now()).expect("tenant a");
        assert_eq!(id_a.tenant_id, tenant_a);
        assert_eq!(id_a.user_id, "user-a");
        let id_b = keys.verify_user_identity_any_tenant(&tok_b, &allowed, now()).expect("tenant b");
        assert_eq!(id_b.tenant_id, tenant_b);
        assert_eq!(id_b.user_id, "user-b");

        // Issuer claiming a different tenant than `tid` is rejected.
        let mut mismatch = TestIssuer::user_claims(APP, tenant_a, "user-a", now());
        mismatch["iss"] = json!(format!("https://login.microsoftonline.com/{tenant_b}/v2.0"));
        assert_eq!(keys.verify_user_identity_any_tenant(&ms.sign(&mismatch).expect("sign"), &allowed, now()), Err(ValidationError::WrongIssuer));

        // Malformed / empty tenant ID is rejected.
        let mut bad_tid = TestIssuer::user_claims(APP, "../evil", "user-a", now());
        assert_eq!(keys.verify_user_identity_any_tenant(&ms.sign(&bad_tid).expect("sign"), &allowed, now()), Err(ValidationError::WrongTenant));
        bad_tid["tid"] = json!("");
        assert_eq!(keys.verify_user_identity_any_tenant(&ms.sign(&bad_tid).expect("sign"), &allowed, now()), Err(ValidationError::WrongTenant));
    }
}
