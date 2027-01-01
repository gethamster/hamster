//! Adopting pull requests or merge requests on external Git hosts as changes on a thread.
//!
//! Provider-neutral seam: each host adds one [`Host`] arm and its own verification adapter,
//! reusing the `thread_external_changes` table, join gate, evidence check, thread timeline,
//! and merge recording.
use super::{cache, github};
use crate::{
    AppState,
    error::{AppError, AppResult},
    github::repositories::Reach,
    source::{Provider, config::valid_branch, evidence_check, project_sources, raise},
    team_work::completion,
    thread_conversation::{Entry, Reason, Subject},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// An external Git host. One arm per adapter; Phase 1 has one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Host {
    Github,
}

impl Host {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Github => "github",
        }
    }

    pub(super) fn from_provider(provider: Provider) -> Option<Self> {
        match provider {
            Provider::Github => Some(Self::Github),
            Provider::OurGit => None,
        }
    }

    pub(crate) fn change_id(self, repository_id: &str, number: &str) -> String {
        format!("{}:{repository_id}:{number}", self.name())
    }
}

/// What a member asks to adopt (or open and adopt) as a change on a thread.
pub(super) struct Adopt {
    pub operation_id: Uuid,
    pub thread_id: Uuid,
    pub repository_id: String,
    pub number: Option<String>,
    pub branch: String,
    pub base_branch: Option<String>,
    pub head_sha: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub media: Vec<Uuid>,
}

/// What a host adapter verified about the change request.
#[derive(Debug)]
pub(super) struct Verified {
    pub number: String,
    pub url: String,
    pub title: String,
    pub base_branch: String,
    pub body: Option<String>,
    pub draft: bool,
    pub blockers: Vec<String>,
    pub files: Vec<Value>,
    /// Whether Studio opened a new pull request in this call (`true`) or adopted an existing one.
    pub opened: bool,
    /// When the host merged it, for a change linked after its merge.
    pub merged_at: Option<DateTime<Utc>>,
    pub merge_sha: Option<String>,
}

fn refused(message: String, recovery: String) -> AppError {
    AppError::ConflictWithRecovery { message, recovery }
}

fn no_repository() -> AppError {
    refused(
        "This project has no repository with that id.".into(),
        "Read source for the project's repositories, and raise with the repositoryId of the one you pushed to.".into(),
    )
}

/// A change is raised on a thread only by someone who opened it, joined it, or raised on it before.
pub(super) async fn require_joined(pool: &PgPool, thread: Uuid, actor: Uuid) -> AppResult<()> {
    let joined: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM thread_activity WHERE thread_id=$1 AND actor_id=$2 AND kind='joined')
             OR EXISTS(SELECT 1 FROM resources WHERE id=$1 AND creator_id=$2)
             OR EXISTS(SELECT 1 FROM workspace_thread_members WHERE thread_id=$1 AND user_id=$2 AND role='owner')
             OR EXISTS(SELECT 1 FROM thread_external_changes WHERE thread_id=$1 AND raised_by=$2)",
    )
    .bind(thread)
    .bind(actor)
    .fetch_one(pool)
    .await?;
    if !joined {
        return Err(refused(
            "You have not joined this thread, so you can't raise a pull request on it.".into(),
            format!(
                "Join it first: create threads/{thread}/participants?key=<key>[&repository=<fullName>]&branch=<branch>. Use the checkout's fullName from read source, not its repositoryId. If no repository matches, use the checkout folder name from the kit's join line if it gives one; otherwise omit repository. Omit repository if the name is over 200 bytes; never shorten it. The join runs the overlap check. Then raise the pull request again."
            ),
        ));
    }
    Ok(())
}

/// Controls how external change adoption enforces thread membership and evidence checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AdoptMode {
    /// Existing member MCP path: enforces `require_joined` and `evidence_check::refusal`.
    MemberMcp,
    /// Delivery sandbox path (already authorized by `require_live_generation`): skips
    /// `require_joined`, never hard-refuses with `evidence_check::refusal`, and optionally defers
    /// PR creation when evidence is short.
    DeliverySandbox { defer_if_short_of_evidence: bool },
}

