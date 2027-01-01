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
use sqlx::{PgConnection, Row};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Input {
    pub(super) operation_id: Uuid,
    pub(super) thread_id: Uuid,
    pub(super) repository_id: Option<Uuid>,
    pub(super) head_sha: String,
    /// The change's one-line title, when the member words it; else its commits name it.
    #[serde(default)]
    pub(super) title: Option<String>,
    /// The change's short Markdown description; else the one its delivery reported.
    #[serde(default)]
    pub(super) description: Option<String>,
}

pub(super) async fn repositories(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Vec<RepositoryBinding>> {
    let mut conn = state.pool.acquire().await?;
    repositories_in(&mut conn, org, project, thread).await
}

async fn repositories_in(
    conn: &mut PgConnection,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> AppResult<Vec<RepositoryBinding>> {
    let value: Option<Value> = sqlx::query_scalar("SELECT b.repositories FROM thread_source_bindings b JOIN resources r ON r.id=b.thread_id AND r.project_id=b.project_id WHERE b.thread_id=$1 AND b.project_id=$2 AND r.org_id=$3 AND r.kind='thread'")
        .bind(thread).bind(project).bind(org).fetch_optional(conn).await?;
    let bindings: Vec<RepositoryBinding> =
        serde_json::from_value(value.unwrap_or_else(|| json!([])))
            .map_err(|_| AppError::Invalid("Invalid thread source binding.".into()))?;
    Ok(bindings
        .into_iter()
        .filter(|binding| binding.provider == Provider::OurGit)
        .collect())
}

pub(super) async fn recorded_repository(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    repository: Option<Uuid>,
) -> AppResult<RepositoryBinding> {
    let mut conn = state.pool.acquire().await?;
    recorded_repository_in(&mut conn, org, project, thread, repository).await
}

/// [`recorded_repository`] on the caller's connection. A transaction that has checked access
/// holds the organization's revision row, so it must not wait for a second connection: that one
/// may be held by a request waiting for the row.
async fn recorded_repository_in(
    conn: &mut PgConnection,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    repository: Option<Uuid>,
) -> AppResult<RepositoryBinding> {
    let bindings = repositories_in(conn, org, project, thread).await?;
    match repository {
        Some(id) => match bindings
            .into_iter()
            .find(|binding| binding.repository_id.parse::<Uuid>().ok() == Some(id))
        {
            Some(binding) => Some(binding),
            // A change a member raised from their own branch needs no checkout by the thread:
            // its repository is one the project selected (`raise.rs`).
            None => raised_repository(conn, org, project, thread, id).await?,
        },
        None => match bindings.as_slice() {
            [binding] => Some(binding.clone()),
            [] => None,
            _ => {
                // A pre-upgrade thread's sole Our Git checkout has no recorded
                // checkout path. Its old link still names that repository after
                // the thread checks out additional repositories on demand.
                let paths: Option<Value> = sqlx::query_scalar("SELECT checkout_paths FROM thread_source_bindings WHERE thread_id=$1 AND project_id=$2")
                    .bind(thread).bind(project).fetch_optional(&mut *conn).await?;
                let mut historical = bindings.into_iter().filter(|binding| {
                    paths.as_ref().and_then(|paths| paths.get(&binding.repository_id)).is_none()
                });
                match (historical.next(), historical.next()) {
                    (Some(binding), None) => Some(binding),
                    _ => return Err(AppError::Conflict("Choose the repository to review.".into())),
                }
            }
        },
    }
    .ok_or(AppError::NotFound)
}

/// The project's selected Our Git repository `repository`, as a binding, for a change raised
/// from a member's branch. None when the project does not select it.
pub(super) async fn project_repository(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    repository: Uuid,
) -> AppResult<Option<RepositoryBinding>> {
    let mut conn = state.pool.acquire().await?;
    project_repository_in(&mut conn, org, project, repository).await
}

async fn project_repository_in(
    conn: &mut PgConnection,
    org: Uuid,
    project: Uuid,
    repository: Uuid,
) -> AppResult<Option<RepositoryBinding>> {
    let row: Option<(String, String, Option<String>)> = sqlx::query_as("SELECT r.full_name,r.base_branch,p.public_config->>'remote' FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id JOIN projects w ON w.id=r.project_id WHERE r.id=$1 AND r.project_id=$2 AND w.org_id=$3 AND r.selected AND p.org_id=w.org_id AND p.library_id='our-git'")
        .bind(repository).bind(project).bind(org).fetch_optional(conn).await?;
    Ok(
        row.map(|(full_name, base_branch, remote)| RepositoryBinding {
            provider: Provider::OurGit,
            repository_id: repository.to_string(),
            full_name,
            base_branch,
            remote,
        }),
    )
}

/// The repository of a change raised on `thread` from a member's branch in `repository`.
async fn raised_repository(
    conn: &mut PgConnection,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    repository: Uuid,
) -> AppResult<Option<RepositoryBinding>> {
    let raised: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM source_submissions WHERE thread_id=$1 AND project_id=$2 AND repository_id=$3 AND source_branch IS NOT NULL)")
        .bind(thread).bind(project).bind(repository).fetch_one(&mut *conn).await?;
    match raised {
        true => project_repository_in(conn, org, project, repository).await,
        false => Ok(None),
    }
}

pub(super) async fn repository(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    repository: Option<Uuid>,
) -> AppResult<RepositoryBinding> {
    let binding = recorded_repository(state, org, project, thread, repository).await?;
    let mut tx = state.pool.begin().await?;
    require_live(&mut tx, org, project, &binding).await?;
    tx.commit().await?;
    Ok(binding)
}

/// Check the recorded checkout against the current Source connection. Keep the
/// project and connection rows stable until a source mutation is admitted.
pub(super) async fn require_live(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: Uuid,
    project: Uuid,
    binding: &RepositoryBinding,
) -> AppResult<()> {
    let repository = binding
        .repository_id
        .parse::<Uuid>()
        .map_err(|_| AppError::Forbidden)?;
    let active: Option<Uuid> = sqlx::query_scalar("SELECT r.id FROM our_git_repositories r JOIN projects w ON w.id=r.project_id JOIN provider_connections p ON p.id=r.id WHERE r.id=$1 AND w.id=$2 AND w.org_id=$3 AND w.archived_at IS NULL AND r.selected AND p.org_id=w.org_id AND p.library_id='our-git' AND p.state='active' AND p.public_config->>'remote'=$4 AND r.base_branch=$5 FOR SHARE OF r,w,p")
        .bind(repository).bind(project).bind(org).bind(&binding.remote).bind(&binding.base_branch)
        .fetch_optional(&mut **tx).await?;
    active.map(|_| ()).ok_or(AppError::Forbidden)
}

pub(super) async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, project, "git_read")
        .await?;
    let rows: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(s) FROM source_submissions s JOIN projects p ON p.id=s.project_id JOIN our_git_repositories g ON g.id=s.repository_id WHERE s.project_id=$1 AND p.org_id=$2 AND (p.archived_at IS NOT NULL OR (g.project_id=p.id AND (g.access_project_id IS NULL OR authz_permission_valid($2,$3,g.access_project_id,'git_read',false,ARRAY[]::uuid[])))) ORDER BY s.created_at DESC LIMIT 50")
        .bind(project).bind(org).bind(user.user_id).fetch_all(&state.pool).await?;
    let threads: Vec<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',r.id,'title',COALESCE(w.title,r.data->>'title',r.id::text)) FROM resources r LEFT JOIN workspace_threads w ON w.id=r.id JOIN thread_source_bindings b ON b.thread_id=r.id JOIN projects p ON p.id=r.project_id WHERE r.project_id=$1 AND p.org_id=$2 AND r.kind='thread' AND EXISTS (SELECT 1 FROM jsonb_array_elements(b.repositories) source JOIN our_git_repositories g ON g.id::text=source->>'repositoryId' WHERE source->>'provider'='our_git' AND (p.archived_at IS NOT NULL OR (g.project_id=p.id AND (g.access_project_id IS NULL OR authz_permission_valid($2,$3,g.access_project_id,'git_read',false,ARRAY[]::uuid[]))))) ORDER BY r.updated_at DESC LIMIT 50")
        .bind(project).bind(org).bind(user.user_id).fetch_all(&state.pool).await?;
    Ok(Json(json!({"submissions":rows,"threads":threads})))
}

