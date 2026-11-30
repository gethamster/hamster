//! Slack thread-list mirror: each install with a list channel holds its own event
//! subscriptions (`thread.updated`, `thread.activity`), not tied to DM prompts. Activity is
//! team-visible timeline copy, not follower wording.

use super::{THREAD_ACTIVITY, THREAD_UPDATED, store, subscription_id};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::json;
use uuid::Uuid;

pub const ORIGIN: &str = "chat-thread-list";
const SECRET: &str = "whsec_unused-chat-thread-list-feed";
const EVENTS: [&str; 2] = [THREAD_UPDATED, THREAD_ACTIVITY];

fn eligible() -> String {
    format!(
        "SELECT i.thread_list_connection FROM chat_installs i \
         JOIN agent_connections c ON c.id=i.thread_list_connection \
         WHERE i.revoked_at IS NULL AND i.thread_list_channel IS NOT NULL \
           AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL"
    )
}

/// Makes thread-list subscriptions match installs that have a list channel and live connection.
pub(crate) async fn ensure(state: &AppState) -> AppResult<()> {
    let active_connections: Vec<Uuid> = sqlx::query_scalar(
        "SELECT i.thread_list_connection FROM chat_installs i \
         WHERE i.revoked_at IS NULL AND i.thread_list_channel IS NOT NULL \
           AND i.thread_list_connection IS NOT NULL",
    )
    .fetch_all(&state.pool)
    .await?;
    crate::agent_access::renew_internal(
        &state.pool,
        &active_connections,
        crate::chat::thread_list::LIST_FEED_CLIENT,
    )
    .await?;
    let eligible = eligible();
    sqlx::query(&format!(
        "DELETE FROM mcp_event_subscriptions WHERE origin='{ORIGIN}' AND grant_id NOT IN ({eligible})"
    ))
    .execute(&state.pool)
    .await?;
    let missing: Vec<(Uuid, String)> = sqlx::query_as(&format!(
        "SELECT e.thread_list_connection,ev FROM ({eligible}) e CROSS JOIN unnest($1::text[]) AS ev \
         WHERE NOT EXISTS(SELECT 1 FROM mcp_event_subscriptions s WHERE s.grant_id=e.thread_list_connection AND s.origin='{ORIGIN}' AND s.event=ev)"
    ))
    .bind(EVENTS.map(str::to_owned).to_vec())
    .fetch_all(&state.pool)
    .await?;
    for (connection, event) in missing {
        if let Err(error) = add(state, connection, &event).await {
            tracing::warn!(%connection, event, %error, "thread-list feed subscription not added yet");
        }
    }
    Ok(())
}

async fn add(state: &AppState, connection: Uuid, event: &str) -> AppResult<()> {
    let grant = match crate::agent_access::home_grant(state, connection).await {
        Ok(grant) => grant,
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => return Ok(()),
        Err(error) => return Err(error),
    };
    let url = format!("{ORIGIN}:{connection}");
    let id = subscription_id(grant.id, &url, event, &json!({"origin": ORIGIN}));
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
            seen: &store::Seen::default(),
            origin: ORIGIN,
            batch: false,
        },
    )
    .await?;
    Ok(())
}

/// Ends feed subscriptions and clears the stored connection when the list channel is turned off.
pub(crate) async fn remove(pool: &sqlx::PgPool, connections: &[Uuid]) -> AppResult<()> {
    if connections.is_empty() {
        return Ok(());
    }
    sqlx::query(&format!(
        "DELETE FROM mcp_event_subscriptions WHERE origin='{ORIGIN}' AND grant_id=ANY($1)"
    ))
    .bind(connections)
    .execute(pool)
    .await?;
    Ok(())
}

/// Timeline copy for the shared list channel, not follower phrasing or DM prompts.
pub(crate) fn describe_mirror(event: &str, change: &str, data: &mut serde_json::Value) {
    if !data["change"].is_string() {
        data["change"] = json!(change);
    }
    if event == THREAD_ACTIVITY {
        if data["line"]
            .as_str()
            .is_none_or(|line| line.trim().is_empty())
        {
            let mut entry = data.clone();
            if entry.get("kind").is_none() {
                entry["kind"] = data["change"].clone();
            }
            data["line"] = json!(crate::thread_conversation::summary(&entry));
        }
        return;
    }
    super::observe::describe(event, change, data, Uuid::nil());
}

/// The list mirror's observation of a thread: the delivery key plus the title. Other
/// `thread.updated` subscribers keep the delivery key alone, so a title-only edit is not
/// an event for them.
pub(crate) fn with_title(delivery_key: &str, title: &str) -> String {
    let mut value: serde_json::Value = serde_json::from_str(delivery_key).unwrap_or(json!({}));
    let Some(object) = value.as_object_mut() else {
        return delivery_key.to_owned();
    };
    object.insert("title".into(), json!(title.trim()));
    value.to_string()
}

/// The title stored beside a delivery key, when this observation recorded one.
pub(crate) fn recorded_title(key: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(key).ok()?;
    value
        .get("title")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

/// Whether the list has already recorded this thread under a different title. A thread
/// seen for the first time is not a rename. A key from before titles were recorded is:
/// the resource changed and the parent still shows whatever title was current then.
pub(crate) fn title_renamed(previous_key: Option<&str>, title: &str) -> bool {
    let Some(previous) = previous_key else {
        return false;
    };
    recorded_title(previous).as_deref().unwrap_or("") != title.trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_mirror_formats_completed_outcome_with_result_title() {
        let mut data = json!({
            "change": "outcome",
            "by": null,
            "data": {
                "state": "completed",
                "reason": "Fix duplicate Delivery finished notifications"
            }
        });
        describe_mirror(THREAD_ACTIVITY, "outcome", &mut data);
        assert_eq!(
            data["line"],
            "Delivery finished: Fix duplicate Delivery finished notifications"
        );

        let mut bare = json!({
            "change": "outcome",
            "by": null,
            "data": { "state": "completed" }
        });
        describe_mirror(THREAD_ACTIVITY, "outcome", &mut bare);
        assert_eq!(bare["line"], "Delivery finished");
    }
}
