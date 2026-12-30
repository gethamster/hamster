//! Durable MCP Events subscriptions and the state each one last observed.
//!
//! Subscription secrets (`secret`, `previous_secret`) and `auth_header` are stored sealed at rest
//! in `*_sealed` columns (see [`studio_core::column_seal`]). Once startup backfill has cleared the
//! legacy plaintext columns, the upgrade is one-way: older Studio binaries cannot deliver webhooks
//! on rollback until Studio rolls forward again, and database restores (including a hosted tenant
//! database restored into a new namespace) must preserve `STUDIO_HARNESS_SERVICE_SECRET`.
use super::{chat, thread_list_feed};
use crate::error::{AppError, AppResult};
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{PgPool, Row};
use studio_core::column_seal::{
    self, MCP_EVENT_SUBSCRIPTION_AUTH_HEADER, MCP_EVENT_SUBSCRIPTION_PREVIOUS_SECRET,
    MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL, MCP_EVENT_SUBSCRIPTION_SECRET,
};
use studio_core::restored::Restore;
use subtle::ConstantTimeEq;
use uuid::Uuid;

const TABLE: &str = "mcp_event_subscriptions";
/// Why nothing is sent for a subscription whose secret the restore of this workspace lost.
/// Settings shows it with the webhook, and senders learn that its events do not arrive.
const LOST: &str = "This webhook's secret could not be restored. Set the webhook up again.";

/// Whether `error`, from opening a subscription's columns, means that they are lost for good.
fn lost(restore: &Restore, error: &AppError, updated_at: DateTime<Utc>) -> bool {
    matches!(error, AppError::Internal(_)) && restore.lost(TABLE, updated_at.timestamp_millis())
}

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
    /// The secret a refresh replaced, while it still signs beside `secret` (`super::ROTATION`).
    pub previous_secret: Option<String>,
    /// Sent as the `Authorization` header (Studio-configured webhooks only).
    pub auth_header: Option<String>,
    pub observed_through: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    /// `client` (events/subscribe), `studio` (Settings) or `chat` (a linked chat member's
    /// direct-message prompts, `super::chat`).
    pub origin: String,
    /// Its receiver takes events in batches (`super::batch`); false when it opted out.
    pub batch: bool,
}

pub struct New<'a> {
    pub id: &'a str,
    pub grant_id: Uuid,
    pub event: &'a str,
    pub arguments: &'a Value,
    pub url: &'a str,
    pub secret: &'a str,
    pub expires_at: Option<DateTime<Utc>>,
    /// The states a new subscription starts from, recorded without delivery.
    pub seen: &'a Seen,
    /// `client` or `chat`; Studio-configured webhooks are written by `replace_studio`.
    pub origin: &'a str,
    /// The receiver takes events in batches.
    pub batch: bool,
}

/// What a new `decision.requested` subscription starts from: the states it records without
/// delivery, as (resource, key), and whether a proposal waits for this member by name. Those
/// are left out of `keys`, and the subscription's first sweep sends them.
#[derive(Default)]
pub struct Seen {
    pub keys: Vec<(Uuid, String)>,
    pub owed: bool,
}

