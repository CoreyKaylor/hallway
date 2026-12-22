//! Stateless HMAC-SHA256 signed webhook tokens and channel identifiers.
//!
//! A hook token carries `version (1B) || key_id (1B) || channel_id (16B) || expires_unix (8B) ||
//! mac (16B)` (42 bytes, 56 base64url chars). Any relay replica verifies both Microsoft Graph's
//! `?validationToken=` handshake and webhook deliveries in nanoseconds without a database lookup.

use std::fmt;
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, TimeZone, Utc};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2_11::Sha256;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

const TOKEN_VERSION: u8 = 1;
const PAYLOAD_LEN: usize = 1 + 1 + 16 + 8;
const MAC_LEN: usize = 16;
const TOKEN_BYTES: usize = PAYLOAD_LEN + MAC_LEN;

/// 128-bit random channel identifier encoded as 22 URL-safe base64 characters.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ChannelId([u8; 16]);

impl ChannelId {
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Shard index for lock-striped in-memory channel tables.
    pub const fn shard(&self, shard_count: usize) -> usize {
        if shard_count == 0 { 0 } else { (self.0[0] as usize) % shard_count }
    }

    pub fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }
}

impl fmt::Display for ChannelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.encode())
    }
}

impl fmt::Debug for ChannelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ChannelId({})", self.encode())
    }
}

impl FromStr for ChannelId {
    type Err = TokenError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let decoded = URL_SAFE_NO_PAD.decode(s).map_err(|_| TokenError::Malformed)?;
        let bytes: [u8; 16] = decoded.try_into().map_err(|_| TokenError::Malformed)?;
        Ok(Self(bytes))
    }
}

impl Serialize for ChannelId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.encode())
    }
}

impl<'de> Deserialize<'de> for ChannelId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        s.parse().map_err(serde::de::Error::custom)
    }
}

/// 256-bit HMAC signing key for stateless hook tokens.
#[derive(Clone)]
pub struct HookSecret([u8; 32]);

impl HookSecret {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for HookSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("HookSecret([REDACTED])")
    }
}

/// Active signing key plus an optional previous key for zero-downtime secret rotation.
#[derive(Clone, Debug)]
pub struct KeyRing {
    current_id: u8,
    current: HookSecret,
    previous: Option<(u8, HookSecret)>,
}

/// Verified claims extracted from a signed hook token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedHook {
    pub channel_id: ChannelId,
    pub expires_at: DateTime<Utc>,
    pub key_id: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenError {
    Malformed,
    UnsupportedVersion,
    UnknownKey,
    InvalidSignature,
    Expired,
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TokenError::Malformed => f.write_str("malformed hook token"),
            TokenError::UnsupportedVersion => f.write_str("unsupported hook token version"),
            TokenError::UnknownKey => f.write_str("unknown signing key"),
            TokenError::InvalidSignature => f.write_str("invalid hook token signature"),
            TokenError::Expired => f.write_str("hook token expired"),
        }
    }
}

impl std::error::Error for TokenError {}

impl KeyRing {
    /// Create a key ring with one active secret (`key_id = 1`).
    pub const fn single(secret: HookSecret) -> Self {
        Self::with_id(1, secret)
    }

    /// Create a key ring with one active secret and explicit `current_id`.
    pub const fn with_id(current_id: u8, current: HookSecret) -> Self {
        Self { current_id, current, previous: None }
    }

    /// Create a key ring supporting verification with a previous secret during rotation.
    pub const fn with_previous(current_id: u8, current: HookSecret, previous_id: u8, previous: HookSecret) -> Self {
        Self { current_id, current, previous: Some((previous_id, previous)) }
    }

