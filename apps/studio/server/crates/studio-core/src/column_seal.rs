//! Application-column encryption at rest using AES-256-GCM with domain-separated subkeys.
//!
//! Each sealed value is stored as a self-describing versioned envelope:
//! `enc:v1:<base64(nonce_12_bytes || ciphertext || tag_16_bytes)>`.
//!
//! - Subkeys are derived per column purpose via HMAC-SHA256 from Studio's service secret
//!   (`STUDIO_HARNESS_SERVICE_SECRET`), so each table/column has an independent 256-bit key.
//! - Every write generates a fresh random 96-bit nonce via `ring::rand::SystemRandom`.
//! - Additional authenticated data (AAD) binds the ciphertext to `(purpose, row_id, owner_id)`
//!   using length-prefixed framing, preventing cross-row, cross-owner, or cross-table transplant.
//! - Backward-compatible reads (`open_or_legacy`) decrypt `enc:v1:` envelopes strictly (failing
//!   closed on tamper or wrong key) while continuing to read pre-upgrade plaintext rows during
//!   zero-downtime rolling deploys.

use crate::error::{AppError, AppResult};
use anyhow::anyhow;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

/// Envelope prefix for version 1 AES-256-GCM sealed column values.
pub const PREFIX: &str = "enc:v1:";
/// Prefix for version 1 keyed HMAC-SHA256 digests.
pub const HMAC_PREFIX: &str = "hmac:v1:";

/// Domain-separated purpose tags (one per table/column).
pub const ALERT_DESTINATION_HEADERS: &str = "alert_destinations.headers";
pub const ALERT_DESTINATION_SIGNING_SECRET: &str = "alert_destinations.signing_secret";
pub const ALERT_DESTINATION_REQUEST_HASH: &str = "alert_destinations.request_hash";
pub const MCP_EVENT_SUBSCRIPTION_SECRET: &str = "mcp_event_subscriptions.secret";
pub const MCP_EVENT_SUBSCRIPTION_PREVIOUS_SECRET: &str = "mcp_event_subscriptions.previous_secret";
pub const MCP_EVENT_SUBSCRIPTION_AUTH_HEADER: &str = "mcp_event_subscriptions.auth_header";
pub const IDENTITY_LOGIN_FLOW_SESSION_TOKEN: &str = "identity_login_flows.provider_session_token";

/// Non-secret sentinel stored in the legacy NOT NULL `mcp_event_subscriptions.secret` column
/// when the real secret is sealed in `secret_sealed`. Satisfies the legacy CHECK constraint
/// (`secret ~ '^whsec_' AND char_length(secret) <= 128`) without storing secret material.
pub const MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL: &str = "whsec_sealed";

const MINIMUM_SECRET_LEN: usize = 32;
const KEY_DERIVATION_DOMAIN: &[u8] = b"studio column-seal v1\0";

/// Resolves Studio's service secret from an explicit config value or `STUDIO_HARNESS_SERVICE_SECRET`.
pub fn resolve_secret(configured: Option<&str>) -> AppResult<Zeroizing<String>> {
    if let Some(secret) = configured.filter(|s| s.len() >= MINIMUM_SECRET_LEN) {
        return Ok(Zeroizing::new(secret.to_owned()));
    }
    crate::env::var("STUDIO_HARNESS_SERVICE_SECRET")
        .ok()
        .filter(|s| s.len() >= MINIMUM_SECRET_LEN)
        .map(Zeroizing::new)
        .ok_or_else(|| {
            AppError::NotConfigured(
                "Column encryption is not available: Studio has no service secret. Set STUDIO_HARNESS_SERVICE_SECRET."
                    .into(),
            )
        })
}

/// Returns true when `stored` carries the v1 sealed column envelope prefix.
pub fn is_sealed(stored: &str) -> bool {
    stored.starts_with(PREFIX)
}

fn derive_subkey(secret: &str, purpose: &str) -> Zeroizing<[u8; 32]> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes a key of any length");
    mac.update(KEY_DERIVATION_DOMAIN);
    mac.update(purpose.as_bytes());
    Zeroizing::new(mac.finalize().into_bytes().into())
}

