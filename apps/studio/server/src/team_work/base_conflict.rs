//! Start a settled thread again to resolve a conflict with its base branch.
//!
//! Source brings a thread up to date with its base by itself when the two merge cleanly
//! (`source::changes`). A real conflict needs the thread's delivery agent: once a member has
//! accepted the change, Studio sends the thread one message that names the conflict. Work
//! that is ready for its next message takes it as a follow-up; completed work starts again,
//! which is the only way out of `completed`. Its environment follows through dispatch
//! (`minion::admission_ready`): a suspended one wakes and a retired one is requested anew.
use super::{bound_waits, minion, owner_can_run, recheck_owner};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use uuid::Uuid;

/// Most times Studio asks one thread to resolve conflicts in one repository. A thread that
/// cannot resolve them would otherwise run again whenever its base moves.
const LIMIT: i64 = 5;

/// A conflict between a thread's branch and its base branch in one repository.
pub(crate) struct Conflict<'a> {
    pub(crate) thread: Uuid,
    pub(crate) repository: Uuid,
    /// The repository as people name it, such as `owner/name`.
    pub(crate) repository_name: &'a str,
    pub(crate) base_branch: &'a str,
    pub(crate) base: &'a str,
    pub(crate) head: &'a str,
    pub(crate) paths: &'a [String],
}

/// What Studio's ask of the thread came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// The thread has the message and starts again.
    Now,
    /// The thread was asked about this base and head before, and settled without resolving.
    Before,
    /// The thread's turn still runs; Source asks again when it settles.
    Working,
    /// The thread takes no message now, and can once a person has acted (a retry of blocked
    /// or failed work, access given back to the member who started it). The reason is
    /// written for a person and ends with that step.
    Later(String),
    /// The thread takes no message, for good. The reason is written for a person and ends
    /// with the step they can take.
    Refused(String),
}

const START_AGAIN: &str = "Reject the change and start the work again in a new thread.";

/// The key of the one message Studio sends for this base and head.
fn operation(conflict: &Conflict<'_>) -> String {
    key(conflict.repository, conflict.base, conflict.head)
}

fn key(repository: Uuid, base: &str, head: &str) -> String {
    format!("base-conflict:{repository}:{base}:{head}")
}

/// Whether Studio sent the thread its message about this base and head.
pub(crate) async fn asked(
    pool: &sqlx::PgPool,
    thread: Uuid,
    repository: Uuid,
    base: &str,
    head: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_deliveries WHERE thread_id=$1 AND origin_actor_id IS NULL AND operation_id=$2)")
        .bind(thread)
        .bind(key(repository, base, head))
        .fetch_one(pool)
        .await?)
}

/// What the thread's delivery agent reads. The Git host refuses force pushes, so it merges.
fn message(conflict: &Conflict<'_>) -> String {
    let Conflict {
        thread,
        repository_name,
        base_branch,
        base,
        paths,
        ..
    } = conflict;
    let listed = paths
        .iter()
        .take(20)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let files = match (listed.is_empty(), paths.len().saturating_sub(20)) {
        (true, _) => String::new(),
        (false, 0) => format!(" The conflicting files are: {listed}."),
        (false, more) => format!(" The conflicting files are: {listed} and {more} more."),
    };
    format!(
        "Hamster: a member accepted this thread's change in {repository_name}, but {base_branch} moved to {base} and now conflicts with it.{files} Hamster started this thread again to resolve the conflicts. Fetch origin and merge origin/{base_branch} into threads/{thread}. Do not rebase: the Git host refuses force pushes. Resolve each conflict so that this thread's change and the new {base_branch} commits both keep working. Change nothing else. Run the checks for the files you resolved, push the thread branch, then complete the work and cite those checks. Hamster returns the change for approval when you finish."
    )
}