    /// Mint a stateless signed hook token valid until `expires_at`.
    pub fn sign(&self, channel_id: ChannelId, expires_at: DateTime<Utc>) -> String {
        let mut raw = [0u8; TOKEN_BYTES];
        raw[0] = TOKEN_VERSION;
        raw[1] = self.current_id;
        raw[2..18].copy_from_slice(channel_id.as_bytes());
        raw[18..26].copy_from_slice(&expires_at.timestamp().to_be_bytes());
        let tag = compute_mac(&self.current, &raw[..PAYLOAD_LEN]);
        raw[PAYLOAD_LEN..].copy_from_slice(&tag);
        URL_SAFE_NO_PAD.encode(raw)
    }

    /// Verify a hook token's signature and expiry at `now`.
    pub fn verify(&self, token: &str, now: DateTime<Utc>) -> Result<VerifiedHook, TokenError> {
        // 42 bytes always encodes to 56 base64url chars without padding.
        if token.len() != 56 {
            return Err(TokenError::Malformed);
        }
        let decoded = URL_SAFE_NO_PAD.decode(token).map_err(|_| TokenError::Malformed)?;
        let raw: [u8; TOKEN_BYTES] = decoded.try_into().map_err(|_| TokenError::Malformed)?;
        if raw[0] != TOKEN_VERSION {
            return Err(TokenError::UnsupportedVersion);
        }
        let key_id = raw[1];
        let payload = &raw[..PAYLOAD_LEN];
        let tag = &raw[PAYLOAD_LEN..];
        let verified = if key_id == self.current_id {
            let current_ok = bool::from(compute_mac(&self.current, payload).ct_eq(tag));
            // Fall back to the previous secret when operators rotate `RELAY_SECRET` ->
            // `RELAY_PREVIOUS_SECRET` without bumping `RELAY_KEY_ID` / `RELAY_PREVIOUS_KEY_ID`.
            current_ok || self.previous.as_ref().is_some_and(|(_, prev)| bool::from(compute_mac(prev, payload).ct_eq(tag)))
        } else if let Some((prev_id, ref prev)) = self.previous
            && prev_id == key_id
        {
            bool::from(compute_mac(prev, payload).ct_eq(tag))
        } else {
            return Err(TokenError::UnknownKey);
        };
        if !verified {
            return Err(TokenError::InvalidSignature);
        }
        let mut cid = [0u8; 16];
        cid.copy_from_slice(&raw[2..18]);
        let mut ts_bytes = [0u8; 8];
        ts_bytes.copy_from_slice(&raw[18..26]);
        let ts = i64::from_be_bytes(ts_bytes);
        let expires_at = Utc.timestamp_opt(ts, 0).single().ok_or(TokenError::Malformed)?;
        if expires_at <= now {
            return Err(TokenError::Expired);
        }
        Ok(VerifiedHook { channel_id: ChannelId::from_bytes(cid), expires_at, key_id })
    }
}

fn compute_mac(secret: &HookSecret, payload: &[u8]) -> [u8; MAC_LEN] {
    let mut out = [0u8; MAC_LEN];
    if let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) {
        mac.update(payload);
        let full = mac.finalize().into_bytes();
        out.copy_from_slice(&full[..MAC_LEN]);
    }
    out
}

