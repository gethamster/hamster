//! App secrets kept in Studio's own database, encrypted one secret at a time.
//!
//! Each row of `app_secrets` holds the key ID, a random 96-bit nonce and the AES-256-GCM
//! ciphertext with its tag. The additional authenticated data is the row's own ID and its
//! owner (project, chat install or provider connection), so a row copied to another owner or
//! ID does not decrypt. Other tables keep the opaque reference `studio-secret-<row id>`.
//!
//! The keys come from the install: `STUDIO_SECRETS_KEYS` (or a file named by
//! `STUDIO_SECRETS_KEYS_FILE`) lists `<key id>:<base64 of 32 bytes>` pairs, comma separated;
//! the first is the current key. No value, ciphertext or key byte is ever logged.
use super::*;
use base64::Engine as _;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use sqlx::PgPool;
use std::sync::OnceLock;
use zeroize::Zeroizing;

/// Every reference to an encrypted row starts with this; no Google reference does.
pub(crate) const PREFIX: &str = "studio-secret-";
const SETTING: &str = "STUDIO_SECRETS_KEYS";
const SETTING_FILE: &str = "STUDIO_SECRETS_KEYS_FILE";
/// The largest value Studio stores, the same bound the Google storage had.
const MAX_VALUE: usize = 65_536;

/// The install's keys. The first is the current key, which encrypts every new row.
pub(crate) struct Keys {
    keys: Vec<(String, LessSafeKey)>,
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keys")
            .field("ids", &self.ids().collect::<Vec<_>>())
            .finish()
    }
}

impl Keys {
    /// Parses the setting's text. An error names what is wrong, never a key byte.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let mut keys: Vec<(String, LessSafeKey)> = Vec::new();
        for (index, pair) in text.trim().split(',').enumerate() {
            let pair = pair.trim();
            let (id, encoded) = pair
                .split_once(':')
                .ok_or_else(|| format!("entry {} is not <key id>:<base64 key>", index + 1))?;
            if id.is_empty()
                || id.len() > 32
                || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return Err(format!(
                    "entry {} has a key ID that is not 1 to 32 letters, digits or -",
                    index + 1
                ));
            }
            if keys.iter().any(|(known, _)| known == id) {
                return Err(format!("key `{id}` is listed twice"));
            }
            let bytes = Zeroizing::new(
                base64::engine::general_purpose::STANDARD
                    .decode(encoded.trim())
                    .map_err(|_| format!("key `{id}` is not base64"))?,
            );
            if bytes.len() != 32 {
                return Err(format!("key `{id}` is not 32 bytes"));
            }
            let key = UnboundKey::new(&AES_256_GCM, &bytes)
                .map_err(|_| format!("key `{id}` cannot be used"))?;
            keys.push((id.to_owned(), LessSafeKey::new(key)));
        }
        if keys.is_empty() {
            return Err("no key is listed".into());
        }
        Ok(Self { keys })
    }

    pub(crate) fn current(&self) -> &str {
        &self.keys[0].0
    }

    pub(crate) fn ids(&self) -> impl Iterator<Item = &str> {
        self.keys.iter().map(|(id, _)| id.as_str())
    }

    fn key(&self, id: &str) -> Option<&LessSafeKey> {
        self.keys
            .iter()
            .find(|(known, _)| known == id)
            .map(|(_, key)| key)
    }
}

/// The install's keys, read once. `Ok(None)` is an install that gives no key.
fn configured() -> &'static Result<Option<Keys>, String> {
    static KEYS: OnceLock<Result<Option<Keys>, String>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let text = match (
            studio_core::env::var(SETTING).ok(),
            studio_core::env::var(SETTING_FILE).ok(),
        ) {
            (Some(text), _) => Zeroizing::new(text),
            (None, Some(path)) => Zeroizing::new(
                std::fs::read_to_string(&path)
                    .map_err(|error| format!("{SETTING_FILE} cannot be read: {}", error.kind()))?,
            ),
            (None, None) => return Ok(None),
        };
        Keys::parse(&text)
            .map(Some)
            .map_err(|problem| format!("{SETTING} is not valid: {problem}"))
    })
}

