//! Direct-message prompts for linked chat members (`crate::chat::prompts`).
//!
//! A linked member's chat connection (`chat_links.connection_id`) holds one `chat`-origin
//! subscription per event while the link lives, whatever their Slack profile: the same events
//! redraw their Slack Home. Whether one becomes a direct message is `prompts::record`'s choice.
//! So a `chat` subscription does not show that direct messages reach the member ([`DELIVERS`]).
//! The sweep reads those subscriptions like any other, with the member's own access, and hands
//! each event to the chat core instead of a webhook. Each sweep first makes the rows match: it
//! adds the missing ones and deletes the ones that no longer qualify (link ended, connection
//! ended). A new one starts as an events/subscribe subscription does, through `store::upsert`.
use super::{
    DECISION_REQUESTED, DISCOVERY_UPDATED, MESSAGE_UPDATED, THREAD_ACTIVITY, THREAD_UPDATED, store,
    subscription_id, sweep,
};
use crate::{
    AppState, agent_access,
    error::{AppError, AppResult},
};
use serde_json::json;
use uuid::Uuid;

pub const ORIGIN: &str = "chat";
// `thread.activity` only for review requests (`prompts::items`); it starts from now, so a new
// subscription replays no past activity, and it never becomes a notice.
const EVENTS: [&str; 5] = [
    DISCOVERY_UPDATED,
    THREAD_UPDATED,
    DECISION_REQUESTED,
    MESSAGE_UPDATED,
    THREAD_ACTIVITY,
];
/// The column is required and shaped like a webhook's; nothing signs with it.
const SECRET: &str = "whsec_unused-chat-direct-message-prompts";

/// The connections that should hold chat subscriptions: a live link on a live install, and a
/// live connection. Home only drops the event in `prompts::record`, after which it still redraws
/// the member's Home.
const ELIGIBLE: &str = "SELECT l.connection_id FROM chat_links l \
     JOIN chat_installs i ON i.id=l.install_id \
     JOIN agent_connections c ON c.id=l.connection_id \
     WHERE l.revoked_at IS NULL AND i.revoked_at IS NULL \
     AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL";

/// Whether subscription `s` brings its events to the member, rather than only redrawing their
/// Slack Home: any other origin does, and a `chat` one does for a member who gets direct messages.
pub(crate) static DELIVERS: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        "(s.origin<>'{ORIGIN}' OR EXISTS(SELECT 1 FROM chat_links l JOIN chat_installs i ON i.id=l.install_id \
         WHERE l.connection_id=s.grant_id AND l.revoked_at IS NULL AND {} AND {}))",
        crate::chat::prompts::REACHES,
        crate::chat::prompts::SLACK_OPTED_IN
    )
});

/// Makes the chat subscriptions match the links. A link whose connection ended is ended first
/// (and gets one "link again" message), so it counts as gone here.
pub(crate) async fn ensure(state: &AppState) -> AppResult<()> {
    crate::chat::prompts::lapse(&state.pool).await?;
    sqlx::query(&format!(
        "DELETE FROM mcp_event_subscriptions WHERE origin='{ORIGIN}' AND grant_id NOT IN ({ELIGIBLE})"
    ))
    .execute(&state.pool)
    .await?;
    let missing: Vec<(Uuid, String)> = sqlx::query_as(&format!(
        "SELECT e.connection_id,ev FROM ({ELIGIBLE}) e CROSS JOIN unnest($1::text[]) AS ev \
         WHERE NOT EXISTS(SELECT 1 FROM mcp_event_subscriptions s WHERE s.grant_id=e.connection_id AND s.origin='{ORIGIN}' AND s.event=ev)"
    ))
    .bind(EVENTS.map(str::to_owned).to_vec())
    .fetch_all(&state.pool)
    .await?;
    for (connection, event) in missing {
        // One that cannot start now (for example, the proposals could not be listed) is tried
        // again next sweep; the others still start.
        if let Err(error) = add(state, connection, &event).await {
            tracing::warn!(%connection, event, %error, "chat prompt subscription not added yet");
        }
    }
    Ok(())
}

async fn add(state: &AppState, connection: Uuid, event: &str) -> AppResult<()> {
    let grant = match agent_access::home_grant(state, connection).await {
        Ok(grant) => grant,
        // The member lost access: the link is ended when they next message the app.
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => return Ok(()),
        Err(error) => return Err(error),
    };
    let url = format!("{ORIGIN}:{connection}");
    let id = subscription_id(grant.id, &url, event, &json!({"origin": ORIGIN}));
    // As events/subscribe: proposals already waiting are recorded without delivery, except
    // those that name this member, which the first sweep sends.
    let seen = if event == DECISION_REQUESTED {
        let projects = sweep::observed_projects(state, &grant, None, false).await?;
        sweep::seen(state, &projects, None).await?
    } else {
        store::Seen::default()
    };
    store::upsert(
        &state.pool,
        store::New {
            id: &id,
            grant_id: grant.id,
            event,
            arguments: &json!({}),
            url: &url,
            secret: SECRET,
            expires_at: None,
            seen: &seen,
            origin: ORIGIN,
            batch: false,
        },
    )
    .await?;
    Ok(())
}

/// Ends members' chat subscriptions at once, rather than at the next sweep.
#[cfg(test)]
pub(crate) async fn remove(pool: &sqlx::PgPool, connections: &[Uuid]) -> AppResult<()> {
    sqlx::query(&format!(
        "DELETE FROM mcp_event_subscriptions WHERE origin='{ORIGIN}' AND grant_id=ANY($1)"
    ))
    .bind(connections)
    .execute(pool)
    .await?;
    Ok(())
}
