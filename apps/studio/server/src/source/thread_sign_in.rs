//! A thread's own Git sign-in for each Our Git repository it works in. Its connection id
//! names the credential at the sandbox gateway; the repository's id names the variable it has
//! in the sandbox, the one the repository's shared credential uses.
use crate::{AppState, error::AppResult, integrations::sandbox_access::SYSTEM_PLACEMENT_ACTOR};
use std::collections::HashMap;
use studio_identity::sandbox_access::{Error, SandboxAccess};
use system_provider_library::{connection_id, connection_name, profile_name};
use uuid::Uuid;

#[cfg(test)]
#[path = "thread_sign_in_tests.rs"]
mod tests;

/// Sign-ins deleted per pass; a backlog drains over the following passes.
const BATCH: i64 = 20;

/// The thread's own providers by repository. One made from an earlier configuration of its
/// repository does not count.
pub(super) async fn providers(
    conn: &mut sqlx::PgConnection,
    thread: Uuid,
) -> AppResult<HashMap<String, String>> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT t.repository_id,t.id FROM thread_git_connections t
         JOIN provider_connections c ON c.id=t.repository_id
         WHERE t.thread_id=$1 AND t.state='active' AND t.public_config=c.public_config",
    )
    .bind(thread)
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(repository, id)| (repository.to_string(), provider_name(id)))
        .collect())
}

fn provider_name(id: Uuid) -> String {
    connection_name(&id.simple().to_string())
}

fn provider_id(name: &str) -> Option<Uuid> {
    connection_id(name).and_then(|id| Uuid::parse_str(id).ok())
}

/// Whether `name` is a thread's own sign-in in this organization.
pub(crate) async fn is_thread_sign_in(
    pool: &sqlx::PgPool,
    org: Uuid,
    name: &str,
) -> AppResult<bool> {
    let Some(id) = provider_id(name) else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM thread_git_connections WHERE id=$1 AND org_id=$2)",
    )
    .bind(id)
    .bind(org)
    .fetch_one(pool)
    .await?)
}

/// Whether Studio may make this gateway request for a thread's own sign-in: it stores one as
/// the member who started the thread, and deletes one that is over as itself. `None` when
/// `name` is no thread's sign-in.
pub(crate) async fn may_write(
    pool: &sqlx::PgPool,
    org: Uuid,
    actor: Uuid,
    name: &str,
    method: Option<&str>,
) -> AppResult<Option<bool>> {
    let Some(id) = provider_id(name) else {
        return Ok(None);
    };
    let row: Option<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT t.actor_id,t.state,EXISTS(SELECT 1 FROM users u WHERE u.id=t.actor_id AND u.active)
         FROM thread_git_connections t WHERE t.id=$1 AND t.org_id=$2",
    )
    .bind(id)
    .bind(org)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(starter, state, active)| {
        if state == "revoking" {
            actor == SYSTEM_PLACEMENT_ACTOR
                && matches!(method, Some("DeleteProvider" | "DeleteProviderProfile"))
        } else {
            active && actor == starter
        }
    }))
}

/// Deletes the sign-ins of threads whose sandbox is gone, and those a newer one replaced.
pub(crate) async fn retire(state: &AppState, access: &SandboxAccess) -> AppResult<u64> {
    retire_with(state, |id, org| {
        let access = access.clone();
        async move {
            let id = id.simple().to_string();
            access
                .revoke_provider(
                    &connection_name(&id),
                    &profile_name(&id),
                    1,
                    SYSTEM_PLACEMENT_ACTOR,
                    org,
                )
                .await
        }
    })
    .await
}

/// [`retire`], with `delete` as the gateway deletion.
async fn retire_with<F, Fut>(state: &AppState, delete: F) -> AppResult<u64>
where
    F: Fn(Uuid, Uuid) -> Fut,
    Fut: Future<Output = Result<(), Error>>,
{
    sqlx::query(
        "UPDATE thread_git_connections t SET state='revoking',updated_at=now()
         WHERE t.state<>'revoking' AND NOT EXISTS(
             SELECT 1 FROM team_delivery_environments e
             WHERE e.thread_id=t.thread_id AND e.phase<>'retired')",
    )
    .execute(&state.pool)
    .await?;
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT id,org_id FROM thread_git_connections WHERE state='revoking'
         ORDER BY updated_at,id LIMIT $1",
    )
    .bind(BATCH)
    .fetch_all(&state.pool)
    .await?;
    let mut deleted = 0;
    for (id, org) in rows {
        match delete(id, org).await {
            Ok(()) => {
                sqlx::query("DELETE FROM thread_git_connections WHERE id=$1 AND state='revoking'")
                    .bind(id)
                    .execute(&state.pool)
                    .await?;
                deleted += 1;
            }
            // A sandbox can still hold it. The others go first at the next pass.
            Err(error) => {
                tracing::warn!(%id, %error, "A thread's Git sign-in was not deleted yet");
                sqlx::query("UPDATE thread_git_connections SET updated_at=now() WHERE id=$1")
                    .bind(id)
                    .execute(&state.pool)
                    .await?;
            }
        }
    }
    Ok(deleted)
}
