//! A failed turn whose key the model server refused: which connection the key belongs to, and
//! where its reader can replace it.
//!
//! The agent's events say that the key was refused and which provider the model has, never the
//! connection. Without the hosted broker a sandbox holds one key for each provider, so Studio
//! finds the connection when it shows the failure. Every surface asks here: the web app through
//! [`super::rate_limit_hint::hint`], a Discovery ask's error with its Slack reply, and a
//! thread's status line. The sentence for the failure's code stays when the key is the
//! installation's own, which no Settings page holds, and when the connection cannot be told.
use super::*;
use studio_core::turn_failure::{KeyConnection, RefusedKey, TurnFailure};

/// The providers whose key a connection holds, by the name the agent's model reference starts
/// with. It is also the place of the key in the sandbox (`slot`).
const PROVIDERS: [&str; 4] = ["openrouter", "tuara", "openai", "anthropic"];

/// The person who reads the failure.
#[derive(Clone, Copy)]
pub(crate) struct Reader {
    pub id: Uuid,
    /// Whether they are an administrator of the installation.
    pub admin: bool,
}

/// Names the connection in `failure` when the model server refused its key. `reader` is `None`
/// for a line that every member reads.
pub(crate) async fn name(
    state: &AppState,
    reader: Option<Reader>,
    conversation: Uuid,
    failure: &mut TurnFailure,
) {
    let Some(refused) = failure.refused_key.clone() else {
        return;
    };
    if let Some(connection) = connection(state, reader, conversation, &refused).await {
        failure.name_refused_key(&connection);
    }
}

/// The connection of the refused key, as `reader` may see it. A failed lookup names none.
pub(crate) async fn connection(
    state: &AppState,
    reader: Option<Reader>,
    conversation: Uuid,
    refused: &RefusedKey,
) -> Option<KeyConnection> {
    find(state, reader, conversation, refused)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, %conversation, "the connection of a refused key was not found");
            None
        })
}

async fn find(
    state: &AppState,
    reader: Option<Reader>,
    conversation: Uuid,
    refused: &RefusedKey,
) -> AppResult<Option<KeyConnection>> {
    if !PROVIDERS.contains(&refused.provider.as_str()) || hosted_transport()? {
        return Ok(None);
    }
    let mut conn = state.pool.acquire().await?;
    // A delivery's sandbox holds the keys of the person who started it; Chief's holds only the
    // team's.
    let place: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "SELECT c.org_id,(SELECT w.actor_id FROM team_work w
                          JOIN team_delivery_environments e ON e.thread_id=w.thread_id
                          WHERE w.conversation_id=c.id LIMIT 1)
         FROM agent_conversations c
         WHERE c.id=$1 AND ($2::uuid IS NULL OR EXISTS(
             SELECT 1 FROM memberships m WHERE m.org_id=c.org_id AND m.user_id=$2 AND m.active))",
    )
    .bind(conversation)
    .bind(reader.map(|reader| reader.id))
    .fetch_optional(&mut *conn)
    .await?;
    let Some((organization, actor)) = place else {
        return Ok(None);
    };
    let held =
        crate::providers::held_in_slot(&mut conn, organization, actor, &refused.provider).await?;
    drop(conn);
    // A connection made after the failure is not the one whose key was refused.
    let failed_at = refused
        .at
        .as_deref()
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok());
    let Some(held) = held.filter(|held| failed_at.is_none_or(|at| held.created_at <= at)) else {
        return Ok(None);
    };
    if let Some(owner) = held.owner {
        return Ok(Some(match reader {
            Some(reader) if reader.id == owner => KeyConnection::Own(held.name),
            _ => KeyConnection::Member,
        }));
    }
    let manages = match reader {
        None => false,
        Some(reader) if held.organization => state
            .authz
            .check(reader.id, organization, organization, "manage_org")
            .await
            .is_ok(),
        Some(reader) => reader.admin,
    };
    Ok(Some(if manages {
        KeyConnection::Managed(held.name)
    } else {
        KeyConnection::Shared(held.name)
    }))
}