/// Logs once at start what the install's keys allow, by key ID only.
pub(crate) fn report_configuration() {
    match configured() {
        Ok(Some(keys)) => tracing::info!(
            current = keys.current(),
            keys = keys.ids().count(),
            "App secrets are stored encrypted in Studio's database"
        ),
        Ok(None) => tracing::info!(
            "No app secret encryption key is set; secrets saved in the app cannot be stored in Studio's database"
        ),
        Err(problem) => tracing::error!(%problem, "App secret encryption keys are not valid"),
    }
}

static POOL: OnceLock<PgPool> = OnceLock::new();

/// Remembers the server's pool for the app secret storage. The first call wins.
pub(crate) fn register(pool: &PgPool) {
    let _ = POOL.set(pool.clone());
}

fn unavailable(detail: impl std::fmt::Display) -> AppError {
    AppError::Unavailable(format!("Credential storage is unavailable: {detail}."))
}

fn missing_key() -> AppError {
    unavailable(
        "this install has no encryption key for app secrets. Set STUDIO_SECRETS_KEYS, or run the installer's refresh, then restart Studio",
    )
}

/// The keys and pool, or why app secrets cannot be stored here.
pub(crate) fn ready() -> AppResult<(&'static Keys, &'static PgPool)> {
    let keys = match configured() {
        Ok(Some(keys)) => keys,
        Ok(None) => return Err(missing_key()),
        Err(problem) => return Err(unavailable(problem)),
    };
    let pool = POOL
        .get()
        .ok_or_else(|| unavailable("the database is not connected yet"))?;
    Ok((keys, pool))
}

pub(crate) fn available() -> bool {
    ready().is_ok()
}

pub(crate) fn is_reference(reference: &str) -> bool {
    reference.starts_with(PREFIX)
}

pub(crate) fn reference(id: Uuid) -> String {
    format!("{PREFIX}{id}")
}

pub(crate) fn row_id(reference: &str) -> AppResult<Uuid> {
    reference
        .strip_prefix(PREFIX)
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or(AppError::Forbidden)
}

fn aad(id: Uuid, owner: Uuid) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    bytes[..16].copy_from_slice(id.as_bytes());
    bytes[16..].copy_from_slice(owner.as_bytes());
    bytes
}

/// One sealed value: the key ID, nonce and ciphertext with its tag.
pub(crate) struct Sealed {
    pub(crate) key_id: String,
    pub(crate) nonce: [u8; 12],
    pub(crate) ciphertext: Vec<u8>,
}

pub(crate) fn seal(keys: &Keys, id: Uuid, owner: Uuid, value: &str) -> AppResult<Sealed> {
    if value.len() > MAX_VALUE {
        return Err(AppError::Invalid(
            "The secret is larger than 64 KB. Use a smaller value.".into(),
        ));
    }
    let key_id = keys.current();
    let key = keys.key(key_id).ok_or_else(missing_key)?;
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).map_err(|_| unavailable("no random bytes are available"))?;
    let mut ciphertext = value.as_bytes().to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(aad(id, owner)),
        &mut ciphertext,
    )
    .map_err(|_| unavailable("the secret could not be encrypted"))?;
    Ok(Sealed {
        key_id: key_id.to_owned(),
        nonce,
        ciphertext,
    })
}

pub(crate) fn open(
    keys: &Keys,
    id: Uuid,
    owner: Uuid,
    key_id: &str,
    nonce: &[u8],
    ciphertext: &[u8],
) -> AppResult<Zeroizing<String>> {
    let key = keys
        .key(key_id)
        .ok_or_else(|| unavailable(format_args!("key `{key_id}` is missing")))?;
    let nonce: [u8; 12] = nonce
        .try_into()
        .map_err(|_| unavailable("a stored secret is damaged"))?;
    let mut bytes = Zeroizing::new(ciphertext.to_vec());
    let plain = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad(id, owner)),
            &mut bytes,
        )
        .map_err(|_| {
            unavailable(format_args!(
                "a stored secret does not open with key `{key_id}`"
            ))
        })?;
    let text = std::str::from_utf8(plain).map_err(|_| unavailable("a stored secret is damaged"))?;
    Ok(Zeroizing::new(text.to_owned()))
}

