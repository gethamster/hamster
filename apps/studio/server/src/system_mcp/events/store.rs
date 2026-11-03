//! Durable MCP Events subscriptions and the state each one last observed.
use crate::error::AppResult;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// Subscriptions one grant may hold at once.
pub const PER_GRANT: i64 = 50;

#[derive(Debug, Clone)]
pub struct Subscription {
    pub id: String,
    pub grant_id: Uuid,
    pub event: String,
    pub arguments: Value,
    pub url: String,
    pub secret: String,
    pub observed_through: DateTime<Utc>,
}

pub struct New<'a> {
    pub id: &'a str,
    pub grant_id: Uuid,
    pub event: &'a str,
    pub arguments: &'a Value,
    pub url: &'a str,
    pub secret: &'a str,
    pub expires_at: Option<DateTime<Utc>>,
}

/// Create or refresh. A refresh keeps what the subscription already observed.
pub async fn upsert(pool: &PgPool, new: New<'_>) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("mcp-event-subscriptions:{}", new.grant_id))
        .execute(&mut *tx)
        .await?;
    let held: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1 AND id<>$2",
    )
    .bind(new.grant_id)
    .bind(new.id)
    .fetch_one(&mut *tx)
    .await?;
    if held >= PER_GRANT {
        return Ok(false);
    }
    sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(id) DO UPDATE SET secret=EXCLUDED.secret,expires_at=EXCLUDED.expires_at,updated_at=now()")
        .bind(new.id).bind(new.grant_id).bind(new.event).bind(new.arguments).bind(new.url).bind(new.secret).bind(new.expires_at)
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(true)
}

