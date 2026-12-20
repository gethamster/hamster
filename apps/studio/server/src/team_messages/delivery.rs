//! When a message first reached one of its recipient's clients (`delivered_at`). A message
//! counts as delivered once it was read over MCP, delivered by the recipient's webhook or
//! chat, or counted in the notice `read /` gives at session start. `read /` counts only
//! pending messages never delivered, so the same backlog is not told again every session.
//! Delivered is not answered: a recipient's state stays pending until they reply or mark it
//! seen, and `messages?state=pending` still lists it.
use crate::{agent_access::Grant, error::AppResult};
use serde_json::Value;
use uuid::Uuid;

/// Record that `messages` reached a client of `recipient`. Only the recipient's own rows move,
/// and only the first time.
pub(crate) async fn mark(
    pool: &sqlx::PgPool,
    recipient: Uuid,
    messages: &[Uuid],
) -> AppResult<u64> {
    if messages.is_empty() {
        return Ok(0);
    }
    let marked = sqlx::query("UPDATE team_message_recipients SET delivered_at=now() WHERE recipient_id=$1 AND message_id=ANY($2) AND delivered_at IS NULL")
        .bind(recipient)
        .bind(messages)
        .execute(pool)
        .await?;
    Ok(marked.rows_affected())
}

/// Record that `messages` reached the member who owns agent connection `connection`: a
/// webhook or chat delivery made under that connection's subscription.
pub(crate) async fn mark_for_connection(
    pool: &sqlx::PgPool,
    connection: Uuid,
    messages: &[Uuid],
) -> AppResult<u64> {
    if messages.is_empty() {
        return Ok(0);
    }
    let marked = sqlx::query("UPDATE team_message_recipients r SET delivered_at=now() FROM agent_connections c WHERE c.id=$1 AND r.recipient_id=c.actor_id AND r.message_id=ANY($2) AND r.delivered_at IS NULL")
        .bind(connection)
        .bind(messages)
        .execute(pool)
        .await?;
    Ok(marked.rows_affected())
}

/// The messages a `messages` or `messages/<id>` read showed the member as a recipient: each
/// message, and each reply, that carries the reader's own `yourState`.
pub(crate) fn shown(result: &Value) -> Vec<Uuid> {
    let mut ids = Vec::new();
    let mut add = |message: &Value| {
        if message["yourState"].is_string()
            && let Some(id) = message["messageId"].as_str().and_then(|id| id.parse().ok())
        {
            ids.push(id);
        }
    };
    for message in result["messages"].as_array().into_iter().flatten() {
        add(message);
    }
    add(result);
    for reply in result["replies"].as_array().into_iter().flatten() {
        add(reply);
    }
    ids
}

