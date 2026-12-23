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
//! - [`backfill`] encrypts any pre-upgrade plaintext rows idempotently at startup right after SQL
//!   migrations, clearing plaintext columns in place. Runtime reads are strict and never fall
//!   back to plaintext.
//!
//! # Rollback and secret-preservation notes
//!
//! - **One-way upgrade once backfilled:** Although migration
//!   `20261204020942_mcp_event_subscriptions_sealed_columns.sql` is schema-additive, the upgrade
//!   is **not rollback-safe** once [`backfill`] has run. Plaintext columns are cleared in place
//!   (`whsec_sealed` sentinel in `mcp_event_subscriptions.secret`, `NULL` in `previous_secret` and
//!   `auth_header`, and `enc:v1:...` envelopes in `alert_destinations` and `identity_login_flows`),
//!   so an older Studio binary rolled back onto the database cannot read sealed webhook, alert
//!   destination, or login-flow credentials until Studio rolls forward again. (The merged SQL
//!   migration file itself is left untouched to preserve its `_sqlx_migrations` SHA-384 checksum.)
//! - **Preserve `STUDIO_HARNESS_SERVICE_SECRET` across restores:** Changing
//!   `STUDIO_HARNESS_SERVICE_SECRET` makes all sealed rows in `alert_destinations`,
//!   `mcp_event_subscriptions`, and `identity_login_flows` unreadable (as well as `team_messages`).
//!   A database restored into another environment—for example, a hosted tenant database restored
//!   into a new namespace—must keep its original `STUDIO_HARNESS_SERVICE_SECRET`.
//! - **When the old secret is gone:** the restore passes its time in [`RESTORED_AT`], and
//!   [`lost`] tells rows that can never be opened again from every other failure.

use crate::error::{AppError, AppResult};
use anyhow::anyhow;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::Value;
use sha2::Sha256;
use sqlx::{PgPool, Row};
use std::{collections::BTreeSet, sync::Mutex};
use subtle::ConstantTimeEq;
use uuid::Uuid;
use zeroize::Zeroizing;

/// Envelope prefix for version 1 AES-256-GCM sealed column values.
pub const PREFIX: &str = "enc:v1:";
/// Prefix for version 1 keyed HMAC-SHA256 digests.
pub const HMAC_PREFIX: &str = "hmac:v1:";
/// Prefix for version 1 keyed digests wrapped from pre-upgrade legacy SHA-256 hashes.
pub const HMAC_LEGACY_PREFIX: &str = "hmac:v1:legacy:";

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

/// When this database was restored from an earlier installation, in milliseconds since 1970.
/// The tenant manager sets it for a workspace it imported, and for no other.
pub const RESTORED_AT: &str = "STUDIO_RESTORED_AT";

const MINIMUM_SECRET_LEN: usize = 32;
const KEY_DERIVATION_DOMAIN: &[u8] = b"studio column-seal v1\0";
const BACKFILL_LOCK_KEY: &str = "studio-column-seal-backfill-v1";

/// Counts of legacy plaintext rows encrypted and cleared by [`backfill`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BackfillReport {
    pub alert_destinations: u64,
    pub mcp_event_subscriptions: u64,
    pub identity_login_flows: u64,
}

impl BackfillReport {
    pub fn total(&self) -> u64 {
        self.alert_destinations + self.mcp_event_subscriptions + self.identity_login_flows
    }
}

/// Validates at startup that Studio's column-sealing secret is configured and meets the minimum
/// length. Refuses startup with a clear, actionable message if missing or too short.
pub fn require_secret(configured: Option<&str>) -> anyhow::Result<()> {
    resolve_secret(configured).map(|_| ()).map_err(|_| {
        anyhow!(
            "Studio cannot start: STUDIO_HARNESS_SERVICE_SECRET is missing or shorter than {MINIMUM_SECRET_LEN} characters. Set STUDIO_HARNESS_SERVICE_SECRET and restart Studio."
        )
    })
}

