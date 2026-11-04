//! The bounded background sweep: every few seconds, for each live subscription, re-read the
//! invocations or threads whose stored state moved since its last sweep, through the same
//! operation its read tool runs under the subscribing grant, and deliver each change. The
//! request path never waits on it; deliveries run on their own tasks.
use super::{
    DISCOVERY_UPDATED, OFFERS, SUBSCRIPTION_HEADER, THREAD_UPDATED, event_id,
    observe::{InvocationKey, ThreadKey, guide, invocation_payload, thread_payload},
    scoped,
    store::{self, Subscription},
};
use crate::{
    AppState, agent_access,
    agent_access::Grant,
    error::{AppError, AppResult},
    integrations::external_agents,
    webhooks::{Delivery, Secret, Sender},
};
use chrono::{DateTime, Utc};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

pub const INTERVAL: Duration = Duration::from_secs(5);
/// Rows committed late can carry an earlier timestamp; look back this far each sweep.
/// Recorded observations keep the overlap from repeating an event.
const OVERLAP: chrono::Duration = chrono::Duration::seconds(30);
/// At most one progress event per resource this often; a newer report replaces a held one.
// ponytail: a report held back when the sweep passes it is superseded by the next change.
const PROGRESS_GAP: chrono::Duration = chrono::Duration::seconds(30);

/// How one event's observed state is compared and delivered.
trait Observed: Serialize + DeserializeOwned {
    fn of(status: &Value) -> Self;
    fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str>;
    fn payload(change: &str, status: &Value) -> Value;
}

impl Observed for InvocationKey {
    fn of(status: &Value) -> Self {
        InvocationKey::of(status)
    }
    fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        InvocationKey::changes(previous, now)
    }
    fn payload(change: &str, status: &Value) -> Value {
        invocation_payload(change, status)
    }
}

impl Observed for ThreadKey {
    fn of(status: &Value) -> Self {
        ThreadKey::of(status)
    }
    fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        ThreadKey::changes(previous, now)
    }
    fn payload(change: &str, status: &Value) -> Value {
        thread_payload(change, status)
    }
}

/// One signed event waiting to be sent.
struct Outgoing {
    subscription: Subscription,
    id: String,
    body: String,
}

/// Runs forever, one sweep per interval.
pub async fn run(state: AppState) {
    let sender = Sender::default();
    let mut interval = tokio::time::interval(INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        if let Err(error) = sweep(&state, &sender).await {
            tracing::warn!(%error, "MCP Events sweep pending");
        }
    }
}

pub(super) async fn sweep(state: &AppState, sender: &Sender) -> AppResult<()> {
    let (now, subscriptions) = store::live(&state.pool).await?;
    for group in subscriptions.chunk_by(|a, b| a.grant_id == b.grant_id) {
        let grant = group[0].grant_id;
        match sweep_grant(state, grant, group, now).await {
            Ok(outgoing) => {
                for event in outgoing {
                    tokio::spawn(deliver(state.pool.clone(), sender.clone(), event));
                }
            }
            Err(error) => tracing::warn!(%grant, %error, "MCP Events sweep for a grant pending"),
        }
    }
    Ok(())
}

