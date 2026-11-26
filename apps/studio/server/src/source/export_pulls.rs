//! A copy of each submitted change as a pull request on the export target's host.
//! Review and merge stay in Supabuild: Studio pushes the thread's branch there, opens
//! the pull request, and closes it when the change is rejected. It reads nothing back.
use super::{
    export::{Kind, TRANSFER, development, fetch_ours, git, parse_remote, pinned, with_pin},
    export_hosts::{self as hosts, Pull},
};
use crate::{
    AppState,
    error::{AppError, AppResult},
    variables::secret_store,
};
use sqlx::Row;
use studio_core::PRODUCT_NAME;
use uuid::Uuid;

enum Done {
    Open(Pull),
    Closed,
}

/// Do one piece of pull request work: the newest submission of a thread decides whether
/// its pull request must be open at that commit, or closed. A failure is retried after
/// one minute, then two, up to about an hour.
/// ponytail: one pull request per pass; add workers if many changes wait.
pub(super) async fn reconcile(state: &AppState) -> AppResult<()> {
    let claimed = sqlx::query(
        "WITH latest AS (
           SELECT DISTINCT ON (s.repository_id,s.thread_id)
                  s.repository_id,s.thread_id,s.state,s.head_sha
           FROM source_submissions s
           JOIN source_export_targets t ON t.repository_id=s.repository_id
           WHERE s.source_branch IS NULL
           ORDER BY s.repository_id,s.thread_id,s.created_at DESC
         ), due AS (
           SELECT l.repository_id,l.thread_id
           FROM latest l
           JOIN source_export_targets t ON t.repository_id=l.repository_id
             AND t.pushed_sha IS NOT NULL
           JOIN our_git_repositories r ON r.id=t.repository_id AND r.selected
           JOIN projects p ON p.id=t.project_id AND p.archived_at IS NULL
           JOIN provider_connections c ON c.id=r.id AND c.state='active'
           LEFT JOIN source_export_pulls x
             ON x.repository_id=l.repository_id AND x.thread_id=l.thread_id
           WHERE (x.claimed_until IS NULL OR x.claimed_until < now())
             AND (x.attempted_at IS NULL OR x.failures=0 OR x.attempted_at
                   < now() - interval '30 seconds' * power(2, least(x.failures,7)))
             AND CASE WHEN l.state IN ('pending','approved','held')
                   THEN NOT COALESCE(x.open,false) OR x.head_sha IS DISTINCT FROM l.head_sha
                   ELSE COALESCE(x.open,false) END
           ORDER BY x.attempted_at NULLS FIRST LIMIT 1
         )
         INSERT INTO source_export_pulls(repository_id,thread_id,claimed_until)
         SELECT repository_id,thread_id,now() + interval '30 minutes' FROM due
         ON CONFLICT(repository_id,thread_id) DO UPDATE SET claimed_until=excluded.claimed_until
           WHERE source_export_pulls.claimed_until IS NULL
              OR source_export_pulls.claimed_until < now()
         RETURNING repository_id,thread_id,claimed_until",
    )
    .fetch_optional(&state.pool)
    .await?;
    let Some(claimed) = claimed else {
        return Ok(());
    };
    let repository: Uuid = claimed.get("repository_id");
    let thread: Uuid = claimed.get("thread_id");
    let lease: chrono::DateTime<chrono::Utc> = claimed.get("claimed_until");
    let done = attempt(state, repository, thread).await;
    let (open, pull) = match &done {
        Ok(Some((Done::Open(pull), head))) => (Some(true), Some((pull, head))),
        Ok(Some((Done::Closed, _))) => (Some(false), None),
        Ok(None) | Err(_) => (None, None),
    };
    // Only this attempt's own claim is written. A row that was removed with a replaced
    // target and claimed again belongs to the newer attempt.
    sqlx::query(
        "UPDATE source_export_pulls SET claimed_until=NULL,attempted_at=now(),updated_at=now(),
           failures=CASE WHEN $3 THEN failures+1 ELSE 0 END,open=COALESCE($4,open),
           number=COALESCE($5,number),url=COALESCE($6,url),head_sha=COALESCE($7,head_sha)
         WHERE repository_id=$1 AND thread_id=$2 AND claimed_until=$8",
    )
    .bind(repository)
    .bind(thread)
    .bind(done.is_err())
    .bind(open)
    .bind(pull.map(|(pull, _)| pull.number.as_str()))
    .bind(pull.and_then(|(pull, _)| pull.url.as_deref()))
    .bind(pull.map(|(_, head)| head.as_str()))
    .bind(lease)
    .execute(&state.pool)
    .await?;
    done.map(|_| ())
}