/// Create or refresh. A new subscription records `seen` in the same transaction; a refresh
/// keeps what the subscription already observed, and one that replaces the secret keeps the
/// replaced one for `super::ROTATION`. `false` when the grant holds too many.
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
    let seal_secret = column_seal::resolve_secret(None)?;
    let grant_id_str = new.grant_id.to_string();
    let sealed_secret = column_seal::seal_with(
        &seal_secret,
        MCP_EVENT_SUBSCRIPTION_SECRET,
        new.id,
        &grant_id_str,
        new.secret,
    )?;
    let existing = sqlx::query(
        "SELECT secret, secret_sealed, updated_at FROM mcp_event_subscriptions WHERE id=$1 FOR UPDATE",
    )
    .bind(new.id)
    .fetch_optional(&mut *tx)
    .await?;
    let created = if let Some(existing) = existing {
        let restore = Restore::read(&mut tx, Some(&seal_secret)).await?;
        let current_secret = match column_seal::open_required_sealed(
            Some(&seal_secret),
            MCP_EVENT_SUBSCRIPTION_SECRET,
            new.id,
            &grant_id_str,
            existing.get("secret"),
            existing.get("secret_sealed"),
        ) {
            Ok(secret) => Some(secret),
            // Nothing can sign with the lost secret, so the new one takes over at once.
            Err(error) if lost(&restore, &error, existing.get("updated_at")) => None,
            Err(error) => return Err(error),
        };
        let rotated = current_secret
            .as_ref()
            .is_none_or(|current| !bool::from(current.as_bytes().ct_eq(new.secret.as_bytes())));
        if rotated {
            let sealed_previous = current_secret
                .map(|current| {
                    column_seal::seal_with(
                        &seal_secret,
                        MCP_EVENT_SUBSCRIPTION_PREVIOUS_SECRET,
                        new.id,
                        &grant_id_str,
                        &current,
                    )
                })
                .transpose()?;
            sqlx::query("UPDATE mcp_event_subscriptions SET batch=$2,secret=$3,secret_sealed=$4,previous_secret=NULL,previous_secret_sealed=$5,rotated_at=now(),expires_at=$6,updated_at=now(),last_delivery_error=nullif(last_delivery_error,$7) WHERE id=$1")
                .bind(new.id)
                .bind(new.batch)
                .bind(MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL)
                .bind(&sealed_secret)
                .bind(&sealed_previous)
                .bind(new.expires_at)
                .bind(LOST)
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query("UPDATE mcp_event_subscriptions SET batch=$2,secret=$3,secret_sealed=$4,expires_at=$5,updated_at=now() WHERE id=$1")
                .bind(new.id)
                .bind(new.batch)
                .bind(MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL)
                .bind(&sealed_secret)
                .bind(new.expires_at)
                .execute(&mut *tx)
                .await?;
        }
        false
    } else {
        sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,secret_sealed,expires_at,origin,batch) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)")
            .bind(new.id)
            .bind(new.grant_id)
            .bind(new.event)
            .bind(new.arguments)
            .bind(new.url)
            .bind(MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL)
            .bind(&sealed_secret)
            .bind(new.expires_at)
            .bind(new.origin)
            .bind(new.batch)
            .execute(&mut *tx)
            .await?;
        true
    };
    if created {
        record_seen(&mut tx, new.id, new.seen).await?;
        start_from_waiting_messages(&mut tx, new.id).await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// A new `message.updated` subscription starts at the member's oldest message still waiting
/// for them that no client of theirs has had, so a message sent before the webhook existed
/// still reaches it. The sweep skips
/// older messages that no longer wait. Other events are untouched.
async fn start_from_waiting_messages(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    subscription: &str,
) -> AppResult<()> {
    sqlx::query("UPDATE mcp_event_subscriptions s SET observed_through=least(s.observed_through,( \
        SELECT min(t.created_at) FROM team_messages t JOIN team_message_recipients r ON r.message_id=t.id \
        JOIN agent_connections c ON c.id=s.grant_id \
        WHERE r.recipient_id=c.actor_id AND t.org_id=c.org_id AND r.state='pending' AND r.delivered_at IS NULL)) \
        WHERE s.id=$1 AND s.event=$2")
        .bind(subscription)
        .bind(super::MESSAGE_UPDATED)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Record the states a new subscription starts from.
async fn record_seen(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    subscription: &str,
    seen: &Seen,
) -> AppResult<()> {
    // A proposal that names this member is owed: the first sweep starts from the beginning,
    // so it lists the waiting proposals and sends the ones not recorded here.
    if seen.owed {
        sqlx::query("UPDATE mcp_event_subscriptions SET observed_through='epoch' WHERE id=$1")
            .bind(subscription)
            .execute(&mut **tx)
            .await?;
    }
    if seen.keys.is_empty() {
        return Ok(());
    }
    let (resources, keys): (Vec<Uuid>, Vec<&str>) = seen
        .keys
        .iter()
        .map(|(resource, key)| (*resource, key.as_str()))
        .unzip();
    sqlx::query("INSERT INTO mcp_event_observations(subscription_id,resource_id,state_key) SELECT $1,r,k FROM unnest($2::uuid[],$3::text[]) AS s(r,k)")
        .bind(subscription)
        .bind(resources)
        .bind(keys)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The state key that marks a project a `decision.requested` subscription has started from,
/// recorded under the project's own ID: its proposals already waiting were recorded without
/// delivery. The home project needs none; it is started from when the subscription is made.
pub const SEEDED: &str = r#"{"seeded":true}"#;

/// Which of `projects` the subscription has not started from yet.
pub async fn unseeded(
    pool: &PgPool,
    subscription: &str,
    projects: &[Uuid],
) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar("SELECT p.id FROM unnest($2::uuid[]) AS p(id) WHERE NOT EXISTS(SELECT 1 FROM mcp_event_observations o WHERE o.subscription_id=$1 AND o.resource_id=p.id)")
        .bind(subscription)
        .bind(projects)
        .fetch_all(pool)
        .await?)
}

/// Record states without delivery, keeping any already recorded.
pub async fn record(pool: &PgPool, subscription: &str, keys: &[(Uuid, String)]) -> AppResult<()> {
    let (resources, keys): (Vec<Uuid>, Vec<&str>) = keys
        .iter()
        .map(|(resource, key)| (*resource, key.as_str()))
        .unzip();
    sqlx::query("INSERT INTO mcp_event_observations(subscription_id,resource_id,state_key) SELECT $1,r,k FROM unnest($2::uuid[],$3::text[]) AS s(r,k) ON CONFLICT(subscription_id,resource_id) DO NOTHING")
        .bind(subscription)
        .bind(resources)
        .bind(keys)
        .execute(pool)
        .await?;
    Ok(())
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
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM mcp_event_subscriptions WHERE grant_id=$1")
        .bind(grant_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM mcp_event_verifications WHERE grant_id=$1")
        .bind(grant_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

fn minutes(window: chrono::Duration) -> i32 {
    i32::try_from(window.num_minutes()).unwrap_or(i32::MAX)
}

/// The secret fingerprint the callback last answered a challenge with for this grant, while
/// that answer is younger than `super::VERIFIED_FOR`.
pub async fn verification(pool: &PgPool, grant_id: Uuid, url: &str) -> AppResult<Option<String>> {
    Ok(sqlx::query_scalar("SELECT secret_sha256 FROM mcp_event_verifications WHERE grant_id=$1 AND url=$2 AND verified_at>now()-make_interval(mins=>$3)")
        .bind(grant_id)
        .bind(url)
        .bind(minutes(super::VERIFIED_FOR))
        .fetch_optional(pool)
        .await?)
}

/// Record that the callback answered a challenge signed with this secret.
pub async fn record_verification(
    pool: &PgPool,
    grant_id: Uuid,
    url: &str,
    fingerprint: &str,
) -> AppResult<()> {
    sqlx::query("INSERT INTO mcp_event_verifications(grant_id,url,secret_sha256) VALUES($1,$2,$3) ON CONFLICT(grant_id,url) DO UPDATE SET secret_sha256=EXCLUDED.secret_sha256,verified_at=now()")
        .bind(grant_id)
        .bind(url)
        .bind(fingerprint)
        .execute(pool)
        .await?;
    Ok(())
}

/// Drop expired subscriptions and verifications, and every replaced secret past its rotation
/// window, then return the live subscriptions with the sweep's start time.
pub async fn live(pool: &PgPool) -> AppResult<(DateTime<Utc>, Vec<Subscription>)> {
    sqlx::query("DELETE FROM mcp_event_subscriptions WHERE expires_at<=now()")
        .execute(pool)
        .await?;
    sqlx::query(
        "DELETE FROM mcp_event_verifications WHERE verified_at<=now()-make_interval(mins=>$1)",
    )
    .bind(minutes(super::VERIFIED_FOR))
    .execute(pool)
    .await?;
    // A secret that no longer signs is not kept.
    sqlx::query("UPDATE mcp_event_subscriptions SET previous_secret=NULL,previous_secret_sealed=NULL,rotated_at=NULL WHERE rotated_at<=now()-make_interval(mins=>$1)")
        .bind(minutes(super::ROTATION))
        .execute(pool)
        .await?;
    add_message_events(pool).await?;
    let now: DateTime<Utc> = sqlx::query_scalar("SELECT now()").fetch_one(pool).await?;
    let rows = sqlx::query(&format!(
        "SELECT {COLUMNS} FROM mcp_event_subscriptions ORDER BY grant_id,id"
    ))
    .fetch_all(pool)
    .await?;
    let mut subscriptions = Vec::with_capacity(rows.len());
    let mut unusable: Vec<String> = Vec::new();
    let restore = Restore::read_from(pool, None).await?;
    for row in &rows {
        match subscription(row) {
            Ok(subscription) => subscriptions.push(subscription),
            Err(error @ AppError::NotConfigured(_)) => return Err(error),
            // One that does not open is left out; the others still get their events.
            Err(error) => {
                if lost(&restore, &error, row.get("updated_at")) {
                    unusable.push(row.get("id"));
                }
            }
        }
    }
    if !unusable.is_empty() {
        sqlx::query("UPDATE mcp_event_subscriptions SET last_delivery_error=$2 WHERE id=ANY($1) AND last_delivery_error IS DISTINCT FROM $2")
            .bind(unusable)
            .bind(LOST)
            .execute(pool)
            .await?;
    }
    Ok((now, subscriptions))
}

const COLUMNS: &str = "id,grant_id,event,arguments,url,secret,secret_sealed,previous_secret,previous_secret_sealed,auth_header,auth_header_sealed,observed_through,created_at,updated_at,origin,batch";

/// A subscription row with its sealed columns opened. Nothing signs a chat member's prompts or
/// the Slack thread list, so theirs stay closed: they work whatever key sealed them.
fn subscription(row: &sqlx::postgres::PgRow) -> AppResult<Subscription> {
    let id: String = row.get("id");
    let grant_id: Uuid = row.get("grant_id");
    let grant_id_str = grant_id.to_string();
    let origin: String = row.get("origin");
    if matches!(origin.as_str(), chat::ORIGIN | thread_list_feed::ORIGIN) {
        return Ok(Subscription {
            id,
            grant_id,
            event: row.get("event"),
            arguments: row.get("arguments"),
            url: row.get("url"),
            secret: MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL.into(),
            previous_secret: None,
            auth_header: None,
            observed_through: row.get("observed_through"),
            created_at: row.get("created_at"),
            origin,
            batch: row.get("batch"),
        });
    }
    let secret = column_seal::open_required_sealed(
        None,
        MCP_EVENT_SUBSCRIPTION_SECRET,
        &id,
        &grant_id_str,
        row.get("secret"),
        row.get("secret_sealed"),
    )?;
    let previous_secret = column_seal::open_optional_sealed(
        None,
        MCP_EVENT_SUBSCRIPTION_PREVIOUS_SECRET,
        &id,
        &grant_id_str,
        row.get("previous_secret"),
        row.get("previous_secret_sealed"),
    )?;
    let auth_header = column_seal::open_optional_sealed(
        None,
        MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
        &id,
        &grant_id_str,
        row.get("auth_header"),
        row.get("auth_header_sealed"),
    )?;
    Ok(Subscription {
        id,
        grant_id,
        event: row.get("event"),
        arguments: row.get("arguments"),
        url: row.get("url"),
        secret,
        previous_secret,
        auth_header,
        observed_through: row.get("observed_through"),
        created_at: row.get("created_at"),
        origin,
        batch: row.get("batch"),
    })
}

/// One live subscription: not expired, with its replaced secret only while it still signs
/// (`super::ROTATION`). `None` when it was removed, has expired or lost its secret.
pub async fn by_id(pool: &PgPool, id: &str) -> AppResult<Option<Subscription>> {
    // A sweep clears a replaced secret past its window; until it runs, it is not used here.
    let signs = "rotated_at>now()-make_interval(mins=>$2)";
    let row = sqlx::query(&format!(
        "SELECT id,grant_id,event,arguments,url,secret,secret_sealed,\
         CASE WHEN {signs} THEN previous_secret END AS previous_secret,\
         CASE WHEN {signs} THEN previous_secret_sealed END AS previous_secret_sealed,\
         auth_header,auth_header_sealed,observed_through,created_at,updated_at,origin,batch \
         FROM mcp_event_subscriptions WHERE id=$1 AND (expires_at IS NULL OR expires_at>now())"
    ))
    .bind(id)
    .bind(minutes(super::ROTATION))
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let restore = Restore::read_from(pool, None).await?;
    match subscription(&row) {
        Ok(subscription) => Ok(Some(subscription)),
        Err(error) if lost(&restore, &error, row.get("updated_at")) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Teammates' messages, and what happens on the threads a member follows, always reach a
/// Studio-configured webhook. One saved before `message.updated` or `thread.activity` existed
/// gets its subscription here, under the webhook's URL, header and secret; a message one
/// starts from the member's oldest waiting message, a thread one from now.
async fn add_message_events(pool: &PgPool) -> AppResult<()> {
    for event in [super::MESSAGE_UPDATED, super::THREAD_ACTIVITY] {
        add_studio_event(pool, event).await?;
    }
    Ok(())
}

async fn add_studio_event(pool: &PgPool, event: &str) -> AppResult<()> {
    let missing = sqlx::query("SELECT DISTINCT ON (s.grant_id) s.id,s.grant_id,s.url,s.secret,s.secret_sealed,s.auth_header,s.auth_header_sealed,s.batch,s.updated_at FROM mcp_event_subscriptions s \
        WHERE s.origin='studio' AND NOT EXISTS(SELECT 1 FROM mcp_event_subscriptions m WHERE m.grant_id=s.grant_id AND m.origin='studio' AND m.event=$1) \
        AND (SELECT count(*) FROM mcp_event_subscriptions n WHERE n.grant_id=s.grant_id)<$2 \
        ORDER BY s.grant_id,s.id")
        .bind(event)
        .bind(PER_GRANT)
        .fetch_all(pool)
        .await?;
    if missing.is_empty() {
        return Ok(());
    }
    let seal_secret = column_seal::resolve_secret(None)?;
    let restore = Restore::read_from(pool, None).await?;
    let origin = serde_json::json!({"origin": "studio"});
    for row in missing {
        let source_id: String = row.get("id");
        let (grant_id, url): (Uuid, String) = (row.get("grant_id"), row.get("url"));
        let grant_id_str = grant_id.to_string();
        let opened = column_seal::open_required_sealed(
            Some(&seal_secret),
            MCP_EVENT_SUBSCRIPTION_SECRET,
            &source_id,
            &grant_id_str,
            row.get("secret"),
            row.get("secret_sealed"),
        )
        .and_then(|secret| {
            let auth = column_seal::open_optional_sealed(
                Some(&seal_secret),
                MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
                &source_id,
                &grant_id_str,
                row.get("auth_header"),
                row.get("auth_header_sealed"),
            )?;
            Ok((secret, auth))
        });
        let (plain_secret, plain_auth) = match opened {
            Ok(opened) => opened,
            // A webhook that does not open gets no more events; the others still do.
            Err(error) => {
                lost(&restore, &error, row.get("updated_at"));
                continue;
            }
        };
        let id = super::subscription_id(grant_id, &url, event, &origin);
        let sealed_secret = column_seal::seal_with(
            &seal_secret,
            MCP_EVENT_SUBSCRIPTION_SECRET,
            &id,
            &grant_id_str,
            &plain_secret,
        )?;
        let sealed_auth = plain_auth
            .as_deref()
            .map(|value| {
                column_seal::seal_with(
                    &seal_secret,
                    MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
                    &id,
                    &grant_id_str,
                    value,
                )
            })
            .transpose()?;
        let mut tx = pool.begin().await?;
        let added = sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,secret_sealed,origin,auth_header,auth_header_sealed,expires_at,last_delivery_at,batch) VALUES($1,$2,$3,'{}',$4,$5,$6,'studio',NULL,$7,NULL,now(),$8) ON CONFLICT(id) DO NOTHING")
            .bind(&id)
            .bind(grant_id)
            .bind(event)
            .bind(&url)
            .bind(MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL)
            .bind(&sealed_secret)
            .bind(sealed_auth)
            .bind(row.get::<bool, _>("batch"))
            .execute(&mut *tx)
            .await?;
        if added.rows_affected() == 1 {
            start_from_waiting_messages(&mut tx, &id).await?;
        }
        tx.commit().await?;
    }
    Ok(())
}

/// One Studio-configured webhook: the same URL, header and secret for each chosen event.
pub struct StudioWebhook<'a> {
    pub url: &'a str,
    pub auth_header: Option<&'a str>,
    pub secret: &'a str,
    pub events: &'a [&'a str],
    /// What its `decision.requested` subscription starts from.
    pub seen: &'a Seen,
    /// It takes events in batches.
    pub batch: bool,
}

/// Replace the grant's Studio-configured webhook (`None` removes it). Durable: it ends with
/// the connection, not on a timer. Client subscriptions are untouched. Its subscriptions are
/// new each time, so its `decision.requested` one records `seen` in the same transaction.
pub async fn replace_studio(
    pool: &PgPool,
    grant_id: Uuid,
    webhook: Option<StudioWebhook<'_>>,
) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("mcp-event-subscriptions:{grant_id}"))
        .execute(&mut *tx)
        .await?;
    // Reconnect moves the webhook to the new grant in the transaction that revokes this one.
    // The row lock orders a call still running on the old grant against that move.
    sqlx::query("SELECT 1 FROM agent_connections WHERE id=$1 AND revoked_at IS NULL FOR SHARE")
        .bind(grant_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::Unauthorized)?;
    sqlx::query("DELETE FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='studio'")
        .bind(grant_id)
        .execute(&mut *tx)
        .await?;
    if let Some(webhook) = webhook {
        let held: i64 =
            sqlx::query_scalar("SELECT count(*) FROM mcp_event_subscriptions WHERE grant_id=$1")
                .bind(grant_id)
                .fetch_one(&mut *tx)
                .await?;
        if held + webhook.events.len() as i64 > PER_GRANT {
            return Ok(false);
        }
        let seal_secret = column_seal::resolve_secret(None)?;
        let grant_id_str = grant_id.to_string();
        // Hashing the origin in keeps a Studio subscription's ID apart from a client's.
        let origin = serde_json::json!({"origin": "studio"});
        for event in webhook.events {
            let id = super::subscription_id(grant_id, webhook.url, event, &origin);
            let sealed_secret = column_seal::seal_with(
                &seal_secret,
                MCP_EVENT_SUBSCRIPTION_SECRET,
                &id,
                &grant_id_str,
                webhook.secret,
            )?;
            let sealed_auth = webhook
                .auth_header
                .map(|value| {
                    column_seal::seal_with(
                        &seal_secret,
                        MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
                        &id,
                        &grant_id_str,
                        value,
                    )
                })
                .transpose()?;
            sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,secret_sealed,origin,auth_header,auth_header_sealed,expires_at,last_delivery_at,batch) VALUES($1,$2,$3,'{}',$4,$5,$6,'studio',NULL,$7,NULL,now(),$8)")
                .bind(&id)
                .bind(grant_id)
                .bind(event)
                .bind(webhook.url)
                .bind(MCP_EVENT_SUBSCRIPTION_SEALED_SENTINEL)
                .bind(&sealed_secret)
                .bind(sealed_auth)
                .bind(webhook.batch)
                .execute(&mut *tx)
                .await?;
            if *event == super::DECISION_REQUESTED {
                record_seen(&mut tx, &id, webhook.seen).await?;
            }
            start_from_waiting_messages(&mut tx, &id).await?;
        }
    }
    tx.commit().await?;
    Ok(true)
}

