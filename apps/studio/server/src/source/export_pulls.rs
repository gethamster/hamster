//! A copy of each submitted or raised change as a pull request on the export target's host.
//! Review and merge stay in Hamster: Hamster pushes the change's branch there, opens or
//! updates the pull request, closes it when the change is rejected, and deletes the
//! mirrored branch after merge or rejection. It reads nothing back.
use super::{
    change_title,
    export::{Kind, QUICK, SyncMode, TRANSFER, development, git, parse_remote, pinned, with_pin},
    export_cache, export_errors,
    export_hosts::{self as hosts, Pull},
    export_import,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
    variables::secret_store,
};
use sha2::{Digest, Sha256};
use sqlx::Row;
use studio_core::PRODUCT_NAME;
use uuid::Uuid;

/// Maximum characters of a change's description included in a mirrored PR body.
const DESCRIPTION_BODY_MAX: usize = 2000;
/// Maximum characters of the sanitized branch slug in a mirrored local-session branch name.
const BRANCH_SLUG_MAX: usize = 48;

enum Done {
    Open {
        pull: Pull,
        head: String,
        remote_branch: String,
    },
    Closed,
}

struct AttemptError {
    error: AppError,
    /// True when the remote PR was closed/handled before a subsequent step (branch delete) failed.
    closed_pr: bool,
    /// Set when a mirrored branch was pushed before a subsequent PR API call failed.
    pushed_branch: Option<String>,
}

impl From<AppError> for AttemptError {
    fn from(error: AppError) -> Self {
        Self {
            error,
            closed_pr: false,
            pushed_branch: None,
        }
    }
}

pub(super) struct ClaimedPull {
    repository: Uuid,
    thread: Uuid,
    source_branch: String,
    lease: chrono::DateTime<chrono::Utc>,
}

/// Claim one due pull request export row using an atomic `INSERT ... ON CONFLICT DO UPDATE`
/// lease so concurrent workers never claim the same `(repository_id, thread_id, source_branch)`.
pub(super) async fn claim(state: &AppState) -> AppResult<Option<ClaimedPull>> {
    let claimed = sqlx::query(
        "WITH latest AS (
           SELECT DISTINCT ON (s.repository_id,s.thread_id,COALESCE(s.source_branch,''))
                  s.repository_id,s.thread_id,COALESCE(s.source_branch,'') AS source_branch,
                  s.state,s.head_sha,s.merge_sha
           FROM source_submissions s
           JOIN source_export_targets t ON t.repository_id=s.repository_id
           ORDER BY s.repository_id,s.thread_id,COALESCE(s.source_branch,''),
                    s.created_at DESC,s.id DESC
         ), due AS (
           SELECT l.repository_id,l.thread_id,l.source_branch
           FROM latest l
           JOIN source_export_targets t ON t.repository_id=l.repository_id
             AND t.pushed_sha IS NOT NULL
           JOIN our_git_repositories r ON r.id=t.repository_id AND r.selected
           JOIN projects p ON p.id=t.project_id AND p.archived_at IS NULL
           JOIN provider_connections c ON c.id=r.id AND c.state='active'
           LEFT JOIN LATERAL (
             SELECT m.commit_sha FROM source_merged_revisions m
             WHERE m.project_id=t.project_id AND m.provider='our_git'
               AND m.repository_id=t.repository_id::text
               AND m.branch_ref='refs/heads/'||r.base_branch
             ORDER BY m.observed_at DESC,m.id DESC LIMIT 1
           ) latest_merged ON true
           LEFT JOIN source_export_pulls x
             ON x.repository_id=l.repository_id
            AND x.thread_id=l.thread_id
            AND x.source_branch=l.source_branch
           WHERE (x.claimed_until IS NULL OR x.claimed_until < now())
             AND (x.attempted_at IS NULL OR x.failures=0 OR x.attempted_at
                   < now() - interval '30 seconds' * power(2, least(x.failures,7)))
             AND CASE WHEN l.state IN ('pending','approved','held')
                   THEN NOT COALESCE(x.open,false)
                        OR x.head_sha IS DISTINCT FROM l.head_sha
                        OR (COALESCE(x.open,false) AND t.imported_at IS NOT NULL
                            AND (x.attempted_at IS NULL OR x.attempted_at < t.imported_at))
                   ELSE (COALESCE(x.open,false) OR x.remote_branch IS NOT NULL OR COALESCE(x.failures,0) > 0)
                        AND NOT (l.state='merged' AND (t.state<>'current'
                                 OR (latest_merged.commit_sha IS NOT NULL
                                     AND t.revision_sha IS DISTINCT FROM latest_merged.commit_sha)))
                 END
           ORDER BY x.attempted_at NULLS FIRST LIMIT 1
         )
         INSERT INTO source_export_pulls(repository_id,thread_id,source_branch,claimed_until)
         SELECT repository_id,thread_id,source_branch,now() + interval '30 minutes' FROM due
         ON CONFLICT(repository_id,thread_id,source_branch) DO UPDATE
           SET claimed_until=excluded.claimed_until
           WHERE source_export_pulls.claimed_until IS NULL
              OR source_export_pulls.claimed_until < now()
         RETURNING repository_id,thread_id,source_branch,claimed_until",
    )
    .fetch_optional(&state.pool)
    .await?;
    Ok(claimed.map(|row| ClaimedPull {
        repository: row.get("repository_id"),
        thread: row.get("thread_id"),
        source_branch: row.get("source_branch"),
        lease: row.get("claimed_until"),
    }))
}

