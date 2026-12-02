//! Select the repositories available to the project's threads.
use crate::{
    AppState,
    auth::CurrentUser,
    authz::Authorization,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;

#[cfg(test)]
#[path = "selection_tests.rs"]
mod tests;

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Selection {
    Add(AddSelection),
    Replace(ReplaceSelection),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AddSelection {
    repository_id: Uuid,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ReplaceSelection {
    repository_ids: Vec<Uuid>,
}

impl Selection {
    /// Add one repository to the project's selection.
    pub(super) fn add(repository_id: Uuid) -> Self {
        Self::Add(AddSelection { repository_id })
    }

    #[cfg(test)]
    pub(super) fn replace(repository_ids: Vec<Uuid>) -> Self {
        Self::Replace(ReplaceSelection { repository_ids })
    }
}

pub(super) async fn select(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Selection>,
) -> AppResult<Json<Value>> {
    select_in(&state, user, org, project, input).await
}

/// What the HTTP handler runs; the System MCP runs it too, under the member's own authority.
pub(super) async fn select_in(
    state: &AppState,
    user: CurrentUser,
    org: Uuid,
    project: Uuid,
    input: Selection,
) -> AppResult<Json<Value>> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, project, "git_merge")
        .await?;
    let project_exists: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL FOR UPDATE",
    )
    .bind(project)
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?;
    if project_exists.is_none() {
        return Err(AppError::NotFound);
    }
    let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")
        .map_err(|_| AppError::Unavailable("Our Git needs sandbox access.".into()))?;
    let (requested, added) = match input {
        Selection::Add(input) => (vec![input.repository_id], Some(input.repository_id)),
        Selection::Replace(input) => (input.repository_ids, None),
    };
    let requested: BTreeSet<_> = requested.into_iter().collect();
    let requested: Vec<_> = requested.into_iter().collect();
    let eligible: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT r.id,r.full_name FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id
         WHERE r.id=ANY($1) AND r.project_id=$2 AND p.org_id=$3 AND p.tenant_id=$4
           AND p.library_id='our-git' AND p.state='active' FOR SHARE OF p",
    )
    .bind(&requested)
    .bind(project)
    .bind(org)
    .bind(tenant)
    .fetch_all(&mut *tx)
    .await?;
    if eligible.len() != requested.len() {
        return Err(AppError::NotFound);
    }
    let names: BTreeSet<_> = eligible.iter().map(|(_, name)| name.as_str()).collect();
    if names.len() != eligible.len() {
        return Err(AppError::Invalid(
            "Choose one base branch per repository.".into(),
        ));
    }
    let current: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id,full_name FROM our_git_repositories WHERE project_id=$1 AND selected ORDER BY id",
    )
    .bind(project)
    .fetch_all(&mut *tx)
    .await?;
    let mut selected = requested;
    if added.is_some() {
        selected.extend(
            current
                .iter()
                .filter_map(|(id, name)| (!names.contains(name.as_str())).then_some(*id)),
        );
        selected.sort_unstable();
    }
    let selected_set: BTreeSet<Uuid> = selected.iter().copied().collect();
    let deselected: Vec<Uuid> = current
        .iter()
        .filter_map(|(id, _)| (!selected_set.contains(id)).then_some(*id))
        .collect();
    if !current.iter().map(|(id, _)| id).eq(&selected) {
        sqlx::query(
            "UPDATE our_git_repositories SET selected=(id=ANY($2))
             WHERE project_id=$1 AND selected IS DISTINCT FROM (id=ANY($2))",
        )
        .bind(project)
        .bind(&selected)
        .execute(&mut *tx)
        .await?;
        Authorization::bump_in_tx(
            &mut tx,
            org,
            user.user_id,
            project,
            "source.select",
            json!({"provider":"our_git","repositoryIds":selected}),
        )
        .await?;
    }
    tx.commit().await?;
    for id in deselected {
        super::export_cache::remove(id).await;
    }
    let mut result = json!({"provider":"our_git","repositoryIds":selected});
    if let Some(id) = added {
        result["repositoryId"] = json!(id);
    }
    Ok(Json(result))
}
