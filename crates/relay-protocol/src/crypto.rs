//! Client-side Microsoft Graph change-notification encryption (`includeResourceData: true`).
//!
//! Each Hallway client generates an ephemeral RSA-2048 keypair and self-signed DER X.509v3
//! certificate in memory. Microsoft Graph encrypts change payloads to that certificate; the relay
//! forwards the opaque ciphertext verbatim, and only the client can decrypt it:
//!
//! 1. Unwrap `dataKey` with `RSA-OAEP-SHA1`.
//! 2. Verify `HMAC-SHA256(key, decoded_data) == decoded_dataSignature` in constant time.
//! 3. Decrypt `decoded_data` with `AES-256-CBC` + PKCS#7 padding using `IV = key[0..16]`.

use std::fmt;

use aes::Aes256;
use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Duration, Utc};
use hmac::{Hmac, KeyInit, Mac};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::SeedableRng;
use rsa::traits::PublicKeyParts;
use rsa::{Oaep, Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey};
use sha1::Sha1;
use sha2::Digest as _;
use sha2_11::Sha256 as Sha256_11;

use crate::wire::GraphEncryptedContent;

type HmacSha256 = Hmac<Sha256_11>;
type Aes256CbcDec = cbc::Decryptor<Aes256>;

/// Ephemeral RSA-2048 keypair + self-signed DER X.509v3 certificate for Graph rich notifications.
pub struct EphemeralKey {
    private: RsaPrivateKey,
    cert_der: Vec<u8>,
    cert_base64: String,
    cert_id: String,
}

impl fmt::Debug for EphemeralKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EphemeralKey").field("cert_id", &self.cert_id).field("cert_bytes", &self.cert_der.len()).finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CryptoError {
    KeyGen(String),
    CertificateSign(String),
    InvalidBase64(&'static str),
    KeyUnwrapFailed,
    InvalidSymmetricKeyLength(usize),
    InvalidSignature,
    DecryptionFailed,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CryptoError::KeyGen(e) => write!(f, "RSA key generation failed: {e}"),
            CryptoError::CertificateSign(e) => write!(f, "certificate signing failed: {e}"),
            CryptoError::InvalidBase64(field) => write!(f, "invalid base64 in encryptedContent.{field}"),
            CryptoError::KeyUnwrapFailed => f.write_str("failed to decrypt symmetric dataKey"),
            CryptoError::InvalidSymmetricKeyLength(n) => write!(f, "unexpected symmetric key length: {n} bytes (expected 32)"),
            CryptoError::InvalidSignature => f.write_str("HMAC-SHA256 dataSignature verification failed"),
            CryptoError::DecryptionFailed => f.write_str("AES-256-CBC decryption failed"),
        }
    }
}

impl std::error::Error for CryptoError {}

impl EphemeralKey {
    /// Generate an ephemeral 2048-bit RSA keypair and self-signed X.509v3 certificate valid from
    /// `now - 1h` to `now + 7d`.
    ///
    /// `seed` must come from a cryptographic OS/browser random source (or a fixed seed in tests).
    ///
    /// # Errors
    /// Returns [`CryptoError`] if RSA key generation or certificate signing fails.
    pub fn generate_from_seed(seed: [u8; 32], now: DateTime<Utc>) -> Result<Self, CryptoError> {
        let rsa_seed = derive_subkey(&seed, b"hallway/graph-rsa-key/v1", &[]);
        let mut rng = ChaCha20Rng::from_seed(rsa_seed);
        let private = RsaPrivateKey::new(&mut rng, 2048).map_err(|e| CryptoError::KeyGen(e.to_string()))?;
        Self::from_private_key(private, now)
    }

    /// Build a self-signed certificate around an existing RSA private key (useful for fast tests).
    fn from_private_key(private: RsaPrivateKey, now: DateTime<Utc>) -> Result<Self, CryptoError> {
        let cert_der = build_self_signed_cert(&private, now)?;
        let cert_base64 = STANDARD.encode(&cert_der);
        let thumbprint = sha2::Sha256::digest(&cert_der);
        let cert_id = encode_hex(&thumbprint[..8]);
        Ok(Self { private, cert_der, cert_base64, cert_id })
    }

    /// Base64-encoded DER X.509 certificate for Graph's `encryptionCertificate` field.
    pub fn certificate_base64(&self) -> &str {
        &self.cert_base64
    }

    /// Raw DER X.509 certificate bytes.
    pub fn certificate_der(&self) -> &[u8] {
        &self.cert_der
    }

