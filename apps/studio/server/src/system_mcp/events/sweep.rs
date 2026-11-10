//! The bounded background sweep: every few seconds, for each live subscription, re-read the
//! invocations, threads or proposals whose stored state moved since its last sweep, through
//! the same operation its read tool runs under the subscribing grant, and deliver each change.
//! The request path never waits on it; deliveries run on their own tasks.
use super::{
    DECISION_REQUESTED, DISCOVERY_UPDATED, MESSAGE_UPDATED, OFFERS, SUBSCRIPTION_HEADER,
    THREAD_UPDATED, event_id,
    message::{self, MessageKey},
    observe::{
        DecisionKey, GONE, InvocationKey, ThreadKey, decision_payload, describe, finish_summary,
        invocation_payload, thread_payload, with_card,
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
    system_mcp::{links, mcp_apps},
    webhooks::{Delivery, Secret, Sender},
};
use chrono::{DateTime, Utc};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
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
pub(super) trait Observed: Serialize + DeserializeOwned {
    fn of(status: &Value) -> Self;
    fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str>;
    fn recent_changes(
        previous: Option<&Self>,
        now: &Self,
        _status: &Value,
        _since: DateTime<Utc>,
    ) -> Vec<&'static str> {
        Self::changes(previous, now)
    }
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
    fn recent_changes(
        previous: Option<&Self>,
        now: &Self,
        status: &Value,
        since: DateTime<Utc>,
    ) -> Vec<&'static str> {
        ThreadKey::recent_changes(previous, now, status, since)
    }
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

impl Observed for MessageKey {
    fn of(status: &Value) -> Self {
        MessageKey::of(status)
    }
    fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        MessageKey::changes(previous, now)
    }
    fn payload(change: &str, status: &Value) -> Value {
        message::payload(change, status)
    }
}

/// One signed event waiting to be sent.
pub(super) struct Outgoing {
    subscription: Subscription,
    id: String,
    body: String,
}