/// Execute one previously claimed pull request export and release its lease.
pub(super) async fn execute(state: &AppState, claimed: ClaimedPull) -> AppResult<()> {
    let ClaimedPull {
        repository,
        thread,
        source_branch,
        lease,
    } = claimed;
    let done = attempt(state, repository, thread, &source_branch).await;

    let (failed, open, number, url, head, set_remote_branch, clear_remote_branch, last_error) =
        match &done {
            Ok(Some(Done::Open {
                pull,
                head,
                remote_branch,
            })) => (
                false,
                Some(true),
                Some(pull.number.as_str()),
                pull.url.as_deref(),
                Some(head.as_str()),
                Some(remote_branch.as_str()),
                false,
                None,
            ),
            Ok(Some(Done::Closed)) => (false, Some(false), None, None, None, None, true, None),
            Ok(None) => (false, None, None, None, None, None, false, None),
            Err(err) => (
                true,
                err.closed_pr.then_some(false),
                None,
                None,
                None,
                err.pushed_branch.as_deref(),
                false,
                Some(export_errors::classify_app_error(
                    &err.error,
                    export_errors::pull_failed,
                )),
            ),
        };

    // Only this attempt's own claim is written. A row that was removed with a replaced
    // target and claimed again belongs to the newer attempt.
    sqlx::query(
        "UPDATE source_export_pulls SET claimed_until=NULL,attempted_at=now(),updated_at=now(),
           failures=CASE WHEN $4 THEN failures+1 ELSE 0 END,
           last_error=$12,
           open=COALESCE($5,open),
           number=COALESCE($6,number),
           url=COALESCE($7,url),
           head_sha=COALESCE($8,head_sha),
           remote_branch=CASE WHEN $10 THEN NULL ELSE COALESCE($9,remote_branch) END
         WHERE repository_id=$1 AND thread_id=$2 AND source_branch=$3 AND claimed_until=$11",
    )
    .bind(repository)
    .bind(thread)
    .bind(&source_branch)
    .bind(failed)
    .bind(open)
    .bind(number)
    .bind(url)
    .bind(head)
    .bind(set_remote_branch)
    .bind(clear_remote_branch)
    .bind(lease)
    .bind(last_error)
    .execute(&state.pool)
    .await?;

    done.map(|_| ()).map_err(|err| err.error)
}

/// Do one piece of pull request work: the newest submission for `(repository, thread, source_branch)`
/// decides whether its pull request must be open at that commit, or closed with its mirrored
/// branch deleted. A failure is retried after one minute, then two, up to about an hour.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) async fn reconcile(state: &AppState) -> AppResult<()> {
    let Some(claimed) = claim(state).await? else {
        return Ok(());
    };
    execute(state, claimed).await
}

