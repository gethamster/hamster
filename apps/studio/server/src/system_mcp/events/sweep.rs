//! The bounded background sweep: every few seconds, for each live subscription, re-read the
//! invocations, threads or proposals whose stored state moved since its last sweep, through
//! the same operation its read tool runs under the subscribing grant, and deliver each change.
//! The request path never waits on it; deliveries run on their own tasks.
//!
//! A subscription observes every project its connection covers, or the one project its
//! `arguments.project` names; one that names only a resource observes the home project. Each
//! project is read under its own grant and the member's live policy there ([`Scopes`]), and
//! every payload names its project. The subscription keeps one `observed_through` cursor:
//! changes are taken oldest first across its projects, so the cursor is the earliest point
//! every project was observed through.
use super::{
    DECISION_REQUESTED, DISCOVERY_UPDATED, MESSAGE_UPDATED, OFFERS, SUBSCRIPTION_HEADER,
    THREAD_ACTIVITY, THREAD_UPDATED,
    activity::{self, ActivityKey},
    event_id,
    message::{self, MessageKey},
    observe::{
        DecisionKey, GONE, InvocationKey, OBSERVED_PROJECT, ThreadKey, change_unsettled,
        decision_change, decision_payload, describe, finish_summary, invocation_payload,
        is_source_step, source_step_reaches, thread_payload, with_card,
    },
    scoped,
    store::{self, Subscription},
};
use crate::{
    AppState, agent_access,
    agent_access::{CoveredProject, Grant},
    error::{AppError, AppResult},
    integrations::external_agents,
    knowledge_files::{self, acceptance},
    repeated_warning::Repeats,
    system_mcp::{links, mcp_apps, tools},
    webhooks::{Delivery, Failure, Secret, Sender},
};
use chrono::{DateTime, Utc};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use uuid::Uuid;

pub const INTERVAL: Duration = Duration::from_secs(5);
/// The advisory lock that lets one Studio sweep at a time.
pub(super) const SWEEP_LOCK: &str = "studio.mcp-events-sweep";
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
    /// The events to send: each change with the ID of the source change it is about (empty
    /// when it is about the thread or its one change) and its payload.
    fn events(
        previous: Option<&Self>,
        now: &Self,
        status: &Value,
        since: DateTime<Utc>,
    ) -> Vec<(&'static str, String, Value)> {
        Self::recent_changes(previous, now, status, since)
            .into_iter()
            .map(|change| (change, String::new(), Self::payload(change, status)))
            .collect()
    }
    fn carry_forward(&mut self, _previous: Option<&Self>) {}
    fn is_first_submitted(_previous: Option<&Self>, _change_id: &str) -> bool {
        false
    }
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
    fn events(
        previous: Option<&Self>,
        now: &Self,
        status: &Value,
        since: DateTime<Utc>,
    ) -> Vec<(&'static str, String, Value)> {
        let mut events: Vec<_> = Self::recent_changes(previous, now, status, since)
            .into_iter()
            .map(|change| (change, String::new(), thread_payload(change, status)))
            .collect();
        // Each change of a thread that spans several repositories is the thread's change in
        // the payload of its own event.
        for (change, id) in ThreadKey::moved_changes(previous, now) {
            let item = status["sourceChanges"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| c["id"] == id.as_str());
            let updated_at = item.and_then(|c| {
                c["updatedAt"].as_str().and_then(|at| {
                    chrono::DateTime::parse_from_rfc3339(at)
                        .ok()
                        .map(|at| at.with_timezone(&Utc))
                })
            });
            if !ThreadKey::source_is_news(previous, &id, updated_at, since) {
                continue;
            }
            let mut of_change = status.clone();
            of_change["sourceChange"] = item.cloned().unwrap_or(Value::Null);
            events.push((change, id, thread_payload(change, &of_change)));
        }
        events
    }
    fn carry_forward(&mut self, previous: Option<&Self>) {
        ThreadKey::carry_forward(self, previous);
    }
    fn is_first_submitted(previous: Option<&Self>, change_id: &str) -> bool {
        ThreadKey::is_first_submitted(previous, change_id)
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
    /// A change agrees with the newest receipt: an accepted revision ends historical.
    fn events(
        previous: Option<&Self>,
        now: &Self,
        status: &Value,
        since: DateTime<Utc>,
    ) -> Vec<(&'static str, String, Value)> {
        // A card needs a fresh set of buttons on edits, including cards from
        // before we tracked content. Agent subscribers still get one request.
        if previous.is_some_and(|old| old.waiting() && old.awaited)
            && now.waiting()
            && status["refreshCard"] != true
        {
            return Vec::new();
        }
        Self::recent_changes(previous, now, status, since)
            .into_iter()
            .map(|change| {
                let change = decision_change(change, status);
                (change, String::new(), Self::payload(change, status))
            })
            .collect()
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

impl Observed for ActivityKey {
    fn of(status: &Value) -> Self {
        ActivityKey::of(status)
    }
    fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        ActivityKey::changes(previous, now)
    }
    fn payload(change: &str, status: &Value) -> Value {
        activity::payload(change, status)
    }
}

/// One signed event waiting to be sent.
pub(super) struct Outgoing {
    pub(super) subscription: Subscription,
    pub(super) id: String,
    pub(super) body: String,
    /// True when this is a `thread.updated` `submitted` event for a change ID this
    /// subscription has not previously seen pending.
    pub(super) first_submitted: bool,
}

/// One observed state change waiting to be delivered, paired with the observation row(s)
/// to commit in Postgres only after delivery succeeds.
pub(super) struct PendingDelivery {
    pub(super) subscription_id: String,
    pub(super) observations: Vec<(Uuid, String)>,
    pub(super) events: Vec<Outgoing>,
}

/// One subscription's pending deliveries and optional cursor advance from an observation pass.
pub(super) struct SubscriptionSweep {
    pub(super) subscription_id: String,
    pub(super) deliveries: Vec<PendingDelivery>,
    /// `Some(through)` when the observation pass was complete; committed only after every
    /// delivery in `deliveries` succeeds.
    pub(super) observed_through: Option<DateTime<Utc>>,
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

pub(crate) async fn sweep(state: &AppState, sender: &Sender) -> AppResult<()> {
    // Two Studios run while a release replaces one. Each observation is recorded under
    // its own lock, but a sweep reads a resource before it records it, so two sweeps
    // at once could record states out of order and send a stale event. One sweeps at a
    // time; the other skips this pass. The pass reads agent history and other services, so
    // the lock is held on its own connection, never in a pooled transaction.
    let Some(alone) = crate::db_lock::Exclusive::try_take(&state.pool, SWEEP_LOCK).await? else {
        return Ok(());
    };
    let swept = sweep_alone(state, sender).await;
    alone.release().await?;
    swept
}

async fn sweep_alone(state: &AppState, sender: &Sender) -> AppResult<()> {
    // Linked chat members' prompt subscriptions match their links before this pass reads them.
    if let Err(error) = super::chat::ensure(state).await {
        tracing::warn!(%error, "chat prompt subscriptions not updated this sweep");
    }
    if let Err(error) = super::thread_list_feed::ensure(state).await {
        tracing::warn!(%error, "thread-list feed subscriptions not updated this sweep");
    }
    if let Err(error) = renew_standalone_webhooks(state).await {
        tracing::warn!(%error, "standalone webhook connections not renewed this sweep");
    }
    let (now, subscriptions) = store::live(&state.pool).await?;
    for group in subscriptions.chunk_by(|a, b| a.grant_id == b.grant_id) {
        let grant = group[0].grant_id;
        match sweep_grant(state, grant, group, now).await {
            Ok(sweeps) => deliver_and_commit(state, sender, sweeps).await,
            Err(error) => tracing::warn!(%grant, %error, "MCP Events sweep for a grant pending"),
        }
    }
    Ok(())
}

/// Auto-renew standalone webhook connections (`client_id = 'webhook'`) that still back an active
/// Studio webhook subscription and whose owner remains an active member of the organization.
async fn renew_standalone_webhooks(state: &AppState) -> AppResult<()> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT c.id FROM agent_connections c \
         WHERE c.client_id = $1 AND c.revoked_at IS NULL AND c.token_hash IS NOT NULL \
           AND c.expires_at < now() + interval '15 days' \
           AND EXISTS (SELECT 1 FROM mcp_event_subscriptions s WHERE s.grant_id = c.id AND s.origin = 'studio') \
           AND EXISTS (SELECT 1 FROM memberships m WHERE m.user_id = c.actor_id AND m.org_id = c.org_id AND m.active)",
    )
    .bind(agent_access::WEBHOOK_CLIENT)
    .fetch_all(&state.pool)
    .await?;
    if !ids.is_empty() {
        agent_access::renew_internal(&state.pool, &ids, agent_access::WEBHOOK_CLIENT).await?;
    }
    Ok(())
}