    /// Short stable identifier for Graph's `encryptionCertificateId` field.
    pub fn certificate_id(&self) -> &str {
        &self.cert_id
    }

    /// Public key corresponding to this ephemeral keypair.
    pub fn public_key(&self) -> RsaPublicKey {
        RsaPublicKey::from(&self.private)
    }

    /// Verify and decrypt Microsoft Graph `encryptedContent` into the raw UTF-8 JSON resource.
    ///
    /// # Errors
    /// Fails if base64 decoding, RSA-OAEP-SHA1 unwrapping, constant-time HMAC-SHA256 verification,
    /// or AES-256-CBC/PKCS#7 decryption fails.
    pub fn decrypt(&self, content: &GraphEncryptedContent) -> Result<Vec<u8>, CryptoError> {
        let encrypted_key = STANDARD.decode(content.data_key.trim()).map_err(|_| CryptoError::InvalidBase64("dataKey"))?;
        let signature = STANDARD.decode(content.data_signature.trim()).map_err(|_| CryptoError::InvalidBase64("dataSignature"))?;
        let ciphertext = STANDARD.decode(content.data.trim()).map_err(|_| CryptoError::InvalidBase64("data"))?;

        let padding = Oaep::new::<Sha1>();
        let sym_key = self.private.decrypt(padding, &encrypted_key).map_err(|_| CryptoError::KeyUnwrapFailed)?;
        let key: [u8; 32] = sym_key.try_into().map_err(|v: Vec<u8>| CryptoError::InvalidSymmetricKeyLength(v.len()))?;

        let mut mac = HmacSha256::new_from_slice(&key).map_err(|_| CryptoError::InvalidSignature)?;
        mac.update(&ciphertext);
        mac.verify_slice(&signature).map_err(|_| CryptoError::InvalidSignature)?;

        let mut iv = [0u8; 16];
        iv.copy_from_slice(&key[..16]);
        let decryptor = Aes256CbcDec::new(&key.into(), &iv.into());
        decryptor.decrypt_padded_vec::<Pkcs7>(&ciphertext).map_err(|_| CryptoError::DecryptionFailed)
    }
}

/// The `clientState` of the `seq`th Graph subscription made with `seed`.
///
/// Graph echoes it in plain text through the relay, and `seed` also makes the private key, so it
/// is a domain-separated one-way HMAC-SHA256: seeing any number of states says nothing about the
/// seed or the RSA key.
pub fn client_state(seed: &[u8; 32], seq: u64) -> String {
    encode_hex(&derive_subkey(seed, b"hallway/graph-client-state/v1", &seq.to_be_bytes()))
}

fn derive_subkey(seed: &[u8; 32], domain: &[u8], extra: &[u8]) -> [u8; 32] {
    // A key padded with zeros to the hash's block size is the same HMAC key.
    let mut key = [0u8; 64];
    key[..32].copy_from_slice(seed);
    let mut mac = HmacSha256::new(&key.into());
    mac.update(domain);
    mac.update(extra);
    mac.finalize().into_bytes().into()
}

/// Produce a Microsoft Graph–compatible [`GraphEncryptedContent`] for tests.
#[cfg(any(test, feature = "test-encrypt"))]
pub fn encrypt_for_test(
    public_key: &RsaPublicKey,
    cert_id: &str,
    sym_key: [u8; 32],
    rng_seed: [u8; 32],
    plaintext: &[u8],
) -> Result<GraphEncryptedContent, CryptoError> {
    use aes::cipher::BlockModeEncrypt;
    type Aes256CbcEnc = cbc::Encryptor<Aes256>;

    let mut iv = [0u8; 16];
    iv.copy_from_slice(&sym_key[..16]);
    let ciphertext = Aes256CbcEnc::new(&sym_key.into(), &iv.into()).encrypt_padded_vec::<Pkcs7>(plaintext);

    let mut mac = HmacSha256::new_from_slice(&sym_key).map_err(|_| CryptoError::InvalidSignature)?;
    mac.update(&ciphertext);
    let signature = mac.finalize().into_bytes();

    let mut rng = ChaCha20Rng::from_seed(rng_seed);
    let encrypted_key = public_key.encrypt(&mut rng, Oaep::new::<Sha1>(), &sym_key).map_err(|_| CryptoError::KeyUnwrapFailed)?;

    Ok(GraphEncryptedContent {
        data: STANDARD.encode(&ciphertext),
        data_signature: STANDARD.encode(signature),
        data_key: STANDARD.encode(&encrypted_key),
        encryption_certificate_id: Some(cert_id.to_string()),
        encryption_certificate_thumbprint: None,
    })
}