pub(super) async fn submit(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Input>,
) -> AppResult<Json<Value>> {
    submit_as(&state, user.user_id, org, project, input, false)
        .await
        .map(Json)
}

/// Freeze the thread's exact commit for review as `actor`, who needs `git_write`. The
/// operation id names the submission: the same submission again is the same one. A thread
/// its base branch has moved past is accepted too, as a held submission. On a change in review,
/// the words of a `delivery` after the first follow those already there; anyone else's replace them.
pub(super) async fn submit_as(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    input: Input,
    delivery: bool,
) -> AppResult<Value> {
    state.authz.check(actor, org, project, "git_write").await?;
    let title = super::raise::title(input.title.as_deref())?;
    let given_description = super::raise::description(input.description.as_deref())?;
    if !matches!(input.head_sha.len(), 40 | 64)
        || !input.head_sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(AppError::Invalid("Provide the exact thread commit.".into()));
    }
    let binding = repository(state, org, project, input.thread_id, input.repository_id).await?;
    let repository_id: Uuid = binding
        .repository_id
        .parse()
        .map_err(|_| AppError::Forbidden)?;
    super::require_repository_access(state, actor, org, project, &binding, "git_write").await?;
    if let Some(row) = sqlx::query(
        "SELECT project_id,thread_id,repository_id,head_sha FROM source_submissions WHERE id=$1",
    )
    .bind(input.operation_id)
    .fetch_optional(&state.pool)
    .await?
    {
        let recorded: String = row.get("head_sha");
        // Studio freezes a held submission again at a later head of the same thread (its
        // own merge of the base, or the thread's resolution), so a retry that names the
        // head it submitted is still the same submission.
        let same = row.get::<Uuid, _>("project_id") == project
            && row.get::<Uuid, _>("thread_id") == input.thread_id
            && row.get::<Uuid, _>("repository_id") == repository_id
            && (recorded == input.head_sha
                || descends(&binding, input.thread_id, &input.head_sha, &recorded).await);
        if !same {
            return Err(AppError::Conflict("Submission identity was reused.".into()));
        }
        return Ok(json!({"id":input.operation_id}));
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
    if head != input.head_sha || head == base || adds_nothing(&checkout, &base, &head).await? {
        return Err(AppError::Conflict(
            "Thread commit changed or has no changes.".into(),
        ));
    }
    // Exit code 1 is an answer: the thread does not contain the base branch's tip. Its
    // submission is recorded held, which accepts the change: Studio then brings the thread
    // up to date (`changes::our_git::reconcile`) and returns it for approval.
    let submitted = match checkout
        .exit(&["merge-base", "--is-ancestor", &base, &head], None, None)
        .await?
    {
        (0, _) => "pending",
        (1, _) => {
            // The base contains the whole thread: nothing is left to bring up to date.
            if let (0, _) = checkout
                .exit(&["merge-base", "--is-ancestor", &head, &base], None, None)
                .await?
            {
                return Err(AppError::Conflict("This change is already merged.".into()));
            }
            "held"
        }
        _ => {
            return Err(AppError::Conflict(
                "Our Git revision changed or could not be read. Refresh before retrying.".into(),
            ));
        }
    };
    let tree = checkout
        .run(&["rev-parse", &format!("{head}^{{tree}}")], None, None)
        .await?;
    // The counts the change's status shows, kept now so its first read downloads nothing.
    // A held change is brought up to date first, and a count that fails is read later.
    let file_stats = match submitted {
        "pending" => super::changes::our_git::kept_stats(
            &checkout,
            &base,
            &head,
            &Default::default(),
            title.as_deref(),
        )
        .await
        .ok(),
        // A held change keeps only the member's title; its counts are read when it is brought up to date.
        _ => title
            .as_ref()
            .map(|title| json!({"subject": title, "subjectFrom": super::changes::our_git::RAISER})),
    };
    // The review's patch and merge check too, so opening the change downloads nothing. A
    // pending head contains its base, so it lands as its own tree.
    let files = file_stats.as_ref().and_then(|stats| {
        serde_json::from_value::<Vec<serde_json::Value>>(stats["files"].clone()).ok()
    });
    let landed = match submitted {
        "pending" => Some(super::landing::Landing::Tree(tree.clone())),
        "held" => super::landing::landing(&checkout, &base, &head).await.ok(),
        _ => None,
    };
    super::changes::our_git::patch::keep_from(
        state,
        &checkout,
        &repository_id.to_string(),
        (&base, &head),
        files,
        landed.as_ref(),
    )
    .await;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, project, "git_write")
        .await?;
    super::require_repository_access_in(state, &mut tx, actor, org, project, &binding, "git_write")
        .await?;
    require_live(&mut tx, org, project, &binding).await?;
    // Described by what its delivery reported, when it already reported.
    let update = given_description.clone().unwrap_or_default();
    let description = match given_description {
        Some(given) => Some(given),
        None => {
            crate::team_work::completion::delivered_description(&mut tx, input.thread_id).await?
        }
    };
    // Lock the thread's latest submission in this repository so a new head advances an
    // open submission in place instead of leaving the earlier code open for approval beside
    // it, and concurrent `our_git_reconcile` + `team.source.submit` cannot create duplicate
    // active rows. An approved one with no merge commit yet is still open (`raise::record`);
    // with one it is merging, and a new head is a new submission.
    type Latest = (Uuid, String, String, Option<Uuid>, bool, Option<String>);
    let latest: Option<Latest> = sqlx::query_as(
        "SELECT id,state,head_sha,approved_by,merge_sha IS NOT NULL,description FROM source_submissions \
         WHERE thread_id=$1 AND project_id=$2 AND repository_id=$3 AND source_branch IS NULL \
         ORDER BY created_at DESC,id DESC LIMIT 1 FOR UPDATE",
    )
    .bind(input.thread_id)
    .bind(project)
    .bind(repository_id)
    .fetch_optional(&mut *tx)
    .await?;
    let (submission_id, replaced_head) = match latest {
        Some((existing_id, existing_state, existing_head, approver, merging, kept))
            if existing_state == "held"
                || (existing_head != head
                    && (existing_state == "pending"
                        || (existing_state == "approved" && !merging))) =>
        {
            // Two submissions at once: this one read the thread before the other moved the
            // change on, so its head is the earlier code.
            if existing_state != "held"
                && !matches!(
                    checkout
                        .exit(
                            &["merge-base", "--is-ancestor", &existing_head, &head],
                            None,
                            None,
                        )
                        .await?,
                    (0, _)
                )
            {
                return Err(AppError::ConflictWithRecovery {
                    message: "This commit does not contain the commit that is in review.".into(),
                    recovery: format!(
                        "Merge commit {existing_head} into the thread's branch, keep your correction, push the branch, then submit its new commit."
                    ),
                });
            }
            // Read under the lock, so of two corrections at once neither is lost. The same commit
            // again changes nothing the text could tell.
            let description = match kept {
                Some(kept)
                    if delivery
                        && crate::team_work::completion::delivered_before(
                            &mut tx,
                            input.thread_id,
                        )
                        .await? =>
                {
                    Some(match existing_head == head {
                        true => kept,
                        false => crate::team_work::completion::updated_description(&kept, &update),
                    })
                }
                _ => description,
            };
            let keep_approval =
                approver.is_some() && existing_head == head && submitted == "pending";
            let next_state = if keep_approval { "approved" } else { submitted };
            sqlx::query(
                "UPDATE source_submissions \
                 SET head_pushed_at=CASE WHEN head_sha<>$3 THEN now() ELSE head_pushed_at END,base_sha=$2,head_sha=$3,tree_sha=$4,state=$5,merge_sha=NULL,\
                     approved_by=CASE WHEN $6 THEN approved_by END,\
                     approved_at=CASE WHEN $6 THEN approved_at END,\
                     file_stats=COALESCE($7,file_stats),\
                     description=COALESCE($8,description),\
                     updated_at=now() \
                 WHERE id=$1",
            )
            .bind(existing_id)
            .bind(&base)
            .bind(&head)
            .bind(&tree)
            .bind(next_state)
            .bind(keep_approval)
            .bind(&file_stats)
            .bind(&description)
            .execute(&mut *tx)
            .await?;
            if let Some(approver) = approver.filter(|_| existing_head != head) {
                crate::thread_conversation::record_approval_dropped(
                    &mut tx,
                    existing_id,
                    approver,
                    &existing_head,
                )
                .await?;
            }
            let replaced = (existing_head != head).then_some(existing_head);
            (existing_id, replaced)
        }
        Some((existing_id, existing_state, existing_head, _, _, _))
            if matches!(existing_state.as_str(), "pending" | "approved")
                && existing_head == head =>
        {
            if description.is_some() {
                sqlx::query(
                    "UPDATE source_submissions SET description=COALESCE(description,$2),updated_at=now() \
                     WHERE id=$1 AND description IS NULL",
                )
                .bind(existing_id)
                .bind(&description)
                .execute(&mut *tx)
                .await?;
            }
            (existing_id, None)
        }
        _ => {
            let inserted = sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,state,file_stats,description) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(id) DO NOTHING")
                .bind(input.operation_id).bind(project).bind(input.thread_id).bind(repository_id)
                .bind(&base).bind(&head).bind(&tree).bind(actor).bind(submitted).bind(&file_stats).bind(&description).execute(&mut *tx).await?;
            if inserted.rows_affected() == 0 {
                let matches: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM source_submissions WHERE id=$1 AND project_id=$2 AND thread_id=$3 AND repository_id=$4 AND head_sha=$5)")
                    .bind(input.operation_id).bind(project).bind(input.thread_id).bind(repository_id)
                    .bind(&head).fetch_one(&mut *tx).await?;
                if !matches {
                    return Err(AppError::Conflict("Submission identity was reused.".into()));
                }
            }
            (input.operation_id, None)
        }
    };
    tx.commit().await?;
    super::export::wake();
    crate::chat::unfurl::mark_dirty(&state.pool, "change", submission_id).await;
    crate::chat::unfurl::mark_dirty(&state.pool, "thread", input.thread_id).await;
    if let Some(old_head) = replaced_head {
        super::changes::our_git::patch::replaced(state, repository_id, &old_head).await;
    }
    // The thread's walkthrough is the change's evidence too.
    crate::team_work::screenshot::to_submission(state, actor, submission_id).await;
    Ok(json!({"id":submission_id}))
}

