//! Owner review of history imported before Source became authoritative.
use super::{Provider, RepositoryBinding, bindings, git::Checkout};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

#[cfg(test)]
#[path = "imports_tests.rs"]
mod tests;

fn oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && value.bytes().any(|b| b != b'0')
}

async fn selected(
    state: &AppState,
    user: CurrentUser,
    org: Uuid,
    project: Uuid,
    repository: Option<Uuid>,
) -> AppResult<RepositoryBinding> {
    state
        .authz
        .check(user.user_id, org, project, "git_read")
        .await?;
    let state = &state.sharing_revision();
    let mut tx = state.pool.begin().await?;
    let repositories = bindings::project_selection(&mut tx, project, org).await?;
    let binding = match repository {
        Some(id) => repositories.into_iter().find(|binding| {
            binding.provider == Provider::OurGit
                && binding.repository_id.parse::<Uuid>().ok() == Some(id)
        }),
        None => match repositories.as_slice() {
            [binding] if binding.provider == Provider::OurGit => Some(binding.clone()),
            _ => None,
        },
    };
    let Some(binding) = binding else {
        let linked: Vec<Uuid> = sqlx::query_scalar(
            "SELECT r.id FROM our_git_repositories r JOIN projects p ON p.id=r.project_id
             WHERE p.id=$1 AND p.org_id=$2 AND p.archived_at IS NULL AND r.selected
               AND ($3::uuid IS NULL OR r.id=$3) LIMIT 2",
        )
        .bind(project)
        .bind(org)
        .bind(repository)
        .fetch_all(&mut *tx)
        .await?;
        if let [id] = linked.as_slice() {
            bindings::require_our_git_access_in(
                state,
                &mut tx,
                user.user_id,
                org,
                project,
                *id,
                "git_read",
            )
            .await?;
            return Err(AppError::Unavailable(
                "The selected Our Git connection is unavailable.".into(),
            ));
        }
        return Err(if repository.is_some() {
            AppError::NotFound
        } else {
            AppError::Invalid("Choose the Our Git repository to review.".into())
        });
    };
    super::require_repository_access_in(
        state,
        &mut tx,
        user.user_id,
        org,
        project,
        &binding,
        "git_read",
    )
    .await?;
    tx.commit().await?;
    Ok(binding)
}

