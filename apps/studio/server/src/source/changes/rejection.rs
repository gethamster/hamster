//! Rejecting a delivery thread's Our Git change: an audited record, then the thread
//! branch retired. Nothing already merged or approved for merging is touched. A change a
//! member raised from their own branch is rejected as a record only: its branch stays.
use super::{Change, ChangeId, our_git, our_git::reconcile, require_change};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    source::{RepositoryBinding, git::Checkout, submissions},
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::source) struct RejectInput {
    pub(in crate::source) operation_id: Uuid,
    pub(in crate::source) head_sha: String,
}

pub(in crate::source) async fn reject(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, String)>,
    Json(input): Json<RejectInput>,
) -> AppResult<Json<Change>> {
    let result = reject_as(&state, user.user_id, org, project, &id, input).await;
    super::cache::invalidate_project(project);
    result.map(Json)
}

/// Reject the thread's change at its exact head as `actor`, who needs Write Git on its
/// repository. The operation id names the rejection, so retrying it returns the same record.
pub(super) async fn reject_as(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: &str,
    input: RejectInput,
) -> AppResult<Change> {
    let change = ChangeId::parse(id)?;
    let access = require_change(state, actor, org, project, &change).await?;
    if access.archived || !access.write {
        return Err(AppError::Forbidden);
    }
    let (thread, repository) = match change {
        ChangeId::Thread(thread, repository) => (thread, repository),
        ChangeId::Submission(id) => {
            let (thread, repository, raised) = sqlx::query_as::<_, (Uuid, Uuid, bool)>(
                "SELECT thread_id,repository_id,source_branch IS NOT NULL FROM source_submissions WHERE id=$1 AND project_id=$2",
            )
            .bind(id)
            .bind(project)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
            if raised {
                let change =
                    reject_raised(state, actor, org, project, id, thread, repository, &input)
                        .await?;
                return Ok(access.apply(change));
            }
            (thread, Some(repository))
        }
        _ => {
            return Err(AppError::Conflict(
                "Only a thread's change can be rejected here.".into(),
            ));
        }
    };
    let binding = submissions::repository(state, org, project, thread, repository).await?;
    crate::source::require_repository_access(state, actor, org, project, &binding, "git_write")
        .await?;
    let repository: Uuid = binding
        .repository_id
        .parse()
        .map_err(|_| AppError::NotFound)?;
    if let Some(recorded) = recorded(state, &input, project, thread, repository).await? {
        retire(state, &binding, thread, &recorded.head_sha).await;
        return Ok(access.apply(recorded));
    }
    let branch = format!("threads/{thread}");
    let checkout = Checkout::fetch_if_exists(
        binding.remote.as_deref().ok_or(AppError::Forbidden)?,
        &binding.base_branch,
        &branch,
    )
    .await?
    .ok_or(AppError::NotFound)?;
    let base = checkout
        .run(&["rev-parse", "refs/heads/base"], None, None)
        .await?;
    let head = checkout
        .run(&["rev-parse", "refs/heads/submission"], None, None)
        .await?;
    if head != input.head_sha {
        return Err(AppError::Conflict(
            "This thread changed. Review its current revision before rejecting it.".into(),
        ));
    }
    if reconcile::is_ancestor(&checkout, &head, &base).await? {
        // Its work landed another way: the open record of this head is merged, not held.
        if let Err(error) = landed(state, project, thread, repository, &head).await {
            tracing::warn!(%thread, %error, "A landed change could not be recorded merged");
        }
        return Err(AppError::Conflict(
            "This change is already merged and can’t be rejected.".into(),
        ));
    }
    let tree = checkout
        .run(&["rev-parse", &format!("{head}^{{tree}}")], None, None)
        .await?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, project, "git_write")
        .await?;
    crate::source::require_repository_access_in(
        state,
        &mut tx,
        actor,
        org,
        project,
        &binding,
        "git_write",
    )
    .await?;
    submissions::require_live(&mut tx, org, project, &binding).await?;
    let open: Vec<(Uuid, String, String)> = sqlx::query_as("SELECT id,state,head_sha FROM source_submissions WHERE thread_id=$1 AND project_id=$2 AND repository_id=$3 AND source_branch IS NULL AND state IN ('pending','held','approved') FOR UPDATE")
        .bind(thread).bind(project).bind(repository).fetch_all(&mut *tx).await?;
    if open.iter().any(|(_, state, _)| state == "approved") {
        return Err(AppError::Conflict(
            "This change is already approved and merging.".into(),
        ));
    }
    // An open submission of this exact head becomes the rejection; otherwise the operation
    // records it. Older open submissions of the thread are rejected with it.
    let current = open
        .iter()
        .find(|(_, _, submitted)| *submitted == head)
        .map(|(id, _, _)| *id);
    sqlx::query("UPDATE source_submissions SET state='rejected',rejected_by=$4,rejected_at=now(),updated_at=now() WHERE thread_id=$1 AND project_id=$2 AND repository_id=$3 AND source_branch IS NULL AND state IN ('pending','held')")
        .bind(thread).bind(project).bind(repository).bind(actor).execute(&mut *tx).await?;
    let record = match current {
        Some(id) => id,
        None => {
            sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,rejected_by,rejected_at) VALUES($1,$2,$3,$4,$5,$6,$7,'rejected',$8,$8,now())")
                .bind(input.operation_id).bind(project).bind(thread).bind(repository)
                .bind(&base).bind(&head).bind(&tree).bind(actor).execute(&mut *tx).await?;
            input.operation_id
        }
    };
    crate::thread_conversation::record_change(&mut tx, record, "rejected", Some(actor)).await?;
    crate::authz::Authorization::bump_in_tx(
        &mut tx,
        org,
        actor,
        project,
        "source.reject",
        json!({"submissionId":record,"threadId":thread,"repositoryId":repository,"headSha":head}),
    )
    .await?;
    tx.commit().await?;
    crate::source::export::wake();
    retire(state, &binding, thread, &head).await;
    let change = our_git::submission(state, org, project, record, false).await?;
    Ok(access.apply(change))
}