/// Parse a 32-byte secret from either 64 hex characters or 43-44 base64/base64url characters.
///
/// # Errors
/// Returns an error message when the input does not decode to 32 bytes.
pub fn parse_secret(input: &str) -> Result<HookSecret, String> {
    let trimmed = input.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut out = [0u8; 32];
        let (pairs, _) = trimmed.as_bytes().as_chunks::<2>();
        for (i, &[hi_b, lo_b]) in pairs.iter().enumerate() {
            let hi = hex_nibble(hi_b).ok_or_else(|| "invalid hex digit".to_string())?;
            let lo = hex_nibble(lo_b).ok_or_else(|| "invalid hex digit".to_string())?;
            out[i] = (hi << 4) | lo;
        }
        return Ok(HookSecret::from_bytes(out));
    }
    if let Ok(bytes) = URL_SAFE_NO_PAD.decode(trimmed)
        && bytes.len() == 32
    {
        let mut out = [0u8; 32];
        out.copy_from_slice(&bytes);
        return Ok(HookSecret::from_bytes(out));
    }
    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(trimmed)
        && bytes.len() == 32
    {
        let mut out = [0u8; 32];
        out.copy_from_slice(&bytes);
        return Ok(HookSecret::from_bytes(out));
    }
    Err("secret must be 64 hex characters or 32 bytes in base64/base64url".to_string())
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone, Utc};

    use super::{ChannelId, HookSecret, KeyRing, TokenError, parse_secret};

    fn fixed_now() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).single().expect("valid timestamp")
    }

    #[test]
    fn sign_verify_and_reject_tampering_or_expiry() {
        let ring = KeyRing::single(HookSecret::from_bytes([0x42; 32]));
        let cid = ChannelId::from_bytes([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        let now = fixed_now();
        let expires = now + Duration::hours(1);

        let tok = ring.sign(cid, expires);
        let verified = ring.verify(&tok, now).expect("valid token");
        assert_eq!(verified.channel_id, cid);
        assert_eq!(verified.expires_at, expires);

        // Expired token fails.
        assert_eq!(ring.verify(&tok, expires), Err(TokenError::Expired));

        // Flip one character in the signature.
        let mut tampered = tok.into_bytes();
        let last = tampered.len() - 1;
        tampered[last] = if tampered[last] == b'A' { b'B' } else { b'A' };
        let tampered = String::from_utf8(tampered).expect("ascii");
        assert_eq!(ring.verify(&tampered, now), Err(TokenError::InvalidSignature));
    }

    #[test]
    fn key_rotation_accepts_previous_and_current_keys() {
        let old_secret = HookSecret::from_bytes([0x11; 32]);
        let new_secret = HookSecret::from_bytes([0x22; 32]);
        let old_ring = KeyRing::single(old_secret.clone());
        let rotated_ring = KeyRing::with_previous(2, new_secret, 1, old_secret);

        let cid = ChannelId::from_bytes([9; 16]);
        let now = fixed_now();
        let expires = now + Duration::minutes(30);

        let old_tok = old_ring.sign(cid, expires);
        let new_tok = rotated_ring.sign(cid, expires);

        let v_old = rotated_ring.verify(&old_tok, now).expect("previous key verifies");
        let v_new = rotated_ring.verify(&new_tok, now).expect("current key verifies");
        assert_eq!(v_old.channel_id, cid);
        assert_eq!(v_old.key_id, 1);
        assert_eq!(v_new.channel_id, cid);
        assert_eq!(v_new.key_id, 2);

        // Rotating RELAY_SECRET -> RELAY_PREVIOUS_SECRET without bumping RELAY_KEY_ID /
        // RELAY_PREVIOUS_KEY_ID (defaults: current_id = 1, previous_id = 0) must still verify
        // existing tokens signed with the previous secret under key_id = 1.
        let default_ids_ring = KeyRing::with_previous(1, HookSecret::from_bytes([0x22; 32]), 0, HookSecret::from_bytes([0x11; 32]));
        let v_fallback = default_ids_ring.verify(&old_tok, now).expect("previous secret fallback verifies");
        assert_eq!(v_fallback.channel_id, cid);
        let new_default_tok = default_ids_ring.sign(cid, expires);
        assert_eq!(default_ids_ring.verify(&new_default_tok, now).expect("new key verifies").channel_id, cid);
        // Unrelated key_id still fails with UnknownKey.
        assert_eq!(default_ids_ring.verify(&new_tok, now), Err(TokenError::UnknownKey));
    }

    #[test]
    fn parse_secret_supports_hex_and_base64() {
        let hex = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
        let s = parse_secret(hex).expect("hex secret");
        assert_eq!(s.as_bytes()[0], 0x00);
        assert_eq!(s.as_bytes()[15], 0xff);

        assert!(parse_secret("too-short").is_err());
    }
}