/// What was done; `None` when nothing is needed any more.
async fn attempt(
    state: &AppState,
    repository: Uuid,
    thread: Uuid,
    source_branch: &str,
) -> Result<Option<Done>, AttemptError> {
    let row = sqlx::query(
        "SELECT s.id AS submission_id,s.state,s.head_sha,s.merge_sha,s.description,
                s.file_stats->>'subject' AS subject,
                s.file_stats->>'subjectFrom' AS subject_from,
                CASE WHEN s.source_branch IS NULL THEN
                  (SELECT d.data->'delivered'->>'title' FROM resources d
                   WHERE d.parent_id=x.thread_id AND d.kind='document'
                     AND d.data ? 'deliveryOperationId'
                   ORDER BY d.created_at DESC LIMIT 1)
                END AS delivered_title,
                (SELECT count(*) FROM media_attachments a
                 JOIN media m ON m.id=a.media_id
                 WHERE a.target_kind='change'
                   AND a.target_id='submission:'||s.id::text
                   AND a.removed_at IS NULL AND m.state='ready') AS evidence_count,
                t.project_id,t.kind,t.remote,t.secret_reference,t.sync_mode,t.imported_at,t.pushed_sha,
                r.base_branch,c.public_config->>'remote' AS our_remote,
                COALESCE(w.title,e.data->>'title') AS thread_title,
                x.number,x.url,x.open,x.head_sha AS pushed,x.remote_branch,x.attempted_at
         FROM source_export_pulls x
         JOIN source_export_targets t ON t.repository_id=x.repository_id
         JOIN our_git_repositories r ON r.id=t.repository_id
         JOIN provider_connections c ON c.id=r.id
         JOIN LATERAL (
           SELECT s.id,s.state,s.head_sha,s.merge_sha,s.description,s.file_stats,s.source_branch
           FROM source_submissions s
           WHERE s.repository_id=x.repository_id
             AND s.thread_id=x.thread_id
             AND COALESCE(s.source_branch,'')=x.source_branch
           ORDER BY s.created_at DESC,s.id DESC LIMIT 1
         ) s ON true
         LEFT JOIN resources e ON e.id=x.thread_id
         LEFT JOIN workspace_threads w ON w.id=x.thread_id
         WHERE x.repository_id=$1 AND x.thread_id=$2 AND x.source_branch=$3",
    )
    .bind(repository)
    .bind(thread)
    .bind(source_branch)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::from)?;
    let Some(row) = row else { return Ok(None) };

    let development = development(state);
    let kind = Kind::parse(row.get("kind")).ok_or(AppError::Forbidden)?;
    let remote = parse_remote(row.get("remote"), development)?;
    let project_id: Uuid = row.get("project_id");
    let token = secret_store::read(project_id, row.get("secret_reference")).await?;
    let submission_id: Uuid = row.get("submission_id");
    let head: String = row.get("head_sha");
    let base: String = row.get("base_branch");
    let submission: String = row.get("state");
    let sync_mode = SyncMode::parse(row.get("sync_mode")).unwrap_or_default();

    if matches!(submission.as_str(), "pending" | "approved" | "held") {
        // Layer B retry: after an import, re-check an already-open mirrored PR on the host
        // so squash/rebase merges close the change even if the API failed at import time.
        let imported_at: Option<chrono::DateTime<chrono::Utc>> = row.get("imported_at");
        let attempted_at: Option<chrono::DateTime<chrono::Utc>> = row.get("attempted_at");
        let needs_import_check =
            imported_at.is_some_and(|imp| attempted_at.is_none_or(|att| att < imp));
        if needs_import_check
            && row.get::<bool, _>("open")
            && let (Some(number), Some(pushed_head), Some(imported_tip)) = (
                row.get::<Option<String>, _>("number"),
                row.get::<Option<String>, _>("pushed"),
                row.get::<Option<String>, _>("pushed_sha"),
            )
        {
            let mut client = hosts::Client::new(kind, &remote, &token, development)?;
            let pull_state = match client.pull_state(&number).await? {
                Ok(ps) => ps,
                Err(response) => return Err(api_error(&response).into()),
            };
            if pull_state.merged {
                let cache = export_cache::lock(repository).await;
                let our_remote: Option<String> = row.get("our_remote");
                let recorded = if let Some(our_remote) = our_remote.as_deref() {
                    let branch_ref = format!("refs/heads/{base}");
                    match export_cache::fetch_into_cache(
                        &cache,
                        our_remote,
                        &branch_ref,
                        "refs/heads/export",
                    )
                    .await
                    {
                        Ok(_) => export_import::record_if_host_merged(
                            state,
                            cache.path(),
                            submission_id,
                            &head,
                            &pushed_head,
                            &base,
                            &imported_tip,
                            kind,
                            &pull_state,
                        )
                        .await
                        .unwrap_or(false),
                        Err(_) => false,
                    }
                } else {
                    false
                };
                export_cache::finish_use(cache).await;
                if recorded {
                    let stored_rb: Option<String> = row.get("remote_branch");
                    let rb = stored_rb.or_else(|| {
                        source_branch
                            .is_empty()
                            .then(|| format!("threads/{thread}"))
                    });
                    if let Some(ref rb) = rb
                        && is_safe_mirrored_branch(rb, &base)
                    {
                        let _ = delete_remote_branch(rb, kind, &remote, &token, development).await;
                    }
                    return Ok(Some(Done::Closed));
                }
            }
        }

        let remote_branch = remote_branch_name(thread, source_branch);
        if !is_safe_mirrored_branch(&remote_branch, &base) {
            return Err(AppError::Unavailable(
                "The mirrored branch name conflicts with the repository base branch.".into(),
            )
            .into());
        }
        let our_ref = our_git_ref(thread, source_branch);
        let mut pushed_branch = None;
        if row.get::<Option<String>, _>("pushed").as_deref() != Some(head.as_str())
            || row.get::<Option<String>, _>("remote_branch").as_deref()
                != Some(remote_branch.as_str())
        {
            let our_remote: Option<String> = row.get("our_remote");
            let our_remote = our_remote.ok_or(AppError::Forbidden)?;
            push(
                repository,
                &our_remote,
                &our_ref,
                &remote_branch,
                &head,
                kind,
                &remote,
                &token,
                development,
            )
            .await?;
            pushed_branch = Some(remote_branch.clone());
        }
        let with_branch = |error: AppError| AttemptError {
            error,
            closed_pr: false,
            pushed_branch: pushed_branch.clone(),
        };
        let mut client =
            hosts::Client::new(kind, &remote, &token, development).map_err(with_branch)?;

        let own = change_title::own_title(
            row.get::<Option<String>, _>("subject").as_deref(),
            row.get::<Option<String>, _>("subject_from").as_deref(),
            row.get::<Option<String>, _>("delivered_title").as_deref(),
        );
        let thread_title: Option<String> = row.get("thread_title");
        let title = pr_title(own.as_deref(), thread_title.as_deref());
        let description: Option<String> = row.get("description");
        let evidence_count: i64 = row.get("evidence_count");
        let origin = state.config.origin();
        let change_url = crate::system_mcp::links::change(
            origin,
            project_id,
            &format!("submission:{submission_id}"),
        );
        let thread_url = crate::system_mcp::links::thread(origin, &thread.to_string());
        let body = pr_body(
            description.as_deref(),
            &change_url,
            &thread_url,
            evidence_count,
            sync_mode,
        );

        // A re-submission updates the pull request Hamster already opened.
        if let (true, Some(number)) = (
            row.get::<bool, _>("open"),
            row.get::<Option<String>, _>("number"),
        ) {
            let url = row.get("url");
            let updated = client
                .update_pull(&number, &title, &body)
                .await
                .map_err(with_branch)?;
            if updated.status.is_success() {
                return Ok(Some(Done::Open {
                    pull: Pull { number, url },
                    head,
                    remote_branch,
                }));
            }
            // If the PR is gone on the remote host, fall through to find/re-open it.
            if !matches!(updated.status.as_u16(), 404 | 410) {
                return Err(with_branch(api_error(&updated)));
            }
        }

        let found_pull = match client
            .find_open(&remote_branch)
            .await
            .map_err(with_branch)?
        {
            Ok(pull) => pull,
            Err(response) => return Err(with_branch(api_error(&response))),
        };
        if let Some(pull) = found_pull {
            // Keep title/body fresh if an existing open PR was rediscovered.
            let _ = client.update_pull(&pull.number, &title, &body).await;
            return Ok(Some(Done::Open {
                pull,
                head,
                remote_branch,
            }));
        }

        let opened = match client
            .open_pull(&remote_branch, &base, &title, &body)
            .await
            .map_err(with_branch)?
        {
            Ok(Some(pull)) => pull,
            Ok(None) => {
                return Err(with_branch(AppError::Unavailable(
                    export_errors::pull_failed(),
                )));
            }
            Err(response) => return Err(with_branch(api_error(&response))),
        };
        return Ok(Some(Done::Open {
            pull: opened,
            head,
            remote_branch,
        }));
    }

    // Merged or rejected: close/comment on the PR (if open) and delete the mirrored branch.
    let is_open: bool = row.get("open");
    let number: Option<String> = row.get("number");
    let stored_remote_branch: Option<String> = row.get("remote_branch");
    // For rows created before `remote_branch` existed, only delivery sandbox rows (`source_branch == ""`)
    // have a deterministic legacy branch `threads/<thread>` that Hamster created.
    let branch_to_delete = stored_remote_branch
        .or_else(|| (is_open && source_branch.is_empty()).then(|| format!("threads/{thread}")));

    if !is_open && branch_to_delete.is_none() {
        return Ok(None);
    }

    let mut closed_pr = false;
    if is_open && let Some(number) = number {
        let mut client = hosts::Client::new(kind, &remote, &token, development)?;
        if submission == "merged" {
            let merge: Option<String> = row.get("merge_sha");
            if let Some(merge_sha) = merge.filter(|sha| !sha.is_empty()) {
                let text = format!("Merged in {PRODUCT_NAME} as {merge_sha}.");
                if let Some(response) = client.finish_merged(&number, &text).await? {
                    return Err(api_error(&response).into());
                }
            }
        } else {
            let response = client.close_pull(&number).await?;
            // A pull request that is gone or already closed needs nothing more.
            if !response.status.is_success()
                && !matches!(response.status.as_u16(), 404 | 409 | 410 | 422)
            {
                return Err(api_error(&response).into());
            }
        }
        closed_pr = true;
    }

    if let Some(ref rb) = branch_to_delete
        && is_safe_mirrored_branch(rb, &base)
    {
        delete_remote_branch(rb, kind, &remote, &token, development)
            .await
            .map_err(|error| AttemptError {
                error,
                closed_pr,
                pushed_branch: Some(rb.clone()),
            })?;
    }

    Ok(Some(Done::Closed))
}

