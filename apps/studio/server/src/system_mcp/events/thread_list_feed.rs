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
/// An install also needs the feed while a thread started from one of its Slack conversations
/// (`chat::origin_mirror`).
const ORIGINS: &str = "EXISTS(SELECT 1 FROM intelligence_channel_threads t \
     WHERE t.connection_id=i.id AND t.origin_channel IS NOT NULL AND t.origin_thread IS NOT NULL)";

fn eligible() -> String {
    format!(
        "SELECT i.thread_list_connection FROM chat_installs i \
         JOIN agent_connections c ON c.id=i.thread_list_connection \
         WHERE i.revoked_at IS NULL \
           AND (i.thread_list_channel IS NOT NULL \
                OR EXISTS(SELECT 1 FROM slack_thread_list_project_channels pc \
                          JOIN projects p ON p.id=pc.project_id AND p.archived_at IS NULL \
                          WHERE pc.install_id=i.id AND pc.channel_id IS NOT NULL) \
                OR {origins}) \
           AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL",
        origins = ORIGINS,
    )
}

/// Ensures every active thread-list feed connection covers all non-archived projects in its
/// organization, including newly created projects. Live read permission for each project is
/// still enforced per sweep in `Scopes::scope`.
pub(crate) async fn sync_connection_projects(
    pool: &sqlx::PgPool,
    connections: &[Uuid],
) -> AppResult<()> {
    if connections.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO agent_connection_projects (connection_id, org_id, project_id) \
         SELECT c.id, c.org_id, p.id \
         FROM agent_connections c \
         JOIN projects p ON p.org_id = c.org_id AND p.archived_at IS NULL \
         WHERE c.id = ANY($1) AND c.client_id = $2 AND c.revoked_at IS NULL \
         ON CONFLICT DO NOTHING",
    )
    .bind(connections)
    .bind(crate::chat::thread_list::LIST_FEED_CLIENT)
    .execute(pool)
    .await?;
    Ok(())
}

/// Makes thread-list subscriptions match installs that have a list channel and live connection.
pub(crate) async fn ensure(state: &AppState) -> AppResult<()> {
    let active_connections: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT i.thread_list_connection FROM chat_installs i \
         WHERE i.revoked_at IS NULL \
           AND (i.thread_list_channel IS NOT NULL \
                OR EXISTS(SELECT 1 FROM slack_thread_list_project_channels pc \
                          JOIN projects p ON p.id=pc.project_id AND p.archived_at IS NULL \
                          WHERE pc.install_id=i.id AND pc.channel_id IS NOT NULL) \
                OR {ORIGINS}) \
           AND i.thread_list_connection IS NOT NULL",
    ))
    .fetch_all(&state.pool)
    .await?;
    crate::agent_access::renew_internal(
        &state.pool,
        &active_connections,
        crate::chat::thread_list::LIST_FEED_CLIENT,
    )
    .await?;
    sync_connection_projects(&state.pool, &active_connections).await?;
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

/// Adds the thread's latest local-session join entry ID (or `null` when none exists) to the
/// list mirror's observation key. Storing explicit `null` distinguishes a post-rollout
/// observation with zero joins from a pre-rollout observation that did not track joins.
pub(crate) fn with_joined(key: &str, joined: Option<Uuid>) -> String {
    let mut value: serde_json::Value = serde_json::from_str(key).unwrap_or(json!({}));
    let Some(object) = value.as_object_mut() else {
        return key.to_owned();
    };
    object.insert(
        "joined".into(),
        match joined {
            Some(id) => json!(id.to_string()),
            None => serde_json::Value::Null,
        },
    );
    value.to_string()
}

/// Whether this observation key explicitly recorded join state (even if `null`).
pub(crate) fn has_recorded_joined(key: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(key)
        .ok()
        .and_then(|value| {
            value
                .as_object()
                .map(|object| object.contains_key("joined"))
        })
        .unwrap_or(false)
}

/// The latest local-session join entry ID recorded in a list-mirror observation key, if any.
pub(crate) fn recorded_joined(key: &str) -> Option<Uuid> {
    let value: serde_json::Value = serde_json::from_str(key).ok()?;
    value
        .get("joined")
        .and_then(serde_json::Value::as_str)
        .and_then(|id| Uuid::parse_str(id).ok())
}

