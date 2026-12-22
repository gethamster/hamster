//! Non-destructive pull-back reconciliation from a remote Git host into Our Git.
//!
//! Runs inside the base-branch export attempt (automatic in `two_way` mode, or on demand
//! via `POST …/export/import` / `update source/export/import` in either mode) under the
//! repository's Postgres lease and bare cache mutex.
use super::{
    bindings::require_our_git_access_in,
    changes::our_git::landed,
    export::{
        self, COLUMNS, GitOutput, Kind, QUICK, Reason, SyncMode, TRANSFER, development, git,
        parse_remote, pinned, projection, with_pin,
    },
    export_cache, export_errors,
    export_hosts::{self as hosts, PullState},
    git::{hardened, our_git_token},
    landing::{self, Landing},
    our_git::merge_tip,
    readiness,
};
use crate::{
    AppState,
    auth::{AgentPerson, CurrentUser},
    authz::Authorization,
    error::{AppError, AppResult},
    variables::secret_store,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use std::{path::Path as FsPath, process::Stdio};
use uuid::Uuid;

/// Maximum compare-and-swap restarts in one attempt when Our Git's base moves concurrently.
const MAX_CAS_RETRIES: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Classification {
    Equal,
    OursAhead,
    FirstPushNonEmpty { related: bool },
    RemoteRewritten,
    RemoteAhead,
    Unrelated,
    BothMoved,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum MergeBuild {
    Clean {
        commit_sha: String,
        tree_sha: String,
    },
    Conflict(Vec<String>),
}

#[derive(Debug)]
enum OurGitPush {
    Ok,
    StaleLease,
    Failed(String),
}

/// Everything an automatic or manual reconciliation needs for one leased export target.
pub(super) struct TargetRow {
    pub(super) repository_id: Uuid,
    pub(super) org_id: Uuid,
    pub(super) project_id: Uuid,
    pub(super) full_name: String,
    pub(super) kind: Kind,
    pub(super) remote: url::Url,
    pub(super) secret_reference: String,
    pub(super) base_branch: String,
    pub(super) our_remote: String,
    pub(super) sync_mode: SyncMode,
    pub(super) sync_mode_set_by: Option<Uuid>,
    pub(super) created_by: Option<Uuid>,
    pub(super) pushed_sha: Option<String>,
    pub(super) latest_merged_sha: Option<String>,
    pub(super) import_sha: Option<String>,
    pub(super) import_base_sha: Option<String>,
    pub(super) import_by: Option<Uuid>,
    pub(super) reconcile: Option<Value>,
    pub(super) lease: DateTime<Utc>,
}

/// Outcome of one reconciliation attempt after its final DB write has been committed.
#[derive(Debug)]
pub(super) enum Outcome {
    UpToDate {
        tip: String,
    },
    FastForwarded {
        tip: String,
    },
    Merged {
        tip: String,
    },
    Conflict {
        conflicts: Vec<String>,
        branch: String,
    },
    Diverged {
        reason: Reason,
        detail: String,
    },
    Failed {
        detail: String,
    },
    RetryPending,
}

#[cfg(test)]
#[path = "export_two_way_tests.rs"]
mod two_way_tests;

#[cfg(test)]
pub(super) mod test_hooks {
    use super::*;
    use std::{future::Future, pin::Pin};
    use tokio::sync::Mutex;

    pub(super) type HookFn =
        Box<dyn FnMut() -> Pin<Box<dyn Future<Output = AppResult<()>> + Send>> + Send>;

    static BEFORE_OUR_GIT_PUSH: Mutex<Option<HookFn>> = Mutex::const_new(None);
    static BEFORE_RECORD_IMPORT: Mutex<Option<HookFn>> = Mutex::const_new(None);

    pub(super) struct HookGuard {
        slot: &'static Mutex<Option<HookFn>>,
    }

    impl Drop for HookGuard {
        fn drop(&mut self) {
            if let Ok(mut guard) = self.slot.try_lock() {
                *guard = None;
            }
        }
    }

    pub(super) async fn set_before_our_git_push(hook: HookFn) -> HookGuard {
        *BEFORE_OUR_GIT_PUSH.lock().await = Some(hook);
        HookGuard {
            slot: &BEFORE_OUR_GIT_PUSH,
        }
    }

    pub(super) async fn set_before_record_import(hook: HookFn) -> HookGuard {
        *BEFORE_RECORD_IMPORT.lock().await = Some(hook);
        HookGuard {
            slot: &BEFORE_RECORD_IMPORT,
        }
    }

    pub(super) async fn run_before_our_git_push() -> AppResult<()> {
        let fut = {
            let mut guard = BEFORE_OUR_GIT_PUSH.lock().await;
            guard.as_mut().map(|f| f())
        };
        if let Some(fut) = fut {
            fut.await?;
        }
        Ok(())
    }

    pub(super) async fn run_before_record_import() -> AppResult<()> {
        let fut = {
            let mut guard = BEFORE_RECORD_IMPORT.lock().await;
            guard.as_mut().map(|f| f())
        };
        if let Some(fut) = fut {
            fut.await?;
        }
        Ok(())
    }
}

/// Run a local, credential-free `git` command in `directory`.
async fn local_git(
    directory: &FsPath,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> AppResult<GitOutput> {
    let mut command = hardened(directory, None);
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let output = tokio::time::timeout(
        QUICK,
        command
            .args(args)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output(),
    )
    .await
    .map_err(|_| AppError::Unavailable("A local Git check timed out. Try again.".into()))?
    .map_err(|error| AppError::Internal(error.into()))?;
    let stderr_len = output.stderr.len().min(8192);
    Ok(GitOutput {
        code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr[..stderr_len]).into_owned(),
    })
}

async fn commit_exists(dir: &FsPath, sha: &str) -> AppResult<bool> {
    let out = local_git(dir, &["cat-file", "-e", &format!("{sha}^{{commit}}")], &[]).await?;
    Ok(out.code == 0)
}

pub(super) async fn is_ancestor(dir: &FsPath, ancestor: &str, of: &str) -> AppResult<bool> {
    let out = local_git(dir, &["merge-base", "--is-ancestor", ancestor, of], &[]).await?;
    match out.code {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err(AppError::Unavailable(
            "Our Git revision could not be read. Try again in a moment.".into(),
        )),
    }
}

async fn has_merge_base(dir: &FsPath, a: &str, b: &str) -> AppResult<bool> {
    let out = local_git(dir, &["merge-base", a, b], &[]).await?;
    match out.code {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err(AppError::Unavailable(
            "Our Git revision could not be read. Try again in a moment.".into(),
        )),
    }
}

async fn commit_tree_oid(dir: &FsPath, sha: &str) -> AppResult<String> {
    let out = local_git(dir, &["rev-parse", &format!("{sha}^{{tree}}")], &[]).await?;
    if out.code != 0 {
        return Err(AppError::Unavailable(
            "Our Git revision could not be read. Try again in a moment.".into(),
        ));
    }
    Ok(out.stdout.trim().to_owned())
}

pub(super) async fn resolve_commit(dir: &FsPath, sha: &str) -> AppResult<Option<String>> {
    let out = local_git(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{sha}^{{commit}}"),
        ],
        &[],
    )
    .await?;
    if out.code == 0 {
        let resolved = out.stdout.trim();
        if !resolved.is_empty() {
            return Ok(Some(resolved.to_owned()));
        }
    }
    Ok(None)
}

/// Classify the relationship between Our Git tip `our_sha`, remote tip `remote_sha`,
/// and the last commit Hamster pushed (`pushed_sha`). Both commits must exist in `cache_dir`.
pub(super) async fn classify(
    cache_dir: &FsPath,
    our_sha: &str,
    remote_sha: &str,
    pushed_sha: Option<&str>,
) -> AppResult<Classification> {
    if our_sha == remote_sha {
        return Ok(Classification::Equal);
    }
    if is_ancestor(cache_dir, remote_sha, our_sha).await? {
        return Ok(Classification::OursAhead);
    }
    let Some(pushed) = pushed_sha else {
        let related = has_merge_base(cache_dir, our_sha, remote_sha).await?;
        return Ok(Classification::FirstPushNonEmpty { related });
    };
    if !commit_exists(cache_dir, pushed).await?
        || !is_ancestor(cache_dir, pushed, remote_sha).await?
    {
        if !has_merge_base(cache_dir, our_sha, remote_sha).await? {
            return Ok(Classification::Unrelated);
        }
        return Ok(Classification::RemoteRewritten);
    }
    if is_ancestor(cache_dir, our_sha, remote_sha).await? {
        return Ok(Classification::RemoteAhead);
    }
    if !has_merge_base(cache_dir, our_sha, remote_sha).await? {
        return Ok(Classification::Unrelated);
    }
    Ok(Classification::BothMoved)
}

/// Build the deterministic two-parent merge commit `M = merge(our_sha, remote_sha)` in `cache_dir`
/// without a working tree, index, or HEAD change.
pub(super) async fn build_merge_commit(
    cache_dir: &FsPath,
    our_sha: &str,
    remote_sha: &str,
    host_label: &str,
    base_branch: &str,
) -> AppResult<MergeBuild> {
    let args = landing::merge_tree_args(&[our_sha, remote_sha]);
    let merged = local_git(cache_dir, &args, &[]).await?;
    match landing::parse_merge_tree(merged.code, &merged.stdout)? {
        Landing::Conflict(paths) => Ok(MergeBuild::Conflict(paths)),
        Landing::Tree(tree_sha) => {
            let date_out =
                local_git(cache_dir, &["show", "-s", "--format=%cI", remote_sha], &[]).await?;
            if date_out.code != 0 {
                return Err(AppError::Unavailable(
                    "Our Git revision could not be read. Try again in a moment.".into(),
                ));
            }
            let date = date_out.stdout.trim().to_owned();
            let short = &remote_sha[..remote_sha.len().min(12)];
            let message =
                format!("Merge {host_label} {base_branch} {short} into Our Git {base_branch}");
            let committed = local_git(
                cache_dir,
                &[
                    "commit-tree",
                    &tree_sha,
                    "-p",
                    our_sha,
                    "-p",
                    remote_sha,
                    "-m",
                    &message,
                ],
                &[("GIT_AUTHOR_DATE", &date), ("GIT_COMMITTER_DATE", &date)],
            )
            .await?;
            if committed.code != 0 {
                return Err(AppError::Unavailable(
                    "Could not create the reconciliation merge commit. Try again.".into(),
                ));
            }
            let commit_sha = committed.stdout.trim().to_owned();
            let updated = local_git(
                cache_dir,
                &["update-ref", "refs/hamster/reconcile", &commit_sha],
                &[],
            )
            .await?;
            if updated.code != 0 {
                return Err(AppError::Unavailable(
                    "Could not keep the reconciliation merge commit in cache. Try again.".into(),
                ));
            }
            Ok(MergeBuild::Clean {
                commit_sha,
                tree_sha,
            })
        }
        Landing::Merged => Err(AppError::Unavailable(
            "Unexpected merge state during reconciliation.".into(),
        )),
    }
}

/// Fetch the remote base branch into `refs/hamster/remote` without wiping the cache on failure.
async fn fetch_remote_base(
    cache_dir: &FsPath,
    kind: Kind,
    remote: &url::Url,
    token: &str,
    pin: &Option<String>,
    branch: &str,
) -> AppResult<String> {
    let refspec = format!("+refs/heads/{branch}:refs/hamster/remote");
    let fetched = git(
        cache_dir,
        &kind.authorization(token),
        TRANSFER,
        &with_pin(
            pin,
            &["fetch", "--quiet", "--no-tags", remote.as_str(), &refspec],
        ),
    )
    .await?;
    if fetched.code != 0 {
        return Err(AppError::Unavailable(export_errors::classify_git_read(
            &fetched.stderr,
        )));
    }
    let resolved = local_git(cache_dir, &["rev-parse", "refs/hamster/remote"], &[]).await?;
    if resolved.code != 0 {
        return Err(AppError::Unavailable(export_errors::unreadable()));
    }
    Ok(resolved.stdout.trim().to_owned())
}

async fn push_our_git_leased(
    cache_dir: &FsPath,
    our_remote: &str,
    branch: &str,
    new_sha: &str,
    expected_old_sha: &str,
) -> AppResult<OurGitPush> {
    let token = our_git_token()?;
    let auth = format!("Bearer {token}");
    let lease_arg = format!("--force-with-lease=refs/heads/{branch}:{expected_old_sha}");
    let refspec = format!("{new_sha}:refs/heads/{branch}");
    let pushed = git(
        cache_dir,
        &auth,
        TRANSFER,
        &["push", "--porcelain", &lease_arg, our_remote, &refspec],
    )
    .await?;
    if pushed.code == 0 {
        return Ok(OurGitPush::Ok);
    }
    let combined = format!("{}\n{}", pushed.stdout, pushed.stderr).to_ascii_lowercase();
    if combined.contains("stale info")
        || combined.contains("cannot lock ref")
        || (combined.contains("[rejected]")
            && (combined.contains("fetch first")
                || combined.contains("non-fast-forward")
                || combined.contains("stale")))
    {
        return Ok(OurGitPush::StaleLease);
    }
    Ok(OurGitPush::Failed(
        "Could not update Our Git's base branch with imported commits. Try again in a moment."
            .into(),
    ))
}

async fn push_reconcile_branch(
    cache_dir: &FsPath,
    our_remote: &str,
    branch_name: &str,
    remote_sha: &str,
) -> AppResult<()> {
    let token = our_git_token()?;
    let auth = format!("Bearer {token}");
    let lease_arg = format!("--force-with-lease=refs/heads/{branch_name}:");
    let refspec = format!("{remote_sha}:refs/heads/{branch_name}");
    let pushed = git(
        cache_dir,
        &auth,
        TRANSFER,
        &["push", "--porcelain", &lease_arg, our_remote, &refspec],
    )
    .await?;
    if pushed.code == 0 {
        return Ok(());
    }
    // If the branch already exists at the same commit, treat it as success.
    if let Ok(existing) = merge_tip(our_remote, branch_name).await
        && existing == remote_sha
    {
        return Ok(());
    }
    Err(AppError::Unavailable(
        "Could not push the reconciliation branch to Our Git. Try again in a moment.".into(),
    ))
}

pub(super) async fn delete_reconcile_branch(our_remote: &str, branch_name: &str) {
    if !branch_name.starts_with("hamster/reconcile-export-") {
        return;
    }
    let Ok(token) = our_git_token() else { return };
    let Ok(dir) = tempfile::tempdir() else { return };
    let auth = format!("Bearer {token}");
    if git(dir.path(), &auth, QUICK, &["init", "--bare", "--quiet"])
        .await
        .is_ok_and(|out| out.code == 0)
    {
        let refspec = format!(":refs/heads/{branch_name}");
        if let Err(error) = git(
            dir.path(),
            &auth,
            QUICK,
            &["push", "--quiet", our_remote, &refspec],
        )
        .await
        {
            tracing::warn!(%error, %branch_name, "Could not delete reconcile branch on Our Git");
        }
    }
}

pub(super) fn sha_matches(reported: &str, expected: &str) -> bool {
    if reported.eq_ignore_ascii_case(expected) {
        return true;
    }
    reported.len() >= 12
        && reported.len() < expected.len()
        && expected.len() >= 40
        && expected[..reported.len()].eq_ignore_ascii_case(reported)
}

/// Check if a single mirrored pull request was merged on the remote host with exact evidence,
/// and if so record its submission merged in Postgres. Returns `Ok(true)` if recorded merged.
#[allow(clippy::too_many_arguments)]
pub(super) async fn record_if_host_merged(
    state: &AppState,
    cache_dir: &FsPath,
    submission_id: Uuid,
    submission_head: &str,
    pushed_head: &str,
    base_branch: &str,
    imported_tip: &str,
    kind: Kind,
    pull_state: &PullState,
) -> AppResult<bool> {
    if !pull_state.merged {
        return Ok(false);
    }
    let Some(ref pr_head) = pull_state.head_sha else {
        return Ok(false);
    };
    if !sha_matches(pr_head, pushed_head) || !sha_matches(pr_head, submission_head) {
        return Ok(false);
    }
    if pull_state.base.as_deref() != Some(base_branch) {
        return Ok(false);
    }
    let Some(ref merge_sha) = pull_state.merge_sha else {
        return Ok(false);
    };
    let Some(resolved_merge) = resolve_commit(cache_dir, merge_sha).await? else {
        return Ok(false);
    };
    if !is_ancestor(cache_dir, &resolved_merge, imported_tip).await? {
        return Ok(false);
    }

    let mut tx = state.pool.begin().await?;
    let unchanged: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM source_submissions WHERE id=$1 AND head_sha=$2 FOR UPDATE",
    )
    .bind(submission_id)
    .bind(submission_head)
    .fetch_optional(&mut *tx)
    .await?;
    let recorded = if unchanged.is_some() {
        let short = &resolved_merge[..resolved_merge.len().min(12)];
        let note = format!("Merged on {} as {short}.", kind.label());
        landed::record_with(&mut tx, submission_id, json!({"note": note})).await?
    } else {
        false
    };
    tx.commit().await?;
    Ok(recorded)
}