fn build_aad(purpose: &str, row_id: &str, owner_id: &str) -> Vec<u8> {
    let mut aad =
        Vec::with_capacity(12 + purpose.len() + row_id.len() + owner_id.len());
    for part in [purpose.as_bytes(), row_id.as_bytes(), owner_id.as_bytes()] {
        let len = u32::try_from(part.len()).unwrap_or(u32::MAX);
        aad.extend_from_slice(&len.to_be_bytes());
        aad.extend_from_slice(part);
    }
    aad
}

fn aead_key(secret: &str, purpose: &str) -> AppResult<LessSafeKey> {
    let raw = derive_subkey(secret, purpose);
    let unbound = UnboundKey::new(&AES_256_GCM, &*raw)
        .map_err(|_| anyhow!("column sealing key could not be created for {purpose}"))?;
    Ok(LessSafeKey::new(unbound))
}

/// Encrypts `plaintext` into a versioned `enc:v1:...` envelope bound to `(purpose, row_id, owner_id)`.
pub fn seal(
    configured_secret: Option<&str>,
    purpose: &str,
    row_id: &str,
    owner_id: &str,
    plaintext: &str,
) -> AppResult<String> {
    let secret = resolve_secret(configured_secret)?;
    seal_with(&secret, purpose, row_id, owner_id, plaintext)
}

/// Encrypts `plaintext` with an explicit `secret` into a versioned `enc:v1:...` envelope.
pub fn seal_with(
    secret: &str,
    purpose: &str,
    row_id: &str,
    owner_id: &str,
    plaintext: &str,
) -> AppResult<String> {
    let mut nonce = [0u8; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| anyhow!("no random nonce available for {purpose}"))?;
    let mut buf = Zeroizing::new(plaintext.as_bytes().to_vec());
    let aad = build_aad(purpose, row_id, owner_id);
    aead_key(secret, purpose)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad.as_slice()),
            &mut *buf,
        )
        .map_err(|_| anyhow!("column value could not be sealed for {purpose}"))?;
    let mut combined = Vec::with_capacity(NONCE_LEN + buf.len());
    combined.extend_from_slice(&nonce);
    combined.extend_from_slice(&buf);
    Ok(format!("{PREFIX}{}", STANDARD.encode(&combined)))
}

/// Strictly decrypts a versioned `enc:v1:...` envelope bound to `(purpose, row_id, owner_id)`.
pub fn open(
    configured_secret: Option<&str>,
    purpose: &str,
    row_id: &str,
    owner_id: &str,
    stored: &str,
) -> AppResult<String> {
    let secret = resolve_secret(configured_secret)?;
    open_with(&secret, purpose, row_id, owner_id, stored)
}

/// Strictly decrypts a versioned `enc:v1:...` envelope with an explicit `secret`.
pub fn open_with(
    secret: &str,
    purpose: &str,
    row_id: &str,
    owner_id: &str,
    stored: &str,
) -> AppResult<String> {
    let broken = || AppError::from(anyhow!("sealed column value could not be opened for {purpose}"));
    let encoded = stored.strip_prefix(PREFIX).ok_or_else(broken)?;
    let raw = STANDARD.decode(encoded).map_err(|_| broken())?;
    if raw.len() < NONCE_LEN + AES_256_GCM.tag_len() {
        return Err(broken());
    }
    let (nonce_bytes, rest) = raw.split_at(NONCE_LEN);
    let nonce = Nonce::try_assume_unique_for_key(nonce_bytes).map_err(|_| broken())?;
    let mut buf = Zeroizing::new(rest.to_vec());
    let aad = build_aad(purpose, row_id, owner_id);
    let plain = aead_key(secret, purpose)?
        .open_in_place(nonce, Aad::from(aad.as_slice()), &mut buf)
        .map_err(|_| broken())?;
    String::from_utf8(plain.to_vec()).map_err(|_| broken())
}