/// Runs forever, one sweep per interval.
pub async fn run(state: AppState) {
    let sender = Sender::for_config(&state.config);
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
    let mut approval = Approval::Unknown;
    let mut outgoing = Vec::new();
    for subscription in subscriptions {
        let observed = match subscription.event.as_str() {
            DISCOVERY_UPDATED => {
                observe::<InvocationKey>(
                    &scoped,
                    &grant,
                    subscription,
                    &mut approval,
                    now,
                    &mut outgoing,
                )
                .await
            }
            THREAD_UPDATED => {
                observe::<ThreadKey>(
                    &scoped,
                    &grant,
                    subscription,
                    &mut approval,
                    now,
                    &mut outgoing,
                )
                .await
            }
            DECISION_REQUESTED => {
                observe::<DecisionKey>(
                    &scoped,
                    &grant,
                    subscription,
                    &mut approval,
                    now,
                    &mut outgoing,
                )
                .await
            }
            MESSAGE_UPDATED => {
                observe::<MessageKey>(
                    &scoped,
                    &grant,
                    subscription,
                    &mut approval,
                    now,
                    &mut outgoing,
                )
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

/// Whether the grant's member may decide proposals, on their own policy: asked at most once
/// per sweep, and only when a decision subscription needs it.
pub(super) enum Approval {
    Unknown,
    Known(bool),
    /// The check failed this sweep: decision subscriptions wait for the next one.
    Failed,
}

impl Approval {
    async fn decider(&mut self, state: &AppState, grant: &Grant) -> Option<bool> {
        if matches!(self, Approval::Unknown) {
            *self = match acceptance::member_approval(state, grant).await {
                Ok(member) => Approval::Known(member.is_some()),
                Err(error) => {
                    tracing::warn!(grant = %grant.id, %error, "MCP Events approval check pending; decision subscriptions wait");
                    Approval::Failed
                }
            };
        }
        match self {
            Approval::Known(decider) => Some(*decider),
            _ => None,
        }
    }
}

/// One changed resource: when it changed, and its status when it is already read.
type Changed = (Uuid, DateTime<Utc>, Option<Value>);

/// `approval` is asked only for `decision.requested`.
pub(super) async fn observe<K: Observed>(
    state: &AppState,
    grant: &Grant,
    subscription: &Subscription,
    approval: &mut Approval,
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
    let (changed, through): (Vec<Changed>, _) = match offer.name {
        DISCOVERY_UPDATED => paged(
            store::changed_invocations(&state.pool, grant, only, since).await?,
            now,
        ),
        THREAD_UPDATED => paged(
            store::changed_threads(&state.pool, grant, only, since).await?,
            now,
        ),
        MESSAGE_UPDATED => paged(
            crate::team_messages::changed(
                &state.pool,
                grant,
                only,
                since,
                store::CHANGED_LIMIT as i64,
            )
            .await?,
            now,
        ),
        DECISION_REQUESTED => {
            match decision_statuses(state, grant, subscription, only, since, approval).await? {
                Some(statuses) => (
                    statuses
                        .into_iter()
                        .map(|(id, at, status)| (id, at, Some(status)))
                        .collect(),
                    now,
                ),
                None => return Ok(()),
            }
        }
        _ => return Ok(()),
    };
    let cards = matches!(offer.name, DECISION_REQUESTED | MESSAGE_UPDATED)
        && !changed.is_empty()
        && mcp_apps::enabled(state, grant)
            .await
            .is_some_and(|host| mcp_apps::cards(&host));
    let mut complete = true;
    for (resource, at, read) in changed {
        let mut status = match read {
            Some(status) => status,
            // The read tool's own operation: its authorization and status reducer, every time.
            None => {
                let mut args = json!({ offer.args_key: resource });
                if offer.name == DISCOVERY_UPDATED {
                    args["questionOutcomes"] = json!(true);
                }
                match external_agents::execute(state, grant, offer.operation, &args).await {
                    Ok(status) => status,
                    Err(AppError::NotFound | AppError::Forbidden) => continue,
                    Err(error) => {
                        tracing::warn!(%resource, %error, "MCP Events status read pending");
                        complete = false;
                        continue;
                    }
                }
            }
        };
        // A thread's payload carries the preview links its read tool gives.
        if offer.name == THREAD_UPDATED {
            links::annotate(
                offer.operation,
                &mut status,
                state.config.origin(),
                grant.project_id,
            );
        }
        let mut observed = K::of(&status);
        // A thread whose change couldn't be read this time keeps the change it last recorded:
        // its change reads neither as gone nor, next time, as news, and the thread's own
        // events still go out. The cursor moves on: a change that moves while it can't be
        // read is shown on the card and in Studio, but not announced.
        if offer.name == THREAD_UPDATED && status[crate::team_work::CHANGE_UNAVAILABLE] == true {
            tracing::warn!(%resource, "MCP Events kept a thread's last change; it couldn't be read");
            let last = store::previous(&state.pool, &subscription.id, resource).await?;
            let key = serde_json::to_value(&observed).map_err(anyhow::Error::from)?;
            observed = serde_json::from_value(with_last_source(key, last.map(|(key, _)| key)))
                .map_err(anyhow::Error::from)?;
        }
        if progress_held(state, subscription, resource, &observed, &status, now).await? {
            continue;
        }
        let key = serde_json::to_string(&observed).map_err(anyhow::Error::from)?;
        let Some((previous, revision)) =
            store::swap(&state.pool, &subscription.id, resource, &key).await?
        else {
            continue;
        };
        let previous: Option<K> = previous.and_then(|p| serde_json::from_str(&p).ok());
        for change in K::recent_changes(previous.as_ref(), &observed, &status, since) {
            let id = event_id(&subscription.id, resource, revision, change);
            let mut data = K::payload(change, &status);
            describe(&subscription.event, change, &mut data, grant.actor_id);
            if cards {
                with_card(&subscription.event, &mut data);
            }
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
            finish_summary(&mut data);
            let body = json!({
                "eventId": id,
                "name": subscription.event,
                "timestamp": at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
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

/// The changed resources, each still to be read, and where the next sweep continues: `now`,
/// or after the last one read when a full page may leave later changes unread.
fn paged(changed: Vec<(Uuid, DateTime<Utc>)>, now: DateTime<Utc>) -> (Vec<Changed>, DateTime<Utc>) {
    let through = match changed.last() {
        Some((_, at)) if changed.len() == store::CHANGED_LIMIT => *at + OVERLAP,
        _ => now,
    };
    (
        changed.into_iter().map(|(id, at)| (id, at, None)).collect(),
        through,
    )
}

/// A thread's observed key with the change (`source`) of the key it last recorded, or none
/// when nothing was recorded: for a thread whose change couldn't be read this time.
pub(super) fn with_last_source(mut key: Value, last: Option<String>) -> Value {
    let source = last
        .and_then(|last| serde_json::from_str::<Value>(&last).ok())
        .map(|last| last["source"].clone())
        .filter(Value::is_string);
    if let Some(key) = key.as_object_mut() {
        match source {
            Some(source) => key.insert("source".into(), source),
            None => key.remove("source"),
        };
    }
    key
}

/// What a `decision.requested` subscription observes this sweep, by document, each status
/// carrying the member's `decider`. Nothing while no knowledge in the project moved, or while
/// a member who cannot decide has no proposal on record. Otherwise the grant's listed
/// proposals (or its one document), a read of each recorded proposal no longer listed, so
/// a decided, removed or unreadable one is seen, and a full read of each listed proposal that
/// starts waiting, for `proposedBy`. `None`: the approval check failed, so this subscription
/// waits for the next sweep.
///
/// A publication names no document, so each change carries when the project's knowledge last
/// moved: exact when one proposal moved, the latest movement when several did.
async fn decision_statuses(
    state: &AppState,
    grant: &Grant,
    subscription: &Subscription,
    only: Option<Uuid>,
    since: DateTime<Utc>,
    approval: &mut Approval,
) -> AppResult<Option<Vec<(Uuid, DateTime<Utc>, Value)>>> {
    let Some(moved) = store::knowledge_moved(&state.pool, grant, since).await? else {
        return Ok(Some(Vec::new()));
    };
    let Some(decider) = approval.decider(state, grant).await else {
        return Ok(None);
    };
    // Every key this subscription recorded, read once: unchanged proposals are skipped here,
    // so only a change costs a swap.
    let keys: BTreeMap<Uuid, String> = store::observations(&state.pool, &subscription.id)
        .await?
        .into_iter()
        .collect();
    // Only a key that involved this member can turn into `accepted`, `rejected` or `withdrawn`.
    // A member who cannot decide still lists proposals: they may have proposed one.
    let recorded: BTreeSet<Uuid> = keys
        .iter()
        .filter(|(_, key)| serde_json::from_str::<DecisionKey>(key).is_ok_and(|key| key.involved()))
        .map(|(resource, _)| *resource)
        .collect();
    let mut statuses = current(state, grant, only).await?;
    for resource in recorded {
        if let std::collections::btree_map::Entry::Vacant(entry) = statuses.entry(resource) {
            entry.insert(document(state, grant, resource).await?);
        }
    }
    for status in statuses.values_mut() {
        status["decider"] = json!(decider && named(status, grant));
        status["awaited"] = json!(asks_by_name(status, grant));
        status["proposer"] = json!(proposed_by(status, grant));
    }
    statuses.retain(|resource, status| {
        let key = serde_json::to_string(&DecisionKey::of(status)).ok();
        key.as_ref() != keys.get(resource)
    });
    // A listed proposal that now waits for this member is read in full, for who proposed it.
    for (resource, status) in statuses.iter_mut() {
        if DecisionKey::of(status).waiting() && status.get("proposedBy").is_none() {
            let read = document(state, grant, *resource).await;
            read_in_full(status, read, *resource);
        }
    }
    Ok(Some(
        statuses
            .into_iter()
            .map(|(resource, status)| (resource, moved, status))
            .collect(),
    ))
}

/// A listed proposal's full read replaces its listed status. A failed read keeps the listed
/// status, sent without `proposedBy`, rather than hold every event of the subscription.
pub(super) fn read_in_full(status: &mut Value, read: AppResult<Value>, resource: Uuid) {
    match read {
        Ok(read) => {
            // The listing already decided this member's part in it.
            let (decider, proposer) = (status["decider"].clone(), status["proposer"].clone());
            *status = read;
            status["decider"] = decider;
            status["proposer"] = proposer;
        }
        Err(error) => {
            tracing::warn!(%resource, %error, "MCP Events proposer read failed; sent without proposedBy");
        }
    }
}

/// Most proposals one listing returns (`knowledge.list`'s own ceiling).
const PROPOSALS_LIMIT: usize = 500;

/// What the grant can read now, by document, each status shaped as `knowledge.get` returns
/// it: the one document a subscription names, or every proposal at the head from one
/// `knowledge.list`, which authorizes and filters as the read does.
///
/// Knowledge is called on its owner directly, as `external_agents::execute` routes it: going
/// through the router would form an async call cycle, since `update webhook` seeds through
/// this listing.
async fn current(
    state: &AppState,
    grant: &Grant,
    only: Option<Uuid>,
) -> AppResult<BTreeMap<Uuid, Value>> {
    if let Some(resource) = only {
        return Ok(BTreeMap::from([(
            resource,
            document(state, grant, resource).await?,
        )]));
    }
    let mut listed = knowledge_files::execute(
        state,
        grant,
        "knowledge.list",
        &json!({"standing": "proposed", "limit": PROPOSALS_LIMIT}),
    )
    .await?;
    let Value::Array(documents) = listed["documents"].take() else {
        return Ok(BTreeMap::new());
    };
    if documents.len() >= PROPOSALS_LIMIT {
        tracing::warn!(
            grant = %grant.id,
            limit = PROPOSALS_LIMIT,
            "MCP Events decision listing is full; proposals past the limit are not observed"
        );
    }
    let revision = listed["revision"].take();
    Ok(documents
        .into_iter()
        .filter_map(|document| {
            let resource = document["id"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())?;
            Some((
                resource,
                Value::Object(serde_json::Map::from_iter([
                    ("revision".to_owned(), revision.clone()),
                    ("document".to_owned(), document),
                ])),
            ))
        })
        .collect())
}

/// One document as `knowledge.get` reads it under the grant; standing `gone` once the grant
/// can no longer read it, or it no longer exists.
async fn document(state: &AppState, grant: &Grant, resource: Uuid) -> AppResult<Value> {
    match knowledge_files::execute(state, grant, "knowledge.get", &json!({"id": resource})).await {
        Ok(status) => Ok(status),
        Err(AppError::NotFound | AppError::Forbidden) => {
            Ok(json!({"document": {"id": resource, "standing": GONE}}))
        }
        Err(error) => Err(error),
    }
}

/// Whether a proposal asks this member to decide: it names no deciders (every approver), or
/// names them. A proposal that names others is not this member's request, so it stays quiet.
fn named(status: &Value, grant: &Grant) -> bool {
    let deciders = status["document"]["deciders"].as_array();
    deciders.is_none_or(|ids| {
        ids.is_empty()
            || ids
                .iter()
                .any(|id| id.as_str() == Some(grant.actor_id.to_string().as_str()))
    })
}

/// Whether this member published the proposal's current content. A listed proposal carries
/// it on the document, a read one beside it.
fn proposed_by(status: &Value, grant: &Grant) -> bool {
    let me = grant.actor_id.to_string();
    [&status["document"]["proposedBy"], &status["proposedBy"]]
        .iter()
        .any(|by| by["actorId"].as_str() == Some(me.as_str()))
}

/// What a new `decision.requested` subscription starts from: a key for every proposal the
/// grant can read now, recorded with the subscription and without delivery, so proposals
/// already waiting do not arrive as a burst. Named participants without approval are
/// tracked for outcomes, but are never asked to approve.
pub(super) async fn seen(
    state: &AppState,
    grant: &Grant,
    only: Option<Uuid>,
) -> AppResult<store::Seen> {
    let mut seen = store::Seen::default();
    // Nothing published yet: nothing to list, and no object storage to ask.
    if knowledge_files::head(state, grant.project_id)
        .await?
        .is_none()
    {
        return Ok(seen);
    }
    let can_approve = acceptance::member_approval(state, grant).await?.is_some();
    for (resource, mut status) in current(&scoped(state, grant), grant, only).await? {
        status["decider"] = json!(can_approve && named(&status, grant));
        status["awaited"] = json!(asks_by_name(&status, grant));
        status["proposer"] = json!(proposed_by(&status, grant));
        // Asked of this member by name: sent once the subscription exists, not recorded.
        if asks_by_name(&status, grant) && DecisionKey::of(&status).waiting() {
            seen.owed = true;
            continue;
        }
        let key = serde_json::to_string(&DecisionKey::of(&status)).map_err(anyhow::Error::from)?;
        seen.keys.push((resource, key));
    }
    Ok(seen)
}

/// Whether the proposal names this member among its deciders (not merely names none).
fn asks_by_name(status: &Value, grant: &Grant) -> bool {
    let me = grant.actor_id.to_string();
    status["document"]["deciders"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|id| id.as_str() == Some(me.as_str())))
}

/// Whether this observation is only new progress, reported less than `PROGRESS_GAP` after
/// the last recorded one: then it is not recorded, and a later sweep reports the newest.
async fn progress_held<K: Observed>(
    state: &AppState,
    subscription: &Subscription,
    resource: Uuid,
    observed: &K,
    status: &Value,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    let Some((key, at)) = store::previous(&state.pool, &subscription.id, resource).await? else {
        return Ok(false);
    };
    let Ok(previous) = serde_json::from_str::<K>(&key) else {
        return Ok(false);
    };
    Ok(K::recent_changes(
        Some(&previous),
        observed,
        status,
        subscription.observed_through - OVERLAP,
    ) == ["progress"]
        && now - at < PROGRESS_GAP)
}

/// Send one event; 410 ends the subscription, 413 drops only this event.
async fn deliver(pool: sqlx::PgPool, sender: Sender, event: Outgoing) {
    let subscription = &event.subscription;
    let Ok(mut secret) = Secret::parse(&subscription.secret) else {
        tracing::warn!(subscription = %subscription.id, "stored webhook secret is invalid");
        return;
    };
    // Within the rotation window the secret a refresh replaced signs as well.
    if let Some(previous) = subscription.previous_secret.as_deref() {
        match Secret::parse(previous) {
            Ok(previous) => secret = secret.rotated_from(previous),
            Err(_) => {
                tracing::warn!(subscription = %subscription.id, "stored previous webhook secret is invalid");
            }
        }
    }
    let mut headers = vec![(SUBSCRIPTION_HEADER, subscription.id.as_str())];
    if let Some(value) = &subscription.auth_header {
        headers.push(("authorization", value.as_str()));
    }
    let observation = crate::system_mcp::telemetry::Trace::new("outbound", "events/notify");
    observation.attribute("mcp.event.type", json!(subscription.event));
    observation.attribute("mcp.subscription.id", json!(subscription.id));
    let outcome = observation
        .scope(sender.deliver(
            &subscription.url,
            &event.id,
            &secret,
            &headers,
            event.body.as_bytes(),
        ))
        .await;
    match &outcome {
        Delivery::Delivered | Delivery::Gone => {}
        Delivery::TooLarge => observation.failure(
            "rejected",
            "http",
            "413",
            "MCP event receiver refused the event size",
        ),
        Delivery::Failed(failure) => observation.failure(
            "provider_error",
            "transport",
            "delivery_failed",
            failure.describe(),
        ),
    }
    observation.finish(true);
    let error = match &outcome {
        Delivery::Delivered | Delivery::Gone => None,
        Delivery::TooLarge => Some("The receiver refused an event's size (413).".to_owned()),
        Delivery::Failed(failure) => Some(format!(
            "Not delivered after retries. {}",
            failure.describe()
        )),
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