/// The branch a submission was frozen from: the member's branch it was raised from, or
/// the thread's own `threads/<thread>`.
pub(super) fn branch(thread: Uuid, source_branch: Option<String>) -> String {
    source_branch.unwrap_or_else(|| format!("threads/{thread}"))
}

/// Whether the thread's recorded head `later` descends from `earlier`. A read that fails
/// answers no.
async fn descends(binding: &RepositoryBinding, thread: Uuid, earlier: &str, later: &str) -> bool {
    let Some(remote) = binding.remote.as_deref() else {
        return false;
    };
    let Ok(Some(checkout)) =
        Checkout::fetch_if_exists(remote, &binding.base_branch, &format!("threads/{thread}")).await
    else {
        return false;
    };
    matches!(
        checkout
            .exit(&["merge-base", "--is-ancestor", earlier, later], None, None)
            .await,
        Ok((0, _))
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Approval {
    pub(super) head_sha: String,
}
pub(super) async fn approve(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
    Json(input): Json<Approval>,
) -> AppResult<Json<Value>> {
    approve_as(&state, user.user_id, org, project, id, input)
        .await
        .map(Json)
}

/// Approve the exact submitted commit as `actor`, who needs `git_merge`. The merge worker
/// (`merge::run`) merges it. Where the project enforces Verdict, a change whose Verdict does
/// not allow its merge is refused.
pub(super) async fn approve_as(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    input: Approval,
) -> AppResult<Value> {
    state.authz.check(actor, org, project, "git_merge").await?;
    // Read before the transaction: both lock the organization to check access. The merge
    // worker reads it again.
    let verdict_blocks =
        super::changes::verdict_blocks_merge(state, actor, org, project, id, &input.head_sha)
            .await?;
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, project, "git_merge")
        .await?;
    let row=sqlx::query("SELECT s.head_sha,s.state,s.thread_id,s.repository_id,s.source_branch FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.id=$1 AND s.project_id=$2 AND p.org_id=$3 AND p.archived_at IS NULL FOR UPDATE OF s").bind(id).bind(project).bind(org).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let recorded: String = row.get("head_sha");
    if recorded != input.head_sha {
        // A raised change follows its branch: name the head it moved to, so the approver
        // reviews and approves that one.
        if let Some(branch) = row.get::<Option<String>, _>("source_branch") {
            return Err(super::follow::moved_on(id, &branch, &recorded));
        }
        return Err(AppError::Conflict(
            "Approve the exact submitted commit.".into(),
        ));
    }
    let binding = recorded_repository_in(
        &mut tx,
        org,
        project,
        row.get("thread_id"),
        Some(row.get("repository_id")),
    )
    .await?;
    super::require_repository_access_in(state, &mut tx, actor, org, project, &binding, "git_merge")
        .await?;
    require_live(&mut tx, org, project, &binding).await?;
    if row.get::<String, _>("state") == "held"
        && let Some(branch) = row.get::<Option<String>, _>("source_branch")
    {
        return Err(super::raise::held(&branch, &binding.base_branch));
    }
    if row.get::<String, _>("state") == "held" {
        return Err(AppError::Conflict(
            "Hamster is bringing this change up to date with its base branch. Approve it when it returns for approval.".into(),
        ));
    }
    if verdict_blocks {
        return Err(AppError::ConflictWithRecovery {
            message: "Merge waits for the contract to pass.".into(),
            recovery: format!("Review the evidence in {}.", studio_core::PRODUCT_NAME),
        });
    }
    sqlx::query("UPDATE source_submissions SET state='approved',approved_by=$2,approved_at=now(),updated_at=now() WHERE id=$1 AND state='pending'").bind(id).bind(actor).execute(&mut *tx).await?;
    // The approver follows the thread, so they hear the change merged, published and live.
    crate::thread_conversation::subscribe(
        &mut tx,
        org,
        row.get("thread_id"),
        &[actor],
        crate::thread_conversation::Reason::Decided,
    )
    .await?;
    crate::authz::Authorization::audit_in_tx(
        &mut tx,
        org,
        actor,
        project,
        "source.approve",
        json!({"submissionId":id,"headSha":input.head_sha}),
    )
    .await?;
    tx.commit().await?;
    super::export::wake();
    crate::chat::unfurl::mark_dirty(&state.pool, "change", id).await;
    crate::chat::unfurl::mark_dirty(&state.pool, "thread", row.get("thread_id")).await;
    Ok(json!({"id":id}))
}

/// Hold a member's raised change that conflicts with its base, and keep the conflicting
/// `paths` on its record (`file_stats.conflicts`) so a read that fetches no Git names them.
/// No paths keeps those already kept. Only a pending or held raised change moves, so a
/// thread's own change is never held here.
pub(crate) async fn hold_raised(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    paths: &[String],
) -> AppResult<()> {
    let thread: Option<Uuid> = sqlx::query_scalar("UPDATE source_submissions s SET state='held',file_stats=CASE WHEN cardinality($4::text[])>0 THEN COALESCE(s.file_stats,'{}'::jsonb)||jsonb_build_object('conflicts',to_jsonb($4::text[])) ELSE s.file_stats END,updated_at=now() FROM projects p WHERE s.id=$1 AND s.project_id=$2 AND p.id=s.project_id AND p.org_id=$3 AND s.state IN ('pending','held') AND s.source_branch IS NOT NULL RETURNING s.thread_id")
        .bind(id).bind(project).bind(org).bind(paths).fetch_optional(&state.pool).await?;
    super::export::wake();
    if let Some(thread_id) = thread {
        crate::chat::unfurl::mark_dirty(&state.pool, "change", id).await;
        crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread_id).await;
    }
    Ok(())
}

