//! Approved Our Git submissions retain their inputs before any merge effect.
use super::{Provider, RepositoryBinding, git::Checkout};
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Input {
    operation_id: Uuid,
    thread_id: Uuid,
    head_sha: String,
}

pub(super) async fn repository(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<RepositoryBinding> {
    let value: Option<Value> = sqlx::query_scalar("SELECT b.repositories FROM thread_source_bindings b JOIN resources r ON r.id=b.thread_id AND r.project_id=b.project_id JOIN projects p ON p.id=b.project_id WHERE b.thread_id=$1 AND b.project_id=$2 AND p.org_id=$3 AND r.kind='thread'")
        .bind(thread).bind(project).bind(org).fetch_optional(&state.pool).await?;
    let repositories: Vec<RepositoryBinding> =
        serde_json::from_value(value.ok_or(AppError::NotFound)?)
            .map_err(|_| AppError::Invalid("Invalid thread source binding.".into()))?;
    let [binding] = repositories.as_slice() else {
        return Err(AppError::Invalid(
            "This thread needs one Our Git repository.".into(),
        ));
    };
    if binding.provider != Provider::OurGit {
        return Err(AppError::Invalid(
            "This thread does not use Our Git.".into(),
        ));
    }
    let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE r.id::text=$1 AND r.project_id=$2 AND p.org_id=$3 AND p.state='active' AND p.public_config->>'remote'=$4 AND r.base_branch=$5)")
        .bind(&binding.repository_id).bind(project).bind(org).bind(&binding.remote).bind(&binding.base_branch).fetch_one(&state.pool).await?;
    if !active {
        return Err(AppError::Forbidden);
    }
    Ok(binding.clone())
}

pub(super) async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    let rows: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(s) FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.project_id=$1 AND p.org_id=$2 ORDER BY s.created_at DESC LIMIT 50")
        .bind(project).bind(org).fetch_all(&state.pool).await?;
    let threads: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',r.id,'title',COALESCE(w.title,r.data->>'title',r.id::text)) FROM resources r LEFT JOIN workspace_threads w ON w.id=r.id JOIN thread_source_bindings b ON b.thread_id=r.id JOIN projects p ON p.id=r.project_id WHERE r.project_id=$1 AND p.org_id=$2 AND r.kind='thread' AND b.repositories @> '[{\"provider\":\"our_git\"}]'::jsonb ORDER BY r.updated_at DESC LIMIT 50")
        .bind(project).bind(org).fetch_all(&state.pool).await?;
    Ok(Json(json!({"submissions":rows,"threads":threads})))
}