/// Reject a change a member raised from their own branch, at its exact frozen head. Only
/// the record changes: the branch is the member's, so it is never deleted. Rejecting it
/// again returns the same record.
#[allow(clippy::too_many_arguments)]
async fn reject_raised(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    thread: Uuid,
    repository: Uuid,
    input: &RejectInput,
) -> AppResult<Change> {
    let binding = submissions::repository(state, org, project, thread, Some(repository)).await?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, project, "git_write")
        .await?;
    crate::source::require_repository_access_in(
        state,
        &mut tx,
        actor,
        org,
        project,
        &binding,
        "git_write",
    )
    .await?;
    submissions::require_live(&mut tx, org, project, &binding).await?;
    let (recorded_state, head): (String, String) = sqlx::query_as(
        "SELECT state,head_sha FROM source_submissions WHERE id=$1 AND project_id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(project)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    if head != input.head_sha {
        return Err(AppError::Conflict(
            "This change was raised again at a newer commit. Read it again and reject that commit."
                .into(),
        ));
    }
    match recorded_state.as_str() {
        "pending" | "held" => {
            sqlx::query("UPDATE source_submissions SET state='rejected',rejected_by=$2,rejected_at=now(),updated_at=now() WHERE id=$1")
                .bind(id).bind(actor).execute(&mut *tx).await?;
            crate::thread_conversation::record_change(&mut tx, id, "rejected", Some(actor)).await?;
            crate::authz::Authorization::bump_in_tx(
                &mut tx,
                org,
                actor,
                project,
                "source.reject",
                json!({"submissionId":id,"threadId":thread,"repositoryId":repository,"headSha":head}),
            )
            .await?;
            tx.commit().await?;
            crate::source::export::wake();
            crate::chat::unfurl::mark_dirty(&state.pool, "change", id).await;
            crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread).await;
        }
        "rejected" => drop(tx),
        "approved" => {
            return Err(AppError::Conflict(
                "This change is already approved and merging.".into(),
            ));
        }
        _ => {
            return Err(AppError::Conflict(
                "This change is already merged and can’t be rejected.".into(),
            ));
        }
    }
    our_git::submission(state, org, project, id, false).await
}

/// The rejection this request already made: its operation's record, or the thread's
/// rejected record of the same head once the branch is retired.
async fn recorded(
    state: &AppState,
    input: &RejectInput,
    project: Uuid,
    thread: Uuid,
    repository: Uuid,
) -> AppResult<Option<Change>> {
    let row: Option<(Uuid, Uuid, Uuid, String, String)> = sqlx::query_as("SELECT id,thread_id,repository_id,head_sha,state FROM source_submissions WHERE project_id=$1 AND ((id=$2) OR (thread_id=$3 AND repository_id=$4 AND head_sha=$5 AND state='rejected' AND source_branch IS NULL)) ORDER BY (id=$2) DESC LIMIT 1")
        .bind(project).bind(input.operation_id).bind(thread).bind(repository).bind(&input.head_sha)
        .fetch_optional(&state.pool).await?;
    let Some((id, recorded_thread, recorded_repository, head, recorded_state)) = row else {
        return Ok(None);
    };
    if recorded_thread != thread
        || recorded_repository != repository
        || head != input.head_sha
        || recorded_state != "rejected"
    {
        return Err(AppError::Conflict("Rejection identity was reused.".into()));
    }
    let org: Uuid = sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1")
        .bind(project)
        .fetch_one(&state.pool)
        .await?;
    our_git::submission(state, org, project, id, false)
        .await
        .map(Some)
}

/// Delete the thread branch only while it is still the rejected head, so newer work and
/// anything merged since stay. A failure leaves the rejection in place; retrying the same
/// rejection retires the branch. A Git host may refuse every branch delete (Foundry's
/// `retain-history` rule does): the branch then stays, and the rejection record alone keeps
/// that head out of the change list and the bring-up pass (`our_git::rejected_heads`).
async fn retire(state: &AppState, binding: &RepositoryBinding, thread: Uuid, head: &str) {
    let Some(remote) = binding.remote.as_deref() else {
        return;
    };
    let branch = format!("refs/heads/threads/{thread}");
    let result = async {
        let checkout = Checkout::empty(remote).await?;
        let advertised = checkout
            .run(&["ls-remote", "--heads", "origin", &branch], None, None)
            .await?;
        if advertised.is_empty() {
            return Ok(());
        }
        checkout
            .run(
                &[
                    "push",
                    "--porcelain",
                    &format!("--force-with-lease={branch}:{head}"),
                    "origin",
                    &format!(":{branch}"),
                ],
                None,
                None,
            )
            .await
            .map(drop)
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(%thread, %error, "A rejected thread branch could not be retired");
    }
    studio_identity::auth::bump_our_git_refs(&state.pool, &binding.full_name).await;
}

/// Record the thread's open submissions of `head`, which its base already holds, merged.
async fn landed(
    state: &AppState,
    project: Uuid,
    thread: Uuid,
    repository: Uuid,
    head: &str,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    let open: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM source_submissions WHERE thread_id=$1 AND project_id=$2 AND repository_id=$3 AND source_branch IS NULL AND head_sha=$4 AND state IN ('pending','held') FOR UPDATE")
        .bind(thread).bind(project).bind(repository).bind(head).fetch_all(&mut *tx).await?;
    for id in open {
        our_git::landed::record(&mut tx, id).await?;
    }
    tx.commit().await?;
    Ok(())
}
