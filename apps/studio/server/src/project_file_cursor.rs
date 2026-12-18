//! Keep Studio's indexed (version, UUID) seeks, including across a page of entirely
//! private rows. A cursor is never an access grant. Seal the boundary so it cannot
//! disclose the UUID of a hidden item. Old agents pass the next value back verbatim.
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use sha2::{Digest, Sha256};
use studio_core::column_seal;
use uuid::Uuid;

pub(crate) fn seal(state: &AppState, project: Uuid, kind: &str, id: Uuid) -> AppResult<String> {
    column_seal::seal(
        state.config.harness_service_secret.as_deref(),
        "chief.project-files.cursor",
        kind,
        &project.to_string(),
        &id.to_string(),
    )
}

pub(crate) fn open(state: &AppState, project: Uuid, kind: &str, value: &str) -> AppResult<Uuid> {
    // Includes pre-upgrade cursors and the min/max sentinels.
    if let Ok(id) = Uuid::parse_str(value) {
        return Ok(id);
    }
    let invalid = || AppError::Invalid("Start the project file search again.".into());
    let raw = column_seal::open(
        state.config.harness_service_secret.as_deref(),
        "chief.project-files.cursor",
        kind,
        &project.to_string(),
        value,
    )
    .map_err(|_| invalid())?;
    Uuid::parse_str(&raw).map_err(|_| invalid())
}

/// Only readers who already had the UUID can match this tombstone to a local entry.
pub(crate) fn removal(id: Uuid) -> Uuid {
    Uuid::from_slice(&Sha256::digest(id.as_bytes())[..16]).expect("16 bytes")
}
