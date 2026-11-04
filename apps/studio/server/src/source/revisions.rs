//! Durable source-finalization evidence, independent of build or deployment state.
use super::{Provider, config::valid_branch};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

#[cfg(test)]
#[path = "revisions_tests.rs"]
mod tests;

pub(super) struct Observation {
    pub provider: Provider,
    pub repository_id: String,
    pub branch_ref: String,
    pub commit_sha: String,
    pub tree_sha: String,
    pub approval_reference: String,
    pub merged_at: DateTime<Utc>,
}

pub(super) async fn record(
    pool: &sqlx::PgPool,
    project: Uuid,
    observed: &Observation,
) -> AppResult<Uuid> {
    let valid_oid = |value: &str| {
        matches!(value.len(), 40 | 64)
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && !value.bytes().all(|byte| byte == b'0')
    };
    if observed.repository_id.is_empty()
        || observed.repository_id.len() > 256
        || observed.repository_id.chars().any(char::is_control)
        || !observed
            .branch_ref
            .strip_prefix("refs/heads/")
            .is_some_and(valid_branch)
        || !valid_oid(&observed.commit_sha)
        || !valid_oid(&observed.tree_sha)
        || observed.approval_reference.is_empty()
        || observed.approval_reference.len() > 1024
        || observed.approval_reference.chars().any(char::is_control)
    {
        return Err(AppError::Invalid("Invalid merged source evidence.".into()));
    }
    let provider = match observed.provider {
        Provider::Github => "github",
        Provider::OurGit => "our_git",
    };
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO source_merged_revisions(project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(project_id,provider,repository_id,branch_ref,commit_sha) DO NOTHING")
        .bind(project).bind(provider).bind(&observed.repository_id).bind(&observed.branch_ref).bind(&observed.commit_sha).bind(&observed.tree_sha).bind(&observed.approval_reference).bind(observed.merged_at).execute(&mut *tx).await?;
    let row=sqlx::query("SELECT id,tree_sha,approval_reference,merged_at FROM source_merged_revisions WHERE project_id=$1 AND provider=$2 AND repository_id=$3 AND branch_ref=$4 AND commit_sha=$5")
        .bind(project).bind(provider).bind(&observed.repository_id).bind(&observed.branch_ref).bind(&observed.commit_sha).fetch_one(&mut *tx).await?;
    if row.get::<String, _>("tree_sha") != observed.tree_sha
        || row.get::<String, _>("approval_reference") != observed.approval_reference
        || row.get::<DateTime<Utc>, _>("merged_at").timestamp_micros()
            != observed.merged_at.timestamp_micros()
    {
        return Err(AppError::Conflict(
            "Source merge evidence conflicts with the retained revision.".into(),
        ));
    }
    let id = row.get("id");
    tx.commit().await?;
    Ok(id)
}

#[derive(Serialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase")]
struct Revision {
    id: Uuid,
    provider: String,
    repository_id: String,
    branch_ref: String,
    commit_sha: String,
    tree_sha: String,
    approval_reference: String,
    merged_at: DateTime<Utc>,
    observed_at: DateTime<Utc>,
}

pub(super) async fn recent(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2)")
            .bind(project)
            .bind(org)
            .fetch_one(&mut *tx)
            .await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    let revisions=sqlx::query_as::<_,Revision>("SELECT id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at,observed_at FROM source_merged_revisions WHERE project_id=$1 ORDER BY observed_at DESC,id DESC LIMIT 50")
        .bind(project).fetch_all(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"revisions":revisions})))
}
