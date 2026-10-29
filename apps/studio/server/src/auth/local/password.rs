//! Bounded Argon2id work, off the asynchronous request executor.
use crate::error::{AppError, AppResult};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use tokio::sync::Semaphore;
static WORK: Semaphore = Semaphore::const_new(2);

pub(super) fn validate(password: &str) -> AppResult<()> {
    if !(12..=1024).contains(&password.len()) {
        return Err(AppError::Invalid(
            "Use a password between 12 and 1,024 bytes.".into(),
        ));
    }
    Ok(())
}
pub(super) async fn hash(password: String) -> AppResult<String> {
    let permit = WORK
        .try_acquire()
        .map_err(|_| AppError::Unavailable("Sign-in is busy. Try again shortly.".into()))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes)
            .map_err(|_| AppError::Internal(anyhow::anyhow!("Password salt unavailable")))?;
        let salt = SaltString::encode_b64(&bytes)
            .map_err(|_| AppError::Internal(anyhow::anyhow!("Password salt invalid")))?;
        Argon2::default()
            .hash_password(password.as_bytes(), &salt)
            .map(|h| h.to_string())
            .map_err(|_| AppError::Internal(anyhow::anyhow!("Password hashing failed")))
    })
    .await
    .map_err(|_| AppError::Internal(anyhow::anyhow!("Password worker failed")))?
}
pub(super) async fn verify(password: String, encoded: String) -> AppResult<bool> {
    let permit = WORK
        .try_acquire()
        .map_err(|_| AppError::Unavailable("Sign-in is busy. Try again shortly.".into()))?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let hash = PasswordHash::new(&encoded).map_err(|_| {
            AppError::Internal(anyhow::anyhow!("Stored local credential is invalid"))
        })?;
        match Argon2::default().verify_password(password.as_bytes(), &hash) {
            Ok(()) => Ok(true),
            Err(argon2::password_hash::Error::Password) => Ok(false),
            Err(_) => Err(AppError::Internal(anyhow::anyhow!(
                "Local password verification failed"
            ))),
        }
    })
    .await
    .map_err(|_| AppError::Internal(anyhow::anyhow!("Password worker failed")))?
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn salts_are_unique_and_wrong_passwords_fail() {
        let value = "isolated-test-password".to_string();
        let first = hash(value.clone()).await.unwrap();
        let second = hash(value.clone()).await.unwrap();
        assert_ne!(first, second);
        assert!(first.starts_with("$argon2id$"));
        assert!(verify(value, first.clone()).await.unwrap());
        assert!(
            !verify("incorrect-test-password".into(), first)
                .await
                .unwrap()
        );
    }
}