fn api_error(response: &hosts::Response) -> AppError {
    AppError::Unavailable(export_errors::classify_api_response(
        response.status,
        &response.text,
    ))
}

/// The Our Git ref holding the change's commits.
fn our_git_ref(thread: Uuid, source_branch: &str) -> String {
    if source_branch.is_empty() {
        format!("refs/heads/threads/{thread}")
    } else {
        format!("refs/heads/{source_branch}")
    }
}

/// Unambiguous remote branch name on the export host.
/// Delivery sandbox changes keep `threads/<thread>`.
/// Local-session changes use `hamster/<thread>/<slug>-<hash8>` so they never collide with
/// the base branch, with `threads/<thread>` (avoiding Git file-vs-directory ref conflicts),
/// or with other changes on the same thread.
pub(super) fn remote_branch_name(thread: Uuid, source_branch: &str) -> String {
    if source_branch.is_empty() {
        return format!("threads/{thread}");
    }
    let digest = Sha256::digest(source_branch.as_bytes());
    let hash8 = format!(
        "{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    );
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in source_branch.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= BRANCH_SLUG_MAX {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "change" } else { slug };
    format!("hamster/{thread}/{slug}-{hash8}")
}

/// Guard ensuring Hamster only pushes to or deletes mirrored branches it owns, never the
/// base branch or an unrelated remote branch.
pub(super) fn is_safe_mirrored_branch(remote_branch: &str, base_branch: &str) -> bool {
    !remote_branch.is_empty()
        && remote_branch != base_branch
        && (remote_branch.starts_with("threads/") || remote_branch.starts_with("hamster/"))
}

/// Prefer the change's own title, falling back to the thread title, then a default.
pub(super) fn pr_title(own_title: Option<&str>, thread_title: Option<&str>) -> String {
    own_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| thread_title.map(str::trim).filter(|s| !s.is_empty()))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Change from {PRODUCT_NAME}"))
        .chars()
        .take(200)
        .collect()
}

