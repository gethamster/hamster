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

pub(crate) async fn policy(state: &AppState, org: Uuid) -> AppResult<i64> {
    Ok(
        sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
            .bind(org)
            .fetch_one(&state.pool)
            .await?,
    )
}

// Stable across replicas, restarts and service credential changes. Only the
// transient, opaque position uses this key. Reads still require live access.
async fn paging_key(state: &AppState) -> AppResult<String> {
    // No process cache. Rotate by updating seal_key in Studio Postgres. An
    // in-flight cursor then asks for a fresh search, with no restart needed.
    const READ: &str = "SELECT seal_key FROM project_file_paging WHERE singleton";
    if let Some(key) = sqlx::query_scalar(READ).fetch_optional(&state.pool).await? {
        return Ok(key);
    }
    // A schema-only install or restore may have no row. A separate SELECT
    // after the insert sees the committed winner even on competing replicas.
    sqlx::query(
        "INSERT INTO project_file_paging(singleton,seal_key)
         VALUES(true,gen_random_uuid()::text || gen_random_uuid()::text)
         ON CONFLICT(singleton) DO NOTHING",
    )
    .execute(&state.pool)
    .await?;
    Ok(sqlx::query_scalar(READ).fetch_one(&state.pool).await?)
}

pub(crate) async fn seal(
    state: &AppState,
    project: Uuid,
    kind: &str,
    id: Uuid,
) -> AppResult<String> {
    let sealed = column_seal::seal_with(
        &paging_key(state).await?,
        "chief.project-files.cursor",
        kind,
        &project.to_string(),
        &id.to_string(),
    )?;
    Ok(format!("page:{sealed}"))
}

pub(crate) async fn open(
    state: &AppState,
    project: Uuid,
    kind: &str,
    value: &str,
) -> AppResult<Uuid> {
    if let Ok(id) = Uuid::parse_str(value) {
        return Ok(id);
    }
    let invalid = || AppError::Invalid("Start the project file search again.".into());
    let purpose = "chief.project-files.cursor";
    let owner = project.to_string();
    let raw = if let Some(sealed) = value.strip_prefix("page:") {
        column_seal::open_with(&paging_key(state).await?, purpose, kind, &owner, sealed)
    } else {
        // A page already in flight from the previous Studio.
        column_seal::open(
            state.config.harness_service_secret.as_deref(),
            purpose,
            kind,
            &owner,
            value,
        )
    }
    .map_err(|_| invalid())?;
    Uuid::parse_str(&raw).map_err(|_| invalid())
}

/// Only readers who already had the UUID can match this tombstone to a local entry.
pub(crate) fn removal(id: Uuid) -> Uuid {
    Uuid::from_slice(&Sha256::digest(id.as_bytes())[..16]).expect("16 bytes")
}