/// Layer B: after a successful import, check open mirrored pull requests for this repository
/// on the remote host so squash and rebase merges close their Hamster changes by exact evidence.
#[allow(clippy::too_many_arguments)]
async fn reconcile_mirrored_pulls(
    state: &AppState,
    repository_id: Uuid,
    kind: Kind,
    remote: &url::Url,
    token: &str,
    development: bool,
    base_branch: &str,
    imported_tip: &str,
    cache_dir: &FsPath,
) {
    let rows = match sqlx::query(
        "SELECT x.number, x.head_sha AS pushed_head,
                s.id AS submission_id, s.head_sha AS submission_head
         FROM source_export_pulls x
         JOIN LATERAL (
           SELECT s.id, s.state, s.head_sha
           FROM source_submissions s
           WHERE s.repository_id = x.repository_id
             AND s.thread_id = x.thread_id
             AND COALESCE(s.source_branch, '') = x.source_branch
           ORDER BY s.created_at DESC, s.id DESC LIMIT 1
         ) s ON true
         WHERE x.repository_id = $1
           AND x.open = true
           AND x.number IS NOT NULL
           AND x.head_sha IS NOT NULL
           AND s.state IN ('pending', 'held', 'approved')",
    )
    .bind(repository_id)
    .fetch_all(&state.pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, %repository_id, "Could not list open mirrored pulls for Layer B check");
            return;
        }
    };
    if rows.is_empty() {
        return;
    }
    let Ok(mut client) = hosts::Client::new(kind, remote, token, development) else {
        return;
    };
    for row in rows {
        let number: String = row.get("number");
        let pushed_head: String = row.get("pushed_head");
        let submission_id: Uuid = row.get("submission_id");
        let submission_head: String = row.get("submission_head");
        let pull_state = match client.pull_state(&number).await {
            Ok(Ok(ps)) => ps,
            Ok(Err(resp)) => {
                tracing::debug!(status = %resp.status, %number, "Layer B pull_state non-2xx; skipping");
                continue;
            }
            Err(error) => {
                tracing::debug!(%error, %number, "Layer B pull_state failed; skipping");
                continue;
            }
        };
        if let Err(error) = record_if_host_merged(
            state,
            cache_dir,
            submission_id,
            &submission_head,
            &pushed_head,
            base_branch,
            imported_tip,
            kind,
            &pull_state,
        )
        .await
        {
            tracing::warn!(%error, %submission_id, %number, "Layer B submission update failed");
        }
    }
}