/// Build a minimal, standards-compliant DER-encoded self-signed X.509v3 certificate containing the
/// RSA public key and signed with `sha256WithRSAEncryption`.
fn build_self_signed_cert(private: &RsaPrivateKey, now: DateTime<Utc>) -> Result<Vec<u8>, CryptoError> {
    // OID 1.2.840.113549.1.1.11 (sha256WithRSAEncryption) + NULL params
    const SHA256_WITH_RSA_ALG: &[u8] = &[0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00];
    // OID 1.2.840.113549.1.1.1 (rsaEncryption) + NULL params
    const RSA_ENCRYPTION_ALG: &[u8] = &[0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01, 0x05, 0x00];
    // OID 2.5.4.3 (commonName)
    const OID_COMMON_NAME: &[u8] = &[0x06, 0x03, 0x55, 0x04, 0x03];

    // [0] EXPLICIT INTEGER v3 (2)
    let version = der_tlv(0xa0, &der_tlv(0x02, &[0x02]));

    // Positive 8-byte serial number (ensure MSB is 0 and non-zero). It comes from the public
    // modulus: the certificate is sent out, so nothing in it may reveal the key's seed.
    let mut serial_bytes = [0u8; 8];
    for (dst, &src) in serial_bytes.iter_mut().zip(sha2::Sha256::digest(private.n().to_bytes_be()).iter()) {
        *dst = src;
    }
    serial_bytes[0] &= 0x7f;
    if serial_bytes.iter().all(|&b| b == 0) {
        serial_bytes[7] = 1;
    }
    let serial = der_unsigned_integer(&serial_bytes);

    // Subject / Issuer: SEQUENCE { SET { SEQUENCE { OID(CN), UTF8String("hallway-ephemeral") } } }
    let mut cn_attr = Vec::new();
    cn_attr.extend_from_slice(OID_COMMON_NAME);
    cn_attr.extend_from_slice(&der_tlv(0x0c, b"hallway-ephemeral"));
    let name = der_tlv(0x30, &der_tlv(0x31, &der_tlv(0x30, &cn_attr)));

    // Validity: notBefore = now - 1h, notAfter = now + 7d (UTCTime YYMMDDHHMMSSZ).
    let not_before = (now - Duration::hours(1)).format("%y%m%d%H%M%SZ").to_string();
    let not_after = (now + Duration::days(7)).format("%y%m%d%H%M%SZ").to_string();
    let mut validity_inner = Vec::new();
    validity_inner.extend_from_slice(&der_tlv(0x17, not_before.as_bytes()));
    validity_inner.extend_from_slice(&der_tlv(0x17, not_after.as_bytes()));
    let validity = der_tlv(0x30, &validity_inner);

    // SubjectPublicKeyInfo: SEQUENCE { rsaEncryption, BIT STRING(RSAPublicKey) }
    let n_bytes = private.n().to_bytes_be();
    let e_bytes = private.e().to_bytes_be();
    let mut rsa_pub_inner = Vec::with_capacity(n_bytes.len() + e_bytes.len() + 16);
    rsa_pub_inner.extend_from_slice(&der_unsigned_integer(&n_bytes));
    rsa_pub_inner.extend_from_slice(&der_unsigned_integer(&e_bytes));
    let rsa_pub_der = der_tlv(0x30, &rsa_pub_inner);

    let mut spki_inner = Vec::with_capacity(RSA_ENCRYPTION_ALG.len() + rsa_pub_der.len() + 8);
    spki_inner.extend_from_slice(RSA_ENCRYPTION_ALG);
    spki_inner.extend_from_slice(&der_bit_string(&rsa_pub_der));
    let spki = der_tlv(0x30, &spki_inner);

    // TBSCertificate
    let mut tbs_inner = Vec::with_capacity(spki.len() + 128);
    tbs_inner.extend_from_slice(&version);
    tbs_inner.extend_from_slice(&serial);
    tbs_inner.extend_from_slice(SHA256_WITH_RSA_ALG);
    tbs_inner.extend_from_slice(&name);
    tbs_inner.extend_from_slice(&validity);
    tbs_inner.extend_from_slice(&name);
    tbs_inner.extend_from_slice(&spki);
    let tbs_der = der_tlv(0x30, &tbs_inner);

    // Sign SHA-256(TBSCertificate) with RSASSA-PKCS1-v1_5.
    let digest = sha2::Sha256::digest(&tbs_der);
    let sig = private.sign(Pkcs1v15Sign::new::<sha2::Sha256>(), &digest).map_err(|e| CryptoError::CertificateSign(e.to_string()))?;

    let mut cert_inner = Vec::with_capacity(tbs_der.len() + SHA256_WITH_RSA_ALG.len() + sig.len() + 16);
    cert_inner.extend_from_slice(&tbs_der);
    cert_inner.extend_from_slice(SHA256_WITH_RSA_ALG);
    cert_inner.extend_from_slice(&der_bit_string(&sig));
    Ok(der_tlv(0x30, &cert_inner))
}