/// The grant's Studio-configured webhook: its URL, whether it sends a header, and its events.
/// The grant's Studio-configured webhook.
pub struct StudioView {
    pub url: String,
    pub authorization: bool,
    pub events: Vec<String>,
    /// It takes events in batches.
    pub batch: bool,
    /// The latest delivery across its events, and its error if it failed.
    pub last_delivery_at: Option<DateTime<Utc>>,
    pub last_delivery_error: Option<String>,
}

/// Plaintext credentials of a grant's Studio-configured webhook, opened under their
/// subscription's AAD so edits without a new URL can re-seal them under new subscription IDs
/// and per-connection tests can sign directly.
pub struct StudioCredentials {
    pub url: String,
    pub auth_header: Option<String>,
    pub secret: String,
    pub batch: bool,
}

pub async fn studio_credentials(
    pool: &PgPool,
    grant_id: Uuid,
    configured_secret: Option<&str>,
) -> AppResult<Option<StudioCredentials>> {
    let row = sqlx::query(
        "SELECT id, url, auth_header, auth_header_sealed, secret, secret_sealed, batch, updated_at \
         FROM mcp_event_subscriptions \
         WHERE grant_id=$1 AND origin='studio' \
         ORDER BY updated_at DESC, id LIMIT 1",
    )
    .bind(grant_id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let sub_id: String = row.get("id");
    let owner = grant_id.to_string();
    let restore = Restore::read_from(pool, configured_secret).await?;
    let explained = |error: AppError| {
        if lost(&restore, &error, row.get("updated_at")) {
            AppError::Invalid(LOST.into())
        } else {
            error
        }
    };
    let secret = column_seal::open_required_sealed(
        configured_secret,
        MCP_EVENT_SUBSCRIPTION_SECRET,
        &sub_id,
        &owner,
        row.get("secret"),
        row.get("secret_sealed"),
    )
    .map_err(explained)?;
    let auth_header = column_seal::open_optional_sealed(
        configured_secret,
        MCP_EVENT_SUBSCRIPTION_AUTH_HEADER,
        &sub_id,
        &owner,
        row.get("auth_header"),
        row.get("auth_header_sealed"),
    )
    .map_err(explained)?;
    Ok(Some(StudioCredentials {
        url: row.get("url"),
        auth_header,
        secret,
        batch: row.get("batch"),
    }))
}

pub async fn studio(pool: &PgPool, grant_id: Uuid) -> AppResult<Option<StudioView>> {
    type Row = (
        String,
        bool,
        String,
        Option<DateTime<Utc>>,
        Option<String>,
        bool,
    );
    let rows: Vec<Row> = sqlx::query_as("SELECT url,auth_header_sealed IS NOT NULL,event,last_delivery_at,last_delivery_error,batch FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin='studio' ORDER BY last_delivery_at DESC NULLS LAST,event")
        .bind(grant_id)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .first()
        .map(|(url, authorization, _, at, error, batch)| {
            let mut events: Vec<String> = rows.iter().map(|row| row.2.clone()).collect();
            events.sort();
            StudioView {
                url: url.clone(),
                authorization: *authorization,
                events,
                batch: *batch,
                last_delivery_at: *at,
                last_delivery_error: error.clone(),
            }
        }))
}