/// Observe one grant's subscriptions under its revocation guard, as a tool call would run.
async fn sweep_grant(
    state: &AppState,
    grant_id: Uuid,
    subscriptions: &[Subscription],
    now: DateTime<Utc>,
) -> AppResult<Vec<Outgoing>> {
    let guard = agent_access::operation_guard(state, grant_id).await?;
    let grant = match agent_access::active_grant(state, grant_id).await {
        Ok(grant) => grant,
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => {
            guard.commit().await?;
            // A revoked or expired connection's subscriptions end with it.
            store::remove_grant(&state.pool, grant_id).await?;
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    let scoped = scoped(state, &grant);
    let mut outgoing = Vec::new();
    for subscription in subscriptions {
        let observed = match subscription.event.as_str() {
            DISCOVERY_UPDATED => {
                observe::<InvocationKey>(&scoped, &grant, subscription, now, &mut outgoing).await
            }
            THREAD_UPDATED => {
                observe::<ThreadKey>(&scoped, &grant, subscription, now, &mut outgoing).await
            }
            _ => Ok(()),
        };
        if let Err(error) = observed {
            tracing::warn!(subscription = %subscription.id, %error, "MCP Events observation pending");
        }
    }
    guard.commit().await?;
    Ok(outgoing)
}

async fn observe<K: Observed>(
    state: &AppState,
    grant: &Grant,
    subscription: &Subscription,
    now: DateTime<Utc>,
    outgoing: &mut Vec<Outgoing>,
) -> AppResult<()> {
    let Some(offer) = OFFERS.iter().find(|o| o.name == subscription.event) else {
        return Ok(());
    };
    let only = subscription.arguments[offer.argument]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok());
    let since = subscription.observed_through - OVERLAP;
    let changed = if offer.name == DISCOVERY_UPDATED {
        store::changed_invocations(&state.pool, grant, only, since).await?
    } else {
        store::changed_threads(&state.pool, grant, only, since).await?
    };
    let mut complete = true;
    for (resource, _) in &changed {
        let args = json!({ offer.argument: resource });
        // The read tool's own operation: its authorization and status reducer, every time.
        let status = match external_agents::execute(state, grant, offer.operation, &args).await {
            Ok(status) => status,
            Err(AppError::NotFound | AppError::Forbidden) => continue,
            Err(error) => {
                tracing::warn!(%resource, %error, "MCP Events status read pending");
                complete = false;
                continue;
            }
        };
        let observed = K::of(&status);
        if progress_held(state, subscription, *resource, &observed, now).await? {
            continue;
        }
        let key = serde_json::to_string(&observed).map_err(anyhow::Error::from)?;
        let Some((previous, revision)) =
            store::swap(&state.pool, &subscription.id, *resource, &key).await?
        else {
            continue;
        };
        let previous: Option<K> = previous.and_then(|p| serde_json::from_str(&p).ok());
        for change in K::changes(previous.as_ref(), &observed) {
            let id = event_id(&subscription.id, *resource, revision, change);
            let mut data = K::payload(change, &status);
            let (summary, next) = guide(&subscription.event, change, &data, grant.actor_id);
            data["summary"] = json!(summary);
            data["next"] = json!(next);
            if offer.name == THREAD_UPDATED {
                data["studioUrl"] = json!(format!(
                    "{}/#thread={resource}",
                    state.config.public_origin.trim_end_matches('/')
                ));
            }
            let body = json!({
                "eventId": id,
                "name": subscription.event,
                "timestamp": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                "data": data,
                "cursor": null,
            })
            .to_string();
            outgoing.push(Outgoing {
                subscription: subscription.clone(),
                id,
                body,
            });
        }
    }
    if complete {
        // A full page may leave later changes unread: continue from the last one read.
        let through = match changed.last() {
            Some((_, at)) if changed.len() == store::CHANGED_LIMIT => *at + OVERLAP,
            _ => now,
        };
        store::observed_through(&state.pool, &subscription.id, through).await?;
    }
    Ok(())
}

/// Whether this observation is only new progress, reported less than `PROGRESS_GAP` after
/// the last recorded one: then it is not recorded, and a later sweep reports the newest.
async fn progress_held<K: Observed>(
    state: &AppState,
    subscription: &Subscription,
    resource: Uuid,
    observed: &K,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    let Some((key, at)) = store::previous(&state.pool, &subscription.id, resource).await? else {
        return Ok(false);
    };
    let Ok(previous) = serde_json::from_str::<K>(&key) else {
        return Ok(false);
    };
    Ok(K::changes(Some(&previous), observed) == ["progress"] && now - at < PROGRESS_GAP)
}

/// Send one event; 410 ends the subscription, 413 drops only this event.
async fn deliver(pool: sqlx::PgPool, sender: Sender, event: Outgoing) {
    let subscription = &event.subscription;
    let Ok(secret) = Secret::parse(&subscription.secret) else {
        tracing::warn!(subscription = %subscription.id, "stored webhook secret is invalid");
        return;
    };
    let mut headers = vec![(SUBSCRIPTION_HEADER, subscription.id.as_str())];
    if let Some(value) = &subscription.auth_header {
        headers.push(("authorization", value.as_str()));
    }
    let outcome = sender
        .deliver(
            &subscription.url,
            &event.id,
            &secret,
            &headers,
            event.body.as_bytes(),
        )
        .await;
    let error = match &outcome {
        Delivery::Delivered | Delivery::Gone => None,
        Delivery::TooLarge => Some("The receiver refused an event's size (413).".to_owned()),
        Delivery::Failed(error) => Some(format!("Not delivered after retries: {error}.")),
    };
    if outcome != Delivery::Gone
        && let Err(failure) = store::delivered(&pool, &subscription.id, error.as_deref()).await
    {
        tracing::warn!(subscription = %subscription.id, error = %failure, "delivery outcome not recorded");
    }
    match outcome {
        Delivery::Delivered => {}
        Delivery::Gone => {
            if let Err(error) = store::remove_by_id(&pool, &subscription.id).await {
                tracing::warn!(subscription = %subscription.id, %error, "gone subscription not removed");
            }
        }
        Delivery::TooLarge => {
            tracing::warn!(subscription = %subscription.id, event = %event.id, "subscriber refused the event size; dropped");
        }
        Delivery::Failed(_) => {
            tracing::warn!(subscription = %subscription.id, event = %event.id, "event undeliverable after retries");
        }
    }
}