/// Delivers each observed batch first, then commits its `mcp_event_observations` rows and
/// advances `observed_through` only when every delivery in the subscription succeeded. A crash
/// or transient delivery failure leaves the uncommitted observation and cursor in Postgres so
/// the next sweep retries without dropping events.
pub(super) async fn deliver_and_commit(
    state: &AppState,
    sender: &Sender,
    sweeps: Vec<SubscriptionSweep>,
) {
    let mut list_cache = crate::chat::thread_list::SweepCache::default();
    for sub_sweep in sweeps {
        let mut all_delivered = true;
        for delivery in sub_sweep.deliveries {
            let mut delivery_ok = true;
            for event in delivery.events {
                if !deliver_event(state, sender, event, &mut list_cache).await {
                    delivery_ok = false;
                }
            }
            if delivery_ok {
                for (resource, key) in delivery.observations {
                    if let Err(error) =
                        store::swap(&state.pool, &delivery.subscription_id, resource, &key).await
                    {
                        tracing::warn!(
                            subscription = %delivery.subscription_id,
                            %resource,
                            %error,
                            "MCP Events observation commit pending"
                        );
                        all_delivered = false;
                    }
                }
            } else {
                all_delivered = false;
            }
        }
        if all_delivered
            && let Some(through) = sub_sweep.observed_through
            && let Err(error) =
                store::observed_through(&state.pool, &sub_sweep.subscription_id, through).await
        {
            tracing::warn!(
                subscription = %sub_sweep.subscription_id,
                %error,
                "MCP Events cursor advance pending"
            );
        }
    }
}

/// Delivers one outgoing event. Returns `false` when a synchronous durable target (such as
/// the Slack thread list or chat prompts) failed transiently so its observation and cursor
/// stay uncommitted for the next sweep.
async fn deliver_event(
    state: &AppState,
    sender: &Sender,
    event: Outgoing,
    list_cache: &mut crate::chat::thread_list::SweepCache,
) -> bool {
    // The thread-list mirror has its own subscription (`chat-thread-list`).
    // Routing only it to `thread_list::project` stops per-member DM/webhook
    // subscriptions from re-projecting actor-personalized copies of the same
    // event (e.g. both "Asked a teammate" and "Needs your answer").
    if event.subscription.origin == super::thread_list_feed::ORIGIN {
        if let Err(error) =
            crate::chat::thread_list::project_with_cache(state, &event.body, list_cache).await
        {
            tracing::warn!(%error, "thread list did not get the bridge event; will retry next sweep");
            return false;
        }
        return true;
    }
    if let Err(error) = crate::chat::worker::post_bridge_event(state, &event.body).await {
        tracing::warn!(%error, "origin thread did not get the bridge event");
    }
    // A chat subscription has no webhook: the chat core records a prompt and
    // its worker posts it.
    if event.subscription.origin == super::chat::ORIGIN {
        match crate::chat::prompts::record(state, &event.subscription, &event.body).await {
            Ok(true) => messages_delivered(&state.pool, &event.subscription, &event.body).await,
            // Home only: no direct message goes out, so a teammate's message is not delivered
            // yet and the member's agent still counts it at session start.
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(%error, "chat prompt not recorded; will retry next sweep");
                return false;
            }
        }
        // The member's Slack Home shows the same work: redraw it if they opened it.
        crate::chat::slack::views::home_changed(state, event.subscription.grant_id).await;
        return true;
    }
    // Chat already recorded. Every other origin is masked by this connection's profile.
    match super::updates::allows(&state.pool, event.subscription.grant_id, &event.body).await {
        Ok(true) => {}
        Ok(false) => return true,
        // A profile that cannot be read never drops an event: it is sent.
        Err(error) => {
            tracing::warn!(%error, "notification profile not read; event sent unfiltered");
        }
    }
    // Project-wide `thread.updated` source-change steps are scoped by stake (with one first
    // `submitted` for approvers) and deduplicated against `thread.activity`. Returning `true`
    // lets `deliver_and_commit` advance the observation and cursor so nothing replays.
    match source_step_allows(&state.pool, &event).await {
        Ok(true) => {}
        Ok(false) => return true,
        Err(error) => {
            tracing::warn!(%error, "source-change scope not read; event sent unfiltered");
        }
    }
    // A receiver that takes batches hears a burst as one call (`super::batch`).
    if event.subscription.batch {
        super::batch::hold(state.pool.clone(), sender.clone(), event);
        return true;
    }
    studio_core::db_pool::spawn(
        "event delivery",
        send(
            state.pool.clone(),
            sender.clone(),
            vec![event.subscription],
            event.id,
            event.body,
        ),
    );
    true
}

/// Whether a `thread.updated` outgoing event should be delivered after stake scoping and
/// `thread.activity` deduplication. Non-`thread.updated` events, single-thread subscriptions,
/// and non-source-change steps return `Ok(true)` without touching the database.
pub(super) async fn source_step_allows(pool: &sqlx::PgPool, event: &Outgoing) -> AppResult<bool> {
    if event.subscription.event != THREAD_UPDATED {
        return Ok(true);
    }
    let only = event.subscription.arguments["threadId"]
        .as_str()
        .is_some_and(|id| !id.is_empty());
    if only {
        return Ok(true);
    }
    let Ok(parsed) = serde_json::from_str::<Value>(&event.body) else {
        return Ok(true);
    };
    let data = &parsed["data"];
    let change = data["change"].as_str().unwrap_or_default();
    if !is_source_step(change) {
        return Ok(true);
    }
    let Some(thread_id) = data["threadId"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
    else {
        return Ok(true);
    };
    let Some((org_id, viewer)): Option<(Uuid, Uuid)> =
        sqlx::query_as("SELECT org_id, actor_id FROM agent_connections WHERE id = $1")
            .bind(event.subscription.grant_id)
            .fetch_optional(pool)
            .await?
    else {
        return Ok(true);
    };
    let source_change = &data["sourceChange"];
    let follows: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM thread_subscriptions WHERE thread_id = $1 AND member_id = $2 AND subscribed)",
    )
    .bind(thread_id)
    .bind(viewer)
    .fetch_one(pool)
    .await?;
    let check_dedup =
        change == "merged" || (change == "submitted" && source_change["forReviewer"] != true);
    let hears_entry = if check_dedup {
        hears_activity_entry(
            pool,
            event.subscription.grant_id,
            org_id,
            viewer,
            thread_id,
            change,
            source_change,
        )
        .await?
    } else {
        false
    };
    Ok(source_step_reaches(
        change,
        source_change,
        viewer,
        only,
        follows,
        event.first_submitted,
        hears_entry,
    ))
}