/// Every subscription the grant holds, for `read help`: (event, origin, URL).
pub async fn held(pool: &PgPool, grant_id: Uuid) -> AppResult<Vec<(String, String, String)>> {
    Ok(sqlx::query_as("SELECT event,origin,url FROM mcp_event_subscriptions WHERE grant_id=$1 AND origin<>'chat' AND (expires_at IS NULL OR expires_at>now()) ORDER BY origin,event")
        .bind(grant_id)
        .fetch_all(pool)
        .await?)
}

/// Record one delivery's outcome: `None` for accepted, or why it was not.
pub async fn delivered(pool: &PgPool, id: &str, error: Option<&str>) -> AppResult<()> {
    let error = error.map(|text| text.chars().take(500).collect::<String>());
    sqlx::query("UPDATE mcp_event_subscriptions SET last_delivery_at=now(),last_delivery_error=$2 WHERE id=$1")
        .bind(id)
        .bind(error)
        .execute(pool)
        .await?;
    Ok(())
}

/// The key a subscription last recorded for one resource, and when.
pub async fn previous(
    pool: &PgPool,
    subscription: &str,
    resource: Uuid,
) -> AppResult<Option<(String, DateTime<Utc>)>> {
    Ok(sqlx::query_as("SELECT state_key,observed_at FROM mcp_event_observations WHERE subscription_id=$1 AND resource_id=$2")
        .bind(subscription)
        .bind(resource)
        .fetch_optional(pool)
        .await?)
}