fn der_tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(value.len() + 6);
    out.push(tag);
    let len = value.len();
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xff {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xffff {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xff) as u8);
    } else {
        out.push(0x83);
        out.push((len >> 16) as u8);
        out.push(((len >> 8) & 0xff) as u8);
        out.push((len & 0xff) as u8);
    }
    out.extend_from_slice(value);
    out
}

fn der_unsigned_integer(bytes: &[u8]) -> Vec<u8> {
    let stripped = match bytes.iter().position(|&b| b != 0) {
        Some(idx) => &bytes[idx..],
        None => &[0],
    };
    if stripped[0] & 0x80 != 0 {
        let mut padded = Vec::with_capacity(stripped.len() + 1);
        padded.push(0x00);
        padded.extend_from_slice(stripped);
        der_tlv(0x02, &padded)
    } else {
        der_tlv(0x02, stripped)
    }
}

fn der_bit_string(bytes: &[u8]) -> Vec<u8> {
    let mut inner = Vec::with_capacity(bytes.len() + 1);
    inner.push(0x00); // 0 unused bits
    inner.extend_from_slice(bytes);
    der_tlv(0x03, &inner)
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use chrono::{TimeZone, Utc};

    use super::{CryptoError, EphemeralKey, client_state, encrypt_for_test};

    #[test]
    fn generates_valid_der_cert_and_decrypts_graph_rich_payload() {
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 15, 0, 0).single().expect("valid time");
        let key = EphemeralKey::generate_from_seed([0x5a; 32], now).expect("keygen");

        // Certificate is a DER SEQUENCE (0x30) and round-trips through base64.
        let der = STANDARD.decode(key.certificate_base64()).expect("valid base64 cert");
        assert_eq!(der, key.certificate_der());
        assert_eq!(der.first(), Some(&0x30));
        assert_eq!(key.certificate_id().len(), 16);

        let plaintext = br#"{"id":"1700000000000","body":{"content":"Hello encrypted Graph!"}}"#;
        let encrypted = encrypt_for_test(&key.public_key(), key.certificate_id(), [0x33; 32], [0x77; 32], plaintext).expect("encrypt");

        let decrypted = key.decrypt(&encrypted).expect("decrypt");
        assert_eq!(decrypted, plaintext);

        // Tampering with ciphertext fails HMAC verification before decryption.
        let mut bad_sig = encrypted.clone();
        let mut raw = STANDARD.decode(&bad_sig.data).expect("b64");
        raw[0] ^= 0x01;
        bad_sig.data = STANDARD.encode(&raw);
        assert_eq!(key.decrypt(&bad_sig), Err(CryptoError::InvalidSignature));

        // Wrong key cannot unwrap dataKey.
        let other = EphemeralKey::generate_from_seed([0x99; 32], now).expect("other keygen");
        assert_eq!(other.decrypt(&encrypted), Err(CryptoError::KeyUnwrapFailed));
    }

    #[test]
    fn client_states_differ_and_never_expose_the_seed_byte_by_byte() {
        let seed: [u8; 32] = std::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(11));
        let state = client_state(&seed, 1);
        assert_eq!(state.len(), 64);
        assert_eq!(state, client_state(&seed, 1), "a renewed check compares against the same state");
        assert_ne!(state, client_state(&seed, 2));

        // A state mixed from seed bytes changes in one or two places when one seed byte does; a
        // one-way function changes nearly everywhere, whichever byte it was.
        for i in 0..seed.len() {
            let mut other = seed;
            other[i] ^= 1;
            let changed = state.bytes().zip(client_state(&other, 1).bytes()).filter(|(a, b)| a != b).count();
            assert!(changed > 32, "seed byte {i} changed only {changed} of 64 digits");
        }
    }

    #[test]
    fn the_certificate_does_not_carry_seed_bytes() {
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 15, 0, 0).single().expect("valid time");
        let seed: [u8; 32] = std::array::from_fn(|i| (i as u8).wrapping_mul(37).wrapping_add(11));
        let key = EphemeralKey::generate_from_seed(seed, now).expect("keygen");
        assert!(!key.certificate_der().windows(7).any(|w| w == &seed[1..8]));
    }
}