async fn inspect(
    binding: &RepositoryBinding,
    commit: &str,
) -> AppResult<(Checkout, String, String, String)> {
    if commit != "current" && !oid(commit) {
        return Err(AppError::Invalid(
            "Provide a complete imported commit.".into(),
        ));
    }
    let checkout = Checkout::fetch(
        binding.remote.as_deref().ok_or(AppError::Forbidden)?,
        &binding.base_branch,
        &binding.base_branch,
    )
    .await?;
    let head = checkout
        .run(&["rev-parse", "refs/heads/base"], None, None)
        .await?;
    let commit = if commit == "current" {
        head.clone()
    } else {
        commit.into()
    };
    checkout
        .run(&["merge-base", "--is-ancestor", &commit, &head], None, None)
        .await?;
    let tree = checkout
        .run(&["rev-parse", &format!("{commit}^{{tree}}")], None, None)
        .await?;
    Ok((checkout, head, commit, tree))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RepositoryQuery {
    repository_id: Option<Uuid>,
}

pub(super) async fn review(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, commit)): Path<(Uuid, Uuid, String)>,
    Query(query): Query<RepositoryQuery>,
) -> AppResult<Json<Value>> {
    let binding = selected(&state, user, org, project, query.repository_id).await?;
    let (checkout, head, commit, tree) = inspect(&binding, &commit).await?;
    let diff = checkout
        .patch(
            &[
                "show",
                "--format=fuller",
                "--stat",
                "--patch",
                "--no-ext-diff",
                "--no-renames",
                &commit,
                "--",
            ],
            &[],
        )
        .await?;
    super::require_repository_access(&state, user.user_id, org, project, &binding, "git_read")
        .await?;
    Ok(Json(
        json!({"repositoryId":binding.repository_id,"baseSha":head,"commitSha":commit,"treeSha":tree,"diff":diff}),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Approval {
    operation_id: Uuid,
    repository_id: String,
    base_sha: String,
    commit_sha: String,
    tree_sha: String,
}

pub(super) async fn approve(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Approval>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, project, "git_merge")
        .await?;
    if ![&input.base_sha, &input.commit_sha, &input.tree_sha]
        .into_iter()
        .all(|v| oid(v))
    {
        return Err(AppError::Invalid(
            "Approve the exact reviewed commit and tree.".into(),
        ));
    }
    let repository = input
        .repository_id
        .parse::<Uuid>()
        .map_err(|_| AppError::NotFound)?;
    let binding = selected(&state, user, org, project, Some(repository)).await?;
    super::require_repository_access(&state, user.user_id, org, project, &binding, "git_merge")
        .await?;
    let branch = format!("refs/heads/{}", binding.base_branch);
    let reference = format!("our_git:import:{}", input.operation_id);
    let prior_response = |row: sqlx::postgres::PgRow| -> AppResult<Json<Value>> {
        if row.get::<String, _>("repository_id") != binding.repository_id
            || row.get::<String, _>("branch_ref") != branch
            || row.get::<String, _>("commit_sha") != input.commit_sha
            || row.get::<String, _>("tree_sha") != input.tree_sha
        {
            return Err(AppError::Conflict(
                "The import approval operation was already used for different source.".into(),
            ));
        }
        Ok(Json(
            json!({"revisionId":row.get::<Uuid,_>("id"),"commitSha":input.commit_sha,"treeSha":input.tree_sha}),
        ))
    };
    // Reconcile an uncertain approval before checking a branch that may have
    // advanced since the successful write.
    if let Some(row) = sqlx::query("SELECT id,repository_id,branch_ref,commit_sha,tree_sha FROM source_merged_revisions WHERE project_id=$1 AND approval_reference=$2")
        .bind(project).bind(&reference).fetch_optional(&state.pool).await? {
        return prior_response(row);
    }
    // Approving an already retained tuple is a read, even when this review used
    // a new operation ID. Do not turn a lost response into a stale-head failure.
    if let Some(row) = sqlx::query("SELECT id,repository_id,branch_ref,commit_sha,tree_sha FROM source_merged_revisions WHERE project_id=$1 AND provider='our_git' AND repository_id=$2 AND branch_ref=$3 AND commit_sha=$4")
        .bind(project).bind(&binding.repository_id).bind(&branch).bind(&input.commit_sha).fetch_optional(&state.pool).await? {
        return prior_response(row);
    }
    let (_, head, commit, tree) = inspect(&binding, &input.commit_sha).await?;
    if head != input.base_sha || tree != input.tree_sha {
        return Err(AppError::Conflict(
            "Source changed. Review the imported revision again.".into(),
        ));
    }
    let mut tx = state.pool.begin().await?;
    super::require_repository_access_in(
        &state,
        &mut tx,
        user.user_id,
        org,
        project,
        &binding,
        "git_merge",
    )
    .await?;
    let exists: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL FOR UPDATE",
    )
    .bind(project)
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?;
    if exists.is_none() {
        return Err(AppError::NotFound);
    }
    if let Some(row) = sqlx::query("SELECT id,repository_id,branch_ref,commit_sha,tree_sha FROM source_merged_revisions WHERE project_id=$1 AND approval_reference=$2")
        .bind(project).bind(&reference).fetch_optional(&mut *tx).await? {
        let result = prior_response(row)?;
        tx.commit().await?;
        return Ok(result);
    }
    if !bindings::project_selection(&mut tx, project, org)
        .await?
        .contains(&binding)
    {
        return Err(AppError::Conflict(
            "The selected repository changed. Review it again.".into(),
        ));
    }

    let inserted: Option<Uuid> = sqlx::query_scalar("INSERT INTO source_merged_revisions(project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at) VALUES($1,'our_git',$2,$3,$4,$5,$6,now()) ON CONFLICT(project_id,provider,repository_id,branch_ref,commit_sha) DO NOTHING RETURNING id")
        .bind(project).bind(&binding.repository_id).bind(&branch).bind(&commit).bind(&tree).bind(reference).fetch_optional(&mut *tx).await?;
    let row = sqlx::query("SELECT id,tree_sha FROM source_merged_revisions WHERE project_id=$1 AND provider='our_git' AND repository_id=$2 AND branch_ref=$3 AND commit_sha=$4")
        .bind(project).bind(&binding.repository_id).bind(&branch).bind(&commit).fetch_one(&mut *tx).await?;
    if row.get::<String, _>("tree_sha") != tree {
        return Err(AppError::Conflict(
            "The retained source approval has a different tree.".into(),
        ));
    }
    if inserted.is_some() {
        crate::authz::Authorization::audit_in_tx(&mut tx, org, user.user_id, project, "source.approve", json!({"imported":true,"repositoryId":binding.repository_id,"commitSha":commit,"treeSha":tree,"baseSha":head})).await?;
    }
    let id: Uuid = row.get("id");
    tx.commit().await?;
    if inserted.is_some() {
        super::export::wake();
    }
    Ok(Json(
        json!({"revisionId":id,"commitSha":commit,"treeSha":tree}),
    ))
}