/// The key, revision, and observation time a subscription last recorded for one resource,
/// without mutating it.
pub async fn peek(
    pool: &PgPool,
    subscription: &str,
    resource: Uuid,
) -> AppResult<Option<(String, i64, DateTime<Utc>)>> {
    Ok(sqlx::query_as(
        "SELECT state_key,revision,observed_at FROM mcp_event_observations WHERE subscription_id=$1 AND resource_id=$2",
    )
    .bind(subscription)
    .bind(resource)
    .fetch_optional(pool)
    .await?)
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

/// Every state one subscription recorded, by resource.
pub async fn observations(pool: &PgPool, subscription: &str) -> AppResult<Vec<(Uuid, String)>> {
    Ok(sqlx::query_as(
        "SELECT resource_id,state_key FROM mcp_event_observations WHERE subscription_id=$1",
    )
    .bind(subscription)
    .fetch_all(pool)
    .await?)
}

/// Most changed resources one subscription examines per sweep.
pub const CHANGED_LIMIT: usize = 200;

/// One changed resource: its project, its id and when it changed.
pub type Changed = (Uuid, Uuid, DateTime<Utc>);

/// MCP invocations of this grant's member in `projects` whose transcript grew since `since`,
/// oldest change first across those projects, with the time of their newest copied event. Also
/// a teammate's private Chief conversation that routed a question to this member: its read
/// shows them only that question, and nothing once no live route names them.
pub async fn changed_invocations(
    pool: &PgPool,
    grant: &crate::agent_access::Grant,
    projects: &[Uuid],
    only: Option<Uuid>,
    since: DateTime<Utc>,
    own: bool,
) -> AppResult<Vec<Changed>> {
    // `own` also admits the member's own asks started anywhere, such as Studio's chat, but
    // never a delivery's `team:` conversation. Only the chat bridge asks for it.
    // An ask changes when an event is copied, a message is delivered or its session ends or
    // starts. It changes again when `read discovery/<invocationId>` may report it lost,
    // measured as that read measures it: its silence reaches `SILENT_AFTER` or `LOST_AFTER`,
    // an open model call's permit expires, or the sandbox its session ran in is replaced
    // within the hour after its last activity. Beyond LOST_AFTER, starting or ending a
    // session cannot newly lose the ask. A follow-up advances active on its own clock.
    // The newest event and session are primary-key
    // probes; deliveries use the creator's (org_id, actor_id) key prefix; open permits use
    // their partial index.
    let minutes = |span: chrono::Duration| i32::try_from(span.num_minutes()).unwrap_or(i32::MAX);
    let lost = minutes(crate::integrations::external_agents::LOST_AFTER);
    let silent = minutes(crate::integrations::external_agents::SILENT_AFTER);
    Ok(sqlx::query_as("SELECT c.project_id,c.id,changed.at FROM agent_conversations c \
        CROSS JOIN LATERAL (SELECT GREATEST((SELECT e.recorded_at FROM conversation_events e WHERE e.conversation_id=c.id ORDER BY e.generation DESC,e.harness_index DESC LIMIT 1),(SELECT max(o.updated_at) FROM backend_operations o WHERE o.org_id=c.org_id AND o.actor_id=c.creator_id AND o.resource_id=c.id AND o.action='agent_message' AND o.state<>'rejected'),c.created_at) AS active, \
            s.ended_at AS ended, s.created_at AS started, \
            (SELECT COALESCE(GREATEST(b.revoked_at,w.updated_at),now()) FROM team_workspace_bindings b LEFT JOIN team_workspaces w ON w.project_id=b.project_id WHERE b.id=s.route_binding AND (w.project_id IS NULL OR w.sandbox_id IS DISTINCT FROM b.sandbox_id)) AS moved, \
            (SELECT max(p.deadline) FROM model_call_permits p WHERE p.conversation_id=c.id AND p.completion IS NULL AND p.deadline<=now()) AS expired \
            FROM (SELECT 1) one LEFT JOIN LATERAL (SELECT * FROM conversation_sessions s WHERE s.conversation_id=c.id ORDER BY s.generation DESC LIMIT 1) s ON true) f \
        CROSS JOIN LATERAL (SELECT GREATEST(f.active, \
            CASE WHEN f.ended<f.active+make_interval(mins=>$7) THEN f.ended END, \
            CASE WHEN f.started<f.active+make_interval(mins=>$7) THEN f.started END, \
            (SELECT max(i.replied_at) FROM intelligence_native_inputs i WHERE i.conversation_id=c.id AND i.respondent_id=$1),CASE WHEN f.active+make_interval(mins=>$7)<=now() THEN f.active+make_interval(mins=>$7) END,CASE WHEN f.active+make_interval(mins=>$9)<=now() THEN f.active+make_interval(mins=>$9) END,CASE WHEN f.moved>=f.active AND f.moved<f.active+make_interval(mins=>$7) THEN LEAST(f.moved,now()) END,CASE WHEN f.expired>f.active THEN f.expired END) AS at) changed \
        WHERE c.org_id=$2 AND c.project_id=ANY($3) AND ((c.creator_id=$1 AND (c.creation_operation LIKE 'mcp-invocation-%' OR ($8 AND c.creation_operation NOT LIKE 'team:%'))) OR EXISTS(SELECT 1 FROM intelligence_events r WHERE r.org_id=c.org_id AND r.resource_id=c.id AND r.producer='studio:teammate-outreach' AND r.direction='observe' AND r.kind='teammate.mcp-route' AND r.payload->>'respondentId'=$1::text AND (r.payload->>'expiresAt')::timestamptz>now() AND NOT EXISTS(SELECT 1 FROM intelligence_events x WHERE x.org_id=r.org_id AND x.producer=r.producer AND x.direction='observe' AND x.kind='teammate.cancelled' AND x.operation_id='teammate.cancelled:'||r.id::text))) AND ($4::uuid IS NULL OR c.id=$4) AND changed.at>$5 ORDER BY changed.at LIMIT $6")
        .bind(grant.actor_id).bind(grant.org_id).bind(projects).bind(only).bind(since).bind(CHANGED_LIMIT as i64).bind(lost).bind(own).bind(silent)
        .fetch_all(pool).await?)
}

/// Threads in `projects` whose stored team-work state, or whose Our Git submission
/// (submitted, approved, merged or held), changed since `since`, oldest change first across
/// those projects. A submission counts even when the thread has no delivery: a change raised
/// on a record of an idea still waits for approval.
pub async fn changed_threads(
    pool: &PgPool,
    grant: &crate::agent_access::Grant,
    projects: &[Uuid],
    only: Option<Uuid>,
    since: DateTime<Utc>,
    chat: bool,
) -> AppResult<Vec<Changed>> {
    Ok(sqlx::query_as("SELECT project_id,thread_id,max(updated_at) AS updated_at FROM (SELECT project_id,thread_id,updated_at FROM team_work WHERE org_id=$1 AND project_id=ANY($2) AND ($3::uuid IS NULL OR thread_id=$3) AND updated_at>$4
        UNION ALL SELECT w.project_id,w.thread_id,e.sandbox_wait_at FROM team_delivery_environments e
        JOIN team_work w ON w.thread_id=e.thread_id
        WHERE $6 AND w.org_id=$1 AND w.project_id=ANY($2) AND ($3::uuid IS NULL OR w.thread_id=$3)
        AND e.sandbox_wait_at>$4
        UNION ALL SELECT s.project_id,s.thread_id,s.updated_at FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE p.org_id=$1 AND s.project_id=ANY($2) AND ($3::uuid IS NULL OR s.thread_id=$3) AND s.updated_at>$4) changed GROUP BY project_id,thread_id ORDER BY max(updated_at) LIMIT $5")
        .bind(grant.org_id).bind(projects).bind(only).bind(since).bind(CHANGED_LIMIT as i64).bind(chat)
        .fetch_all(pool).await?)
}

/// Threads whose title changed since this subscription last recorded them. A rename updates
/// `resources` and not team work, so [`changed_threads`] does not see it. Only the list
/// mirror asks: a title-only change is not a `thread.updated` for every subscriber.
pub async fn changed_thread_titles(
    pool: &PgPool,
    grant: &crate::agent_access::Grant,
    projects: &[Uuid],
    only: Option<Uuid>,
    since: DateTime<Utc>,
    subscription: &str,
) -> AppResult<Vec<Changed>> {
    Ok(sqlx::query_as(
        "SELECT r.project_id, t.id, r.updated_at FROM workspace_threads t \
         JOIN resources r ON r.id=t.id \
         LEFT JOIN mcp_event_observations o ON o.subscription_id=$6 AND o.resource_id=t.id \
         WHERE r.org_id=$1 AND r.project_id=ANY($2) AND r.project_id IS NOT NULL \
           AND r.kind='thread' AND ($3::uuid IS NULL OR t.id=$3) \
           AND r.updated_at > COALESCE(o.observed_at, $4) \
           AND (CASE WHEN o.state_key IS NULL THEN NULL ELSE o.state_key::jsonb ->> 'title' END) \
               IS DISTINCT FROM t.title \
         ORDER BY r.updated_at LIMIT $5",
    )
    .bind(grant.org_id)
    .bind(projects)
    .bind(only)
    .bind(since)
    .bind(CHANGED_LIMIT as i64)
    .bind(subscription)
    .fetch_all(pool)
    .await?)
}

/// Threads with a local-session `joined` activity since `since` whose latest join ID differs
/// from what this list-mirror subscription last recorded. `joined` stays quiet on
/// `thread.activity` (no Slack thread reply), so only the list mirror asks here to open a
/// missing parent card or refresh a reopened thread's card.
pub async fn changed_thread_joins(
    pool: &PgPool,
    grant: &crate::agent_access::Grant,
    projects: &[Uuid],
    only: Option<Uuid>,
    since: DateTime<Utc>,
    subscription: &str,
) -> AppResult<Vec<Changed>> {
    Ok(sqlx::query_as(
        "SELECT latest.project_id, latest.thread_id, latest.created_at \
         FROM ( \
             SELECT DISTINCT ON (e.thread_id) e.project_id, e.thread_id, e.id, e.created_at \
             FROM thread_activity e \
             WHERE e.org_id=$1 AND e.project_id=ANY($2) AND e.project_id IS NOT NULL \
               AND e.kind='joined' AND e.thread_id IS NOT NULL \
               AND ($3::uuid IS NULL OR e.thread_id=$3) \
               AND e.created_at > $4 \
             ORDER BY e.thread_id, e.created_at DESC, e.id DESC \
         ) latest \
         LEFT JOIN mcp_event_observations o ON o.subscription_id=$6 AND o.resource_id=latest.thread_id \
         WHERE (CASE WHEN o.state_key IS NULL THEN NULL ELSE o.state_key::jsonb ->> 'joined' END) \
               IS DISTINCT FROM latest.id::text \
         ORDER BY latest.created_at LIMIT $5",
    )
    .bind(grant.org_id)
    .bind(projects)
    .bind(only)
    .bind(since)
    .bind(CHANGED_LIMIT as i64)
    .bind(subscription)
    .fetch_all(pool)
    .await?)
}

/// The most recent local-session `joined` activity on one thread, if any.
pub async fn latest_thread_join(
    pool: &PgPool,
    org: Uuid,
    thread_id: Uuid,
) -> AppResult<Option<(Uuid, DateTime<Utc>)>> {
    Ok(sqlx::query_as(
        "SELECT id, created_at FROM thread_activity \
         WHERE org_id=$1 AND thread_id=$2 AND kind='joined' \
         ORDER BY created_at DESC, id DESC LIMIT 1",
    )
    .bind(org)
    .bind(thread_id)
    .fetch_optional(pool)
    .await?)
}

/// Immutable creation time of one resource, used to distinguish brand-new threads from
/// pre-enable threads whose `resources.updated_at` was bumped by a quiet metadata command.
pub async fn resource_created_at(
    pool: &PgPool,
    resource: Uuid,
) -> AppResult<Option<DateTime<Utc>>> {
    Ok(
        sqlx::query_scalar("SELECT created_at FROM resources WHERE id=$1")
            .bind(resource)
            .fetch_optional(pool)
            .await?,
    )
}

/// Each of `projects` whose knowledge moved after `since`, with when it last did: a
/// publication (a new, changed or removed proposal) or a decision. Whether a file is proposed
/// lives in the file, not in a column, so a project that moved is listed again rather than
/// scanned here.
pub async fn knowledge_moved(
    pool: &PgPool,
    projects: &[Uuid],
    since: DateTime<Utc>,
) -> AppResult<Vec<(Uuid, DateTime<Utc>)>> {
    Ok(sqlx::query_as("SELECT p.id,m.at FROM unnest($1::uuid[]) AS p(id) CROSS JOIN LATERAL (SELECT GREATEST((SELECT max(created_at) FROM knowledge_file_publications WHERE project_id=p.id AND created_at>$2),(SELECT max(accepted_at) FROM knowledge_file_acceptances WHERE project_id=p.id AND accepted_at>$2)) AS at) m WHERE m.at IS NOT NULL ORDER BY p.id")
        .bind(projects).bind(since)
        .fetch_all(pool).await?)
}

/// The project in the organization a subscription's `project` argument names, by ID or slug.
/// It checks no coverage: `events/unsubscribe` only derives the subscription's ID from it.
pub async fn project_named(pool: &PgPool, org: Uuid, reference: &str) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar("SELECT id FROM projects WHERE org_id=$1 AND (id::text=lower($2) OR slug=$2) ORDER BY id::text<>lower($2) LIMIT 1")
        .bind(org).bind(reference)
        .fetch_optional(pool).await?)
}
