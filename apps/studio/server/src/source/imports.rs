//! Owner review of history imported before Source became authoritative.
use super::{Provider, RepositoryBinding, bindings, git::Checkout};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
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
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<RepositoryBinding> {
    state.authz.check(actor, org, org, "manage_org").await?;
    let mut tx = state.pool.begin().await?;
    let repositories = bindings::project_selection(&mut tx, project, org).await?;
    let [binding] = repositories.as_slice() else {
        return Err(AppError::Invalid(
            "Select one Our Git repository first.".into(),
        ));
    };
    if binding.provider != Provider::OurGit {
        return Err(AppError::Invalid(
            "Select an Our Git repository first.".into(),
        ));
    }
    let binding = binding.clone();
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

pub(super) async fn review(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, commit)): Path<(Uuid, Uuid, String)>,
) -> AppResult<Json<Value>> {
    review_revision(&state, user.user_id, org, project, &commit)
        .await
        .map(Json)
}

async fn review_revision(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    commit: &str,
) -> AppResult<Value> {
    let binding = selected(state, actor, org, project).await?;
    let (checkout, head, commit, tree) = inspect(&binding, commit).await?;
    let diff = checkout
        .run(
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
            None,
            None,
        )
        .await?;
    Ok(
        json!({"repositoryId":binding.repository_id,"baseSha":head,"commitSha":commit,"treeSha":tree,"diff":diff}),
    )
}

#[derive(Deserialize, PartialEq, Eq, sqlx::FromRow)]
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
    approve_and_record(&state, user.user_id, org, project, input)
        .await
        .map(Json)
}

async fn approve_and_record(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    input: Approval,
) -> AppResult<Value> {
    state.authz.check(actor, org, org, "manage_org").await?;
    let id = input.operation_id;
    let stored = requested(state, org, project, id).await?;
    if stored
        .as_ref()
        .is_some_and(|(approval, _)| approval != &input)
    {
        return Err(AppError::Conflict(
            "Approve the exact requested import.".into(),
        ));
    }
    let result = approve_revision(state, actor, org, project, input).await?;
    if stored.is_some() {
        sqlx::query(
            "UPDATE source_import_approval_requests SET approved_at = now()
                    WHERE id = $1 AND project_id = $2 AND approved_at IS NULL",
        )
        .bind(id)
        .bind(project)
        .execute(&state.pool)
        .await?;
    }
    Ok(result)
}

async fn approve_revision(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    input: Approval,
) -> AppResult<Value> {
    if ![&input.base_sha, &input.commit_sha, &input.tree_sha]
        .into_iter()
        .all(|v| oid(v))
    {
        return Err(AppError::Invalid(
            "Approve the exact reviewed commit and tree.".into(),
        ));
    }
    let binding = selected(state, actor, org, project).await?;
    if binding.repository_id != input.repository_id {
        return Err(AppError::Conflict(
            "The selected repository changed. Review it again.".into(),
        ));
    }
    let branch = format!("refs/heads/{}", binding.base_branch);
    let reference = format!("our_git:import:{}", input.operation_id);
    let prior_response = |row: sqlx::postgres::PgRow| -> AppResult<Value> {
        if row.get::<String, _>("repository_id") != binding.repository_id
            || row.get::<String, _>("branch_ref") != branch
            || row.get::<String, _>("commit_sha") != input.commit_sha
            || row.get::<String, _>("tree_sha") != input.tree_sha
        {
            return Err(AppError::Conflict(
                "The import approval operation was already used for different source.".into(),
            ));
        }
        Ok(
            json!({"revisionId":row.get::<Uuid,_>("id"),"commitSha":input.commit_sha,"treeSha":input.tree_sha}),
        )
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
    state
        .authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await?;
    let exists: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM projects WHERE id=$1 AND org_id=$2 FOR UPDATE")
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
    if bindings::project_selection(&mut tx, project, org)
        .await?
        .as_slice()
        != [binding.clone()]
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
        crate::authz::Authorization::bump_in_tx(&mut tx, org, actor, project, "source.approve", json!({"imported":true,"repositoryId":binding.repository_id,"commitSha":commit,"treeSha":tree,"baseSha":head})).await?;
    }
    let id: Uuid = row.get("id");
    tx.commit().await?;
    Ok(json!({"revisionId":id,"commitSha":commit,"treeSha":tree}))
}

async fn requested(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Option<(Approval, bool)>> {
    let row = sqlx::query(
        "SELECT r.id AS operation_id, repository_id, base_sha, commit_sha, tree_sha, approved_at IS NOT NULL AS approved
         FROM source_import_approval_requests r JOIN projects p ON p.id = r.project_id
         WHERE r.id = $1 AND r.project_id = $2 AND p.org_id = $3",
    ).bind(id).bind(project).bind(org).fetch_optional(&state.pool).await?;
    row.map(|row| {
        use sqlx::FromRow;
        Ok((Approval::from_row(&row)?, row.try_get("approved")?))
    })
    .transpose()
}

pub(super) async fn request_approval(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Approval>,
) -> AppResult<Json<Value>> {
    let actor = user.user_id;
    state.authz.check(actor, org, org, "manage_org").await?;
    if let Some((stored, _)) = requested(&state, org, project, input.operation_id).await? {
        if stored == input {
            return Ok(Json(json!({"id":input.operation_id})));
        }
        return Err(AppError::Conflict(
            "Import request identity was reused.".into(),
        ));
    }
    let binding = selected(&state, actor, org, project).await?;
    let (_, base, commit, tree) = inspect(&binding, &input.commit_sha).await?;
    if binding.repository_id != input.repository_id
        || base != input.base_sha
        || commit != input.commit_sha
        || tree != input.tree_sha
    {
        return Err(AppError::Conflict(
            "Source changed. Review the imported revision again.".into(),
        ));
    }
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await?;
    sqlx::query(
        "INSERT INTO source_import_approval_requests(id, project_id, repository_id, base_sha, commit_sha, tree_sha)
         VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (id) DO NOTHING",
    ).bind(input.operation_id).bind(project).bind(&input.repository_id)
        .bind(&input.base_sha).bind(&input.commit_sha).bind(&input.tree_sha).execute(&mut *tx).await?;
    tx.commit().await?;
    if !requested(&state, org, project, input.operation_id)
        .await?
        .is_some_and(|(stored, _)| stored == input)
    {
        return Err(AppError::Conflict(
            "Import request identity was reused.".into(),
        ));
    }
    Ok(Json(json!({"id":input.operation_id})))
}

pub(crate) async fn review_requested(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Value> {
    let (input, approved) = requested(state, org, project, id)
        .await?
        .ok_or(AppError::NotFound)?;
    let mut view = review_revision(state, actor, org, project, &input.commit_sha).await?;
    if view["repositoryId"] != input.repository_id
        || view["baseSha"] != input.base_sha
        || view["treeSha"] != input.tree_sha
    {
        return Err(AppError::Conflict(
            "Source changed. Review the imported revision again.".into(),
        ));
    }
    view["headSha"] = json!(input.commit_sha);
    view["kind"] = json!("import");
    view["state"] = json!(if approved { "approved" } else { "pending" });
    Ok(view)
}

pub(crate) async fn approve_requested(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    head_sha: &str,
) -> AppResult<Value> {
    let (input, _) = requested(state, org, project, id)
        .await?
        .ok_or(AppError::NotFound)?;
    if input.commit_sha != head_sha {
        return Err(AppError::Conflict(
            "Approve the exact requested import.".into(),
        ));
    }
    approve_and_record(state, actor, org, project, input).await
}