/// Encrypts the value into a new row and returns its reference.
pub(crate) async fn store_with<'e, E>(
    executor: E,
    keys: &Keys,
    owner: Uuid,
    id: Uuid,
    value: &str,
    moved_from: Option<&str>,
) -> AppResult<String>
where
    E: sqlx::PgExecutor<'e>,
{
    let sealed = seal(keys, id, owner, value)?;
    sqlx::query(
        "INSERT INTO app_secrets(id,owner_id,key_id,nonce,ciphertext,moved_from) VALUES($1,$2,$3,$4,$5,$6)",
    )
    .bind(id)
    .bind(owner)
    .bind(&sealed.key_id)
    .bind(&sealed.nonce[..])
    .bind(&sealed.ciphertext)
    .bind(moved_from)
    .execute(executor)
    .await?;
    Ok(reference(id))
}

/// Decrypts the row the reference names, for its owner only.
pub(crate) async fn read_with<'e, E>(
    executor: E,
    keys: &Keys,
    owner: Uuid,
    reference: &str,
) -> AppResult<Zeroizing<String>>
where
    E: sqlx::PgExecutor<'e>,
{
    let id = row_id(reference)?;
    let row = sqlx::query("SELECT owner_id,key_id,nonce,ciphertext FROM app_secrets WHERE id=$1")
        .bind(id)
        .fetch_optional(executor)
        .await?
        .ok_or_else(|| unavailable("the stored secret was removed. Enter it again"))?;
    if row.get::<Uuid, _>("owner_id") != owner {
        return Err(AppError::Forbidden);
    }
    open(
        keys,
        id,
        owner,
        row.get("key_id"),
        row.get("nonce"),
        row.get("ciphertext"),
    )
}

/// Deletes the row, so nothing can read it again. Needs no key.
pub(crate) async fn revoke_with<'e, E>(executor: E, owner: Uuid, reference: &str) -> AppResult<()>
where
    E: sqlx::PgExecutor<'e>,
{
    let id = row_id(reference)?;
    sqlx::query("DELETE FROM app_secrets WHERE id=$1 AND owner_id=$2")
        .bind(id)
        .bind(owner)
        .execute(executor)
        .await?;
    Ok(())
}

pub(crate) async fn store(owner: Uuid, id: Uuid, value: &str) -> AppResult<String> {
    let (keys, pool) = ready()?;
    store_with(pool, keys, owner, id, value, None).await
}

pub(crate) async fn read(owner: Uuid, reference: &str) -> AppResult<String> {
    let (keys, pool) = ready()?;
    let value = read_with(pool, keys, owner, reference).await?;
    Ok(String::from(value.as_str()))
}

/// A revoke needs only the database, never a key, so a lost key never blocks it.
pub(crate) async fn revoke(owner: Uuid, reference: &str) -> AppResult<()> {
    let pool = POOL
        .get()
        .ok_or_else(|| unavailable("the database is not connected yet"))?;
    revoke_with(pool, owner, reference).await
}

/// The number of stored secrets per key ID, from the key ID column only.
pub(crate) async fn counts(pool: &PgPool) -> AppResult<Vec<(String, i64)>> {
    Ok(
        sqlx::query_as("SELECT key_id, count(*) FROM app_secrets GROUP BY key_id ORDER BY key_id")
            .fetch_all(pool)
            .await?,
    )
}

