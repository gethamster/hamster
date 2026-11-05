//! The bounded background sweep: every few seconds, for each live subscription, re-read the
//! invocations, threads or proposals whose stored state moved since its last sweep, through
//! the same operation its read tool runs under the subscribing grant, and deliver each change.
//! The request path never waits on it; deliveries run on their own tasks.
use super::{
    DECISION_REQUESTED, DISCOVERY_UPDATED, OFFERS, SUBSCRIPTION_HEADER, THREAD_UPDATED, event_id,
    observe::{
        DecisionKey, GONE, InvocationKey, ThreadKey, decision_payload, guide, invocation_payload,
        thread_payload,
    },
    scoped,
    store::{self, Subscription},
};
use crate::{
    AppState, agent_access,
    agent_access::Grant,
    error::{AppError, AppResult},
    integrations::external_agents,
    knowledge_files::{self, acceptance},
    system_mcp::links,
    webhooks::{Delivery, Secret, Sender},
};
use chrono::{DateTime, Utc};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::BTreeSet;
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

impl Observed for DecisionKey {
    fn of(status: &Value) -> Self {
        DecisionKey::of(status)
    }
    fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        DecisionKey::changes(previous, now)
    }
    fn payload(change: &str, status: &Value) -> Value {
        decision_payload(change, status)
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
    // Whether the member may decide proposals, on their own policy: once per sweep.
    let decider = if subscriptions.iter().any(|s| s.event == DECISION_REQUESTED) {
        acceptance::member_approval(state, &grant).await?.is_some()
    } else {
        false
    };
    let mut outgoing = Vec::new();
    for subscription in subscriptions {
        let observed = match subscription.event.as_str() {
            DISCOVERY_UPDATED => {
                observe::<InvocationKey>(&scoped, &grant, subscription, false, now, &mut outgoing)
                    .await
            }
            THREAD_UPDATED => {
                observe::<ThreadKey>(&scoped, &grant, subscription, false, now, &mut outgoing).await
            }
            DECISION_REQUESTED => {
                observe::<DecisionKey>(&scoped, &grant, subscription, decider, now, &mut outgoing)
                    .await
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

/// `decider`: whether the member may decide proposals (`decision.requested` only).
async fn observe<K: Observed>(
    state: &AppState,
    grant: &Grant,
    subscription: &Subscription,
    decider: bool,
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
    let (changed, through) = match offer.name {
        DISCOVERY_UPDATED => paged(
            store::changed_invocations(&state.pool, grant, only, since).await?,
            now,
        ),
        THREAD_UPDATED => paged(
            store::changed_threads(&state.pool, grant, only, since).await?,
            now,
        ),
        _ => (
            decision_candidates(state, grant, subscription, only, since).await?,
            now,
        ),
    };
    let mut complete = true;
    for resource in &changed {
        let args = json!({ offer.args_key: resource });
        // The read tool's own operation: its authorization and status reducer, every time.
        let mut status = match external_agents::execute(state, grant, offer.operation, &args).await
        {
            Ok(status) => status,
            // A proposal the member can no longer read is no longer waiting for them.
            Err(AppError::NotFound | AppError::Forbidden) if offer.name == DECISION_REQUESTED => {
                json!({"document": {"id": resource, "standing": GONE}})
            }
            Err(AppError::NotFound | AppError::Forbidden) => continue,
            Err(error) => {
                tracing::warn!(%resource, %error, "MCP Events status read pending");
                complete = false;
                continue;
            }
        };
        if offer.name == DECISION_REQUESTED {
            status["decider"] = json!(decider);
        }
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
            } else if offer.name == DECISION_REQUESTED && data["standing"] != GONE {
                data["studioUrl"] = json!(links::document(
                    state.config.origin(),
                    grant.project_id,
                    &resource.to_string(),
                    status["revision"].as_str(),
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
        store::observed_through(&state.pool, &subscription.id, through).await?;
    }
    Ok(())
}

/// The changed resources, and where the next sweep continues: `now`, or after the last one
/// read when a full page may leave later changes unread.
fn paged(changed: Vec<(Uuid, DateTime<Utc>)>, now: DateTime<Utc>) -> (Vec<Uuid>, DateTime<Utc>) {
    let through = match changed.last() {
        Some((_, at)) if changed.len() == store::CHANGED_LIMIT => *at + OVERLAP,
        _ => now,
    };
    (changed.into_iter().map(|(id, _)| id).collect(), through)
}

/// The proposals a `decision.requested` subscription re-reads: none while no knowledge in the
/// project moved; otherwise every proposal the grant can list, and every document the
/// subscription last recorded as proposed, so a decided or removed one is seen too.
async fn decision_candidates(
    state: &AppState,
    grant: &Grant,
    subscription: &Subscription,
    only: Option<Uuid>,
    since: DateTime<Utc>,
) -> AppResult<Vec<Uuid>> {
    if !store::changed_decisions(&state.pool, grant, since).await? {
        return Ok(Vec::new());
    }
    let mut candidates: BTreeSet<Uuid> = proposals(state, grant)
        .await?
        .iter()
        .filter_map(document_id)
        .collect();
    for (resource, key) in store::observations(&state.pool, &subscription.id).await? {
        if serde_json::from_str::<DecisionKey>(&key).is_ok_and(|key| key.standing == "proposed") {
            candidates.insert(resource);
        }
    }
    Ok(candidates
        .into_iter()
        .filter(|id| only.is_none_or(|only| only == *id))
        .collect())
}

/// Most proposals one listing returns (`knowledge.list`'s own ceiling).
const PROPOSALS_LIMIT: usize = 500;

/// The proposals the grant can read at the head: one `knowledge.list`, under its own view.
/// Called straight on the knowledge owner, as `external_agents::execute` routes it: going
/// through the router would loop back here, since `update webhook` seeds through this list.
async fn proposals(state: &AppState, grant: &Grant) -> AppResult<Vec<Value>> {
    let mut listed = knowledge_files::execute(
        state,
        grant,
        "knowledge.list",
        &json!({"standing": "proposed", "limit": PROPOSALS_LIMIT}),
    )
    .await?;
    match listed["documents"].take() {
        Value::Array(documents) => Ok(documents),
        _ => Ok(Vec::new()),
    }
}

fn document_id(document: &Value) -> Option<Uuid> {
    document["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
}

/// What a new `decision.requested` subscription starts from: a key for every proposal the
/// grant can read now, recorded without delivery so proposals already waiting do not arrive
/// as a burst. A listing carries no content: the first sweep that reads one records it, and
/// a changed body alone is no change.
pub(super) async fn seen(
    state: &AppState,
    grant: &Grant,
    only: Option<Uuid>,
) -> AppResult<Vec<(Uuid, String)>> {
    // Nothing published yet: nothing to list, and no object storage to ask.
    if knowledge_files::head(state, grant.project_id)
        .await?
        .is_none()
    {
        return Ok(Vec::new());
    }
    let decider = acceptance::member_approval(state, grant).await?.is_some();
    let mut seen = Vec::new();
    for document in proposals(&scoped(state, grant), grant).await? {
        let Some(resource) = document_id(&document) else {
            continue;
        };
        if only.is_some_and(|only| only != resource) {
            continue;
        }
        let key = DecisionKey::of(&json!({"document": document, "decider": decider}));
        seen.push((
            resource,
            serde_json::to_string(&key).map_err(anyhow::Error::from)?,
        ));
    }
    Ok(seen)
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
