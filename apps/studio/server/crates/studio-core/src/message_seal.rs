//! Message bodies at rest: AES-256-GCM under a key derived from the Studio service secret, so
//! the database alone, such as a dump or a backup, does not show what members wrote to each
//! other. The server that holds the secret still reads them, and webhooks still carry the text.
//! The message ID is bound to its ciphertext, so a body cannot be moved to another message.
use crate::error::{AppError, AppResult};
use anyhow::anyhow;
use hmac::{Hmac, Mac};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::Sha256;
use uuid::Uuid;

/// The key version new bodies are sealed with. To rotate, add a version and keep deriving the
/// older ones for the bodies they sealed.
pub const VERSION: i64 = 1;
const SEAL_CONTEXT: &[u8] = b"studio team-messages seal v1";
const DIGEST_CONTEXT: &[u8] = b"studio team-messages digest v1";
/// The digest scheme new messages store in `digest_version`: the keyed digest alone.
/// Version 0 marks receipts stored before versioning, keyed or unkeyed SHA256; replay never
/// rewrites them, so a row's version always names the scheme that wrote its digest. A new
/// scheme (another context or key) takes the next version.
pub const DIGEST_VERSION: i64 = 1;

/// The Studio service secret every deployment already holds (`STUDIO_HARNESS_SERVICE_SECRET`).
fn secret() -> AppResult<String> {
    crate::env::var("STUDIO_HARNESS_SERVICE_SECRET")
        .ok()
        .filter(|s| s.len() >= 32)
        .ok_or_else(|| {
            AppError::NotConfigured(
                "Messages are not available: Studio has no service secret. Set STUDIO_HARNESS_SERVICE_SECRET.".into(),
            )
        })
}

/// HMAC-SHA256 derivation: each purpose gets its own key, and no key reveals the secret.
fn derive(secret: &str, context: &[u8]) -> [u8; 32] {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC takes a key of any length");
    mac.update(context);
    mac.finalize().into_bytes().into()
}

fn key(secret: &str, version: i64) -> AppResult<LessSafeKey> {
    if version != VERSION {
        return Err(anyhow!("message key version {version} is unknown").into());
    }
    let unbound = UnboundKey::new(&AES_256_GCM, &derive(secret, SEAL_CONTEXT))
        .map_err(|_| anyhow!("message key could not be made"))?;
    Ok(LessSafeKey::new(unbound))
}

/// `nonce || ciphertext || tag` for message `id`'s body, under the current key version.
pub fn seal(id: Uuid, body: &str) -> AppResult<Vec<u8>> {
    seal_with(&secret()?, id, body)
}

/// The body sealed for message `id` under key `version`.
pub fn open(version: i64, id: Uuid, sealed: &[u8]) -> AppResult<String> {
    open_with(&secret()?, version, id, sealed)
}

/// A keyed digest of a draft's content, so a stored digest does not confirm a guessed message.
pub fn digest(content: &[u8]) -> AppResult<String> {
    Ok(digest_with(&secret()?, content))
}

/// The unkeyed SHA256 digest messages stored before digests were keyed.
pub fn legacy_digest(content: &[u8]) -> String {
    hex::encode(<Sha256 as sha2::Digest>::digest(content))
}

/// Whether `stored`, written under digest scheme `version`, is the digest of `content`.
pub fn digest_matches(stored: &str, version: i64, content: &[u8]) -> AppResult<bool> {
    matches_with(&secret()?, stored, version, content)
}

fn digest_with(secret: &str, content: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(&derive(secret, DIGEST_CONTEXT))
        .expect("HMAC takes a key of any length");
    mac.update(content);
    hex::encode(mac.finalize().into_bytes())
}

fn matches_with(secret: &str, stored: &str, version: i64, content: &[u8]) -> AppResult<bool> {
    match version {
        // v0 SHA256 receipts exist only on rows that still hold a plain body. The release that
        // removes plain bodies (migration 0139's contract step) deletes those rows, or rewrites
        // their digest to the keyed one at DIGEST_VERSION in the server (SQL has no secret);
        // then this fallback and `legacy_digest` go.
        0 => Ok(stored == digest_with(secret, content) || stored == legacy_digest(content)),
        DIGEST_VERSION => Ok(stored == digest_with(secret, content)),
        _ => Err(anyhow!("message digest version {version} is unknown").into()),
    }
}

fn seal_with(secret: &str, id: Uuid, body: &str) -> AppResult<Vec<u8>> {
    let mut nonce = [0u8; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| anyhow!("no random nonce for a message"))?;
    let mut sealed = body.as_bytes().to_vec();
    key(secret, VERSION)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(id.as_bytes()),
            &mut sealed,
        )
        .map_err(|_| anyhow!("message could not be sealed"))?;
    Ok([nonce.as_slice(), &sealed].concat())
}

/// [`open`] with an explicit `secret`.
pub fn open_with(secret: &str, version: i64, id: Uuid, sealed: &[u8]) -> AppResult<String> {
    let broken = || AppError::from(anyhow!("message {id} could not be opened"));
    if sealed.len() < NONCE_LEN {
        return Err(broken());
    }
    let (nonce, rest) = sealed.split_at(NONCE_LEN);
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| broken())?;
    let mut buffer = rest.to_vec();
    let plain = key(secret, version)?
        .open_in_place(nonce, Aad::from(id.as_bytes()), &mut buffer)
        .map_err(|_| broken())?;
    String::from_utf8(plain.to_vec()).map_err(|_| broken())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "a-studio-service-secret-of-32-characters";

    #[test]
    fn a_sealed_body_opens_only_for_its_message_and_key() {
        let id = Uuid::new_v4();
        let sealed = seal_with(SECRET, id, "Please look at threads/x.").unwrap();
        assert!(
            !sealed
                .windows(b"threads/x".len())
                .any(|w| w == b"threads/x"),
            "the words are not stored"
        );
        assert_eq!(
            open_with(SECRET, VERSION, id, &sealed).unwrap(),
            "Please look at threads/x."
        );
        assert!(open_with(SECRET, VERSION, Uuid::new_v4(), &sealed).is_err());
        assert!(open_with(&"b".repeat(40), VERSION, id, &sealed).is_err());
        assert!(open_with(SECRET, VERSION + 1, id, &sealed).is_err());
        let mut tampered = sealed.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(open_with(SECRET, VERSION, id, &tampered).is_err());
        assert_ne!(
            sealed,
            seal_with(SECRET, id, "Please look at threads/x.").unwrap(),
            "each seal has its own nonce"
        );
    }

    #[test]
    fn only_version_zero_accepts_the_unkeyed_digest() {
        let (keyed, unkeyed) = (digest_with(SECRET, b"x"), legacy_digest(b"x"));
        assert!(matches_with(SECRET, &keyed, 0, b"x").unwrap());
        assert!(matches_with(SECRET, &unkeyed, 0, b"x").unwrap());
        assert!(matches_with(SECRET, &keyed, DIGEST_VERSION, b"x").unwrap());
        assert!(!matches_with(SECRET, &unkeyed, DIGEST_VERSION, b"x").unwrap());
        assert!(!matches_with(SECRET, &keyed, DIGEST_VERSION, b"y").unwrap());
        assert!(matches!(
            matches_with(SECRET, &unkeyed, DIGEST_VERSION + 1, b"x"),
            Err(AppError::Internal(_))
        ));
    }
}