/// Recover an interrupted import whose `import_sha` was written before a crash.
async fn recover_intent(state: &AppState, target: &mut TargetRow) -> AppResult<()> {
    let Some(import_sha) = target.import_sha.clone() else {
        return Ok(());
    };
    let our_tip = merge_tip(&target.our_remote, &target.base_branch).await?;
    let branch_ref = format!("refs/heads/{}", target.base_branch);
    let cache = export_cache::lock(target.repository_id).await;
    let landed_tree = async {
        export_cache::fetch_into_cache(
            &cache,
            &target.our_remote,
            &branch_ref,
            "refs/heads/export",
        )
        .await?;
        if our_tip == import_sha
            || (commit_exists(cache.path(), &import_sha).await?
                && is_ancestor(cache.path(), &import_sha, &our_tip).await?)
        {
            Ok::<Option<String>, AppError>(Some(commit_tree_oid(cache.path(), &import_sha).await?))
        } else {
            Ok(None)
        }
    }
    .await;
    export_cache::finish_use(cache).await;
    let landed_tree = landed_tree?;

    if let Some(tree_sha) = landed_tree {
        let mut tx = state.pool.begin().await?;
        let approval_ref = format!(
            "our_git:export-import:{}:{import_sha}",
            target.repository_id
        );
        sqlx::query(
            "INSERT INTO source_merged_revisions(project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at)
             VALUES($1,'our_git',$2,$3,$4,$5,$6,now())
             ON CONFLICT(project_id,provider,repository_id,branch_ref,commit_sha) DO NOTHING",
        )
        .bind(target.project_id)
        .bind(target.repository_id.to_string())
        .bind(&branch_ref)
        .bind(&import_sha)
        .bind(&tree_sha)
        .bind(&approval_ref)
        .execute(&mut *tx)
        .await?;

        let renewed: Option<DateTime<Utc>> = sqlx::query_scalar(
            "UPDATE source_export_targets
             SET state='pending',import_sha=NULL,import_base_sha=NULL,import_by=NULL,
                 imported_at=now(),claimed_until=now() + interval '30 minutes',updated_at=now()
             WHERE repository_id=$1 AND secret_reference=$2 AND claimed_until=$3
             RETURNING claimed_until",
        )
        .bind(target.repository_id)
        .bind(&target.secret_reference)
        .bind(target.lease)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(new_lease) = renewed else {
            return Err(AppError::Conflict(
                "The export target lease changed during recovery.".into(),
            ));
        };
        if let Some(actor) = target
            .import_by
            .or(target.sync_mode_set_by)
            .or(target.created_by)
        {
            Authorization::bump_in_tx(
                &mut tx,
                target.org_id,
                actor,
                target.project_id,
                "source.export.import",
                json!({
                    "repositoryId": target.repository_id,
                    "kind": target.kind.name(),
                    "remote": target.remote.as_str(),
                    "importedSha": import_sha,
                    "replacedSha": target.import_base_sha,
                    "mode": "recovery",
                    "automatic": target.import_by.is_none(),
                }),
            )
            .await?;
        }
        tx.commit().await?;
        target.lease = new_lease;
        target.latest_merged_sha = Some(import_sha);
    } else {
        sqlx::query(
            "UPDATE source_export_targets
             SET import_sha=NULL,import_base_sha=NULL,import_by=NULL,updated_at=now()
             WHERE repository_id=$1 AND claimed_until=$2",
        )
        .bind(target.repository_id)
        .bind(target.lease)
        .execute(&state.pool)
        .await?;
    }
    target.import_sha = None;
    target.import_base_sha = None;
    target.import_by = None;
    Ok(())
}