/// Whether this connection holds a live `thread.activity` subscription covering `thread_id`
/// AND the member is sent a matching `thread_activity` `change` entry under the same rules as
/// [`crate::thread_conversation::changed`].
async fn hears_activity_entry(
    pool: &sqlx::PgPool,
    grant_id: Uuid,
    org_id: Uuid,
    viewer: Uuid,
    thread_id: Uuid,
    change: &str,
    source_change: &Value,
) -> AppResult<bool> {
    let Some(change_id) = source_change["id"].as_str().filter(|id| !id.is_empty()) else {
        return Ok(false);
    };
    let has_activity_sub: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM mcp_event_subscriptions \
         WHERE grant_id = $1 AND event = $2 \
           AND (expires_at IS NULL OR expires_at > now()) \
           AND (arguments->>'threadId' IS NULL OR arguments->>'threadId' = $3))",
    )
    .bind(grant_id)
    .bind(THREAD_ACTIVITY)
    .bind(thread_id.to_string())
    .fetch_one(pool)
    .await?;
    if !has_activity_sub {
        return Ok(false);
    }
    match change {
        "merged" => Ok(sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM thread_activity e \
             WHERE e.org_id = $1 AND e.thread_id = $2 \
               AND e.kind = 'change' AND e.subject_kind = 'change' AND e.subject_id = $3 \
               AND e.data->>'state' = 'merged' \
               AND ($4 = ANY(e.addressed) OR EXISTS( \
                   SELECT 1 FROM thread_subscriptions s \
                   WHERE s.thread_id = e.thread_id AND s.member_id = $4 \
                     AND s.subscribed AND s.updated_at <= e.created_at)))",
        )
        .bind(org_id)
        .bind(thread_id)
        .bind(change_id)
        .bind(viewer)
        .fetch_one(pool)
        .await?),
        "submitted" => {
            let head_sha = source_change["headSha"]
                .as_str()
                .filter(|head| !head.is_empty());
            Ok(sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM thread_activity e \
                 WHERE e.org_id = $1 AND e.thread_id = $2 \
                   AND e.kind = 'change' AND e.subject_kind = 'change' AND e.subject_id = $3 \
                   AND e.data->>'state' IN ('raised', 'updated') \
                   AND ($5::text IS NULL OR e.data->>'headSha' IS NULL OR e.data->>'headSha' = $5) \
                   AND e.actor_id IS DISTINCT FROM $4 \
                   AND ($4 = ANY(e.addressed) OR EXISTS( \
                       SELECT 1 FROM thread_subscriptions s \
                       WHERE s.thread_id = e.thread_id AND s.member_id = $4 \
                         AND s.subscribed AND s.updated_at <= e.created_at)))",
            )
            .bind(org_id)
            .bind(thread_id)
            .bind(change_id)
            .bind(viewer)
            .bind(head_sha)
            .fetch_one(pool)
            .await?)
        }
        _ => Ok(false),
    }
}

/// Observe one grant's subscriptions under its revocation guard, as a tool call would run.
async fn sweep_grant(
    state: &AppState,
    grant_id: Uuid,
    subscriptions: &[Subscription],
    now: DateTime<Utc>,
) -> AppResult<Vec<SubscriptionSweep>> {
    let guard = agent_access::operation_guard(state, grant_id).await?;
    let grant = match agent_access::home_grant(state, grant_id).await {
        Ok(grant) => grant,
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => {
            guard.commit().await?;
            // A revoked or expired connection's subscriptions end with it. An archived home
            // project can be restored, so its connections' subscriptions wait for that.
            if !agent_access::home_archived(&state.pool, grant_id).await? {
                store::remove_grant(&state.pool, grant_id).await?;
            }
            return Ok(Vec::new());
        }
        Err(error) => return Err(error),
    };
    if grant.client_id == crate::chat::thread_list::LIST_FEED_CLIENT {
        super::thread_list_feed::sync_connection_projects(&state.pool, &[grant_id]).await?;
    }
    let covered = agent_access::covering(&state.pool, grant_id).await?;
    let mut scopes = Scopes::new(state, &grant, covered);
    let mut sweeps = Vec::with_capacity(subscriptions.len());
    for subscription in subscriptions {
        let observed = match subscription.event.as_str() {
            DISCOVERY_UPDATED => observe::<InvocationKey>(&mut scopes, subscription, now).await,
            THREAD_UPDATED => observe::<ThreadKey>(&mut scopes, subscription, now).await,
            DECISION_REQUESTED => observe::<DecisionKey>(&mut scopes, subscription, now).await,
            MESSAGE_UPDATED => observe::<MessageKey>(&mut scopes, subscription, now).await,
            THREAD_ACTIVITY => observe::<ActivityKey>(&mut scopes, subscription, now).await,
            _ => continue,
        };
        match observed {
            Ok(sub_sweep) => sweeps.push(sub_sweep),
            Err(error) => {
                tracing::warn!(subscription = %subscription.id, %error, "MCP Events observation pending");
            }
        }
    }
    guard.commit().await?;
    Ok(sweeps)
}

/// One event as a receiver reads it: the Standard Webhooks body every delivery sends.
fn event_body(id: &str, name: &str, at: DateTime<Utc>, data: &Value) -> String {
    json!({
        "eventId": id,
        "name": name,
        "timestamp": at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "data": data,
        "cursor": null,
    })
    .to_string()
}

/// What a direct `thread.activity` delivery came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Direct {
    /// The receiver was called; only `Delivery::Delivered` means it accepted the event.
    Sent(Delivery),
    /// The subscription expired or was removed, its connection was revoked, or it no longer
    /// reads the entry.
    NoReceiver,
    /// The connection's notification profile does not take this entry.
    Filtered,
}

/// Delivers one `thread.activity` entry to one subscription now, as a sweep would: the same
/// read under the connection's revocation guard, the same payload, event ID and signature,
/// and the same outcome record. The caller recorded the entry as observed in the transaction
/// that wrote it, so no sweep sends it again. `sender`'s retry waits bound the wait.
pub async fn deliver_activity_now(
    state: &AppState,
    sender: &Sender,
    subscription: &str,
    project: Uuid,
    entry: Uuid,
) -> AppResult<Direct> {
    let Some(subscription) = store::by_id(&state.pool, subscription).await? else {
        return Ok(Direct::NoReceiver);
    };
    let guard = agent_access::operation_guard(state, subscription.grant_id).await?;
    let grant = match agent_access::home_grant(state, subscription.grant_id).await {
        Ok(grant) => grant,
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => {
            guard.commit().await?;
            return Ok(Direct::NoReceiver);
        }
        Err(error) => return Err(error),
    };
    let covered = agent_access::covering(&state.pool, grant.id).await?;
    let mut scopes = Scopes::new(state, &grant, covered);
    let event = match scopes.scope(project).await? {
        Some(scope) => activity_event(scope, &subscription, entry).await?,
        None => None,
    };
    guard.commit().await?;
    let Some(event) = event else {
        return Ok(Direct::NoReceiver);
    };
    match super::updates::allows(&state.pool, subscription.grant_id, &event.body).await {
        Ok(true) => {}
        Ok(false) => return Ok(Direct::Filtered),
        // A profile that cannot be read never drops an event: it is sent.
        Err(error) => {
            tracing::warn!(%error, "notification profile not read; event sent unfiltered");
        }
    }
    if let Err(error) = crate::chat::worker::post_bridge_event(state, &event.body).await {
        tracing::warn!(%error, "origin thread did not get the bridge event");
    }
    let outcome = send(
        state.pool.clone(),
        sender.clone(),
        vec![event.subscription],
        event.id,
        event.body,
    )
    .await;
    Ok(Direct::Sent(outcome))
}

/// The event a sweep would send this subscription for a new entry: `threads.entry` read under
/// the project's grant, then the payload `observe` builds for its first observation.
async fn activity_event(
    scope: &Scope,
    subscription: &Subscription,
    entry: Uuid,
) -> AppResult<Option<Outgoing>> {
    let read = external_agents::execute(
        &scope.state,
        &scope.grant,
        "threads.entry",
        &json!({ "entryId": entry }),
    )
    .await;
    let status = match read {
        Ok(status) => status,
        Err(AppError::NotFound | AppError::Forbidden) => return Ok(None),
        Err(error) => return Err(error),
    };
    let at: DateTime<Utc> =
        sqlx::query_scalar("SELECT created_at FROM thread_activity WHERE id=$1")
            .bind(entry)
            .fetch_one(&scope.state.pool)
            .await?;
    let observed = ActivityKey::of(&status);
    let Some((change, _, mut data)) =
        <ActivityKey as Observed>::events(None, &observed, &status, at)
            .into_iter()
            .next()
    else {
        return Ok(None);
    };
    let id = event_id(&subscription.id, entry, 1, change);
    data["project"] = scope.project.clone();
    describe(&subscription.event, change, &mut data, scope.grant.actor_id);
    if let Some(thread) = data["threadId"].as_str() {
        data["studioUrl"] = json!(format!(
            "{}/threads/{thread}",
            scope.state.config.public_origin.trim_end_matches('/')
        ));
    }
    finish_summary(&mut data);
    Ok(Some(Outgoing {
        subscription: subscription.clone(),
        body: event_body(&id, &subscription.event, at, &data),
        id,
        first_submitted: false,
    }))
}

