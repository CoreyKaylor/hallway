//! Verification of the `validationTokens` Microsoft Graph sends with rich change notifications.
//!
//! Each is a JWT signed by the Microsoft identity platform that says who published the
//! notification, and for which app and tenant. Rules:
//! <https://learn.microsoft.com/graph/change-notifications-with-resource-data#validation-tokens-in-the-change-notification>.

use std::collections::HashMap;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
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

    fn verify(&self, token: &str, app_id: &str, tenant: &str, now: DateTime<Utc>) -> Result<(), ValidationError> {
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
        check_claims(&part(claims)?, key, app_id, tenant, now)
    }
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

    /// The claims of a genuine v2.0 token, valid for a day from `now`.
    pub fn claims(app_id: &str, tenant: &str, now: DateTime<Utc>) -> serde_json::Value {
        serde_json::json!({
            "ver": "2.0", "aud": app_id, "tid": tenant, "iss": format!("https://login.microsoftonline.com/{tenant}/v2.0"),
            "azp": GRAPH_PUBLISHER_APP_ID, "nbf": now.timestamp(), "exp": now.timestamp() + 86_400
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
}