/// Resolves Studio's service secret from an explicit config value or `STUDIO_HARNESS_SERVICE_SECRET`.
pub fn resolve_secret(configured: Option<&str>) -> AppResult<Zeroizing<String>> {
    if let Some(secret) = configured {
        if secret.len() >= MINIMUM_SECRET_LEN {
            return Ok(Zeroizing::new(secret.to_owned()));
        }
        return Err(AppError::NotConfigured(
            "Column encryption is not available: STUDIO_HARNESS_SERVICE_SECRET is shorter than 32 characters."
                .into(),
        ));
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

/// Whether a value in `table` that does not open can never be opened again: its row was last
/// sealed before this database was restored, so the key was the earlier installation's. Only
/// then may a caller give the row up. Any other failure can be a wrong setting that someone
/// corrects, so the row stays as it is. Each answer is logged once for a table.
pub fn lost(table: &'static str, sealed_at_millis: i64) -> bool {
    let lost = sealed_before(
        crate::env::var(RESTORED_AT).ok().as_deref(),
        sealed_at_millis,
    );
    static REPORTED: Mutex<BTreeSet<(&str, bool)>> = Mutex::new(BTreeSet::new());
    if REPORTED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert((table, lost))
    {
        if lost {
            tracing::warn!(
                table,
                "rows sealed before the restore do not open; their secrets are lost"
            );
        } else {
            tracing::error!(
                table,
                "a sealed row does not open with Studio's service secret; it was not changed"
            );
        }
    }
    lost
}

fn sealed_before(restored_at: Option<&str>, sealed_at_millis: i64) -> bool {
    restored_at
        .and_then(|at| at.parse::<i64>().ok())
        .is_some_and(|at| sealed_at_millis < at)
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
    let mut aad = Vec::with_capacity(12 + purpose.len() + row_id.len() + owner_id.len());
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
/// Rejects plaintext, unknown versions, wrong keys, and tampered or transplanted ciphertexts.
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
    let broken = || {
        AppError::from(anyhow!(
            "sealed column value could not be opened for {purpose}"
        ))
    };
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

/// Strictly opens a required column stored in a companion `*_sealed` column.
/// Never falls back to plaintext: `sealed` must be `Some("enc:v1:...")`.
pub fn open_required_sealed(
    configured_secret: Option<&str>,
    purpose: &str,
    row_id: &str,
    owner_id: &str,
    _legacy: String,
    sealed: Option<String>,
) -> AppResult<String> {
    let sealed = sealed.ok_or_else(|| {
        AppError::from(anyhow!(
            "unsealed column value for {purpose}; run startup column encryption backfill"
        ))
    })?;
    open(configured_secret, purpose, row_id, owner_id, &sealed)
}

/// Strictly opens an optional column stored in a companion `*_sealed` column.
/// Never falls back to plaintext: a non-null `legacy` without `sealed` is rejected.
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
    if legacy.is_some() {
        return Err(anyhow!(
            "unsealed column value for {purpose}; run startup column encryption backfill"
        )
        .into());
    }
    Ok(None)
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
    let mut mac = Hmac::<Sha256>::new_from_slice(&*subkey).expect("HMAC takes a key of any length");
    mac.update(data);
    format!("{HMAC_PREFIX}{}", hex::encode(mac.finalize().into_bytes()))
}

/// Wraps a pre-upgrade legacy unkeyed SHA-256 hex digest with a keyed HMAC-SHA256
/// (`hmac:v1:legacy:<hex>`) during backfill so no unkeyed hashes remain in PostgreSQL while
/// preserving idempotent retry matching for pre-upgrade rows.
pub fn keyed_legacy_digest_with(secret: &str, purpose: &str, legacy_hex: &str) -> String {
    let subkey = derive_subkey(secret, purpose);
    let mut mac = Hmac::<Sha256>::new_from_slice(&*subkey).expect("HMAC takes a key of any length");
    mac.update(b"legacy\0");
    mac.update(legacy_hex.as_bytes());
    format!(
        "{HMAC_LEGACY_PREFIX}{}",
        hex::encode(mac.finalize().into_bytes())
    )
}

/// Constant-time match for a stored keyed digest (`hmac:v1:...` or backfilled `hmac:v1:legacy:...`).
/// Unkeyed hashes are never accepted at runtime.
pub fn digest_matches(stored: &str, keyed: &str, keyed_legacy: &str) -> bool {
    if stored.starts_with(HMAC_LEGACY_PREFIX) {
        bool::from(stored.as_bytes().ct_eq(keyed_legacy.as_bytes()))
    } else if stored.starts_with(HMAC_PREFIX) {
        bool::from(stored.as_bytes().ct_eq(keyed.as_bytes()))
    } else {
        false
    }
}

/// Idempotently encrypts all remaining plaintext credential rows across `alert_destinations`,
/// `mcp_event_subscriptions`, and `identity_login_flows`, clearing all plaintext columns in place.
///
/// Once this backfill has committed, older Studio binaries cannot read sealed webhook, alert
/// destination, or login-flow credentials on rollback until Studio rolls forward again, and
/// database restores must preserve `STUDIO_HARNESS_SERVICE_SECRET`.
///
/// Runs inside a single transaction guarded by a PostgreSQL advisory lock so concurrent replicas
/// serialize safely. Re-running once all rows are sealed is a fast no-op.
pub async fn backfill(pool: &PgPool, configured_secret: Option<&str>) -> AppResult<BackfillReport> {
    let secret = resolve_secret(configured_secret)?;
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(BACKFILL_LOCK_KEY)
        .execute(&mut *tx)
        .await?;

    let mut report = BackfillReport::default();

    // 1. alert_destinations: seal plaintext headers/signing_secret and key legacy request_hash.
    let alert_rows = sqlx::query(
        "SELECT id, actor_id, headers, signing_secret, request_hash \
         FROM alert_destinations \
         WHERE jsonb_typeof(headers) <> 'string' \
            OR (headers #>> '{}') NOT LIKE 'enc:v1:%' \
            OR signing_secret NOT LIKE 'enc:v1:%' \
            OR request_hash NOT LIKE 'hmac:v1:%' \
         ORDER BY id \
         FOR UPDATE",
    )
    .fetch_all(&mut *tx)
    .await?;
    for row in alert_rows {
        let id: Uuid = row.get("id");
        let actor_id: Uuid = row.get("actor_id");
        let id_str = id.to_string();
        let actor_str = actor_id.to_string();

        let headers: Value = row.get("headers");
        let new_headers = match &headers {
            Value::String(s) if is_sealed(s) => headers,
            _ => {
                let encoded = serde_json::to_string(&headers)
                    .map_err(|_| anyhow!("alert_destinations.headers could not be encoded"))?;
                Value::String(seal_with(
                    &secret,
                    ALERT_DESTINATION_HEADERS,
                    &id_str,
                    &actor_str,
                    &encoded,
                )?)
            }
        };

        let signing_secret: String = row.get("signing_secret");
        let new_signing_secret = if is_sealed(&signing_secret) {
            signing_secret
        } else {
            seal_with(
                &secret,
                ALERT_DESTINATION_SIGNING_SECRET,
                &id_str,
                &actor_str,
                &signing_secret,
            )?
        };

        let request_hash: String = row.get("request_hash");
        let new_request_hash = if request_hash.starts_with(HMAC_PREFIX) {
            request_hash
        } else {
            keyed_legacy_digest_with(&secret, ALERT_DESTINATION_REQUEST_HASH, &request_hash)
        };

        sqlx::query(
            "UPDATE alert_destinations \
             SET headers = $2, signing_secret = $3, request_hash = $4 \
             WHERE id = $1",
        )
        .bind(id)
        .bind(new_headers)
        .bind(new_signing_secret)
        .bind(new_request_hash)
        .execute(&mut *tx)
        .await?;
        report.alert_destinations += 1;
    }

    // 2. mcp_event_subscriptions: move secret/previous_secret/auth_header into *_sealed and clear plaintext.
    let sub_rows = sqlx::query(
        "SELECT id, grant_id, secret, secret_sealed, previous_secret, previous_secret_sealed, auth_header, auth_header_sealed \
         FROM mcp_event_subscriptions \
         WHERE secret_sealed IS NULL \
            OR secret <> $1 \
            OR previous_secret IS NOT NULL \
            OR auth_header IS NOT NULL \
         ORDER BY id \
         FOR UPDATE",
    )
    .bind(MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL)
    .fetch_all(&mut *tx)
    .await?;
    for row in sub_rows {
        let id: String = row.get("id");
        let grant_id: Uuid = row.get("grant_id");
        let grant_str = grant_id.to_string();

        let legacy_secret: String = row.get("secret");
        let sealed_secret: Option<String> = row.get("secret_sealed");
        let new_secret_sealed = match sealed_secret {
            Some(s) if is_sealed(&s) => s,
            _ => seal_with(
                &secret,
                MCP_EVENT_SUBSCRIPTION_SECRET,
                &id,
                &grant_str,
                &legacy_secret,
            )?,
        };

        let legacy_prev: Option<String> = row.get("previous_secret");
        let sealed_prev: Option<String> = row.get("previous_secret_sealed");
        let new_prev_sealed = match sealed_prev {
            Some(s) if is_sealed(&s) => Some(s),
            _ => legacy_prev
                .as_deref()
                .map(|p| {
                    seal_with(
                        &secret,
                        MCP_EVENT_SUBSCRIPTION_PREVIOUS_SECRET,
                        &id,
                        &grant_str,
                        p,
                    )
                })
                .transpose()?,
        };

        let legacy_auth: Option<String> = row.get("auth_header");
        let sealed_auth: Option<String> = row.get("auth_header_sealed");
        let new_auth_sealed = match sealed_auth {
            Some(s) if is_sealed(&s) => Some(s),
            _ => legacy_auth
                .as_deref()
                .map(|a| {
                    seal_with(
                        &secret,
                        MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
                        &id,
                        &grant_str,
                        a,
                    )
                })
                .transpose()?,
        };

        sqlx::query(
            "UPDATE mcp_event_subscriptions \
             SET secret = $2, secret_sealed = $3, previous_secret = NULL, previous_secret_sealed = $4, auth_header = NULL, auth_header_sealed = $5 \
             WHERE id = $1",
        )
        .bind(&id)
        .bind(MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL)
        .bind(&new_secret_sealed)
        .bind(&new_prev_sealed)
        .bind(&new_auth_sealed)
        .execute(&mut *tx)
        .await?;
        report.mcp_event_subscriptions += 1;
    }

    // 3. identity_login_flows: seal any non-empty plaintext provider_session_token.
    let flow_rows = sqlx::query(
        "SELECT id_hash, binding_hash, provider_session_token \
         FROM identity_login_flows \
         WHERE provider_session_token <> '' \
           AND provider_session_token NOT LIKE 'enc:v1:%' \
         ORDER BY id_hash \
         FOR UPDATE",
    )
    .fetch_all(&mut *tx)
    .await?;
    for row in flow_rows {
        let id_hash: String = row.get("id_hash");
        let binding_hash: String = row.get("binding_hash");
        let token: String = row.get("provider_session_token");
        let sealed_token = seal_with(
            &secret,
            IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
            &id_hash,
            &binding_hash,
            &token,
        )?;
        sqlx::query(
            "UPDATE identity_login_flows \
             SET provider_session_token = $2 \
             WHERE id_hash = $1",
        )
        .bind(&id_hash)
        .bind(&sealed_token)
        .execute(&mut *tx)
        .await?;
        report.identity_login_flows += 1;
    }

    tx.commit().await?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "a-studio-service-secret-of-32-characters";

    #[test]
    fn only_a_row_sealed_before_a_known_restore_is_lost() {
        assert!(sealed_before(Some("1798000000000"), 1_797_999_999_999));
        assert!(!sealed_before(Some("1798000000000"), 1_798_000_000_000));
        for no_restore in [None, Some(""), Some("yesterday")] {
            assert!(!sealed_before(no_restore, 0));
        }
    }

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
        let mut raw = STANDARD
            .decode(sealed.strip_prefix(PREFIX).unwrap())
            .unwrap();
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
    fn strict_open_rejects_plaintext_and_unknown_versions() {
        assert!(
            open_with(
                SECRET,
                ALERT_DESTINATION_SIGNING_SECRET,
                "row-1",
                "actor-1",
                "whsec_legacy_plaintext",
            )
            .is_err()
        );
        assert!(
            open_with(
                SECRET,
                ALERT_DESTINATION_SIGNING_SECRET,
                "row-1",
                "actor-1",
                "enc:v2:AAAA",
            )
            .is_err()
        );
        assert!(
            open_required_sealed(
                Some(SECRET),
                MCP_EVENT_SUBSCRIPTION_SECRET,
                "sub_1",
                "grant-1",
                "whsec_legacy".into(),
                None,
            )
            .is_err()
        );
        assert!(
            open_optional_sealed(
                Some(SECRET),
                MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
                "sub_1",
                "grant-1",
                Some("Bearer legacy".into()),
                None,
            )
            .is_err()
        );
        assert_eq!(
            open_optional_sealed(
                Some(SECRET),
                MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
                "sub_1",
                "grant-1",
                None,
                None,
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn require_secret_fails_fast_when_missing_or_short() {
        let prev = std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET");
        unsafe { std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET") };

        let err = require_secret(None).unwrap_err().to_string();
        assert!(err.contains("STUDIO_HARNESS_SERVICE_SECRET"), "{err}");
        assert!(require_secret(Some("too-short")).is_err());
        assert!(require_secret(Some(SECRET)).is_ok());

        if let Some(val) = prev {
            unsafe { std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", val) };
        }
    }

    #[test]
    fn keyed_digest_rejects_unkeyed_and_matches_backfilled_legacy() {
        let keyed = keyed_digest_with(SECRET, ALERT_DESTINATION_REQUEST_HASH, b"payload");
        let keyed_legacy =
            keyed_legacy_digest_with(SECRET, ALERT_DESTINATION_REQUEST_HASH, "deadbeef");
        assert!(keyed.starts_with(HMAC_PREFIX));
        assert!(keyed_legacy.starts_with(HMAC_LEGACY_PREFIX));
        assert!(digest_matches(&keyed, &keyed, &keyed_legacy));
        assert!(digest_matches(&keyed_legacy, &keyed, &keyed_legacy));
        // Unkeyed legacy hash is rejected at runtime.
        assert!(!digest_matches("deadbeef", &keyed, &keyed_legacy));
        assert!(!digest_matches(&keyed, "hmac:v1:other", &keyed_legacy));
    }
}