/// Write the pre-push intent row and renew the lease. Returns the new lease.
async fn write_intent(
    state: &AppState,
    target: &TargetRow,
    import_sha: &str,
    import_base_sha: &str,
    manual_actor: Option<Uuid>,
) -> AppResult<DateTime<Utc>> {
    let renewed: Option<DateTime<Utc>> = sqlx::query_scalar(
        "UPDATE source_export_targets
         SET import_sha=$2,import_base_sha=$3,import_by=$4,
             claimed_until=now() + interval '30 minutes',updated_at=now()
         WHERE repository_id=$1 AND claimed_until=$5
         RETURNING claimed_until",
    )
    .bind(target.repository_id)
    .bind(import_sha)
    .bind(import_base_sha)
    .bind(manual_actor)
    .bind(target.lease)
    .fetch_optional(&state.pool)
    .await?;
    renewed
        .ok_or_else(|| AppError::Conflict("The export target lease expired before import.".into()))
}

/// Write a final target state (current, diverged, failed, pending) with lease check.
#[allow(clippy::too_many_arguments)]
async fn finalize_target(
    state: &AppState,
    target: &TargetRow,
    state_name: &str,
    reason: Option<Reason>,
    reconcile: Option<Value>,
    last_error: Option<String>,
    pushed_sha: Option<&str>,
    revision_sha: Option<&str>,
) -> AppResult<bool> {
    let updated = sqlx::query(
        "UPDATE source_export_targets
         SET state=$2,reason=$3,reconcile=$4,last_error=$5,
             attempted_at=now(),updated_at=now(),claimed_until=NULL,
             failures=CASE WHEN $2='failed' THEN failures+1 ELSE 0 END,
             pushed_sha=COALESCE($6,pushed_sha),
             revision_sha=CASE WHEN $6 IS NULL THEN revision_sha ELSE COALESCE($7,revision_sha) END,
             import_sha=NULL,import_base_sha=NULL,import_by=NULL
         WHERE repository_id=$1 AND secret_reference=$8 AND claimed_until=$9",
    )
    .bind(target.repository_id)
    .bind(state_name)
    .bind(reason.map(Reason::name))
    .bind(reconcile)
    .bind(last_error)
    .bind(pushed_sha)
    .bind(revision_sha)
    .bind(&target.secret_reference)
    .bind(target.lease)
    .execute(&state.pool)
    .await?;
    Ok(updated.rows_affected() > 0)
}

async fn cleanup_reconcile_branch_if_present(target: &TargetRow) {
    if let Some(branch) = target
        .reconcile
        .as_ref()
        .and_then(|v| v.get("branch"))
        .and_then(Value::as_str)
    {
        delete_reconcile_branch(&target.our_remote, branch).await;
    }
}