/// One covered project a sweep observes in.
pub(super) struct Scope {
    /// Studio as this project's grant sees it: project-scoped authorization, as a tool call.
    state: AppState,
    /// The connection's grant acting in this project.
    grant: Grant,
    /// The project as every payload names it (`tools::project_summary`).
    project: Value,
    home: bool,
    approval: Approval,
}

impl Scope {
    fn new(state: &AppState, home: &Grant, project: &CoveredProject) -> Self {
        let grant = Grant {
            project_id: project.id,
            ..home.clone()
        };
        Self {
            state: scoped(state, &grant),
            grant,
            project: tools::project_summary(project),
            home: project.home,
            approval: Approval::Unknown,
        }
    }

    /// Marks a status read in a project other than the home project, for its recorded key.
    fn mark(&self, status: &mut Value) {
        if !self.home {
            status[OBSERVED_PROJECT] = json!(self.grant.project_id);
        }
    }

    /// Whether a recorded key is of a document in this project.
    fn holds(&self, key: &DecisionKey) -> bool {
        key.project == (!self.home).then_some(self.grant.project_id)
    }
}

/// Why a sweep skips a project: the connection no longer covers it, or its member's live
/// policy refuses it (`forbidden`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dropped {
    // Reached only by a caller that does not filter by coverage first: `MESSAGE_UPDATED` reads
    // each message through the home project, which is uncovered once it is archived.
    Uncovered,
    Forbidden,
}

impl Dropped {
    fn as_str(self) -> &'static str {
        match self {
            Dropped::Uncovered => "uncovered",
            Dropped::Forbidden => "forbidden",
        }
    }
}

/// The reason each connection last logged for skipping a project. A sweep runs every
/// [`INTERVAL`], so a skip that lasts logs when it starts or its reason changes, and once
/// when a change in the project is next read. A project lost, regained and lost again during
/// a quiet stretch (no change met in between) is not logged a second time. The map lives in
/// process memory: a restart logs each lasting skip once more, and each server instance logs
/// its own. Entries are removed on recovery, not when a grant is revoked or a project leaves
/// coverage; it is bounded by grants x projects and tiny.
static DROPPED: Repeats<(Uuid, Uuid)> = Repeats::new();

/// What a sweep logs about one project it resolved.
#[derive(Debug, PartialEq, Eq)]
enum DropLog {
    Started(Dropped),
    Cleared,
    Quiet,
}

fn drop_log(seen: &Repeats<(Uuid, Uuid)>, key: (Uuid, Uuid), dropped: Option<Dropped>) -> DropLog {
    match dropped {
        Some(dropped) if seen.failed(key, dropped.as_str()) => DropLog::Started(dropped),
        Some(_) => DropLog::Quiet,
        None if seen.recovered(&key) => DropLog::Cleared,
        None => DropLog::Quiet,
    }
}

/// The projects one grant's sweep observes in. Coverage is read once per sweep; the member's
/// live policy on a project is checked when a change in it is first met, at most once.
pub(super) struct Scopes {
    state: AppState,
    home: Grant,
    covered: Vec<CoveredProject>,
    resolved: BTreeMap<Uuid, Option<Scope>>,
}

impl Scopes {
    /// `state` is Studio unscoped, `home` the connection's grant in its home project.
    pub(super) fn new(state: &AppState, home: &Grant, covered: Vec<CoveredProject>) -> Self {
        Self {
            state: super::unscoped(state),
            home: home.clone(),
            covered,
            resolved: BTreeMap::new(),
        }
    }

    /// The projects a subscription observes: the one its arguments name, while the
    /// connection still covers it; the home project when they name only a resource; every
    /// covered project otherwise.
    fn selected(&self, arguments: &Value, resource: bool) -> Vec<Uuid> {
        let named = arguments["project"]
            .as_str()
            .map(|id| Uuid::parse_str(id).ok());
        self.covered
            .iter()
            .filter(|project| match named {
                Some(named) => named == Some(project.id),
                None => !resource || project.home,
            })
            .map(|project| project.id)
            .collect()
    }

    /// The project's scope, or `None` when the connection no longer covers it or the member
    /// can no longer read it.
    async fn scope(&mut self, project: Uuid) -> AppResult<Option<&mut Scope>> {
        if !self.resolved.contains_key(&project) {
            let scope = match self.covered.iter().find(|covered| covered.id == project) {
                None => Err(Dropped::Uncovered),
                Some(covered) => match self
                    .state
                    .authz
                    .check(self.home.actor_id, self.home.org_id, project, "read")
                    .await
                {
                    Ok(()) => Ok(Scope::new(&self.state, &self.home, covered)),
                    Err(AppError::Forbidden) => Err(Dropped::Forbidden),
                    Err(error) => return Err(error),
                },
            };
            let grant = self.home.id;
            match drop_log(&DROPPED, (grant, project), scope.as_ref().err().copied()) {
                DropLog::Started(dropped) => {
                    tracing::warn!(%project, %grant, actor = %self.home.actor_id, reason = dropped.as_str(),
                    "MCP Events skips a project the connection no longer covers or its member can no longer read; logged again when the reason changes")
                }
                DropLog::Cleared => {
                    tracing::info!(%project, %grant, actor = %self.home.actor_id, "MCP Events reads a skipped project again")
                }
                DropLog::Quiet => {}
            }
            self.resolved.insert(project, scope.ok());
        }
        Ok(self.resolved.get_mut(&project).and_then(Option::as_mut))
    }

    /// For a test: the approval check of one project has already failed this sweep.
    #[cfg(test)]
    pub(super) async fn fail_approval(&mut self, project: Uuid) -> AppResult<()> {
        if let Some(scope) = self.scope(project).await? {
            scope.approval = Approval::Failed;
        }
        Ok(())
    }
}

/// Whether the grant's member may decide proposals in one project, on their own policy: asked
/// at most once per sweep, and only when a decision subscription needs it.
pub(super) enum Approval {
    Unknown,
    Known(bool),
    /// The check failed this sweep: decision subscriptions wait for the next one.
    Failed,
}