pub(crate) async fn pending(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<Vec<Value>> {
    state.authz.check(actor, org, org, "manage_org").await?;
    Ok(sqlx::query_scalar(
        "SELECT jsonb_build_object('id', s.id, 'headSha', s.head_sha, 'threadId', s.thread_id)
         FROM source_submissions s JOIN projects p ON p.id = s.project_id
         WHERE p.org_id = $1 AND p.id = $2 AND s.state = 'pending'
         ORDER BY s.created_at DESC, s.id LIMIT 50",
    )
    .bind(org)
    .bind(project)
    .fetch_all(&state.pool)
    .await?)
}

pub(super) async fn submit(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Input>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    if !matches!(input.head_sha.len(), 40 | 64)
        || !input.head_sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(AppError::Invalid("Provide the exact thread commit.".into()));
    }
    let binding = repository(&state, org, project, input.thread_id).await?;
    if let Some(row) =
        sqlx::query("SELECT project_id,thread_id,head_sha FROM source_submissions WHERE id=$1")
            .bind(input.operation_id)
            .fetch_optional(&state.pool)
            .await?
    {
        if row.get::<Uuid, _>("project_id") != project
            || row.get::<Uuid, _>("thread_id") != input.thread_id
            || row.get::<String, _>("head_sha") != input.head_sha
        {
            return Err(AppError::Conflict("Submission identity was reused.".into()));
        }
        return Ok(Json(json!({"id":input.operation_id})));
    }
    let checkout = Checkout::fetch(
        binding.remote.as_deref().ok_or(AppError::Forbidden)?,
        &binding.base_branch,
        &format!("threads/{}", input.thread_id),
    )
    .await?;
    let base = checkout
        .run(&["rev-parse", "refs/heads/base"], None, None)
        .await?;
    let head = checkout
        .run(&["rev-parse", "refs/heads/submission"], None, None)
        .await?;
    if head != input.head_sha || head == base {
        return Err(AppError::Conflict(
            "Thread commit changed or has no changes.".into(),
        ));
    }
    checkout
        .run(&["merge-base", "--is-ancestor", &base, &head], None, None)
        .await?;
    let tree = checkout
        .run(&["rev-parse", &format!("{head}^{{tree}}")], None, None)
        .await?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
        .bind(input.operation_id).bind(project).bind(input.thread_id).bind(binding.repository_id.parse::<Uuid>().map_err(|_|AppError::Forbidden)?).bind(base).bind(head).bind(tree).bind(user.user_id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"id":input.operation_id})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Approval {
    head_sha: String,
}
pub(super) async fn approve(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
    Json(input): Json<Approval>,
) -> AppResult<Json<Value>> {
    approve_revision(&state, user.user_id, org, project, id, &input.head_sha)
        .await
        .map(Json)
}

pub(crate) async fn approve_revision(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    head_sha: &str,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await?;
    let row=sqlx::query("SELECT s.head_sha,s.state FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.id=$1 AND s.project_id=$2 AND p.org_id=$3 FOR UPDATE OF s").bind(id).bind(project).bind(org).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    if row.get::<String, _>("head_sha") != head_sha {
        return Err(AppError::Conflict(
            "Approve the exact submitted commit.".into(),
        ));
    }
    if row.get::<String, _>("state") == "held" {
        return Err(AppError::Conflict(
            "Source changed. Reconcile the thread and submit again.".into(),
        ));
    }
    let updated = sqlx::query("UPDATE source_submissions SET state='approved',approved_by=$2,approved_at=now(),updated_at=now() WHERE id=$1 AND state='pending'").bind(id).bind(actor).execute(&mut *tx).await?;
    if updated.rows_affected() != 0 {
        crate::authz::Authorization::bump_in_tx(
            &mut tx,
            org,
            actor,
            project,
            "source.approve",
            json!({"submissionId":id,"headSha":head_sha}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(json!({"id":id}))
}

/// Read the frozen submission, so review never silently follows a moving branch.
pub(super) async fn detail(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    review_revision(&state, user.user_id, org, project, id)
        .await
        .map(Json)
}

pub(crate) async fn review_revision(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Value> {
    state.authz.check(actor, org, org, "manage_org").await?;
    let row=sqlx::query("SELECT s.thread_id,s.base_sha,s.head_sha,s.tree_sha,s.state FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.id=$1 AND s.project_id=$2 AND p.org_id=$3")
        .bind(id).bind(project).bind(org).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let thread: Uuid = row.get("thread_id");
    let binding = repository(state, org, project, thread).await?;
    let checkout = Checkout::fetch(
        binding.remote.as_deref().ok_or(AppError::Forbidden)?,
        &binding.base_branch,
        &format!("threads/{thread}"),
    )
    .await?;
    let base: String = row.get("base_sha");
    let head: String = row.get("head_sha");
    let diff = checkout
        .run(
            &["diff", "--no-ext-diff", "--no-textconv", &base, &head, "--"],
            None,
            None,
        )
        .await?;
    Ok(
        json!({"id":id,"headSha":head,"state":row.get::<String,_>("state"),"treeSha":row.get::<String,_>("tree_sha"),"diff":diff}),
    )
}