/// Ask the thread to merge its base and resolve `conflict`. The message is Studio's own:
/// it runs on the authority of the member who started the thread, which is checked here
/// and again at delivery. One message is sent for each base and head.
pub(crate) async fn ask(state: &AppState, conflict: &Conflict<'_>) -> AppResult<Asked> {
    let thread = conflict.thread;
    let owner = recheck_owner(state, thread).await;
    let mut tx = state.pool.begin().await?;
    // A reader may wait on this ask, so it never waits long for a row a dispatch holds.
    bound_waits(&mut tx).await?;
    // A thread's resource is locked before its work, as `member_stop` locks them.
    sqlx::query("SELECT id FROM resources WHERE id=$1 FOR UPDATE")
        .bind(thread)
        .fetch_optional(&mut *tx)
        .await?;
    let work: Option<(String, Uuid)> =
        sqlx::query_as("SELECT state,grant_id FROM team_work WHERE thread_id=$1 FOR UPDATE")
            .bind(thread)
            .fetch_optional(&mut *tx)
            .await?;
    let Some((lifecycle, grant)) = work else {
        return Ok(Asked::Refused(format!(
            "No delivery sandbox is working on this thread. {START_AGAIN}"
        )));
    };
    let key = operation(conflict);
    // A retry of failed work copies its last delivery under the same key, so asks are
    // counted by key.
    let (asked, total): (bool, i64) = sqlx::query_as("SELECT EXISTS(SELECT 1 FROM team_deliveries WHERE thread_id=$1 AND origin_actor_id IS NULL AND operation_id=$2),(SELECT count(DISTINCT operation_id) FROM team_deliveries WHERE thread_id=$1 AND origin_actor_id IS NULL AND operation_id LIKE $3)")
        .bind(thread)
        .bind(&key)
        .bind(format!("base-conflict:{}:%", conflict.repository))
        .fetch_one(&mut *tx)
        .await?;
    // Blocked or failed work comes before an earlier ask: the ask itself may be what
    // blocked or failed, and a retry of the thread still resolves the conflict.
    match lifecycle.as_str() {
        "queued" | "running" | "waiting" => return Ok(Asked::Working),
        "blocked" => {
            return Ok(Asked::Later(
                "The thread is blocked. Open the thread and retry it.".into(),
            ));
        }
        "failed" => {
            return Ok(Asked::Later(
                "The thread failed. Open the thread and retry it.".into(),
            ));
        }
        "ready" | "completed" if asked => return Ok(Asked::Before),
        "ready" | "completed" if total >= LIMIT => {
            return Ok(Asked::Refused(format!(
                "Hamster asked this thread {LIMIT} times to resolve conflicts with {}. {START_AGAIN}",
                conflict.base_branch
            )));
        }
        "ready" | "completed" => {}
        _ => {
            return Ok(Asked::Refused(format!(
                "The thread was stopped and takes no more messages. {START_AGAIN}"
            )));
        }
    }
    match owner_can_run(state, owner, grant, thread).await {
        Ok(()) => {}
        // What the owner's side refuses is the thread's state: its text is written for people.
        // The member's access or connection can come back, so the ask is tried again.
        Err(AppError::Conflict(reason) | AppError::Unavailable(reason)) => {
            return Ok(Asked::Later(reason));
        }
        Err(error) => return Err(error),
    }
    sqlx::query("UPDATE team_work SET state='queued',progress=$2,updated_at=now() WHERE thread_id=$1 AND state IN ('ready','completed')")
        .bind(thread)
        .bind(format!(
            "Hamster started this thread again to merge {} and resolve conflicts.",
            conflict.base_branch
        ))
        .execute(&mut *tx)
        .await?;
    minion::request_resume(&mut tx, thread).await?;
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,operation_id) VALUES($1,$2,$3,$4)")
        .bind(Uuid::new_v4())
        .bind(thread)
        .bind(message(conflict))
        .bind(&key)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(%thread, repository = %conflict.repository, base = conflict.base, "Asked a delivery thread to resolve a conflict with its base");
    Ok(Asked::Now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_message_names_the_branches_and_tells_the_thread_to_merge() {
        let thread = Uuid::new_v4();
        let paths = ["apps/owner.rs".to_owned()];
        let conflict = Conflict {
            thread,
            repository: Uuid::new_v4(),
            repository_name: "acme/shop",
            base_branch: "main",
            base: "b0b0",
            head: "a1a1",
            paths: &paths,
        };
        let text = message(&conflict);
        assert!(
            text.contains("in acme/shop, but main moved to b0b0"),
            "{text}"
        );
        assert!(
            text.contains("The conflicting files are: apps/owner.rs."),
            "{text}"
        );
        assert!(
            text.contains(&format!("merge origin/main into threads/{thread}")),
            "{text}"
        );
        assert!(text.contains("Do not rebase"), "{text}");
        assert!(
            operation(&conflict).ends_with(":b0b0:a1a1"),
            "one message for each base and head"
        );
    }
}