/// Core reconciliation loop for both the background worker (`manual_actor = None`)
/// and `POST …/export/import` (`manual_actor = Some(user_id)`). `import_rewritten` is true only
/// for the person in Settings, who confirms it: it brings back commits removed on the other host.
pub(super) async fn reconcile_target(
    state: &AppState,
    target: &mut TargetRow,
    token: &str,
    development: bool,
    manual_actor: Option<Uuid>,
    import_rewritten: bool,
) -> AppResult<Outcome> {
    recover_intent(state, target).await?;

    let pin = pinned(&target.remote, development).await?;
    let theirs = target.kind.authorization(token);
    let branch_ref = format!("refs/heads/{}", target.base_branch);

    for _attempt in 0..=MAX_CAS_RETRIES {
        let scratch = tempfile::tempdir().map_err(|error| AppError::Internal(error.into()))?;
        let listed = git(
            scratch.path(),
            &theirs,
            QUICK,
            &with_pin(&pin, &["ls-remote", target.remote.as_str(), &branch_ref]),
        )
        .await?;
        if listed.code != 0 {
            let detail = export_errors::classify_git_push(&listed.stderr, "");
            finalize_target(
                state,
                target,
                "failed",
                None,
                None,
                Some(detail.clone()),
                None,
                None,
            )
            .await?;
            return Ok(Outcome::Failed { detail });
        }
        let remote_tip = listed.stdout.split_whitespace().next().map(str::to_owned);
        let our_tip = merge_tip(&target.our_remote, &target.base_branch).await?;

        if remote_tip.as_deref() == Some(our_tip.as_str()) {
            let rev = target
                .latest_merged_sha
                .as_deref()
                .unwrap_or(our_tip.as_str());
            if finalize_target(
                state,
                target,
                "current",
                None,
                None,
                None,
                Some(&our_tip),
                Some(rev),
            )
            .await?
            {
                cleanup_reconcile_branch_if_present(target).await;
            }
            return Ok(Outcome::UpToDate { tip: our_tip });
        }

        let cache = export_cache::lock(target.repository_id).await;
        let fetched_our_tip = match export_cache::fetch_into_cache(
            &cache,
            &target.our_remote,
            &branch_ref,
            "refs/heads/export",
        )
        .await
        {
            Ok(tip) => tip,
            Err(error) => {
                export_cache::finish_use(cache).await;
                return Err(error);
            }
        };

        // Fast path: empty remote or remote tip already known to be an ancestor of Our Git.
        let need_plain_push = match remote_tip.as_deref() {
            None => true,
            Some(g) => {
                commit_exists(cache.path(), g).await.unwrap_or(false)
                    && is_ancestor(cache.path(), g, &fetched_our_tip)
                        .await
                        .unwrap_or(false)
            }
        };

        if need_plain_push {
            let pushed = git(
                cache.path(),
                &theirs,
                TRANSFER,
                &with_pin(
                    &pin,
                    &[
                        "push",
                        "--porcelain",
                        target.remote.as_str(),
                        &format!("refs/heads/export:{branch_ref}"),
                    ],
                ),
            )
            .await;
            export_cache::finish_use(cache).await;
            let pushed = pushed?;
            return finish_plain_push(state, target, &pushed, fetched_our_tip, remote_tip).await;
        }

        // Mirror-only automatic path never fetches remote objects.
        if manual_actor.is_none() && target.sync_mode == SyncMode::MirrorOnly {
            export_cache::finish_use(cache).await;
            let detail = export_errors::DIVERGED.to_owned();
            let reconcile = json!({
                "remoteSha": remote_tip,
                "ourSha": fetched_our_tip,
            });
            finalize_target(
                state,
                target,
                "diverged",
                Some(Reason::RemoteAhead),
                Some(reconcile),
                Some(detail.clone()),
                None,
                None,
            )
            .await?;
            return Ok(Outcome::Diverged {
                reason: Reason::RemoteAhead,
                detail,
            });
        }

        // Fetch remote base into refs/hamster/remote (never wipes cache on failure).
        let remote_sha = match fetch_remote_base(
            cache.path(),
            target.kind,
            &target.remote,
            token,
            &pin,
            &target.base_branch,
        )
        .await
        {
            Ok(sha) => sha,
            Err(error) => {
                export_cache::finish_use(cache).await;
                let detail = export_errors::classify_app_error(&error, export_errors::unreadable);
                finalize_target(
                    state,
                    target,
                    "failed",
                    None,
                    None,
                    Some(detail.clone()),
                    None,
                    None,
                )
                .await?;
                return Ok(Outcome::Failed { detail });
            }
        };

        let class = match classify(
            cache.path(),
            &fetched_our_tip,
            &remote_sha,
            target.pushed_sha.as_deref(),
        )
        .await
        {
            Ok(c) => c,
            Err(error) => {
                export_cache::finish_use(cache).await;
                return Err(error);
            }
        };

        match class {
            Classification::Equal => {
                export_cache::finish_use(cache).await;
                let rev = target
                    .latest_merged_sha
                    .as_deref()
                    .unwrap_or(fetched_our_tip.as_str());
                if finalize_target(
                    state,
                    target,
                    "current",
                    None,
                    None,
                    None,
                    Some(&fetched_our_tip),
                    Some(rev),
                )
                .await?
                {
                    cleanup_reconcile_branch_if_present(target).await;
                }
                return Ok(Outcome::UpToDate {
                    tip: fetched_our_tip,
                });
            }
            Classification::OursAhead => {
                let pushed = git(
                    cache.path(),
                    &theirs,
                    TRANSFER,
                    &with_pin(
                        &pin,
                        &[
                            "push",
                            "--porcelain",
                            target.remote.as_str(),
                            &format!("refs/heads/export:{branch_ref}"),
                        ],
                    ),
                )
                .await;
                export_cache::finish_use(cache).await;
                let pushed = pushed?;
                return finish_plain_push(
                    state,
                    target,
                    &pushed,
                    fetched_our_tip,
                    Some(remote_sha),
                )
                .await;
            }
            Classification::Unrelated | Classification::FirstPushNonEmpty { related: false } => {
                export_cache::finish_use(cache).await;
                let detail = export_errors::UNRELATED.to_owned();
                let reconcile = json!({
                    "remoteSha": remote_sha,
                    "ourSha": fetched_our_tip,
                });
                finalize_target(
                    state,
                    target,
                    "diverged",
                    Some(Reason::Unrelated),
                    Some(reconcile),
                    Some(detail.clone()),
                    None,
                    None,
                )
                .await?;
                return Ok(Outcome::Diverged {
                    reason: Reason::Unrelated,
                    detail,
                });
            }
            Classification::FirstPushNonEmpty { related: true } if manual_actor.is_none() => {
                export_cache::finish_use(cache).await;
                let detail = export_errors::DIVERGED.to_owned();
                let reconcile = json!({
                    "remoteSha": remote_sha,
                    "ourSha": fetched_our_tip,
                });
                finalize_target(
                    state,
                    target,
                    "diverged",
                    Some(Reason::RemoteAhead),
                    Some(reconcile),
                    Some(detail.clone()),
                    None,
                    None,
                )
                .await?;
                return Ok(Outcome::Diverged {
                    reason: Reason::RemoteAhead,
                    detail,
                });
            }
            Classification::RemoteRewritten if !import_rewritten => {
                export_cache::finish_use(cache).await;
                let detail = export_errors::REMOTE_REWRITTEN.to_owned();
                let reconcile = json!({
                    "remoteSha": remote_sha,
                    "ourSha": fetched_our_tip,
                });
                finalize_target(
                    state,
                    target,
                    "diverged",
                    Some(Reason::RemoteRewritten),
                    Some(reconcile),
                    Some(detail.clone()),
                    None,
                    None,
                )
                .await?;
                return Ok(Outcome::Diverged {
                    reason: Reason::RemoteRewritten,
                    detail,
                });
            }
            Classification::RemoteAhead
            | Classification::FirstPushNonEmpty { related: true }
            | Classification::RemoteRewritten
            | Classification::BothMoved => {
                // Determine whether O is an ancestor of G (Case 1) or both sides moved (Case 2).
                let is_case_1 = class == Classification::RemoteAhead
                    || is_ancestor(cache.path(), &fetched_our_tip, &remote_sha)
                        .await
                        .unwrap_or(false);

                if is_case_1 {
                    let tree_sha = match commit_tree_oid(cache.path(), &remote_sha).await {
                        Ok(tree) => tree,
                        Err(error) => {
                            export_cache::finish_use(cache).await;
                            return Err(error);
                        }
                    };
                    target.lease =
                        write_intent(state, target, &remote_sha, &fetched_our_tip, manual_actor)
                            .await?;

                    #[cfg(test)]
                    if let Err(error) = test_hooks::run_before_our_git_push().await {
                        export_cache::finish_use(cache).await;
                        return Err(error);
                    }

                    let push_result = push_our_git_leased(
                        cache.path(),
                        &target.our_remote,
                        &target.base_branch,
                        &remote_sha,
                        &fetched_our_tip,
                    )
                    .await;
                    let push_result = match push_result {
                        Ok(r) => r,
                        Err(error) => {
                            export_cache::finish_use(cache).await;
                            return Err(error);
                        }
                    };
                    match push_result {
                        OurGitPush::StaleLease => {
                            export_cache::finish_use(cache).await;
                            continue;
                        }
                        OurGitPush::Failed(detail) => {
                            export_cache::finish_use(cache).await;
                            finalize_target(
                                state,
                                target,
                                "failed",
                                None,
                                None,
                                Some(detail.clone()),
                                None,
                                None,
                            )
                            .await?;
                            return Ok(Outcome::Failed { detail });
                        }
                        OurGitPush::Ok => {}
                    }

                    studio_identity::auth::bump_our_git_refs(&state.pool, &target.full_name).await;

                    #[cfg(test)]
                    if let Err(error) = test_hooks::run_before_record_import().await {
                        export_cache::finish_use(cache).await;
                        return Err(error);
                    }

                    let mut tx = state.pool.begin().await?;
                    if let Some(actor) = manual_actor {
                        require_our_git_access_in(
                            state,
                            &mut tx,
                            actor,
                            target.org_id,
                            target.project_id,
                            target.repository_id,
                            "git_merge",
                        )
                        .await?;
                    }
                    let approval_ref = format!(
                        "our_git:export-import:{}:{remote_sha}",
                        target.repository_id
                    );
                    sqlx::query(
                        "INSERT INTO source_merged_revisions(project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at)
                         VALUES($1,'our_git',$2,$3,$4,$5,$6,now())
                         ON CONFLICT(project_id,provider,repository_id,branch_ref,commit_sha) DO NOTHING",
                    )
                    .bind(target.project_id)
                    .bind(target.repository_id.to_string())
                    .bind(&branch_ref)
                    .bind(&remote_sha)
                    .bind(&tree_sha)
                    .bind(&approval_ref)
                    .execute(&mut *tx)
                    .await?;

                    let updated = sqlx::query(
                        "UPDATE source_export_targets
                         SET state='current',reason=NULL,reconcile=NULL,last_error=NULL,failures=0,
                             pushed_sha=$2,revision_sha=$2,
                             import_sha=NULL,import_base_sha=NULL,import_by=NULL,
                             imported_at=now(),attempted_at=now(),updated_at=now(),claimed_until=NULL
                         WHERE repository_id=$1 AND secret_reference=$3 AND claimed_until=$4",
                    )
                    .bind(target.repository_id)
                    .bind(&remote_sha)
                    .bind(&target.secret_reference)
                    .bind(target.lease)
                    .execute(&mut *tx)
                    .await?;
                    if updated.rows_affected() == 0 {
                        export_cache::finish_use(cache).await;
                        return Err(AppError::Conflict(
                            "The export target changed during import. Refresh and try again."
                                .into(),
                        ));
                    }
                    if let Some(actor) = manual_actor
                        .or(target.sync_mode_set_by)
                        .or(target.created_by)
                    {
                        Authorization::bump_in_tx(
                            &mut tx,
                            target.org_id,
                            actor,
                            target.project_id,
                            "source.export.import",
                            json!({
                                "repositoryId": target.repository_id,
                                "kind": target.kind.name(),
                                "remote": target.remote.as_str(),
                                "importedSha": remote_sha,
                                "replacedSha": fetched_our_tip,
                                "mode": "fast_forward",
                                "automatic": manual_actor.is_none(),
                            }),
                        )
                        .await?;
                    }
                    tx.commit().await?;

                    reconcile_mirrored_pulls(
                        state,
                        target.repository_id,
                        target.kind,
                        &target.remote,
                        token,
                        development,
                        &target.base_branch,
                        &remote_sha,
                        cache.path(),
                    )
                    .await;
                    export_cache::finish_use(cache).await;
                    cleanup_reconcile_branch_if_present(target).await;
                    export::wake();
                    return Ok(Outcome::FastForwarded { tip: remote_sha });
                }

                // Case 2: both sides moved. Build M = merge(O, G).
                let built = match build_merge_commit(
                    cache.path(),
                    &fetched_our_tip,
                    &remote_sha,
                    target.kind.label(),
                    &target.base_branch,
                )
                .await
                {
                    Ok(b) => b,
                    Err(error) => {
                        export_cache::finish_use(cache).await;
                        return Err(error);
                    }
                };

                let (merge_sha, tree_sha) = match built {
                    MergeBuild::Conflict(paths) => {
                        let short = &remote_sha[..remote_sha.len().min(12)];
                        let branch = format!("hamster/reconcile-export-{short}");
                        let pushed_branch = push_reconcile_branch(
                            cache.path(),
                            &target.our_remote,
                            &branch,
                            &remote_sha,
                        )
                        .await;
                        export_cache::finish_use(cache).await;
                        pushed_branch?;
                        let detail = export_errors::conflict(paths.len(), &branch);
                        let reconcile = json!({
                            "remoteSha": remote_sha,
                            "ourSha": fetched_our_tip,
                            "conflicts": paths,
                            "branch": branch,
                        });
                        finalize_target(
                            state,
                            target,
                            "diverged",
                            Some(Reason::Conflict),
                            Some(reconcile),
                            Some(detail),
                            None,
                            None,
                        )
                        .await?;
                        return Ok(Outcome::Conflict {
                            conflicts: paths,
                            branch,
                        });
                    }
                    MergeBuild::Clean {
                        commit_sha,
                        tree_sha,
                    } => (commit_sha, tree_sha),
                };

                target.lease =
                    write_intent(state, target, &merge_sha, &fetched_our_tip, manual_actor).await?;

                #[cfg(test)]
                if let Err(error) = test_hooks::run_before_our_git_push().await {
                    export_cache::finish_use(cache).await;
                    return Err(error);
                }

                let push_result = match push_our_git_leased(
                    cache.path(),
                    &target.our_remote,
                    &target.base_branch,
                    &merge_sha,
                    &fetched_our_tip,
                )
                .await
                {
                    Ok(r) => r,
                    Err(error) => {
                        export_cache::finish_use(cache).await;
                        return Err(error);
                    }
                };
                match push_result {
                    OurGitPush::StaleLease => {
                        export_cache::finish_use(cache).await;
                        continue;
                    }
                    OurGitPush::Failed(detail) => {
                        export_cache::finish_use(cache).await;
                        finalize_target(
                            state,
                            target,
                            "failed",
                            None,
                            None,
                            Some(detail.clone()),
                            None,
                            None,
                        )
                        .await?;
                        return Ok(Outcome::Failed { detail });
                    }
                    OurGitPush::Ok => {}
                }

                studio_identity::auth::bump_our_git_refs(&state.pool, &target.full_name).await;

                #[cfg(test)]
                if let Err(error) = test_hooks::run_before_record_import().await {
                    export_cache::finish_use(cache).await;
                    return Err(error);
                }

                // Step 3 (Case 2): record revision & audit, clear intent, keep state='pending'
                // and renew lease before pushing M to the remote host.
                let mut tx = state.pool.begin().await?;
                if let Some(actor) = manual_actor {
                    require_our_git_access_in(
                        state,
                        &mut tx,
                        actor,
                        target.org_id,
                        target.project_id,
                        target.repository_id,
                        "git_merge",
                    )
                    .await?;
                }
                let approval_ref =
                    format!("our_git:export-import:{}:{merge_sha}", target.repository_id);
                sqlx::query(
                    "INSERT INTO source_merged_revisions(project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at)
                     VALUES($1,'our_git',$2,$3,$4,$5,$6,now())
                     ON CONFLICT(project_id,provider,repository_id,branch_ref,commit_sha) DO NOTHING",
                )
                .bind(target.project_id)
                .bind(target.repository_id.to_string())
                .bind(&branch_ref)
                .bind(&merge_sha)
                .bind(&tree_sha)
                .bind(&approval_ref)
                .execute(&mut *tx)
                .await?;

                let renewed: Option<DateTime<Utc>> = sqlx::query_scalar(
                    "UPDATE source_export_targets
                     SET state='pending',import_sha=NULL,import_base_sha=NULL,import_by=NULL,
                         imported_at=now(),claimed_until=now() + interval '30 minutes',updated_at=now()
                     WHERE repository_id=$1 AND secret_reference=$2 AND claimed_until=$3
                     RETURNING claimed_until",
                )
                .bind(target.repository_id)
                .bind(&target.secret_reference)
                .bind(target.lease)
                .fetch_optional(&mut *tx)
                .await?;
                let Some(new_lease) = renewed else {
                    export_cache::finish_use(cache).await;
                    return Err(AppError::Conflict(
                        "The export target changed during import. Refresh and try again.".into(),
                    ));
                };
                if let Some(actor) = manual_actor
                    .or(target.sync_mode_set_by)
                    .or(target.created_by)
                {
                    Authorization::bump_in_tx(
                        &mut tx,
                        target.org_id,
                        actor,
                        target.project_id,
                        "source.export.import",
                        json!({
                            "repositoryId": target.repository_id,
                            "kind": target.kind.name(),
                            "remote": target.remote.as_str(),
                            "importedSha": merge_sha,
                            "replacedSha": fetched_our_tip,
                            "mode": "merge",
                            "automatic": manual_actor.is_none(),
                        }),
                    )
                    .await?;
                }
                tx.commit().await?;
                target.lease = new_lease;

                reconcile_mirrored_pulls(
                    state,
                    target.repository_id,
                    target.kind,
                    &target.remote,
                    token,
                    development,
                    &target.base_branch,
                    &merge_sha,
                    cache.path(),
                )
                .await;

                // Step 4: fast-forward push M to the remote host (no force; G is parent 2 of M).
                let pushed = git(
                    cache.path(),
                    &theirs,
                    TRANSFER,
                    &with_pin(
                        &pin,
                        &[
                            "push",
                            "--porcelain",
                            target.remote.as_str(),
                            &format!("{merge_sha}:{branch_ref}"),
                        ],
                    ),
                )
                .await;
                export_cache::finish_use(cache).await;
                let pushed = pushed?;

                if pushed.code == 0 {
                    if finalize_target(
                        state,
                        target,
                        "current",
                        None,
                        None,
                        None,
                        Some(&merge_sha),
                        Some(&merge_sha),
                    )
                    .await?
                    {
                        cleanup_reconcile_branch_if_present(target).await;
                    }
                    export::wake();
                    return Ok(Outcome::Merged { tip: merge_sha });
                }

                // If the remote moved again between fetch and push, stay pending so the next
                // attempt reconciles (M, G') cleanly without ever marking diverged.
                if pushed
                    .stdout
                    .lines()
                    .any(|line| line.starts_with('!') && line.contains("\t[rejected]"))
                {
                    finalize_target(state, target, "pending", None, None, None, None, None).await?;
                    export::wake();
                    return Ok(Outcome::RetryPending);
                }

                let combined = format!("{}\n{}", pushed.stderr, pushed.stdout).to_ascii_lowercase();
                let reason =
                    export_errors::is_linear_history(&combined).then_some(Reason::LinearHistory);
                let detail = export_errors::classify_git_push(&pushed.stderr, &pushed.stdout);
                finalize_target(
                    state,
                    target,
                    "failed",
                    reason,
                    None,
                    Some(detail.clone()),
                    None,
                    None,
                )
                .await?;
                return Ok(Outcome::Failed { detail });
            }
        }
    }

    // Exhausted CAS retries: leave pending and release the lease so the next tick continues.
    finalize_target(state, target, "pending", None, None, None, None, None).await?;
    Ok(Outcome::RetryPending)
}