/// Adopts an existing pull request on an external Git host as a change on `adopt.thread_id`
/// (open, or merged when `number` names it), or opens one as `actor` when none exists and
/// `title` is provided.
pub(super) async fn adopt_as(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    adopt: Adopt,
) -> AppResult<Value> {
    adopt_with_mode(state, actor, org, project, adopt, AdoptMode::MemberMcp).await
}

/// Delivery-sandbox variant of [`adopt_as`] invoked from `team.source.submit` for GitHub repos.
pub(super) async fn adopt_as_delivery(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    adopt: Adopt,
    defer_if_short_of_evidence: bool,
) -> AppResult<Value> {
    adopt_with_mode(
        state,
        actor,
        org,
        project,
        adopt,
        AdoptMode::DeliverySandbox {
            defer_if_short_of_evidence,
        },
    )
    .await
}

async fn adopt_with_mode(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    mut adopt: Adopt,
    mode: AdoptMode,
) -> AppResult<Value> {
    state.authz.check(actor, org, project, "git_write").await?;
    state
        .authz
        .check(actor, org, adopt.thread_id, "read")
        .await?;
    let thread: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM resources WHERE id=$1 AND project_id=$2 AND org_id=$3 AND kind='thread'",
    )
    .bind(adopt.thread_id)
    .bind(project)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?;
    thread.ok_or(AppError::NotFound)?;

    if !matches!(adopt.head_sha.len(), 40 | 64)
        || !adopt.head_sha.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(AppError::Invalid(
            "Give head as the full commit id of the branch you pushed.".into(),
        ));
    }
    if !valid_branch(&adopt.branch) {
        return Err(refused(
            format!("{} is not a branch name Studio can raise.", adopt.branch),
            "Push your work to a branch named with letters, digits, '-', '_', '.' and '/', then raise that branch.".into(),
        ));
    }
    let base_branch = adopt
        .base_branch
        .as_deref()
        .map(str::trim)
        .filter(|base| !base.is_empty())
        .map(str::to_owned);
    if let Some(base) = base_branch.as_deref() {
        if !valid_branch(base) {
            return Err(refused(
                format!("{base} is not a base branch name Studio can target."),
                "Pass a branch name with letters, digits, '-', '_', '.' and '/', or omit base to use the repository's default base branch.".into(),
            ));
        }
        if base == adopt.branch {
            return Err(refused(
                format!("{} cannot open a pull request into itself.", adopt.branch),
                "Pass a different base branch, or omit base to use the repository's configured base branch.".into(),
            ));
        }
    }
    let title = raise::title(adopt.title.as_deref())?;
    let description = raise::description(adopt.description.as_deref())?;

    if matches!(mode, AdoptMode::MemberMcp) {
        require_joined(&state.pool, adopt.thread_id, actor).await?;
    }

    let source = project_sources(&state.pool, project)
        .await?
        .into_iter()
        .find(|source| source.binding.repository_id == adopt.repository_id)
        .ok_or_else(no_repository)?;
    let host = Host::from_provider(source.binding.provider).ok_or_else(no_repository)?;

    // Reject colliding `operation_id` BEFORE any external side effect (such as opening a PR),
    // and pin a replayed `operation_id` to its already-recorded PR number so a retry never opens
    // a second pull request.
    if let Some(existing_number) =
        replayed_before_verify(&state.pool, project, host, &adopt).await?
        && adopt.number.is_none()
    {
        adopt.number = Some(existing_number);
    }

    // Check caller's live reach BEFORE any call with the binder's token.
    let verified = match host {
        Host::Github => {
            let repo_id: i64 = adopt.repository_id.parse().map_err(|_| no_repository())?;
            let selected = match github::selected(state, org, project, repo_id).await {
                Ok(selected) => selected,
                Err(AppError::NotFound) => return Err(no_repository()),
                Err(error) => return Err(error),
            };
            let reach = cache::reach(state, actor, &selected.binder, true).await?;
            if reach < Reach::Read {
                return Err(refused(
                    format!(
                        "Your GitHub account has no access to {}, so you can't raise its pull request here.",
                        selected.binder.full_name
                    ),
                    "Link the GitHub account that has access (read source, githubNextStep), or ask a repository admin for access.".into(),
                ));
            }
            let thread_url = crate::system_mcp::links::thread(
                state.config.origin(),
                &adopt.thread_id.to_string(),
            );
            adopt.base_branch = base_branch;
            let outcome = github::verify_adoption(
                state,
                actor,
                org,
                project,
                repo_id,
                reach,
                &adopt,
                title.as_deref(),
                description.as_deref(),
                &thread_url,
                mode,
            )
            .await?;
            match outcome {
                github::AdoptionOutcome::Verified(verified) => verified,
                github::AdoptionOutcome::Deferred { evidence_check } => {
                    return Ok(json!({
                        "state": "deferred",
                        "evidenceCheck": evidence_check,
                    }));
                }
                github::AdoptionOutcome::OpenUnsupported { evidence_check } => {
                    return Ok(json!({
                        "state": "openUnsupported",
                        "evidenceCheck": evidence_check,
                    }));
                }
            }
        }
    };

    replayed(&state.pool, project, host, &adopt, &verified.number).await?;

    let change_id = host.change_id(&adopt.repository_id, &verified.number);
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT description FROM thread_external_changes WHERE project_id=$1 AND thread_id=$2 AND provider=$3 AND external_repository_id=$4 AND external_change_id=$5",
    )
    .bind(project)
    .bind(adopt.thread_id)
    .bind(host.name())
    .bind(&adopt.repository_id)
    .bind(&verified.number)
    .fetch_optional(&state.pool)
    .await?
    .flatten();
    let items = evidence_check::items_on(state, &change_id).await;
    let paths: Vec<&str> = verified
        .files
        .iter()
        .filter_map(|file| file["path"].as_str())
        .collect();
    let effective_description = description
        .as_deref()
        .or(stored.as_deref())
        .or(verified.body.as_deref());
    // Merged code has landed: missing evidence is reported, never a reason to refuse the link.
    if matches!(mode, AdoptMode::MemberMcp) && verified.merged_at.is_none() {
        evidence_check::refusal(&paths, adopt.media.len(), items, effective_description)?;
    }

    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, project, "git_write")
        .await?;
    // A later delivery updates the change in review: its words follow those already there, read
    // under the lock, so of two corrections at once neither is lost.
    let description = match (&mode, description) {
        (AdoptMode::DeliverySandbox { .. }, Some(update))
            if completion::delivered_before(&mut tx, adopt.thread_id).await? =>
        {
            let kept: Option<String> = sqlx::query_scalar(
                "SELECT description FROM thread_external_changes WHERE project_id=$1 AND thread_id=$2 AND provider=$3 AND external_repository_id=$4 AND external_change_id=$5 FOR UPDATE",
            )
            .bind(project)
            .bind(adopt.thread_id)
            .bind(host.name())
            .bind(&adopt.repository_id)
            .bind(&verified.number)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
            Some(match kept {
                Some(kept) => completion::updated_description(&kept, &update),
                None => update,
            })
        }
        (_, description) => description,
    };
    let upserted: Option<(Option<String>,)> = sqlx::query_as(
        "INSERT INTO thread_external_changes(project_id,thread_id,provider,external_repository_id,external_change_id,raised_by,description,operation_id,merged_at)
         VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9)
         ON CONFLICT (project_id,provider,external_repository_id,external_change_id) DO UPDATE
         SET raised_by=CASE WHEN thread_external_changes.merged_at IS NULL AND excluded.merged_at IS NULL
                            THEN excluded.raised_by ELSE thread_external_changes.raised_by END,
             description=COALESCE(excluded.description,thread_external_changes.description),
             operation_id=excluded.operation_id,
             closed_at=NULL,
             updated_at=now()
         WHERE thread_external_changes.thread_id=excluded.thread_id
         RETURNING description",
    )
    .bind(project)
    .bind(adopt.thread_id)
    .bind(host.name())
    .bind(&adopt.repository_id)
    .bind(&verified.number)
    .bind(actor)
    .bind(description.as_deref())
    .bind(adopt.operation_id)
    .bind(verified.merged_at)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| {
        if let sqlx::Error::Database(db) = &error
            && db.code().as_deref() == Some("23505")
            && db.constraint() == Some("thread_external_changes_operation_id_key")
        {
            return AppError::Conflict(
                "This key was used for another change. Use a new key.".into(),
            );
        }
        AppError::from(error)
    })?;

    let Some((saved_description,)) = upserted else {
        let existing: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT x.thread_id,COALESCE(wt.title,t.data->>'title','') FROM thread_external_changes x JOIN resources t ON t.id=x.thread_id LEFT JOIN workspace_threads wt ON wt.id=x.thread_id WHERE x.project_id=$1 AND x.provider=$2 AND x.external_repository_id=$3 AND x.external_change_id=$4",
        )
        .bind(project)
        .bind(host.name())
        .bind(&adopt.repository_id)
        .bind(&verified.number)
        .fetch_optional(&mut *tx)
        .await?;
        tx.rollback().await?;
        if let Some((other_thread, title)) = existing
            && state
                .authz
                .check(actor, org, other_thread, "read")
                .await
                .is_ok()
        {
            return Err(refused(
                format!("This pull request is already a change on the thread “{title}”."),
                format!(
                    "Raise it there (threads/{other_thread}), or open a new pull request for this thread."
                ),
            ));
        }
        return Err(refused(
            "This pull request is already a change on another thread.".into(),
            "Open a new pull request for this thread.".into(),
        ));
    };

    if let Some(merged_at) = verified.merged_at {
        // Linking work that merged before is no news, so the new row records nothing. A row
        // linked while it was open records its merge here, once.
        record_merged_in_tx(
            &mut tx,
            project,
            host,
            &adopt.repository_id,
            &verified.number,
            merged_at,
            None,
            Some(&verified.title),
            &adopt.head_sha,
        )
        .await?;
    } else {
        crate::thread_conversation::record(
            &mut tx,
            Entry {
                org,
                project: Some(project),
                thread: Some(adopt.thread_id),
                actor: Some(actor),
                kind: "change",
                subject: Some(Subject::Change(&change_id)),
                addressed: Vec::new(),
                body: None,
                data: json!({
                    "state": "raised",
                    "title": verified.title,
                    "description": saved_description,
                    "headSha": adopt.head_sha,
                }),
                operation: format!("change:raised:{project}:{change_id}:{}", adopt.head_sha),
            },
        )
        .await?;
        crate::thread_conversation::subscribe(
            &mut tx,
            org,
            adopt.thread_id,
            &[actor],
            Reason::Raised,
        )
        .await?;
    }
    crate::authz::Authorization::audit_in_tx(
        &mut tx,
        org,
        actor,
        project,
        "source.raise",
        json!({
            "provider": host.name(),
            "repositoryId": adopt.repository_id,
            "number": verified.number,
            "threadId": adopt.thread_id,
            "branch": adopt.branch,
            "headSha": adopt.head_sha,
        }),
    )
    .await?;
    tx.commit().await?;
    cache::invalidate_project(project);
    crate::chat::unfurl::mark_dirty(&state.pool, "thread", adopt.thread_id).await;

    raise::show_evidence(
        state,
        actor,
        &change_id,
        Some(&adopt.head_sha),
        &adopt.media,
    )
    .await?;

    let effective_description = saved_description.as_deref().or(verified.body.as_deref());
    let evidence =
        evidence_check::of_change(state, &change_id, &verified.files, effective_description).await;
    let open_state = if verified.draft { "draft" } else { "pending" };
    let (state_name, action) = match (verified.merged_at, verified.opened) {
        (Some(_), _) => ("merged", "linked"),
        (None, true) => (open_state, "opened"),
        (None, false) => (open_state, "adopted"),
    };
    Ok(json!({
        "changeId": change_id,
        "state": state_name,
        "action": action,
        "headSha": adopt.head_sha,
        "mergeSha": verified.merge_sha,
        "branch": adopt.branch,
        "baseBranch": verified.base_branch,
        "threadId": adopt.thread_id,
        "provider": host.name(),
        "repositoryId": adopt.repository_id,
        "number": verified.number,
        "prUrl": verified.url,
        "pullRequest": verified.url,
        "blockers": verified.blockers,
        "evidenceCheck": evidence,
    }))
}

