//! A member's sandbox recipe check: before a recipe someone uploaded or pasted in
//! Studio is trial-built, Studio applies the same check `system-agent recipe
//! check` runs in a thread (the shared `system-sandbox-recipe` crate). Studio has
//! no checkout here, so only the recipe itself is checked. The snapshot builder
//! applies the same recipe-only check to every recipe it builds; only `system-agent
//! recipe check` in a checkout also checks the repository's files.
//!
//! The recipe is never stored: the repository's default branch is the only source
//! of truth. A recipe reaches the repository through a project thread (Delivery
//! commits it and opens the pull request as the member who started it; see
//! [`crate::project_recipe_threads`]), never from these routes.
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    project_snapshots::require_project,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// The longest Dockerfile Studio accepts, for a check, a trial or a recipe thread:
/// "Add to repository" attaches it to a thread request, and a scope request is at
/// most 12,000 characters. A recipe committed to a repository may be longer
/// (`system_sandbox_recipe::MAX_RECIPE_BYTES`).
pub(crate) const MAX_UPLOAD_BYTES: usize = 10 * 1024;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/organizations/{org}/projects/{project}/snapshots/recipe-check",
            post(check_route),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/snapshots/repositories",
            get(repositories_route),
        )
        .route(
            "/api/v1/organizations/{org}/projects/{project}/snapshots/recipe-threads",
            post(crate::project_recipe_threads::start_route),
        )
}

/// The project's linked repositories, each of which may carry its own recipe:
/// GitHub repositories, then the selected Our Git repository.
pub(crate) async fn linked_repositories(
    pool: &sqlx::PgPool,
    project: Uuid,
) -> AppResult<Vec<Value>> {
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT 'github', repository_id::text, full_name, default_branch FROM project_repositories WHERE project_id=$1
         UNION ALL
         SELECT 'our_git', id::text, full_name, base_branch FROM our_git_repositories WHERE project_id=$1 AND selected
         ORDER BY 3",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(provider, id, full_name, branch)| {
            json!({"provider": provider, "repositoryId": id, "fullName": full_name, "defaultBranch": branch})
        })
        .collect())
}

/// What the latest recorded snapshot build took from each repository (the
/// records' `sources`): whether its default branch had a recipe, at which
/// commit. The latest build's sources win over the snapshot in use, and Standard
/// over Docker; a repository no build has recorded yet is absent.
async fn recorded_sources(
    pool: &sqlx::PgPool,
    project: Uuid,
) -> AppResult<std::collections::HashMap<String, Value>> {
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT source FROM project_snapshots s,
           LATERAL jsonb_array_elements(COALESCE(s.build_sources, s.current_sources)) WITH ORDINALITY AS e(source, n)
         WHERE s.project_id=$1 ORDER BY s.runtime='standard' DESC, s.runtime, e.n",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    let mut sources = std::collections::HashMap::new();
    for source in rows {
        if let Some(id) = source["repositoryId"].as_str() {
            sources.entry(id.to_owned()).or_insert(source);
        }
    }
    Ok(sources)
}

/// Each linked repository with its recipe status from the snapshot records
/// (`recipe`, `commit`, `recipeSha256`; null until a build recorded it) and the
/// latest recipe thread started for it that the reader may see: who started it,
/// when, and its state.
async fn repositories_route(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, project, "read")
        .await?;
    require_project(&state.pool, org, project).await?;
    let threads = crate::project_recipe_threads::latest(&state, user.user_id, org, project).await?;
    let sources = recorded_sources(&state.pool, project).await?;
    let repositories: Vec<Value> = linked_repositories(&state.pool, project)
        .await?
        .into_iter()
        .map(|mut repository| {
            let id = repository["repositoryId"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let source = sources.get(&id);
            for field in ["recipe", "commit", "recipeSha256"] {
                repository[field] = source.map_or(Value::Null, |source| source[field].clone());
            }
            repository["thread"] = threads.get(&id).cloned().unwrap_or(Value::Null);
            repository
        })
        .collect();
    Ok(Json(json!({ "repositories": repositories })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckRequest {
    recipe: String,
}

/// The size and content limits of an uploaded recipe, before it is checked.
pub(crate) fn validate_upload(recipe: &str) -> AppResult<()> {
    if recipe.trim().is_empty() {
        return Err(AppError::Invalid("Paste or upload a Dockerfile.".into()));
    }
    if recipe.len() > MAX_UPLOAD_BYTES {
        return Err(AppError::Invalid(
            "The Dockerfile is larger than 10 KiB.".into(),
        ));
    }
    if recipe.contains('\0') {
        return Err(AppError::Invalid(
            "The Dockerfile must be UTF-8 text.".into(),
        ));
    }
    Ok(())
}

/// The check report for `recipe`, as the page shows it.
pub(crate) fn report(recipe: &str) -> AppResult<Value> {
    validate_upload(recipe)?;
    let report = system_sandbox_recipe::check(recipe.as_bytes(), None);
    Ok(json!({ "report": report }))
}

async fn check_route(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<CheckRequest>,
) -> AppResult<Json<Value>> {
    // The check only leads to a trial build and a thread, both approve actions.
    state
        .authz
        .check(user.user_id, org, project, "approve")
        .await?;
    require_project(&state.pool, org, project).await?;
    Ok(Json(report(&input.recipe)?))
}

#[cfg(test)]
#[path = "project_recipes_tests.rs"]
mod tests;