async fn finish_plain_push(
    state: &AppState,
    target: &TargetRow,
    pushed: &GitOutput,
    tip: String,
    remote_tip: Option<String>,
) -> AppResult<Outcome> {
    if pushed.code == 0 {
        let rev = target.latest_merged_sha.as_deref().unwrap_or(tip.as_str());
        if finalize_target(
            state,
            target,
            "current",
            None,
            None,
            None,
            Some(&tip),
            Some(rev),
        )
        .await?
        {
            cleanup_reconcile_branch_if_present(target).await;
        }
        return Ok(Outcome::UpToDate { tip });
    }
    if pushed
        .stdout
        .lines()
        .any(|line| line.starts_with('!') && line.contains("\t[rejected]"))
    {
        let detail = export_errors::DIVERGED.to_owned();
        let reconcile = json!({
            "remoteSha": remote_tip,
            "ourSha": tip,
        });
        finalize_target(
            state,
            target,
            "diverged",
            Some(Reason::RemoteAhead),
            Some(reconcile),
            Some(detail.clone()),
            None,
            None,
        )
        .await?;
        return Ok(Outcome::Diverged {
            reason: Reason::RemoteAhead,
            detail,
        });
    }
    let combined = format!("{}\n{}", pushed.stderr, pushed.stdout).to_ascii_lowercase();
    let reason = export_errors::is_linear_history(&combined).then_some(Reason::LinearHistory);
    let detail = export_errors::classify_git_push(&pushed.stderr, &pushed.stdout);
    finalize_target(
        state,
        target,
        "failed",
        reason,
        None,
        Some(detail.clone()),
        None,
        None,
    )
    .await?;
    Ok(Outcome::Failed { detail })
}