async fn replayed_before_verify(
    pool: &PgPool,
    project: Uuid,
    host: Host,
    adopt: &Adopt,
) -> AppResult<Option<String>> {
    let row: Option<(Uuid, Uuid, String, String, String)> = sqlx::query_as(
        "SELECT project_id,thread_id,provider,external_repository_id,external_change_id FROM thread_external_changes WHERE operation_id=$1",
    )
    .bind(adopt.operation_id)
    .fetch_optional(pool)
    .await?;
    let Some((row_project, row_thread, row_provider, row_repo, row_change)) = row else {
        return Ok(None);
    };
    let same = row_project == project
        && row_thread == adopt.thread_id
        && row_provider == host.name()
        && row_repo == adopt.repository_id
        && adopt
            .number
            .as_deref()
            .is_none_or(|number| number == row_change);
    if same {
        Ok(Some(row_change))
    } else {
        Err(AppError::Conflict(
            "This key was used for another change. Use a new key.".into(),
        ))
    }
}

async fn replayed(
    pool: &PgPool,
    project: Uuid,
    host: Host,
    adopt: &Adopt,
    number: &str,
) -> AppResult<()> {
    let row: Option<(Uuid, Uuid, String, String, String)> = sqlx::query_as(
        "SELECT project_id,thread_id,provider,external_repository_id,external_change_id FROM thread_external_changes WHERE operation_id=$1",
    )
    .bind(adopt.operation_id)
    .fetch_optional(pool)
    .await?;
    let Some((row_project, row_thread, row_provider, row_repo, row_change)) = row else {
        return Ok(());
    };
    let same = row_project == project
        && row_thread == adopt.thread_id
        && row_provider == host.name()
        && row_repo == adopt.repository_id
        && row_change == number;
    if same {
        Ok(())
    } else {
        Err(AppError::Conflict(
            "This key was used for another change. Use a new key.".into(),
        ))
    }
}

