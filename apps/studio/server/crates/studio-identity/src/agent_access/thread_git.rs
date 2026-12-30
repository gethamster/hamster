//! A thread's own Git sign-in for one repository. Studio issues the token, the sandbox
//! gateway keeps it, and Studio checks it on each Git request, as it checks a member's.
use super::*;

/// Every thread Git token starts with this; a member's starts with [`GIT_TOKEN_PREFIX`].
pub const THREAD_GIT_TOKEN_PREFIX: &str = "hot_";

/// The thread and the one repository a presented token signs in for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadGit {
    pub connection: Uuid,
    pub thread: Uuid,
    /// The member who started the thread.
    pub actor: Uuid,
    /// `owner/repository`.
    pub repository: String,
}

/// A new token and the hash Studio stores of it.
pub fn new_thread_git_token() -> AppResult<(String, String)> {
    let token = git_connections::token_with(THREAD_GIT_TOKEN_PREFIX)?;
    let hash = hash(&token);
    Ok((token, hash))
}

/// The sign-in a presented token names, while its repository is connected. `None` when it
/// names none.
pub async fn authenticate_thread_git_token(
    pool: &sqlx::PgPool,
    token: &str,
) -> AppResult<Option<ThreadGit>> {
    if !git_connections::has_token_shape(token, THREAD_GIT_TOKEN_PREFIX) {
        return Ok(None);
    }
    let row: Option<(Uuid, Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT t.id,t.thread_id,t.actor_id,r.full_name FROM thread_git_connections t
         JOIN our_git_repositories r ON r.id=t.repository_id
         JOIN provider_connections c ON c.id=r.id AND c.state='active'
         WHERE t.token_hash=$1 AND t.state IN ('pending','active')",
    )
    .bind(hash(token))
    .fetch_optional(pool)
    .await?;
    Ok(
        row.map(|(connection, thread, actor, repository)| ThreadGit {
            connection,
            thread,
            actor,
            repository,
        }),
    )
}

/// Whether the thread's work goes on in a sandbox, which is when it may push.
pub async fn thread_is_working(pool: &sqlx::PgPool, thread: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM team_delivery_environments e
         JOIN team_work w ON w.thread_id=e.thread_id
         WHERE e.thread_id=$1 AND e.phase IN ('starting','active','suspend_requested')
           AND w.state NOT IN ('failed','completed','stopped'))",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?)
}