pub(super) async fn import(
    State(state): State<AppState>,
    user: CurrentUser,
    agent: Option<Extension<AgentPerson>>,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    import_in(&state, user, org, project, id, agent.is_none())
        .await
        .map(Json)
}

/// Non-destructive manual import (`POST …/export/import` and MCP `update source/export/import`).
/// Requires `git_merge` on the project and repository via `require_our_git_access_in`.
pub(super) async fn import_in(
    state: &AppState,
    user: CurrentUser,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    import_rewritten: bool,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    require_our_git_access_in(state, &mut tx, user.user_id, org, project, id, "git_merge").await?;
    let row = sqlx::query(
        "SELECT t.kind,t.remote,t.secret_reference,t.state,t.claimed_until,
                t.sync_mode,t.sync_mode_set_by,t.created_by,t.pushed_sha,
                t.import_sha,t.import_base_sha,t.import_by,t.reconcile,
                r.base_branch,r.full_name,c.public_config->>'remote' AS our_remote,
                latest.commit_sha AS latest_merged_sha
         FROM source_export_targets t
         JOIN our_git_repositories r ON r.id=t.repository_id AND r.selected
         JOIN projects p ON p.id=t.project_id AND p.archived_at IS NULL
         JOIN provider_connections c ON c.id=r.id AND c.library_id='our-git' AND c.state='active'
         LEFT JOIN LATERAL (
           SELECT m.commit_sha FROM source_merged_revisions m
           WHERE m.project_id=t.project_id AND m.provider='our_git'
             AND m.repository_id=t.repository_id::text
             AND m.branch_ref='refs/heads/'||r.base_branch
           ORDER BY m.observed_at DESC,m.id DESC LIMIT 1
         ) latest ON true
         WHERE t.repository_id=$1 AND t.project_id=$2 AND p.org_id=$3
         FOR UPDATE OF t",
    )
    .bind(id)
    .bind(project)
    .bind(org)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;

    let current_state: String = row.get("state");
    if current_state != "diverged" {
        return Err(AppError::Conflict(
            "This remote repository is not diverged.".into(),
        ));
    }
    let claimed_until: Option<DateTime<Utc>> = row.get("claimed_until");
    if claimed_until.is_some_and(|until| until > Utc::now()) {
        return Err(AppError::Conflict(
            "A sync is already in progress for this remote repository. Try again in a moment."
                .into(),
        ));
    }
    let lease: DateTime<Utc> = sqlx::query_scalar(
        "UPDATE source_export_targets
         SET claimed_until=now() + interval '15 minutes',import_by=$2,updated_at=now()
         WHERE repository_id=$1
         RETURNING claimed_until",
    )
    .bind(id)
    .bind(user.user_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    let development = development(state);
    let kind_name: String = row.get("kind");
    let remote_str: String = row.get("remote");
    let secret_reference: String = row.get("secret_reference");
    let our_remote: Option<String> = row.get("our_remote");
    let sync_mode_str: String = row.get("sync_mode");

    let mut current_lease = lease;
    let run = async {
        let kind = Kind::parse(&kind_name).ok_or(AppError::Forbidden)?;
        let remote = parse_remote(&remote_str, development)?;
        let our_remote = our_remote.ok_or(AppError::Forbidden)?;
        let sync_mode = SyncMode::parse(&sync_mode_str).unwrap_or_default();
        let token = secret_store::read(project, &secret_reference).await?;
        let mut target = TargetRow {
            repository_id: id,
            org_id: org,
            project_id: project,
            full_name: row.get("full_name"),
            kind,
            remote,
            secret_reference: secret_reference.clone(),
            base_branch: row.get("base_branch"),
            our_remote,
            sync_mode,
            sync_mode_set_by: row.get("sync_mode_set_by"),
            created_by: row.get("created_by"),
            pushed_sha: row.get("pushed_sha"),
            latest_merged_sha: row.get("latest_merged_sha"),
            import_sha: row.get("import_sha"),
            import_base_sha: row.get("import_base_sha"),
            import_by: row.get("import_by"),
            reconcile: row.get("reconcile"),
            lease: current_lease,
        };
        let res = reconcile_target(
            state,
            &mut target,
            &token,
            development,
            Some(user.user_id),
            import_rewritten,
        )
        .await;
        current_lease = target.lease;
        res
    }
    .await;

    let outcome = match run {
        Ok(outcome) => outcome,
        Err(error) => {
            let _ = sqlx::query(
                "UPDATE source_export_targets
                 SET claimed_until=NULL,attempted_at=now(),updated_at=now()
                 WHERE repository_id=$1 AND claimed_until=$2",
            )
            .bind(id)
            .bind(current_lease)
            .execute(&state.pool)
            .await;
            return Err(error);
        }
    };

    let import_json = match outcome {
        Outcome::UpToDate { tip } => json!({
            "outcome": "up_to_date",
            "importedSha": tip,
            "conflicts": Value::Null,
            "branch": Value::Null,
        }),
        Outcome::FastForwarded { tip } => json!({
            "outcome": "fast_forwarded",
            "importedSha": tip,
            "conflicts": Value::Null,
            "branch": Value::Null,
        }),
        Outcome::Merged { tip } => json!({
            "outcome": "merged",
            "importedSha": tip,
            "conflicts": Value::Null,
            "branch": Value::Null,
        }),
        Outcome::Conflict { conflicts, branch } => json!({
            "outcome": "conflict",
            "importedSha": Value::Null,
            "conflicts": conflicts,
            "branch": branch,
        }),
        Outcome::Diverged {
            reason: Reason::RemoteRewritten,
            ..
        } => {
            return Err(AppError::Conflict(format!(
                "The other host's branch was rewritten, so importing also brings back commits removed there. The person can import them at {}.",
                readiness::settings_url(state.config.origin(), project)
            )));
        }
        Outcome::Diverged { detail, .. } => {
            return Err(AppError::Conflict(detail));
        }
        Outcome::Failed { detail, .. } => {
            return Err(AppError::Unavailable(detail));
        }
        Outcome::RetryPending => {
            return Err(AppError::Conflict(
                "The repository changed during import. Try importing again.".into(),
            ));
        }
    };

    let refreshed = sqlx::query(&format!(
        "SELECT {COLUMNS} FROM source_export_targets WHERE repository_id=$1"
    ))
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;

    let mut body = projection(&refreshed);
    body["import"] = import_json;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn run_git(dir: &FsPath, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn commit_file(work: &FsPath, file: &str, content: &str, msg: &str) -> String {
        std::fs::write(work.join(file), content).unwrap();
        run_git(work, &["add", file]);
        run_git(work, &["commit", "-m", msg]);
        run_git(work, &["rev-parse", "HEAD"])
    }

    #[tokio::test]
    async fn classification_covers_every_shape() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run_git(repo, &["init", "-b", "main"]);
        let base = commit_file(repo, "a.txt", "base\n", "base");
        let ours = commit_file(repo, "ours.txt", "ours\n", "ours");

        // Equal
        assert_eq!(
            classify(repo, &ours, &ours, Some(&base)).await.unwrap(),
            Classification::Equal
        );
        // Ours ahead
        assert_eq!(
            classify(repo, &ours, &base, Some(&base)).await.unwrap(),
            Classification::OursAhead
        );
        // Remote ahead (Case 1)
        assert_eq!(
            classify(repo, &base, &ours, Some(&base)).await.unwrap(),
            Classification::RemoteAhead
        );

        // Both moved (Case 2)
        run_git(repo, &["checkout", "-b", "remote", &base]);
        let remote = commit_file(repo, "remote.txt", "remote\n", "remote");
        assert_eq!(
            classify(repo, &ours, &remote, Some(&base)).await.unwrap(),
            Classification::BothMoved
        );

        // First push to non-empty related repo
        assert_eq!(
            classify(repo, &ours, &remote, None).await.unwrap(),
            Classification::FirstPushNonEmpty { related: true }
        );

        // pushed_sha not an ancestor of remote -> RemoteRewritten
        assert_eq!(
            classify(repo, &ours, &remote, Some(&ours)).await.unwrap(),
            Classification::RemoteRewritten
        );

        // Unrelated orphan history
        run_git(repo, &["checkout", "--orphan", "other"]);
        run_git(repo, &["rm", "-rf", "."]);
        let orphan = commit_file(repo, "orphan.txt", "orphan\n", "orphan");
        assert_eq!(
            classify(repo, &ours, &orphan, Some(&base)).await.unwrap(),
            Classification::Unrelated
        );
        assert_eq!(
            classify(repo, &ours, &orphan, None).await.unwrap(),
            Classification::FirstPushNonEmpty { related: false }
        );
    }

    #[tokio::test]
    async fn the_merge_commit_is_a_pure_function_of_both_tips() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run_git(repo, &["init", "-b", "main"]);
        let base = commit_file(repo, "base.txt", "base\n", "base");
        let ours = commit_file(repo, "a.txt", "a\n", "ours");
        run_git(repo, &["checkout", "-b", "remote", &base]);
        let remote = commit_file(repo, "b.txt", "b\n", "remote");

        let MergeBuild::Clean {
            commit_sha: m1,
            tree_sha: t1,
        } = build_merge_commit(repo, &ours, &remote, "GitHub", "main")
            .await
            .unwrap()
        else {
            panic!("expected clean merge");
        };
        let MergeBuild::Clean {
            commit_sha: m2,
            tree_sha: t2,
        } = build_merge_commit(repo, &ours, &remote, "GitHub", "main")
            .await
            .unwrap()
        else {
            panic!("expected clean merge");
        };
        assert_eq!(m1, m2);
        assert_eq!(t1, t2);

        let parents = run_git(repo, &["rev-list", "--parents", "-1", &m1]);
        assert_eq!(parents, format!("{m1} {ours} {remote}"));

        let expected_tree = run_git(repo, &["merge-tree", "--write-tree", &ours, &remote]);
        assert_eq!(t1, expected_tree.lines().next().unwrap());
    }

    #[tokio::test]
    async fn conflicting_paths_are_listed_and_capped() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        run_git(repo, &["init", "-b", "main"]);
        for i in 0..60 {
            std::fs::write(repo.join(format!("f{i:02}.txt")), "base\n").unwrap();
        }
        run_git(repo, &["add", "."]);
        run_git(repo, &["commit", "-m", "base"]);
        let base = run_git(repo, &["rev-parse", "HEAD"]);

        for i in 0..60 {
            std::fs::write(repo.join(format!("f{i:02}.txt")), "ours\n").unwrap();
        }
        run_git(repo, &["add", "."]);
        run_git(repo, &["commit", "-m", "ours"]);
        let ours = run_git(repo, &["rev-parse", "HEAD"]);

        run_git(repo, &["checkout", "-b", "remote", &base]);
        for i in 0..60 {
            std::fs::write(repo.join(format!("f{i:02}.txt")), "remote\n").unwrap();
        }
        run_git(repo, &["add", "."]);
        run_git(repo, &["commit", "-m", "remote"]);
        let remote = run_git(repo, &["rev-parse", "HEAD"]);

        let MergeBuild::Conflict(paths) =
            build_merge_commit(repo, &ours, &remote, "GitHub", "main")
                .await
                .unwrap()
        else {
            panic!("expected conflict");
        };
        assert_eq!(paths.len(), 50);
        let mut unique = paths.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), 50);
    }
}