/// Decrypts `stored` when it carries an `enc:v1:` envelope, rejects unknown `enc:v*:` versions,
/// and returns legacy pre-upgrade plaintext rows unchanged.
pub fn open_or_legacy(
    configured_secret: Option<&str>,
    purpose: &str,
    row_id: &str,
    owner_id: &str,
    stored: &str,
) -> AppResult<String> {
    if stored.starts_with(PREFIX) {
        open(configured_secret, purpose, row_id, owner_id, stored)
    } else if stored.starts_with("enc:v") {
        Err(anyhow!("unsupported sealed column version for {purpose}").into())
    } else {
        Ok(stored.to_owned())
    }
}

/// Decrypts `stored` with an explicit `secret` when sealed, or returns legacy plaintext unchanged.
pub fn open_or_legacy_with(
    secret: &str,
    purpose: &str,
    row_id: &str,
    owner_id: &str,
    stored: &str,
) -> AppResult<String> {
    if stored.starts_with(PREFIX) {
        open_with(secret, purpose, row_id, owner_id, stored)
    } else if stored.starts_with("enc:v") {
        Err(anyhow!("unsupported sealed column version for {purpose}").into())
    } else {
        Ok(stored.to_owned())
    }
}

/// Opens a required column that stores ciphertext in a companion `*_sealed` column (falling back
/// to the legacy plaintext column only when `sealed` is `None`).
pub fn open_required_sealed(
    configured_secret: Option<&str>,
    purpose: &str,
    row_id: &str,
    owner_id: &str,
    legacy: String,
    sealed: Option<String>,
) -> AppResult<String> {
    if let Some(sealed) = sealed {
        return open(configured_secret, purpose, row_id, owner_id, &sealed);
    }
    open_or_legacy(configured_secret, purpose, row_id, owner_id, &legacy)
}

/// Opens an optional column that stores ciphertext in a companion `*_sealed` column (falling back
/// to the legacy plaintext column only when `sealed` is `None`).
pub fn open_optional_sealed(
    configured_secret: Option<&str>,
    purpose: &str,
    row_id: &str,
    owner_id: &str,
    legacy: Option<String>,
    sealed: Option<String>,
) -> AppResult<Option<String>> {
    if let Some(sealed) = sealed {
        return Ok(Some(open(
            configured_secret,
            purpose,
            row_id,
            owner_id,
            &sealed,
        )?));
    }
    match legacy {
        Some(value) => Ok(Some(open_or_legacy(
            configured_secret,
            purpose,
            row_id,
            owner_id,
            &value,
        )?)),
        None => Ok(None),
    }
}

/// Computes a versioned keyed HMAC-SHA256 digest (`hmac:v1:<hex>`) using a purpose-derived subkey.
pub fn keyed_digest(
    configured_secret: Option<&str>,
    purpose: &str,
    data: &[u8],
) -> AppResult<String> {
    let secret = resolve_secret(configured_secret)?;
    Ok(keyed_digest_with(&secret, purpose, data))
}

/// Computes a versioned keyed HMAC-SHA256 digest (`hmac:v1:<hex>`) with an explicit `secret`.
pub fn keyed_digest_with(secret: &str, purpose: &str, data: &[u8]) -> String {
    let subkey = derive_subkey(secret, purpose);
    let mut mac =
        Hmac::<Sha256>::new_from_slice(&*subkey).expect("HMAC takes a key of any length");
    mac.update(data);
    format!("{HMAC_PREFIX}{}", hex::encode(mac.finalize().into_bytes()))
}