/// Resolves the title recorded on a `change` activity entry: uses `provided` when non-empty,
/// else reuses the latest non-empty title already recorded for this change on the thread,
/// falling back to `Pull request #<number>` only when no title has been stored yet.
async fn resolve_change_title_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    thread_id: Uuid,
    change_id: &str,
    change: &str,
    provided: Option<&str>,
) -> AppResult<String> {
    if let Some(title) = provided.map(str::trim).filter(|title| !title.is_empty()) {
        return Ok(title.to_owned());
    }
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT btrim(data->>'title')
         FROM thread_activity
         WHERE thread_id=$1
           AND kind='change'
           AND subject_kind='change'
           AND subject_id=$2
           AND NULLIF(btrim(data->>'title'), '') IS NOT NULL
         ORDER BY created_at DESC
         LIMIT 1",
    )
    .bind(thread_id)
    .bind(change_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(stored.unwrap_or_else(|| format!("Pull request #{change}")))
}

/// Records that the linked change is merged: once, whoever saw it first.
/// Does not call `end_merged_in_tx`: a raised external change is not the thread's delivery branch.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_merged_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    project: Uuid,
    host: Host,
    repository: &str,
    change: &str,
    merged_at: DateTime<Utc>,
    actor: Option<Uuid>,
    title: Option<&str>,
    head: &str,
) -> AppResult<Option<Uuid>> {
    let updated: Option<(Uuid, Uuid, Option<String>)> = sqlx::query_as(
        "UPDATE thread_external_changes x
         SET merged_at=$5,closed_at=NULL,updated_at=now()
         FROM projects p
         WHERE p.id=x.project_id
           AND x.project_id=$1
           AND x.provider=$2
           AND x.external_repository_id=$3
           AND x.external_change_id=$4
           AND x.merged_at IS NULL
         RETURNING x.thread_id,p.org_id,x.description",
    )
    .bind(project)
    .bind(host.name())
    .bind(repository)
    .bind(change)
    .bind(merged_at)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((thread_id, org, description)) = updated else {
        return Ok(None);
    };
    let change_id = host.change_id(repository, change);
    let title = resolve_change_title_in_tx(tx, thread_id, &change_id, change, title).await?;
    crate::thread_conversation::record(
        tx,
        Entry {
            org,
            project: Some(project),
            thread: Some(thread_id),
            actor,
            kind: "change",
            subject: Some(Subject::Change(&change_id)),
            addressed: Vec::new(),
            body: None,
            data: json!({
                "state": "merged",
                "title": title,
                "description": description,
                "headSha": head,
            }),
            operation: format!("change:merged:{project}:{change_id}"),
        },
    )
    .await?;
    if let Some(actor) = actor {
        crate::thread_conversation::subscribe(tx, org, thread_id, &[actor], Reason::Decided)
            .await?;
    }
    Ok(Some(thread_id))
}