/// Chooses the list-mirror-only `thread.updated` change kind when no delivery or source event
/// fired for this observation:
/// - `"title"` when an already-observed thread was renamed.
/// - `"joined"` when a local session joined or rejoined after the subscription started (and
///   after the previous observation when that observation predated join tracking).
/// - `"opened"` when a thread created since the subscription started is seen for the first
///   time (prevents brand-new Discovery / local-session threads from being swallowed without
///   backfilling pre-enable threads whose `updated_at` changed on quiet commands).
pub(crate) fn list_mirror_change(
    previous_key: Option<&str>,
    previous_observed_at: Option<chrono::DateTime<chrono::Utc>>,
    title: &str,
    latest_joined: Option<(Uuid, chrono::DateTime<chrono::Utc>)>,
    thread_created_at: Option<chrono::DateTime<chrono::Utc>>,
    subscription_created_at: chrono::DateTime<chrono::Utc>,
) -> Option<&'static str> {
    if title_renamed(previous_key, title) {
        return Some("title");
    }
    if let Some((joined_id, joined_at)) = latest_joined {
        let tracked_joins = previous_key.is_some_and(has_recorded_joined);
        let recorded = previous_key.and_then(recorded_joined);
        let is_new_join = joined_at >= subscription_created_at
            && recorded != Some(joined_id)
            && (tracked_joins || previous_observed_at.is_none_or(|obs| joined_at > obs));
        if is_new_join {
            return Some("joined");
        }
    }
    if previous_key.is_none()
        && thread_created_at.is_some_and(|created_at| created_at >= subscription_created_at)
    {
        return Some("opened");
    }
    None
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

    #[test]
    fn with_joined_round_trips_and_marks_explicit_null_when_none() {
        let base = r#"{"state":"queued","title":"Sync"}"#;
        assert!(!has_recorded_joined(base));
        assert_eq!(recorded_joined(base), None);

        let with_none = with_joined(base, None);
        assert!(has_recorded_joined(&with_none));
        assert_eq!(recorded_joined(&with_none), None);
        assert_eq!(recorded_title(&with_none).as_deref(), Some("Sync"));

        let join_id = Uuid::new_v4();
        let with = with_joined(base, Some(join_id));
        assert!(has_recorded_joined(&with));
        assert_eq!(recorded_joined(&with), Some(join_id));
        assert_eq!(recorded_title(&with).as_deref(), Some("Sync"));
    }

    #[test]
    fn list_mirror_change_handles_opened_joined_renamed_and_pre_enable() {
        let sub_created = chrono::DateTime::parse_from_rfc3339("2026-12-01T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let before_enable = sub_created - chrono::Duration::seconds(10);
        let after_enable = sub_created + chrono::Duration::seconds(10);
        let later = sub_created + chrono::Duration::seconds(30);
        let join_1 = Uuid::new_v4();
        let join_2 = Uuid::new_v4();

        // Brand-new thread created after enable -> opened.
        assert_eq!(
            list_mirror_change(
                None,
                None,
                "New idea",
                None,
                Some(after_enable),
                sub_created
            ),
            Some("opened")
        );
        // Pre-enable thread (created before enable, even if updated_at bumped later) -> no backfill.
        assert_eq!(
            list_mirror_change(
                None,
                None,
                "Old idea",
                None,
                Some(before_enable),
                sub_created
            ),
            None
        );
        // Pre-enable thread with old join -> no backfill.
        assert_eq!(
            list_mirror_change(
                None,
                None,
                "Old idea",
                Some((join_1, before_enable)),
                Some(before_enable),
                sub_created
            ),
            None
        );
        // New join on unobserved pre-enable thread after enable -> joined.
        assert_eq!(
            list_mirror_change(
                None,
                None,
                "Old idea",
                Some((join_1, after_enable)),
                Some(before_enable),
                sub_created
            ),
            Some("joined")
        );
        // Already-observed thread renamed -> title.
        let prev = with_title(r#"{"state":"queued"}"#, "Before");
        assert_eq!(
            list_mirror_change(
                Some(&prev),
                Some(after_enable),
                "After",
                None,
                None,
                sub_created
            ),
            Some("title")
        );
        // Legacy observation without joined field: join older than observation is ignored.
        assert_eq!(
            list_mirror_change(
                Some(&prev),
                Some(later),
                "Before",
                Some((join_1, after_enable)),
                None,
                sub_created
            ),
            None
        );
        // Legacy observation without joined field: join newer than observation fires.
        assert_eq!(
            list_mirror_change(
                Some(&prev),
                Some(after_enable),
                "Before",
                Some((join_1, later)),
                None,
                sub_created
            ),
            Some("joined")
        );
        // Post-rollout observation with explicit `"joined": null`: a concurrent join whose
        // transaction timestamp is slightly earlier than `previous_observed_at` still fires.
        let prev_tracked_none = with_joined(&prev, None);
        assert_eq!(
            list_mirror_change(
                Some(&prev_tracked_none),
                Some(later),
                "Before",
                Some((join_1, after_enable)),
                None,
                sub_created
            ),
            Some("joined")
        );
        // Already-recorded join ID unchanged -> None; new rejoin ID -> joined.
        let prev_with_join = with_joined(&prev, Some(join_1));
        assert_eq!(
            list_mirror_change(
                Some(&prev_with_join),
                Some(after_enable),
                "Before",
                Some((join_1, after_enable)),
                None,
                sub_created
            ),
            None
        );
        assert_eq!(
            list_mirror_change(
                Some(&prev_with_join),
                Some(after_enable),
                "Before",
                Some((join_2, later)),
                None,
                sub_created
            ),
            Some("joined")
        );
    }
}