/// Constant-time match for a stored digest: keyed `hmac:` rows only match `keyed`;
/// legacy unprefixed rows match `legacy_unkeyed` for zero-downtime rollout compatibility.
pub fn digest_matches(stored: &str, keyed: &str, legacy_unkeyed: &str) -> bool {
    if stored.starts_with("hmac:") {
        bool::from(stored.as_bytes().ct_eq(keyed.as_bytes()))
    } else {
        bool::from(stored.as_bytes().ct_eq(legacy_unkeyed.as_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "a-studio-service-secret-of-32-characters";

    #[test]
    fn seal_open_roundtrip_and_aad_isolation() {
        let plaintext = "whsec_super_secret_signing_key_value";
        let sealed = seal_with(
            SECRET,
            MCP_EVENT_SUBSCRIPTION_SECRET,
            "sub_00000000000000000000000000000001",
            "grant-a",
            plaintext,
        )
        .unwrap();
        assert!(sealed.starts_with(PREFIX));
        assert!(!sealed.contains("whsec_"));
        assert!(!sealed.contains("super_secret"));

        // Unique random nonce per write.
        let sealed2 = seal_with(
            SECRET,
            MCP_EVENT_SUBSCRIPTION_SECRET,
            "sub_00000000000000000000000000000001",
            "grant-a",
            plaintext,
        )
        .unwrap();
        assert_ne!(sealed, sealed2);

        // Exact AAD opens cleanly.
        assert_eq!(
            open_with(
                SECRET,
                MCP_EVENT_SUBSCRIPTION_SECRET,
                "sub_00000000000000000000000000000001",
                "grant-a",
                &sealed,
            )
            .unwrap(),
            plaintext
        );

        // Cross-row transplant fails.
        assert!(
            open_with(
                SECRET,
                MCP_EVENT_SUBSCRIPTION_SECRET,
                "sub_00000000000000000000000000000002",
                "grant-a",
                &sealed,
            )
            .is_err()
        );

        // Cross-owner transplant fails.
        assert!(
            open_with(
                SECRET,
                MCP_EVENT_SUBSCRIPTION_SECRET,
                "sub_00000000000000000000000000000001",
                "grant-b",
                &sealed,
            )
            .is_err()
        );

        // Cross-purpose transplant fails.
        assert!(
            open_with(
                SECRET,
                MCP_EVENT_SUBSCRIPTION_PREVIOUS_SECRET,
                "sub_00000000000000000000000000000001",
                "grant-a",
                &sealed,
            )
            .is_err()
        );

        // Wrong secret fails.
        assert!(
            open_with(
                &"b".repeat(40),
                MCP_EVENT_SUBSCRIPTION_SECRET,
                "sub_00000000000000000000000000000001",
                "grant-a",
                &sealed,
            )
            .is_err()
        );

        // Tampered ciphertext fails.
        let mut raw = STANDARD.decode(sealed.strip_prefix(PREFIX).unwrap()).unwrap();
        *raw.last_mut().unwrap() ^= 0x01;
        let tampered = format!("{PREFIX}{}", STANDARD.encode(raw));
        assert!(
            open_with(
                SECRET,
                MCP_EVENT_SUBSCRIPTION_SECRET,
                "sub_00000000000000000000000000000001",
                "grant-a",
                &tampered,
            )
            .is_err()
        );
    }

    #[test]
    fn open_or_legacy_preserves_plaintext_and_rejects_unknown_versions() {
        assert_eq!(
            open_or_legacy_with(
                SECRET,
                ALERT_DESTINATION_SIGNING_SECRET,
                "row-1",
                "actor-1",
                "whsec_legacy_plaintext",
            )
            .unwrap(),
            "whsec_legacy_plaintext"
        );
        assert!(
            open_or_legacy_with(
                SECRET,
                ALERT_DESTINATION_SIGNING_SECRET,
                "row-1",
                "actor-1",
                "enc:v2:AAAA",
            )
            .is_err()
        );
        let sealed = seal_with(
            SECRET,
            ALERT_DESTINATION_SIGNING_SECRET,
            "row-1",
            "actor-1",
            "whsec_new_secret",
        )
        .unwrap();
        assert_eq!(
            open_or_legacy_with(
                SECRET,
                ALERT_DESTINATION_SIGNING_SECRET,
                "row-1",
                "actor-1",
                &sealed,
            )
            .unwrap(),
            "whsec_new_secret"
        );
    }

    #[test]
    fn keyed_digest_isolates_keyed_and_legacy_rows() {
        let keyed = keyed_digest_with(SECRET, ALERT_DESTINATION_REQUEST_HASH, b"payload");
        assert!(keyed.starts_with(HMAC_PREFIX));
        let legacy = "deadbeef";
        assert!(digest_matches(&keyed, &keyed, legacy));
        assert!(!digest_matches(&keyed, "hmac:v1:other", legacy));
        assert!(digest_matches(legacy, &keyed, legacy));
        assert!(!digest_matches("other", &keyed, legacy));
    }
}