/// What Settings, the admin API and the `studio secrets keys` command show: per key ID, how
/// many secrets use it and whether this install has it.
pub(crate) async fn key_report(pool: &PgPool) -> AppResult<Value> {
    let keys = match configured() {
        Ok(Some(keys)) => Some(keys),
        _ => None,
    };
    let problem = configured().as_ref().err().cloned();
    let counts = counts(pool).await?;
    let mut rows: Vec<Value> = counts
        .iter()
        .map(|(id, count)| {
            json!({
                "keyId": id,
                "secrets": count,
                "current": keys.is_some_and(|k| k.current() == id),
                "present": keys.is_some_and(|k| k.key(id).is_some()),
            })
        })
        .collect();
    if let Some(keys) = keys {
        for id in keys.ids() {
            if !counts.iter().any(|(known, _)| known == id) {
                rows.push(json!({
                    "keyId": id,
                    "secrets": 0,
                    "current": keys.current() == id,
                    "present": true,
                }));
            }
        }
    }
    Ok(json!({
        "configured": keys.is_some(),
        "currentKeyId": keys.map(Keys::current),
        "problem": problem,
        "keys": rows,
    }))
}

/// Re-encrypts rows still on an older key with the current key, in small batches, each in
/// its own transaction. Rows whose key is not listed are left alone and counted.
pub(crate) async fn reencrypt_older(pool: &PgPool, keys: &Keys) -> AppResult<(u64, u64)> {
    let older: Vec<String> = keys
        .ids()
        .filter(|id| *id != keys.current())
        .map(str::to_owned)
        .collect();
    let mut moved = 0u64;
    let mut failed = 0u64;
    if older.is_empty() {
        return Ok((moved, failed));
    }
    let mut skip: Vec<Uuid> = Vec::new();
    loop {
        let mut tx = pool.begin().await?;
        let rows = sqlx::query(
            "SELECT id,owner_id,key_id,nonce,ciphertext FROM app_secrets WHERE key_id = ANY($1) AND NOT (id = ANY($2)) ORDER BY id LIMIT 50 FOR UPDATE SKIP LOCKED",
        )
        .bind(&older)
        .bind(&skip)
        .fetch_all(&mut *tx)
        .await?;
        if rows.is_empty() {
            return Ok((moved, failed));
        }
        for row in rows {
            let id: Uuid = row.get("id");
            let owner: Uuid = row.get("owner_id");
            let opened = open(
                keys,
                id,
                owner,
                row.get("key_id"),
                row.get("nonce"),
                row.get("ciphertext"),
            );
            let Ok(value) = opened else {
                tracing::warn!(%id, key_id = row.get::<String, _>("key_id"), "An app secret could not be re-encrypted");
                skip.push(id);
                failed += 1;
                continue;
            };
            let sealed = seal(keys, id, owner, &value)?;
            sqlx::query("UPDATE app_secrets SET key_id=$2,nonce=$3,ciphertext=$4 WHERE id=$1")
                .bind(id)
                .bind(&sealed.key_id)
                .bind(&sealed.nonce[..])
                .bind(&sealed.ciphertext)
                .execute(&mut *tx)
                .await?;
            moved += 1;
        }
        tx.commit().await?;
    }
}

/// Starts the background re-encryption after a key rotation.
pub(crate) fn start_rotation(pool: PgPool) {
    let Ok(Some(keys)) = configured() else {
        return;
    };
    if keys.ids().count() < 2 {
        return;
    }
    studio_core::db_pool::spawn("app secret rotation", async move {
        match reencrypt_older(&pool, keys).await {
            Ok((moved, failed)) => tracing::info!(
                moved,
                failed,
                current = keys.current(),
                "App secrets on older keys were re-encrypted"
            ),
            Err(error) => tracing::warn!(%error, "Re-encrypting app secrets on older keys stopped"),
        }
    });
}

#[cfg(test)]
pub(crate) fn test_keys(text: &str) -> Keys {
    Keys::parse(text).expect("test keys")
}

#[cfg(test)]
#[path = "sealed_tests.rs"]
mod tests;