/// Records that an adopted external change was closed without merging.
/// Never marks the change merged or completes the thread, and never overwrites an already-merged change.
pub(crate) async fn record_closed_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    project: Uuid,
    host: Host,
    repository: &str,
    change: &str,
    closed_at: DateTime<Utc>,
) -> AppResult<bool> {
    let result = sqlx::query(
        "UPDATE thread_external_changes
         SET closed_at=$5,updated_at=now()
         WHERE project_id=$1
           AND provider=$2
           AND external_repository_id=$3
           AND external_change_id=$4
           AND merged_at IS NULL
           AND closed_at IS NULL",
    )
    .bind(project)
    .bind(host.name())
    .bind(repository)
    .bind(change)
    .bind(closed_at)
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Clears `closed_at` when a previously closed external change is reopened, restoring it to pending.
pub(crate) async fn record_reopened_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    project: Uuid,
    host: Host,
    repository: &str,
    change: &str,
) -> AppResult<bool> {
    let result = sqlx::query(
        "UPDATE thread_external_changes
         SET closed_at=NULL,updated_at=now()
         WHERE project_id=$1
           AND provider=$2
           AND external_repository_id=$3
           AND external_change_id=$4
           AND merged_at IS NULL
           AND closed_at IS NOT NULL",
    )
    .bind(project)
    .bind(host.name())
    .bind(repository)
    .bind(change)
    .execute(&mut **tx)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Records an idempotent `change`/`updated` thread entry when a new head is pushed to an open
/// adopted external change, keyed by project + change id + head SHA.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn record_updated_in_tx(
    tx: &mut Transaction<'_, Postgres>,
    project: Uuid,
    host: Host,
    repository: &str,
    change: &str,
    title: Option<&str>,
    head: &str,
    previous_head: Option<&str>,
) -> AppResult<bool> {
    let row: Option<(Uuid, Uuid, Option<String>)> = sqlx::query_as(
        "SELECT x.thread_id,p.org_id,x.description
         FROM thread_external_changes x
         JOIN projects p ON p.id=x.project_id
         WHERE x.project_id=$1
           AND x.provider=$2
           AND x.external_repository_id=$3
           AND x.external_change_id=$4
           AND x.merged_at IS NULL
           AND x.closed_at IS NULL",
    )
    .bind(project)
    .bind(host.name())
    .bind(repository)
    .bind(change)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((thread_id, org, description)) = row else {
        return Ok(false);
    };
    let change_id = host.change_id(repository, change);
    let title = resolve_change_title_in_tx(tx, thread_id, &change_id, change, title).await?;
    crate::thread_conversation::record(
        tx,
        Entry {
            org,
            project: Some(project),
            thread: Some(thread_id),
            actor: None,
            kind: "change",
            subject: Some(Subject::Change(&change_id)),
            addressed: Vec::new(),
            body: None,
            data: json!({
                "state": "updated",
                "title": title,
                "description": description,
                "headSha": head,
                "previousHeadSha": previous_head,
            }),
            operation: format!("change:updated:{project}:{change_id}:{head}"),
        },
    )
    .await?;
    Ok(true)
}