/// Build a rich mirrored PR body with the change's description (safely truncated),
/// links to the Hamster change and thread, evidence summary if present, and a
/// mode-appropriate merge notice.
pub(super) fn pr_body(
    description: Option<&str>,
    change_url: &str,
    thread_url: &str,
    evidence_count: i64,
    sync_mode: SyncMode,
) -> String {
    let mut sections = Vec::new();
    if let Some(desc) = description.map(str::trim).filter(|s| !s.is_empty()) {
        let truncated = truncate_chars(desc, DESCRIPTION_BODY_MAX);
        sections.push(format!("{truncated}\n\n---"));
    }
    let mut lines = vec![
        format!("This pull request is a copy of a change in {PRODUCT_NAME}."),
        String::new(),
        format!("- Review, approve and merge in {PRODUCT_NAME}: {change_url}"),
        format!("- Thread: {thread_url}"),
    ];
    if evidence_count > 0 {
        let noun = if evidence_count == 1 { "item" } else { "items" };
        lines.push(format!(
            "- Evidence: {evidence_count} {noun} attached in {PRODUCT_NAME}: {change_url}"
        ));
    }
    lines.push(String::new());
    lines.push(match sync_mode {
        SyncMode::MirrorOnly => format!(
            "Do not merge it here. After the merge in {PRODUCT_NAME}, the base branch here gets the same commits."
        ),
        SyncMode::TwoWay => format!(
            "You can merge here or in {PRODUCT_NAME}. A merge here skips review in {PRODUCT_NAME}."
        ),
    });
    sections.push(lines.join("\n"));
    sections.join("\n\n")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

/// Put the submitted commit on the mirrored branch on the other host. The branch is
/// Hamster's own copy, so a new submission replaces it. Uses the repository's persistent
/// bare Git cache under its per-repository mutex for incremental fetches.
#[allow(clippy::too_many_arguments)]
async fn push(
    repository: Uuid,
    our_remote: &str,
    our_ref: &str,
    remote_branch: &str,
    head: &str,
    kind: Kind,
    remote: &url::Url,
    token: &str,
    development: bool,
) -> AppResult<()> {
    let pin = pinned(remote, development).await?;
    let cache = export_cache::lock(repository).await;
    export_cache::fetch_into_cache(&cache, our_remote, our_ref, "refs/heads/export-pull").await?;
    let target = format!("refs/heads/{remote_branch}");
    let pushed = git(
        cache.path(),
        &kind.authorization(token),
        TRANSFER,
        &with_pin(
            &pin,
            &[
                "push",
                "--quiet",
                remote.as_str(),
                &format!("+{head}:{target}"),
            ],
        ),
    )
    .await;
    export_cache::finish_use(cache).await;
    let pushed = pushed?;
    if pushed.code == 0 {
        Ok(())
    } else {
        Err(AppError::Unavailable(export_errors::classify_git_push(
            &pushed.stderr,
            &pushed.stdout,
        )))
    }
}

/// Delete a mirrored branch Hamster previously pushed. An already-deleted remote branch
/// is treated as success.
async fn delete_remote_branch(
    remote_branch: &str,
    kind: Kind,
    remote: &url::Url,
    token: &str,
    development: bool,
) -> AppResult<()> {
    let pin = pinned(remote, development).await?;
    let directory = tempfile::tempdir().map_err(|error| AppError::Internal(error.into()))?;
    let authorization = kind.authorization(token);
    if git(
        directory.path(),
        &authorization,
        QUICK,
        &["init", "--bare", "--quiet"],
    )
    .await?
    .code
        != 0
    {
        return Err(AppError::Unavailable(export_errors::classify_git_delete(
            "",
        )));
    }
    let target = format!(":refs/heads/{remote_branch}");
    let deleted = git(
        directory.path(),
        &authorization,
        QUICK,
        &with_pin(&pin, &["push", "--quiet", remote.as_str(), &target]),
    )
    .await?;
    if deleted.code == 0 || export_errors::is_remote_ref_missing(&deleted.stderr) {
        Ok(())
    } else {
        Err(AppError::Unavailable(export_errors::classify_git_delete(
            &deleted.stderr,
        )))
    }
}

#[cfg(test)]
#[path = "export_pulls_tests.rs"]
mod tests;