/// Release a member's held raised change that merges cleanly with its base again. One that was
/// approved at its frozen head goes back to the merge worker, which checks the approver's
/// access again and merges it; any other returns for approval. Only a held raised change
/// moves. Returns its state now, or None when it was not held.
pub(crate) async fn release_raised(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Option<String>> {
    let released: Option<(String, Uuid)> = sqlx::query_as("UPDATE source_submissions s SET state=CASE WHEN s.approved_by IS NULL THEN 'pending' ELSE 'approved' END,merge_sha=NULL,file_stats=s.file_stats-'conflicts',updated_at=now() FROM projects p WHERE s.id=$1 AND s.project_id=$2 AND p.id=s.project_id AND p.org_id=$3 AND s.state='held' AND s.source_branch IS NOT NULL RETURNING s.state,s.thread_id")
        .bind(id).bind(project).bind(org).fetch_optional(&state.pool).await?;
    if let Some((ref _state, thread_id)) = released {
        super::export::wake();
        crate::chat::unfurl::mark_dirty(&state.pool, "change", id).await;
        crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread_id).await;
    }
    Ok(released.map(|(state, _)| state))
}

/// Read the frozen submission, so review never silently follows a moving branch.
pub(super) async fn detail(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, project, "git_read")
        .await?;
    let row=sqlx::query("SELECT s.thread_id,s.repository_id,s.base_sha,s.head_sha,s.tree_sha,s.source_branch FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.id=$1 AND s.project_id=$2 AND p.org_id=$3")
        .bind(id).bind(project).bind(org).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let thread: Uuid = row.get("thread_id");
    let binding = repository(&state, org, project, thread, Some(row.get("repository_id"))).await?;
    super::require_repository_access(&state, user.user_id, org, project, &binding, "git_read")
        .await?;
    let checkout = Checkout::fetch(
        binding.remote.as_deref().ok_or(AppError::Forbidden)?,
        &binding.base_branch,
        &branch(thread, row.get("source_branch")),
    )
    .await?;
    let base: String = row.get("base_sha");
    let head: String = row.get("head_sha");
    let diff = checkout
        .patch(
            &["diff", "--no-ext-diff", "--no-textconv", &base, &head, "--"],
            &[],
        )
        .await?;
    super::require_repository_access(&state, user.user_id, org, project, &binding, "git_read")
        .await?;
    Ok(Json(
        json!({"id":id,"headSha":head,"treeSha":row.get::<String,_>("tree_sha"),"diff":diff}),
    ))
}

/// Whether merging `head` into `base` leaves the base's tree as it is: the thread's work is
/// already on the base, though its commits may not be (it landed another way), so there is
/// nothing to submit.
pub(in crate::source) async fn adds_nothing(
    checkout: &Checkout,
    base: &str,
    head: &str,
) -> AppResult<bool> {
    let base_tree = checkout
        .run(&["rev-parse", &format!("{base}^{{tree}}")], None, None)
        .await?;
    let (code, output) = checkout
        .exit(
            &["merge-tree", "--write-tree", "--no-messages", base, head],
            None,
            None,
        )
        .await?;
    Ok(code == 0 && output.lines().next() == Some(base_tree.as_str()))
}