pub async fn remove(pool: &PgPool, id: &str, grant_id: Uuid) -> AppResult<()> {
    sqlx::query("DELETE FROM mcp_event_subscriptions WHERE id=$1 AND grant_id=$2")
        .bind(id)
        .bind(grant_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn remove_by_id(pool: &PgPool, id: &str) -> AppResult<()> {
    sqlx::query("DELETE FROM mcp_event_subscriptions WHERE id=$1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn remove_grant(pool: &PgPool, grant_id: Uuid) -> AppResult<()> {
    sqlx::query("DELETE FROM mcp_event_subscriptions WHERE grant_id=$1")
        .bind(grant_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Drop expired subscriptions and return the live ones with the sweep's start time.
pub async fn live(pool: &PgPool) -> AppResult<(DateTime<Utc>, Vec<Subscription>)> {
    sqlx::query("DELETE FROM mcp_event_subscriptions WHERE expires_at<=now()")
        .execute(pool)
        .await?;
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(pool).await?;
    let rows = sqlx::query("SELECT id,grant_id,event,arguments,url,secret,observed_through FROM mcp_event_subscriptions ORDER BY grant_id,id")
        .fetch_all(pool)
        .await?;
    let subscriptions = rows
        .iter()
        .map(|row| Subscription {
            id: row.get("id"),
            grant_id: row.get("grant_id"),
            event: row.get("event"),
            arguments: row.get("arguments"),
            url: row.get("url"),
            secret: row.get("secret"),
            observed_through: row.get("observed_through"),
        })
        .collect();
    Ok((now, subscriptions))
}

pub async fn observed_through(pool: &PgPool, id: &str, at: DateTime<Utc>) -> AppResult<()> {
    sqlx::query("UPDATE mcp_event_subscriptions SET observed_through=greatest(observed_through,$2) WHERE id=$1")
        .bind(id)
        .bind(at)
        .execute(pool)
        .await?;
    Ok(())
}

/// Record a newly observed state. Returns the previous key and the new revision when the
/// state changed; `None` when it did not, or when another replica recorded it first.
pub async fn swap(
    pool: &PgPool,
    subscription: &str,
    resource: Uuid,
    key: &str,
) -> AppResult<Option<(Option<String>, i64)>> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("mcp-event-observation:{subscription}:{resource}"))
        .execute(&mut *tx)
        .await?;
    let previous: Option<(String, i64)> = sqlx::query_as("SELECT state_key,revision FROM mcp_event_observations WHERE subscription_id=$1 AND resource_id=$2")
        .bind(subscription).bind(resource).fetch_optional(&mut *tx).await?;
    if previous.as_ref().is_some_and(|(stored, _)| stored == key) {
        return Ok(None);
    }
    let revision: i64 = sqlx::query_scalar("INSERT INTO mcp_event_observations(subscription_id,resource_id,state_key) VALUES($1,$2,$3) ON CONFLICT(subscription_id,resource_id) DO UPDATE SET state_key=EXCLUDED.state_key,revision=mcp_event_observations.revision+1,observed_at=now() RETURNING revision")
        .bind(subscription).bind(resource).bind(key).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(Some((previous.map(|(stored, _)| stored), revision)))
}

/// Most changed resources one subscription examines per sweep.
pub const CHANGED_LIMIT: usize = 200;

/// MCP invocations of this grant's member in its project whose transcript grew since `since`,
/// oldest change first, with the time of their newest copied event.
pub async fn changed_invocations(
    pool: &PgPool,
    grant: &crate::agent_access::Grant,
    only: Option<Uuid>,
    since: DateTime<Utc>,
) -> AppResult<Vec<(Uuid, DateTime<Utc>)>> {
    // An ask changes when an event is copied, a message is delivered or its session ends,
    // and once more when its silence reaches `LOST_AFTER` and `read discovery/<invocationId>`
    // reports it lost, measured as that read measures it. The newest event and session are
    // primary-key probes; deliveries use the creator's (org_id, actor_id) key prefix.
    let lost = i32::try_from(crate::integrations::external_agents::LOST_AFTER.num_minutes())
        .unwrap_or(i32::MAX);
    Ok(sqlx::query_as("SELECT c.id,changed.at FROM agent_conversations c \
        CROSS JOIN LATERAL (SELECT GREATEST((SELECT e.recorded_at FROM conversation_events e WHERE e.conversation_id=c.id ORDER BY e.generation DESC,e.harness_index DESC LIMIT 1),(SELECT max(o.updated_at) FROM backend_operations o WHERE o.org_id=c.org_id AND o.actor_id=c.creator_id AND o.resource_id=c.id AND o.action='agent_message' AND o.state<>'rejected'),c.created_at) AS active, \
            (SELECT s.ended_at FROM conversation_sessions s WHERE s.conversation_id=c.id ORDER BY s.generation DESC LIMIT 1) AS ended) f \
        CROSS JOIN LATERAL (SELECT GREATEST(f.active,f.ended,CASE WHEN f.active+make_interval(mins=>$7)<=now() THEN f.active+make_interval(mins=>$7) END) AS at) changed \
        WHERE c.creator_id=$1 AND c.org_id=$2 AND c.project_id=$3 AND c.creation_operation LIKE 'mcp-invocation-%' AND ($4::uuid IS NULL OR c.id=$4) AND changed.at>$5 ORDER BY changed.at LIMIT $6")
        .bind(grant.actor_id).bind(grant.org_id).bind(grant.project_id).bind(only).bind(since).bind(CHANGED_LIMIT as i64).bind(lost)
        .fetch_all(pool).await?)
}

/// Delivery threads in the grant's project whose stored team-work state changed since
/// `since`, oldest change first.
pub async fn changed_threads(
    pool: &PgPool,
    grant: &crate::agent_access::Grant,
    only: Option<Uuid>,
    since: DateTime<Utc>,
) -> AppResult<Vec<(Uuid, DateTime<Utc>)>> {
    Ok(sqlx::query_as("SELECT thread_id,updated_at FROM team_work WHERE org_id=$1 AND project_id=$2 AND ($3::uuid IS NULL OR thread_id=$3) AND updated_at>$4 ORDER BY updated_at LIMIT $5")
        .bind(grant.org_id).bind(grant.project_id).bind(only).bind(since).bind(CHANGED_LIMIT as i64)
        .fetch_all(pool).await?)
}