impl Approval {
    async fn decider(&mut self, state: &AppState, grant: &Grant) -> Option<bool> {
        if matches!(self, Approval::Unknown) {
            *self = match acceptance::member_may(state, grant, "approve").await {
                Ok(member) => Approval::Known(member.is_some()),
                Err(error) => {
                    tracing::warn!(grant = %grant.id, project = %grant.project_id, %error, "MCP Events approval check pending; decision subscriptions wait");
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

/// Session changes and silence deadlines can bring an old conversation back into the
/// sweep. A subscription (including a re-saved webhook) may never have seen that turn.
/// A cancellation can precede its stop confirmation or have no transcript at all.
/// Use the recorded cancellation time for it and the transcript for answers and turn failures.
async fn historical_outcome(
    pool: &sqlx::PgPool,
    resource: Uuid,
    change: &str,
    data: &Value,
    since: DateTime<Utc>,
) -> AppResult<bool> {
    let query = match change {
        "cancelled" => {
            "SELECT cancelled_at FROM conversation_ask_cancellations \
             WHERE conversation_id=$1 ORDER BY cancelled_at DESC LIMIT 1"
        }
        // Liveness failures can be new precisely because nothing was recorded.
        "failed" if !data["error"]["failure"].is_object() => return Ok(false),
        "completed" | "failed" => {
            "SELECT recorded_at FROM conversation_events WHERE conversation_id=$1 \
             ORDER BY generation DESC,harness_index DESC LIMIT 1"
        }
        _ => return Ok(false),
    };
    let outcome_at: Option<DateTime<Utc>> = sqlx::query_scalar(query)
        .bind(resource)
        .fetch_optional(pool)
        .await?;
    Ok(outcome_at.is_some_and(|at| at < since))
}

/// One changed resource: its project, when it changed, and its status when it is already read.
type Changed = (Uuid, Uuid, DateTime<Utc>, Option<Value>);

pub(super) async fn observe<K: Observed>(
    scopes: &mut Scopes,
    subscription: &Subscription,
    now: DateTime<Utc>,
) -> AppResult<SubscriptionSweep> {
    let Some(offer) = OFFERS.iter().find(|o| o.name == subscription.event) else {
        return Ok(SubscriptionSweep {
            subscription_id: subscription.id.clone(),
            deliveries: Vec::new(),
            observed_through: None,
        });
    };
    let only = subscription.arguments[offer.argument]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok());
    let projects = scopes.selected(&subscription.arguments, only.is_some());
    let since = subscription.observed_through - OVERLAP;
    let pool = scopes.state.pool.clone();
    let mut complete = true;
    let (changed, through): (Vec<Changed>, _) = match offer.name {
        DISCOVERY_UPDATED => paged(
            store::changed_invocations(
                &pool,
                &scopes.home,
                &projects,
                only,
                since,
                subscription.origin == super::chat::ORIGIN,
            )
            .await?,
            now,
        ),
        THREAD_UPDATED => {
            let mut changed = store::changed_threads(
                &pool,
                &scopes.home,
                &projects,
                only,
                since,
                subscription.origin == super::chat::ORIGIN
                    || subscription.origin == super::thread_list_feed::ORIGIN,
            )
            .await?;
            // A rename or local-session join is not team work. Only the list mirror hears it;
            // other subscribers keep the delivery events they already had.
            if subscription.origin == super::thread_list_feed::ORIGIN {
                let titles = store::changed_thread_titles(
                    &pool,
                    &scopes.home,
                    &projects,
                    only,
                    since,
                    &subscription.id,
                )
                .await?;
                changed = merge_changed(changed, titles);
                let joins = store::changed_thread_joins(
                    &pool,
                    &scopes.home,
                    &projects,
                    only,
                    since,
                    &subscription.id,
                )
                .await?;
                changed = merge_changed(changed, joins);
            }
            paged(changed, now)
        }
        // A message is for its member, not a project: the connection hears messages sent in
        // any project its member reads, and reads each through its home project.
        MESSAGE_UPDATED => paged(
            crate::team_messages::changed(
                &pool,
                &scopes.home,
                only,
                since,
                store::CHANGED_LIMIT as i64,
            )
            .await?,
            now,
        ),
        // Entries on threads the member follows, or addressed to them; of their own, only
        // outcomes and the comments meant for their agent.
        THREAD_ACTIVITY => paged(
            if subscription.origin == super::thread_list_feed::ORIGIN {
                crate::thread_conversation::changed_for_mirror(
                    &pool,
                    scopes.home.org_id,
                    &projects,
                    only,
                    since,
                    store::CHANGED_LIMIT as i64,
                )
                .await?
            } else {
                crate::thread_conversation::changed(
                    &pool,
                    scopes.home.org_id,
                    scopes.home.actor_id,
                    &projects,
                    only,
                    since,
                    store::CHANGED_LIMIT as i64,
                    // The member's own comments meant for their agent reach an agent
                    // connection, never their chat direct messages.
                    (subscription.origin != super::chat::ORIGIN)
                        .then_some((subscription.grant_id, subscription.id.as_str())),
                )
                .await?
            }
            .into_iter()
            .collect(),
            now,
        ),
        DECISION_REQUESTED => {
            let projects = start_from(scopes, subscription, projects, only, &mut complete).await?;
            let mut changed = Vec::new();
            for (project, moved) in store::knowledge_moved(&pool, &projects, since).await? {
                let statuses = match scopes.scope(project).await {
                    Ok(Some(scope)) => decision_statuses(scope, subscription, only).await,
                    Ok(None) => continue,
                    Err(error) => Err(error),
                };
                match statuses {
                    Ok(Some(statuses)) => changed.extend(
                        statuses
                            .into_iter()
                            .map(|(id, status)| (project, id, moved, Some(status))),
                    ),
                    // The approval check failed: this project waits for the next sweep.
                    Ok(None) => complete = false,
                    Err(error) => {
                        tracing::warn!(subscription = %subscription.id, %project, %error, "MCP Events decision read pending");
                        complete = false;
                    }
                }
            }
            (changed, now)
        }
        _ => {
            return Ok(SubscriptionSweep {
                subscription_id: subscription.id.clone(),
                deliveries: Vec::new(),
                observed_through: None,
            });
        }
    };
    let cards = matches!(offer.name, DECISION_REQUESTED | MESSAGE_UPDATED)
        && !changed.is_empty()
        && mcp_apps::enabled(&scopes.state, &scopes.home)
            .await
            .is_some_and(|host| mcp_apps::cards(&host));
    let origin = scopes.state.config.origin().to_owned();
    let public_origin = scopes.state.config.public_origin.clone();
    let mut deliveries = Vec::new();
    // Messages that waited for the member before this subscription existed, per project:
    // one goes out as itself, several as one catch-up event.
    let mut waited: BTreeMap<Uuid, Vec<(Uuid, String, Outgoing, Value)>> = BTreeMap::new();
    for (project, resource, at, read) in changed {
        let scope = match scopes.scope(project).await {
            Ok(Some(scope)) => scope,
            // No longer covered or readable: nothing of it is reported.
            Ok(None) => continue,
            Err(error) => {
                tracing::warn!(%resource, %project, %error, "MCP Events project check pending");
                complete = false;
                continue;
            }
        };
        let (state, grant) = (&scope.state, &scope.grant);
        let mut status = match read {
            Some(status) => status,
            // The read tool's own operation: its authorization and status reducer, every time.
            // Discovery sweeps read Studio's stored transcript without contacting the harness or
            // touching workspace activity (`transcripts::sync_due` owns live copying).
            None => {
                let read = if offer.name == DISCOVERY_UPDATED {
                    external_agents::sweep_discovery(
                        state,
                        grant,
                        resource,
                        subscription.origin == super::chat::ORIGIN,
                    )
                    .await
                } else {
                    let args = json!({ offer.args_key: resource });
                    external_agents::execute(state, grant, offer.operation, &args).await
                };
                match read {
                    Ok(status) => status,
                    Err(AppError::NotFound | AppError::Forbidden) => continue,
                    // A starting workspace is retried next sweep; it is not a platform error.
                    Err(error) if crate::team_work::workspace::is_starting(&error) => {
                        tracing::debug!(%resource, %error, "MCP Events status read pending");
                        complete = false;
                        continue;
                    }
                    Err(error) => {
                        tracing::warn!(%resource, %error, "MCP Events status read pending");
                        complete = false;
                        continue;
                    }
                }
            }
        };
        // A message from before the subscription existed is news only while it still waits
        // for the member and never reached a client of theirs: one already answered or
        // delivered, or an acknowledgement, is history.
        if offer.name == MESSAGE_UPDATED
            && at < subscription.created_at
            && (status["yourState"] != "pending" || !status["deliveredAt"].is_null())
        {
            continue;
        }
        // A proposal brought to a thread is asked of its decider by `decision.requested`: a
        // member that connection asks hears of it once, as that ask.
        if offer.name == THREAD_ACTIVITY
            && status["kind"] == "proposal"
            && asks_by_name_on_thread(&status, grant)
            && scope.approval.decider(state, grant).await == Some(true)
            && hears_decisions(&pool, subscription).await?
        {
            continue;
        }
        // A thread's payload carries the preview links its read tool gives.
        if offer.name == THREAD_UPDATED {
            links::annotate(offer.operation, &mut status, &origin, grant.project_id);
            // Only chat mirrors turn the wait into a progress edit. Keep the
            // delivery agent's own progress and other subscribers unchanged.
            if (subscription.origin == super::chat::ORIGIN
                || subscription.origin == super::thread_list_feed::ORIGIN)
                && status["attention"]["waitingFor"]["sandboxQueue"] == true
            {
                status["progress"] = status["attention"]["waitingFor"]["message"].clone();
                status["sandboxQueue"] = json!(true);
            }
        }
        let mut observed = K::of(&status);
        // A thread whose change couldn't be read this time, or whose live branch still waits
        // to be brought up to date, keeps the change it last recorded: its change reads
        // neither as gone nor, next time, as news, and the thread's own events still go out.
        // The cursor moves on: a change that moves while it can't be read is shown on the
        // card and in Studio, but not announced.
        let unread = status[crate::team_work::CHANGE_UNAVAILABLE] == true;
        if offer.name == THREAD_UPDATED && (unread || change_unsettled(&status)) {
            if unread {
                tracing::warn!(%resource, "MCP Events kept a thread's last change; it couldn't be read");
            }
            let last = store::previous(&pool, &subscription.id, resource).await?;
            let key = serde_json::to_value(&observed).map_err(anyhow::Error::from)?;
            observed = serde_json::from_value(with_last_source(key, last.map(|(key, _)| key)))
                .map_err(anyhow::Error::from)?;
        }
        if progress_held(&pool, subscription, resource, &observed, &status, now).await? {
            continue;
        }
        let previous_row = store::peek(&pool, &subscription.id, resource).await?;
        let previous: Option<K> = previous_row
            .as_ref()
            .and_then(|(stored, _, _)| serde_json::from_str(stored).ok());
        observed.carry_forward(previous.as_ref());
        let list_mirror = subscription.origin == super::thread_list_feed::ORIGIN;
        let mut key = serde_json::to_string(&observed).map_err(anyhow::Error::from)?;
        let latest_joined = if list_mirror && offer.name == THREAD_UPDATED {
            key = super::thread_list_feed::with_title(&key, status["title"].as_str().unwrap_or(""));
            let latest = store::latest_thread_join(&pool, grant.org_id, resource).await?;
            key = super::thread_list_feed::with_joined(&key, latest.map(|(id, _)| id));
            latest
        } else {
            None
        };
        if previous_row
            .as_ref()
            .is_some_and(|(stored, _, _)| stored == &key)
        {
            continue;
        }
        let (previous_raw, revision, previous_observed_at) = match previous_row {
            Some((stored, rev, observed_at)) => (Some(stored), rev + 1, Some(observed_at)),
            None => (None, 1, None),
        };
        let mut delivered = false;
        let mut deferred_to_waited = false;
        let mut events = Vec::new();
        for (change, of, mut data) in K::events(previous.as_ref(), &observed, &status, since) {
            if offer.name == DISCOVERY_UPDATED
                && historical_outcome(&pool, resource, change, &data, subscription.created_at)
                    .await?
            {
                continue;
            }
            if offer.name == THREAD_UPDATED
                && change == "started"
                && !list_mirror
                && only.is_none()
                && crate::signal_discovery::is_initial_auto_start(&pool, resource).await?
            {
                continue;
            }
            let id = if of.is_empty() {
                event_id(&subscription.id, resource, revision, change)
            } else {
                event_id(
                    &subscription.id,
                    resource,
                    revision,
                    &format!("{change}:{of}"),
                )
            };
            // Every path in the payload is relative to this project: `project.path` goes
            // before it, except in the connection's home project, where no prefix is needed.
            data["project"] = scope.project.clone();
            if list_mirror {
                super::thread_list_feed::describe_mirror(&subscription.event, change, &mut data);
            } else {
                describe(&subscription.event, change, &mut data, grant.actor_id);
            }
            if cards && !list_mirror {
                with_card(&subscription.event, &mut data);
            }
            if !list_mirror {
                if offer.name == THREAD_UPDATED {
                    data["studioUrl"] = json!(format!(
                        "{}/threads/{resource}",
                        public_origin.trim_end_matches('/')
                    ));
                } else if offer.name == THREAD_ACTIVITY
                    && let Some(thread) = data["threadId"].as_str()
                {
                    data["studioUrl"] = json!(format!(
                        "{}/threads/{thread}",
                        public_origin.trim_end_matches('/')
                    ));
                } else if offer.name == DECISION_REQUESTED && data["standing"] != GONE {
                    decision_details(
                        state,
                        grant,
                        resource,
                        &status,
                        &mut data,
                        subscription.origin == super::chat::ORIGIN && change == "requested",
                    )
                    .await?;
                }
                finish_summary(&mut data);
            }
            let first_submitted = offer.name == THREAD_UPDATED
                && change == "submitted"
                && K::is_first_submitted(
                    previous.as_ref(),
                    data["sourceChange"]["id"].as_str().unwrap_or_default(),
                );
            let body = event_body(&id, &subscription.event, at, &data);
            let event = Outgoing {
                subscription: subscription.clone(),
                id,
                body,
                first_submitted,
            };
            if offer.name == MESSAGE_UPDATED && at < subscription.created_at {
                waited
                    .entry(project)
                    .or_default()
                    .push((resource, key.clone(), event, data));
                deferred_to_waited = true;
            } else {
                events.push(event);
            }
            delivered = true;
        }
        // A title edit, local-session join, or brand-new open thread updates the list parent
        // without posting a delivery status sentence.
        if !delivered && list_mirror && offer.name == THREAD_UPDATED {
            let thread_created_at = if previous_raw.is_none() {
                store::resource_created_at(&pool, resource).await?
            } else {
                None
            };
            if let Some(change) = super::thread_list_feed::list_mirror_change(
                previous_raw.as_deref(),
                previous_observed_at,
                status["title"].as_str().unwrap_or(""),
                latest_joined,
                thread_created_at,
                subscription.created_at,
            ) {
                let mut data = thread_payload(change, &status);
                data["summary"] = json!("");
                data["project"] = scope.project.clone();
                let id = event_id(&subscription.id, resource, revision, change);
                let body = event_body(&id, &subscription.event, at, &data);
                events.push(Outgoing {
                    subscription: subscription.clone(),
                    id,
                    body,
                    first_submitted: false,
                });
            }
        }
        if !deferred_to_waited {
            deliveries.push(PendingDelivery {
                subscription_id: subscription.id.clone(),
                observations: vec![(resource, key)],
                events,
            });
        }
    }
    for (_, messages) in waited {
        // One message is told as itself. Several are one event, for a chat subscription too: the
        // member's direct message gets one summary (`chat::prompts`), not one post per old message.
        if messages.len() == 1 {
            if let Some((resource, key, event, _)) = messages.into_iter().next() {
                deliveries.push(PendingDelivery {
                    subscription_id: subscription.id.clone(),
                    observations: vec![(resource, key)],
                    events: vec![event],
                });
            }
            continue;
        }
        let first = &messages[0].2.id;
        let id = event_id(&subscription.id, Uuid::nil(), 1, first);
        let items: Vec<Value> = messages
            .iter()
            .map(|(_, _, _, data)| data.clone())
            .collect();
        let observations: Vec<(Uuid, String)> = messages
            .into_iter()
            .map(|(resource, key, _, _)| (resource, key))
            .collect();
        let mut data = message::digest(&items, now);
        data["project"] = items[0]["project"].clone();
        let body = event_body(&id, &subscription.event, now, &data);
        deliveries.push(PendingDelivery {
            subscription_id: subscription.id.clone(),
            observations,
            events: vec![Outgoing {
                subscription: subscription.clone(),
                id,
                body,
                first_submitted: false,
            }],
        });
    }
    Ok(SubscriptionSweep {
        subscription_id: subscription.id.clone(),
        deliveries,
        observed_through: complete.then_some(through),
    })
}

/// Read the current proposal as the person who received a previous card. A new
/// notification requires a named decider, but refreshing their existing card only
/// requires that the current proposal still lets them decide.
pub(crate) async fn current_chat_proposal(
    state: &AppState,
    grant: &Grant,
    resource: Uuid,
) -> AppResult<Option<Value>> {
    let mut status = document(state, grant, resource).await?;
    if status["document"]["standing"] != "proposed"
        || !named(&status, grant)
        || acceptance::member_may(state, grant, "approve")
            .await?
            .is_none()
    {
        return Ok(None);
    }
    status["decider"] = json!(true);
    status["awaited"] = json!(asks_by_name(&status, grant));
    let mut data = decision_payload("requested", &status);
    describe(DECISION_REQUESTED, "requested", &mut data, grant.actor_id);
    decision_details(state, grant, resource, &status, &mut data, true).await?;
    finish_summary(&mut data);
    Ok(Some(data))
}

async fn decision_details(
    state: &AppState,
    grant: &Grant,
    resource: Uuid,
    status: &Value,
    data: &mut Value,
    chat_request: bool,
) -> AppResult<()> {
    let origin = state.config.origin();
    if chat_request
        && let Some(text) = super::observe::proposal_text(&status["document"])
        && data["excerpt"] != text
        && data["title"] != text
    {
        data["proposalText"] = json!(text.chars().take(750).collect::<String>());
    }
    let thread_info = match crate::thread_conversation::document_thread_summary(
        state,
        grant.actor_id,
        grant.org_id,
        resource,
    )
    .await
    {
        Ok(info) => info,
        Err(error) => {
            tracing::debug!(%resource, %error, "decision thread lookup skipped");
            None
        }
    };
    if let Some((thread_id, thread_title)) = thread_info {
        if chat_request {
            data["build"] = knowledge_files::build::choices(
                &super::unscoped(state),
                grant.actor_id,
                grant.org_id,
                grant.project_id,
                thread_id,
            )
            .await?;
        }
        let thread_id_str = thread_id.to_string();
        data["thread"] = json!({
            "threadId": thread_id_str,
            "title": thread_title,
            "studioUrl": links::thread(origin, &thread_id_str),
        });
        if let Some(untrusted) = data["untrusted"].as_array_mut() {
            if !untrusted.iter().any(|field| field == "thread") {
                untrusted.push(json!("thread"));
            }
        } else {
            data["untrusted"] = json!(["thread"]);
        }
        data["studioUrl"] = json!(links::thread_document(
            origin,
            &thread_id_str,
            &resource.to_string()
        ));
    } else {
        data["studioUrl"] = json!(links::document(
            origin,
            grant.project_id,
            &resource.to_string()
        ));
    }
    Ok(())
}

/// The projects a `decision.requested` subscription observes this sweep, once each one it has
/// not met before is started from as a new subscription is (`seen`): a project the member
/// added to the connection later, or one a subscription made before it covered several. Its
/// proposals already waiting are recorded without delivery, so they do not arrive as a burst
/// on its next change. A project that could not be started from waits for the next sweep.
async fn start_from(
    scopes: &mut Scopes,
    subscription: &Subscription,
    projects: Vec<Uuid>,
    only: Option<Uuid>,
    complete: &mut bool,
) -> AppResult<Vec<Uuid>> {
    let pool = scopes.state.pool.clone();
    let others: Vec<Uuid> = scopes
        .covered
        .iter()
        .filter(|project| !project.home && projects.contains(&project.id))
        .map(|project| project.id)
        .collect();
    if others.is_empty() {
        return Ok(projects);
    }
    let mut waiting = Vec::new();
    for project in store::unseeded(&pool, &subscription.id, &others).await? {
        let Some(covered) = scopes.covered.iter().find(|c| c.id == project).cloned() else {
            continue;
        };
        let started = match scopes.scope(project).await {
            // Not readable now: nothing of it is observed, and it is met again when it is.
            Ok(None) => continue,
            Ok(Some(scope)) => {
                let grant = scope.grant.clone();
                seen(&scopes.state, &[(grant, covered)], only).await
            }
            Err(error) => Err(error),
        };
        let recorded = match started {
            Ok(seen) => store::record(&pool, &subscription.id, &seen.keys).await,
            Err(error) => Err(error),
        };
        if let Err(error) = recorded {
            tracing::warn!(subscription = %subscription.id, %project, %error, "MCP Events could not start from a project; it waits");
            *complete = false;
            waiting.push(project);
        }
    }
    Ok(projects
        .into_iter()
        .filter(|project| !waiting.contains(project))
        .collect())
}

/// One row per thread, oldest change first, at most [`store::CHANGED_LIMIT`].
fn merge_changed(
    mut changed: Vec<store::Changed>,
    more: Vec<store::Changed>,
) -> Vec<store::Changed> {
    changed.extend(more);
    changed.sort_by(|left, right| left.2.cmp(&right.2).then(left.1.cmp(&right.1)));
    let mut kept: Vec<store::Changed> = Vec::new();
    for item in changed {
        if let Some(existing) = kept.iter_mut().find(|(_, id, _)| *id == item.1) {
            if item.2 >= existing.2 {
                *existing = item;
            }
        } else {
            kept.push(item);
        }
    }
    kept.sort_by_key(|(_, _, at)| *at);
    kept.truncate(store::CHANGED_LIMIT);
    kept
}

/// The changed resources, each still to be read, and where the next sweep continues: `now`,
/// or after the last one read when a full page may leave later changes unread.
fn paged(changed: Vec<store::Changed>, now: DateTime<Utc>) -> (Vec<Changed>, DateTime<Utc>) {
    let through = match changed.last() {
        Some((_, _, at)) if changed.len() == store::CHANGED_LIMIT => *at + OVERLAP,
        _ => now,
    };
    (
        changed
            .into_iter()
            .map(|(project, id, at)| (project, id, at, None))
            .collect(),
        through,
    )
}

/// A thread's observed key with the change (`source`) of the key it last recorded, or none
/// when nothing was recorded: for a thread whose change couldn't be read this time.
pub(super) fn with_last_source(mut key: Value, last: Option<String>) -> Value {
    let last = last.and_then(|last| serde_json::from_str::<Value>(&last).ok());
    let source = last
        .as_ref()
        .map(|last| last["source"].clone())
        .filter(Value::is_string);
    let sources = last
        .as_ref()
        .map(|last| last["sources"].clone())
        .filter(Value::is_object);
    let seen_submissions = last
        .as_ref()
        .map(|last| last["seen_submissions"].clone())
        .filter(Value::is_array);
    if let Some(key) = key.as_object_mut() {
        match source {
            Some(source) => key.insert("source".into(), source),
            None => key.remove("source"),
        };
        match sources {
            Some(sources) => key.insert("sources".into(), sources),
            None => key.remove("sources"),
        };
        match seen_submissions {
            Some(seen) => key.insert("seen_submissions".into(), seen),
            None => key.remove("seen_submissions"),
        };
    }
    key
}

/// What a `decision.requested` subscription observes this sweep in one project whose knowledge
/// moved, by document, each status carrying the member's `decider`. Nothing while a member who
/// cannot decide has no proposal on record. Otherwise the grant's listed proposals (or its one
/// document), a read of each proposal recorded in this project and no longer listed, so a
/// decided, removed or unreadable one is seen, and a full read of each listed proposal that
/// starts waiting, for `proposedBy`. `None`: the approval check failed, so this project waits
/// for the next sweep.
///
/// A publication names no document, so each change carries when the project's knowledge last
/// moved: exact when one proposal moved, the latest movement when several did.
async fn decision_statuses(
    scope: &mut Scope,
    subscription: &Subscription,
    only: Option<Uuid>,
) -> AppResult<Option<Vec<(Uuid, Value)>>> {
    let Some(decider) = scope.approval.decider(&scope.state, &scope.grant).await else {
        return Ok(None);
    };
    let (state, grant) = (&scope.state, &scope.grant);
    // Every key this subscription recorded in this project, read once: unchanged proposals
    // are skipped here, so only a change costs a swap.
    let keys: BTreeMap<Uuid, String> = store::observations(&state.pool, &subscription.id)
        .await?
        .into_iter()
        .filter(|(_, key)| {
            // A key that no longer parses is compared in the home project, as before.
            serde_json::from_str::<DecisionKey>(key).map_or(scope.home, |key| scope.holds(&key))
        })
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
        scope.mark(status);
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
        if subscription.origin == super::chat::ORIGIN {
            status["refreshCard"] = json!(true);
            // No new request is emitted for unnamed approvers. Keep any existing
            // card current, including after the last named decider is removed.
            let now = DecisionKey::of(status);
            if now.waiting()
                && !now.awaited
                && keys
                    .get(resource)
                    .and_then(|key| serde_json::from_str::<DecisionKey>(key).ok())
                    .is_some_and(|old| now.edited_since(&old))
            {
                crate::chat::prompts::refresh_unnamed(state, grant, *resource).await?;
            }
        }
    }
    Ok(Some(statuses.into_iter().collect()))
}

/// A listed proposal's full read replaces its listed status. A failed read keeps the listed
/// status, sent without `proposedBy`, rather than hold every event of the subscription.
pub(super) fn read_in_full(status: &mut Value, read: AppResult<Value>, resource: Uuid) {
    match read {
        Ok(read) => {
            // The listing already decided this member's part in it, and its project.
            let kept = [
                ("awaited", status["awaited"].take()),
                ("decider", status["decider"].take()),
                ("proposer", status["proposer"].take()),
                (OBSERVED_PROJECT, status[OBSERVED_PROJECT].take()),
            ];
            *status = read;
            for (name, value) in kept {
                if !value.is_null() {
                    status[name] = value;
                }
            }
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

/// Whether a proposal asks this member to decide: it names no deciders (every approver),
/// names the `"team"` sentinel (case-insensitive), or names them. A proposal that names others
/// is not this member's request, so it stays quiet.
fn named(status: &Value, grant: &Grant) -> bool {
    let deciders = status["document"]["deciders"].as_array();
    deciders.is_none_or(|ids| {
        ids.is_empty()
            || ids.iter().any(|id| {
                id.as_str().is_some_and(|raw| {
                    raw.trim().eq_ignore_ascii_case("team")
                        || raw == grant.actor_id.to_string().as_str()
                })
            })
    })
}

/// Whether a proposal entry waits on this member: it names them, or names nobody, so every
/// member who may approve decides it (as [`named`] reads a document's deciders).
fn asks_by_name_on_thread(entry: &Value, grant: &Grant) -> bool {
    let me = grant.actor_id.to_string();
    entry["to"].as_array().is_none_or(|to| {
        to.is_empty()
            || to
                .iter()
                .any(|m| m["memberId"].as_str() == Some(me.as_str()))
    })
}

/// Whether this connection also hears `decision.requested`, which asks a decider directly.
async fn hears_decisions(pool: &sqlx::PgPool, subscription: &Subscription) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM mcp_event_subscriptions WHERE grant_id=$1 AND event=$2 AND (expires_at IS NULL OR expires_at>now()))",
    )
    .bind(subscription.grant_id)
    .bind(DECISION_REQUESTED)
    .fetch_one(pool)
    .await?)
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
/// connection can read now in the projects it will observe (`projects`, each the connection's
/// grant acting in one project), recorded with the subscription and without delivery, so
/// proposals already waiting do not arrive as a burst. Named participants without approval
/// are tracked for outcomes, but are never asked to approve. `state` is Studio unscoped.
pub(super) async fn seen(
    state: &AppState,
    projects: &[(Grant, CoveredProject)],
    only: Option<Uuid>,
) -> AppResult<store::Seen> {
    let mut seen = store::Seen::default();
    for (grant, project) in projects {
        if !project.home {
            seen.keys.push((project.id, store::SEEDED.to_owned()));
        }
        // Nothing published yet: nothing to list, and no object storage to ask.
        if knowledge_files::head(state, grant.project_id)
            .await?
            .is_none()
        {
            continue;
        }
        let scope = Scope::new(&super::unscoped(state), grant, project);
        let can_approve = acceptance::member_may(state, grant, "approve")
            .await?
            .is_some();
        for (resource, mut status) in current(&scope.state, grant, only).await? {
            status["decider"] = json!(can_approve && named(&status, grant));
            status["awaited"] = json!(asks_by_name(&status, grant));
            status["proposer"] = json!(proposed_by(&status, grant));
            scope.mark(&mut status);
            // Asked of this member by name: sent once the subscription exists, not recorded.
            if asks_by_name(&status, grant) && DecisionKey::of(&status).waiting() {
                seen.owed = true;
                continue;
            }
            let key =
                serde_json::to_string(&DecisionKey::of(&status)).map_err(anyhow::Error::from)?;
            seen.keys.push((resource, key));
        }
    }
    Ok(seen)
}

/// The projects a subscription made now observes, each with the connection's grant acting in
/// it: the one `named`; the grant's own project when the subscription names only a resource;
/// every project the connection covers and its member can read otherwise.
pub(super) async fn observed_projects(
    state: &AppState,
    grant: &Grant,
    named: Option<&(Grant, CoveredProject)>,
    resource: bool,
) -> AppResult<Vec<(Grant, CoveredProject)>> {
    if let Some(named) = named {
        return Ok(vec![named.clone()]);
    }
    Ok(
        agent_access::covered_projects(&super::unscoped(state), grant)
            .await?
            .into_iter()
            .filter(|project| !resource || project.home)
            .map(|project| {
                let grant = Grant {
                    project_id: project.id,
                    ..grant.clone()
                };
                (grant, project)
            })
            .collect(),
    )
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
    pool: &sqlx::PgPool,
    subscription: &Subscription,
    resource: Uuid,
    observed: &K,
    status: &Value,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    let Some((key, at)) = store::previous(pool, &subscription.id, resource).await? else {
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

/// The teammates' messages an event delivered to `subscription`'s member reached their client:
/// `read /` no longer counts them. A failed record is logged; the delivery stands.
pub(super) async fn messages_delivered(
    pool: &sqlx::PgPool,
    subscription: &Subscription,
    body: &str,
) {
    if subscription.event != MESSAGE_UPDATED {
        return;
    }
    let messages = crate::team_messages::delivery::in_event(body);
    if let Err(error) =
        crate::team_messages::delivery::mark_for_connection(pool, subscription.grant_id, &messages)
            .await
    {
        tracing::warn!(subscription = %subscription.id, %error, "delivered messages not recorded");
    }
}

/// Send one delivery, a single event or a batch, signed as the first of `subscriptions`, the
/// subscriptions whose events it carries. Each records the outcome; 410 ends every one of them,
/// 413 drops only this delivery.
pub(super) async fn send(
    pool: sqlx::PgPool,
    sender: Sender,
    subscriptions: Vec<Subscription>,
    id: String,
    body: String,
) -> Delivery {
    let Some(subscription) = subscriptions.first() else {
        return Delivery::Failed(Failure::Refused);
    };
    let Ok(mut secret) = Secret::parse(&subscription.secret) else {
        tracing::warn!(subscription = %subscription.id, "stored webhook secret is invalid");
        return Delivery::Failed(Failure::Refused);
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
    observation.attribute(
        "mcp.event.batch",
        json!(subscriptions.len() > 1 || id.starts_with("batch_")),
    );
    let outcome = observation
        .scope(sender.deliver(&subscription.url, &id, &secret, &headers, body.as_bytes()))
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
        Delivery::Failed(failure) => Some(if failure.is_retryable() {
            format!("Not delivered after retries. {}", failure.describe())
        } else {
            format!("Not delivered. {}", failure.describe())
        }),
    };
    if outcome == Delivery::Delivered {
        // A batch may carry several subscriptions' events; each marks its own member's.
        for subscription in &subscriptions {
            messages_delivered(&pool, subscription, &body).await;
        }
    }
    for subscription in &subscriptions {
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
                tracing::warn!(subscription = %subscription.id, event = %id, "subscriber refused the event size; dropped");
            }
            Delivery::Failed(failure) => {
                tracing::warn!(
                    subscription = %subscription.id,
                    event = %id,
                    retryable = failure.is_retryable(),
                    "event undeliverable"
                );
            }
        }
    }
    outcome
}

#[cfg(test)]
mod drop_log_tests {
    use super::{DropLog, Dropped, drop_log};
    use crate::repeated_warning::Repeats;
    use uuid::Uuid;

    /// A project skipped on every sweep logs once, again when the reason changes, and once
    /// when it is read again; another connection's skip of the same project logs on its own.
    #[test]
    fn a_lasting_skip_logs_when_it_starts_changes_and_clears() {
        static SEEN: Repeats<(Uuid, Uuid)> = Repeats::new();
        let (grant, other, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let at = |grant, dropped| drop_log(&SEEN, (grant, project), dropped);
        assert_eq!(at(grant, None), DropLog::Quiet);
        assert_eq!(
            at(grant, Some(Dropped::Forbidden)),
            DropLog::Started(Dropped::Forbidden)
        );
        assert_eq!(at(grant, Some(Dropped::Forbidden)), DropLog::Quiet);
        assert_eq!(
            at(other, Some(Dropped::Forbidden)),
            DropLog::Started(Dropped::Forbidden)
        );
        assert_eq!(
            at(grant, Some(Dropped::Uncovered)),
            DropLog::Started(Dropped::Uncovered)
        );
        assert_eq!(at(grant, None), DropLog::Cleared);
        assert_eq!(at(grant, None), DropLog::Quiet);
    }
}