/// What was done, with the submitted commit; `None` when nothing is needed any more.
async fn attempt(
    state: &AppState,
    repository: Uuid,
    thread: Uuid,
) -> AppResult<Option<(Done, String)>> {
    let row = sqlx::query(
        "SELECT s.state,s.head_sha,s.merge_sha,t.project_id,t.kind,t.remote,t.secret_reference,
                r.base_branch,c.public_config->>'remote' AS our_remote,
                COALESCE(w.title,e.data->>'title') AS title,
                x.number,x.url,x.open,x.head_sha AS pushed
         FROM source_export_pulls x
         JOIN source_export_targets t ON t.repository_id=x.repository_id
         JOIN our_git_repositories r ON r.id=t.repository_id
         JOIN provider_connections c ON c.id=r.id
         JOIN LATERAL (
           SELECT s.state,s.head_sha,s.merge_sha FROM source_submissions s
           WHERE s.repository_id=x.repository_id AND s.thread_id=x.thread_id
             AND s.source_branch IS NULL
           ORDER BY s.created_at DESC LIMIT 1
         ) s ON true
         LEFT JOIN resources e ON e.id=x.thread_id
         LEFT JOIN workspace_threads w ON w.id=x.thread_id
         WHERE x.repository_id=$1 AND x.thread_id=$2",
    )
    .bind(repository)
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let development = development(state);
    let kind = Kind::parse(row.get("kind")).ok_or(AppError::Forbidden)?;
    let remote = parse_remote(row.get("remote"), development)?;
    let token = secret_store::read(row.get("project_id"), row.get("secret_reference")).await?;
    let head: String = row.get("head_sha");
    let branch = format!("threads/{thread}");
    let call = |call| hosts::send(kind, &token, call, development);
    let submission: String = row.get("state");
    if matches!(submission.as_str(), "pending" | "approved" | "held") {
        if row.get::<Option<String>, _>("pushed").as_deref() != Some(head.as_str()) {
            let our_remote: Option<String> = row.get("our_remote");
            let our_remote = our_remote.ok_or(AppError::Forbidden)?;
            push(
                &our_remote,
                &branch,
                &head,
                kind,
                &remote,
                &token,
                development,
            )
            .await?;
        }
        // A new submission of the thread updates the pull request Studio already opened.
        if let (true, Some(number)) = (
            row.get::<bool, _>("open"),
            row.get::<Option<String>, _>("number"),
        ) {
            let url = row.get("url");
            return Ok(Some((Done::Open(Pull { number, url }), head)));
        }
        let (status, listed) = call(hosts::find(kind, &remote, &branch)?).await?;
        if !status.is_success() {
            return Err(refused());
        }
        if let Some(pull) = hosts::found(kind, &remote, &branch, &listed) {
            return Ok(Some((Done::Open(pull), head)));
        }
        let title: Option<String> = row.get("title");
        let title: String = title
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| concat!("Change from ", studio_core::product_name!()).into())
            .chars()
            .take(200)
            .collect();
        let text = format!(
            "This pull request is a copy of a change in {PRODUCT_NAME}.\n\nReview, approve and merge it in {PRODUCT_NAME}: {}\n\nDo not merge it here. After the merge in {PRODUCT_NAME}, the base branch here gets the same commits.",
            crate::system_mcp::links::thread(state.config.origin(), &thread.to_string())
        );
        let base: String = row.get("base_branch");
        let (status, opened) =
            call(hosts::open(kind, &remote, &branch, &base, &title, &text)?).await?;
        let pull = hosts::pull(kind, &remote, &opened).filter(|_| status.is_success());
        return Ok(Some((Done::Open(pull.ok_or_else(refused)?), head)));
    }
    let number: Option<String> = row.get("number");
    let (true, Some(number)) = (row.get::<bool, _>("open"), number) else {
        return Ok(None);
    };
    let calls = if submission == "merged" {
        let merge: Option<String> = row.get("merge_sha");
        let text = format!("Merged in {PRODUCT_NAME} as {}.", merge.unwrap_or_default());
        hosts::merged(kind, &remote, &number, &text)?
    } else {
        vec![hosts::close(kind, &remote, &number)?]
    };
    for request in calls {
        let (status, _) = call(request).await?;
        // A pull request that is gone or already closed needs nothing more.
        if !status.is_success() && !matches!(status.as_u16(), 404 | 409 | 410 | 422) {
            return Err(refused());
        }
    }
    Ok(Some((Done::Closed, head)))
}

fn refused() -> AppError {
    AppError::Unavailable("The Git host refused the pull request call.".into())
}

/// Put the submitted commit on the thread's branch on the other host. The branch is
/// Studio's own copy, so a new submission of the thread replaces it.
async fn push(
    our_remote: &str,
    branch: &str,
    head: &str,
    kind: Kind,
    remote: &url::Url,
    token: &str,
    development: bool,
) -> AppResult<()> {
    let pin = pinned(remote, development).await?;
    let directory = tempfile::tempdir().map_err(|error| AppError::Internal(error.into()))?;
    let target = format!("refs/heads/{branch}");
    fetch_ours(directory.path(), our_remote, &target).await?;
    let (code, _) = git(
        directory.path(),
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
    .await?;
    (code == 0)
        .then_some(())
        .ok_or_else(|| AppError::Unavailable("The thread's branch was not pushed.".into()))
}