/// The teammates' messages a `message.updated` delivery carried: a single `received` event,
/// a catch-up digest (`waiting`), or either inside a batch.
pub(crate) fn in_event(body: &str) -> Vec<Uuid> {
    let Ok(body) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    let mut add = |event: &Value| {
        if event["name"] != super::EVENT {
            return;
        }
        let data = &event["data"];
        let messages: Vec<&Value> = match data["change"].as_str() {
            Some("received") => vec![&data["messageId"]],
            Some("waiting") => data["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|message| &message["messageId"])
                .collect(),
            _ => Vec::new(),
        };
        ids.extend(
            messages
                .into_iter()
                .filter_map(|id| id.as_str()?.parse::<Uuid>().ok()),
        );
    };
    add(&body);
    for event in body["events"].as_array().into_iter().flatten() {
        add(event);
    }
    ids
}

/// The projects of org `$2` that member `$1` can read, checked once per count rather than per
/// message, as the message reads do.
const ALLOWED: &str = "WITH allowed AS (SELECT id FROM authz_permitted_resources($2, $1, ARRAY(SELECT id FROM projects WHERE org_id = $2), 'read') AS allowed(id))";

/// Pending messages that never reached a client of the member, across readable projects,
/// and when the oldest was sent. Reads only.
#[cfg(test)]
pub(crate) async fn undelivered(
    pool: &sqlx::PgPool,
    grant: &Grant,
) -> AppResult<super::PendingMessages> {
    let row = sqlx::query(&format!("{ALLOWED} SELECT count(*) AS count,min(t.created_at) AS oldest_sent_at FROM team_message_recipients r JOIN team_messages t ON t.id=r.message_id WHERE r.recipient_id=$1 AND r.state='pending' AND r.delivered_at IS NULL AND t.org_id=$2 AND t.project_id IN (SELECT id FROM allowed)"))
        .bind(grant.actor_id)
        .bind(grant.org_id)
        .fetch_one(pool)
        .await?;
    Ok(super::PendingMessages {
        count: sqlx::Row::get(&row, "count"),
        oldest_sent_at: sqlx::Row::get(&row, "oldest_sent_at"),
    })
}

/// The session-start count: the pending messages never delivered, which the count itself now
/// delivers. Counting and marking are one statement, so a message that arrives meanwhile is
/// either counted now or next time, never lost. A granted access request is settled first, as
/// Needs you and the inbox do, so it is not counted.
pub(crate) async fn tell(pool: &sqlx::PgPool, grant: &Grant) -> AppResult<super::PendingMessages> {
    let mut conn = pool.acquire().await?;
    if let Err(error) = super::settle_granted(&mut conn, grant.org_id, grant.actor_id).await {
        tracing::warn!(%error, "session-start count could not mark granted access requests seen");
    }
    let row = sqlx::query(&format!("{ALLOWED}, told AS (UPDATE team_message_recipients r SET delivered_at=now() FROM team_messages t WHERE t.id=r.message_id AND r.recipient_id=$1 AND r.state='pending' AND r.delivered_at IS NULL AND t.org_id=$2 AND t.project_id IN (SELECT id FROM allowed) RETURNING t.created_at) SELECT count(*) AS count,min(created_at) AS oldest_sent_at FROM told"))
        .bind(grant.actor_id)
        .bind(grant.org_id)
        .fetch_one(&mut *conn)
        .await?;
    Ok(super::PendingMessages {
        count: sqlx::Row::get(&row, "count"),
        oldest_sent_at: sqlx::Row::get(&row, "oldest_sent_at"),
    })
}

/// The migration that added `delivered_at`. Messages sent before it was applied have no
/// delivery record from MCP reads or notices; [`backfill`] fills them.
const DELIVERED_AT_MIGRATION: i64 = 20261210000311;

/// Fills `delivered_at` for messages sent before the column existed, by fixed rules, so each
/// run gives the same result and later runs change nothing:
/// - a recorded `message.updated` delivery to one of the recipient's own connections gives
///   its first delivery time;
/// - MCP reads and session-start notices left no record, so a message sent before the column
///   existed counts as delivered (at its answer time, or else when the column was added) for
///   a recipient who had used an agent connection in its organization by then.
///
/// A recipient who had not keeps theirs counted once, at their next session start. Only
/// rows still without a delivery time are touched; an older Studio never reads the column.
pub(crate) async fn backfill_pass(pool: &sqlx::PgPool) -> AppResult<u64> {
    let Some(added) = sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
        "SELECT installed_on FROM _sqlx_migrations WHERE version=$1 AND success",
    )
    .bind(DELIVERED_AT_MIGRATION)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(0);
    };
    let recorded = sqlx::query(
        "UPDATE team_message_recipients r SET delivered_at=d.at FROM ( \
            SELECT o.resource_id AS message_id,c.actor_id,min(o.observed_at) AS at \
            FROM mcp_event_observations o \
            JOIN mcp_event_subscriptions s ON s.id=o.subscription_id AND s.event=$1 \
            JOIN agent_connections c ON c.id=s.grant_id \
            WHERE o.state_key ~ '\"received\":true' AND o.observed_at<$2 \
            GROUP BY o.resource_id,c.actor_id) d \
         WHERE r.message_id=d.message_id AND r.recipient_id=d.actor_id AND r.delivered_at IS NULL",
    )
    .bind(super::EVENT)
    .bind(added)
    .execute(pool)
    .await?
    .rows_affected();
    let shown = sqlx::query(
        "UPDATE team_message_recipients r SET delivered_at=coalesce(r.responded_at,$1) \
         FROM team_messages t \
         WHERE t.id=r.message_id AND r.delivered_at IS NULL AND t.created_at<$1 \
         AND EXISTS(SELECT 1 FROM agent_connections c WHERE c.actor_id=r.recipient_id \
             AND c.org_id=t.org_id AND c.last_used_at IS NOT NULL AND c.created_at<$1)",
    )
    .bind(added)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(recorded + shown)
}

/// Runs [`backfill_pass`] once after Studio starts. A failed pass warns and runs again at the
/// next start, which finds the same rows.
pub async fn backfill(pool: sqlx::PgPool) {
    match backfill_pass(&pool).await {
        Ok(0) => {}
        Ok(filled) => tracing::info!(filled, "Recorded earlier teammate messages as delivered"),
        Err(error) => {
            tracing::warn!(%error, "Recording earlier teammate messages as delivered pending")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_read_shows_only_the_readers_own_received_messages() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let list = json!({"messages":[
            {"messageId":a,"yourState":"pending"},
            {"messageId":b},
        ]});
        assert_eq!(shown(&list), [a]);
        let get = json!({"messageId":a,"yourState":"replied","replies":[
            {"messageId":b},
            {"messageId":c,"yourState":"pending"},
        ]});
        assert_eq!(shown(&get), [a, c]);
    }

    #[test]
    fn an_event_carries_its_received_and_digested_messages() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let single = json!({"name":"message.updated","data":{"change":"received","messageId":a}});
        assert_eq!(in_event(&single.to_string()), [a]);
        let digest = json!({"name":"message.updated","data":{"change":"waiting","messages":[{"messageId":b},{"messageId":c}]}});
        assert_eq!(in_event(&digest.to_string()), [b, c]);
        let acknowledged =
            json!({"name":"message.updated","data":{"change":"acknowledged","messageId":a}});
        assert!(in_event(&acknowledged.to_string()).is_empty());
        let other = json!({"name":"thread.updated","data":{"change":"received","messageId":a}});
        assert!(in_event(&other.to_string()).is_empty());
        let batch = json!({"name":"batch","events":[single, other, digest]});
        assert_eq!(in_event(&batch.to_string()), [a, b, c]);
        assert!(in_event("not json").is_empty());
    }
}