/// Lazy merge reconciliation: records an observed external merge in one short transaction.
/// Failures are logged and never fail the read; the next read tries again.
pub(crate) async fn reconcile_merged(
    state: &AppState,
    project: Uuid,
    host: Host,
    repository: &str,
    change: &str,
    merged_at: DateTime<Utc>,
    title: &str,
    head: &str,
) {
    let result: AppResult<Option<Uuid>> = async {
        let mut tx = state.pool.begin().await?;
        let recorded = record_merged_in_tx(
            &mut tx,
            project,
            host,
            repository,
            change,
            merged_at,
            None,
            Some(title),
            head,
        )
        .await?;
        tx.commit().await?;
        Ok(recorded)
    }
    .await;
    match result {
        Ok(Some(thread_id)) => {
            cache::invalidate_project(project);
            crate::chat::unfurl::mark_dirty(&state.pool, "thread", thread_id).await;
        }
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(
                %project,
                provider = host.name(),
                repository,
                change,
                %error,
                "could not reconcile merged external change"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_resolves_github_and_formats_change_id() {
        assert_eq!(Host::from_provider(Provider::Github), Some(Host::Github));
        assert_eq!(Host::from_provider(Provider::OurGit), None);
        assert_eq!(Host::Github.name(), "github");
        assert_eq!(Host::Github.change_id("9", "7"), "github:9:7");
    }
}
