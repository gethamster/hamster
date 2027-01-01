//! Chief, the agent behind Discovery asks, over System MCP. Each `create discovery` ask is one Chief conversation in the
//! team workspace sandbox, keyed by the caller's idempotency key; Studio's MCP server
//! never runs Chief itself. State is read from Studio's stored transcript (ADR 0008),
//! in the invocation shape MCP clients already understand.
use super::*;
use crate::system_mcp::links;
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::time::Duration;
use studio_core::turn_failure::TurnFailure;
use tokio::time::Instant;

mod cancel;
mod liveness;
pub(crate) use cancel::cancel as cancel_ask;
pub(crate) use liveness::{LOST_AFTER, NOT_DELIVERED, NOT_SENT, SILENT_AFTER, UNCONFIRMED};

const POLL_AFTER_MS: u64 = 2000;
/// How long a `create discovery` ask, or a read of a working ask, holds the call open for the
/// turn to settle, whether or not the client receives progress: below the 60 s tool-call
/// timeout common MCP clients use (progress does not extend it in every client), so a long
/// turn returns `working` and the client follows with `read discovery/<invocationId>`, which
/// waits again.
pub(crate) const ASK_WAIT: Duration = Duration::from_secs(50);
/// Longest a held `create discovery` ask goes without re-checking its grant and stored status
/// while the agent is quiet. Turn events re-check at once.
pub(super) const ASK_REVALIDATE: Duration = Duration::from_secs(10);
/// Events that can change what an ask reports.
const DECISIVE: [&str; 9] = [
    "message.completed",
    "session.waiting",
    "session.completed",
    "session.failed",
    "turn.failed",
    "turn.cancelled",
    "input.requested",
    "input.resolved",
    "authorization.required",
];

/// Stable operation IDs derived from the client's key; retries reuse the same run. A key
/// belongs to the project its call acts in, so the project is part of the ID: the same key
/// sent to another project starts that project's own ask.
fn operations(project: Uuid, key: &str) -> AppResult<(String, String)> {
    crate::integrations::operations::validate_operation(key)?;
    let digest = format!(
        "{:x}",
        Sha256::digest(format!("{project}:{key}").as_bytes())
    );
    let base = format!("mcp-invocation-{}", &digest[..32]);
    Ok((base.clone(), format!("{base}-start")))
}

/// The creation operation of the conversation a new ask with `key` starts in `project`.
pub(crate) fn creation_operation(project: Uuid, key: &str) -> AppResult<String> {
    operations(project, key).map(|(create, _)| create)
}

/// The ask's text, refused before anything is created when the conversation would refuse it,
/// so a refused ask leaves no conversation behind.
fn message(args: &Value) -> AppResult<String> {
    let text = args["message"]
        .as_str()
        .filter(|m| !m.trim().is_empty())
        .ok_or_else(|| AppError::Invalid("message is required.".into()))?;
    if text.len() > super::super::conversations::MESSAGE_MAX {
        return Err(AppError::Invalid(
            "Enter a message of at most 32,000 bytes.".into(),
        ));
    }
    Ok(text.to_owned())
}

/// Whether a `create discovery` call may start a new ask: no follow-up, and a key. Whether
/// its key was ever sent is `queue_ask`'s to decide, under the `chief-admit` lock.
pub(super) fn new_ask(args: &Value) -> bool {
    !args
        .get("continueInvocationId")
        .is_some_and(|v| !v.is_null())
        && args["idempotencyKey"]
            .as_str()
            .is_some_and(|key| crate::integrations::operations::validate_operation(key).is_ok())
}

/// Keeps a `new_ask` whose every delivery attempt found Chief's workspace starting:
/// Studio's Chief message dispatcher sends it once the route is up, and the ask reads
/// `working` until then. `None` when nothing was queued (`queue_ask`): the caller keeps
/// its refusal.
pub(super) async fn queue(
    state: &AppState,
    grant: &Grant,
    args: &Value,
    refused: &AppError,
) -> AppResult<Option<Value>> {
    let key = args["idempotencyKey"]
        .as_str()
        .ok_or_else(|| AppError::Invalid("idempotencyKey is required.".into()))?;
    let (create, send) = operations(grant.project_id, key)?;
    let conversation: Uuid = sqlx::query_scalar("SELECT id FROM agent_conversations WHERE org_id=$1 AND creator_id=$2 AND creation_operation=$3 AND NOT isolated")
        .bind(grant.org_id).bind(grant.actor_id).bind(&create)
        .fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    if !super::super::conversations::admission::queue_ask(
        state,
        grant.org_id,
        conversation,
        grant.actor_id,
        &send,
        grant.id,
        refused,
    )
    .await?
    {
        return Ok(None);
    }
    invocation(state, grant, conversation, Some(&send))
        .await
        .map(Some)
}

/// The caller's own invocation: a conversation it started through MCP.
async fn owned(state: &AppState, grant: &Grant, args: &Value) -> AppResult<Uuid> {
    let id = args["invocationId"]
        .as_str()
        .and_then(|v| Uuid::parse_str(v).ok())
        .ok_or_else(|| AppError::Invalid("invocationId is required.".into()))?;
    let mine: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_conversations WHERE id=$1 AND creator_id=$2 AND creation_operation LIKE 'mcp-invocation-%')")
        .bind(id)
        .bind(grant.actor_id)
        .fetch_one(&state.pool)
        .await?;
    if !mine {
        return Err(AppError::NotFound);
    }
    scoped(state, grant, id).await?;
    Ok(id)
}

/// The ask `args` names that a chat app's member follows and continues: their own, or one
/// they take part in from its shared Slack thread (`conversations::readers::steers`). `true`
/// when it is someone else's; the turn then acts with the member's own permissions. An ask
/// they do not take part in (a direct message, a channel they are not in, a web ask, or one
/// the starter only added them to read) is `NotFound`, as anyone else's ask is.
pub(crate) async fn followed(
    state: &AppState,
    grant: &Grant,
    args: &Value,
) -> AppResult<(Uuid, bool)> {
    match owned(state, grant, args).await {
        Ok(id) => return Ok((id, false)),
        Err(AppError::NotFound) if crate::chat::Provider::parse(&grant.client_id).is_some() => {}
        Err(error) => return Err(error),
    }
    let id = args["invocationId"]
        .as_str()
        .and_then(|v| Uuid::parse_str(v).ok())
        .ok_or(AppError::NotFound)?;
    // A participant may also be a private teammate recipient. Keep those answers
    // on the routed path even when this connection can follow the Slack ask.
    let shared: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_conversations c WHERE c.id=$1 AND c.org_id=$2 AND c.project_id=$3
           AND c.creation_operation LIKE 'mcp-invocation-%' AND c.thread_id IS NULL AND NOT c.isolated
           AND NOT EXISTS(SELECT 1 FROM intelligence_native_inputs q JOIN jsonb_array_elements($4) response
             ON response->>'requestId'=q.input_request_id
             WHERE q.conversation_id=c.id AND q.session_id=c.harness_session_id
               AND q.native_request->'action'->'input' ? 'teammateRouteId'))")
        .bind(id)
        .bind(grant.org_id)
        .bind(grant.project_id)
        .bind(args.get("responses").filter(|r|r.is_array()))
        .fetch_one(&state.pool)
        .await?;
    if !shared {
        return Err(AppError::NotFound);
    }
    // Only an ask the member takes part in from its shared Slack thread: a direct message,
    // a private channel they are not in or a web ask stays its starter's.
    match crate::integrations::conversations::readers::steers(
        state,
        grant.actor_id,
        grant.org_id,
        id,
        Some(grant.project_id),
    )
    .await?
    {
        Ok(()) => Ok((id, true)),
        Err(_) => Err(AppError::NotFound),
    }
}

/// The ask a cancel may stop, and the asker it is read and stopped as: the caller's own ask,
/// or, for an admin of this instance, another member's ask in the connection's project.
async fn cancellable(state: &AppState, grant: &Grant, args: &Value) -> AppResult<(Uuid, Grant)> {
    match followed(state, grant, args).await {
        Ok((id, _)) => return Ok((id, grant.clone())),
        Err(AppError::NotFound) => {}
        Err(error) => return Err(error),
    }
    let id = args["invocationId"]
        .as_str()
        .and_then(|v| Uuid::parse_str(v).ok())
        .ok_or(AppError::NotFound)?;
    let asker: Option<Uuid> = sqlx::query_scalar("SELECT creator_id FROM agent_conversations WHERE id=$1 AND org_id=$2 AND project_id=$3 AND creation_operation LIKE 'mcp-invocation-%' AND NOT isolated")
        .bind(id)
        .bind(grant.org_id)
        .bind(grant.project_id)
        .fetch_optional(&state.pool)
        .await?;
    let Some(asker) = asker else {
        return Err(AppError::NotFound);
    };
    // The member's own admin role, which the connection's project scope cannot see.
    match state
        .authz
        .across_projects()
        .check(grant.actor_id, grant.org_id, grant.org_id, "manage_org")
        .await
    {
        Ok(_) => Ok((
            id,
            Grant {
                actor_id: asker,
                ..grant.clone()
            },
        )),
        // Another member's ask stays out of sight for everyone else.
        Err(AppError::Forbidden | AppError::NotFound) => Err(AppError::NotFound),
        Err(error) => Err(error),
    }
}

/// The member's own ask started in Studio's chat, read for the chat bridge's events only: not
/// an MCP invocation, so `chief.get` still refuses it to MCP clients. Isolated and delivery
/// (`team:`) conversations are never read this way.
pub(crate) async fn studio_ask(state: &AppState, grant: &Grant, id: Uuid) -> AppResult<Value> {
    let mine: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_conversations WHERE id=$1 AND creator_id=$2 AND NOT isolated AND creation_operation NOT LIKE 'mcp-invocation-%' AND creation_operation NOT LIKE 'team:%')")
        .bind(id)
        .bind(grant.actor_id)
        .fetch_one(&state.pool)
        .await?;
    if !mine {
        return Err(AppError::NotFound);
    }
    scoped(state, grant, id).await?;
    invocation_with(state, grant, id, None, ReadMode::Stored).await
}

/// Discovery status read for `system_mcp::events::sweep`: uses Studio's stored transcript and
/// captures pending inputs from it without contacting the harness or touching workspace activity.
/// Live transcript copying is owned by `transcripts::sync_due` and `transcripts::sync_project`.
pub(crate) async fn sweep_discovery(
    state: &AppState,
    grant: &Grant,
    id: Uuid,
    include_studio_asks: bool,
) -> AppResult<Value> {
    let args = json!({"invocationId": id});
    match owned(state, grant, &args).await {
        Ok(id) => invocation_with(state, grant, id, None, ReadMode::Stored).await,
        Err(AppError::NotFound) => {
            if include_studio_asks {
                match studio_ask(state, grant, id).await {
                    Ok(status) => return Ok(status),
                    Err(AppError::NotFound) => {}
                    Err(error) => return Err(error),
                }
            }
            teammate_view(state, grant, id, true).await
        }
        Err(error) => Err(error),
    }
}

/// Each response as (request ID, answer, idempotent operation ID).
/// `scope` keys a teammate's operations by the ask too: request IDs are unique only within one
/// ask. The asker's own operations keep their existing keys.
fn answers(args: &Value, scope: Option<Uuid>) -> AppResult<Vec<(String, String, String)>> {
    let responses = args["responses"]
        .as_array()
        .filter(|r| !r.is_empty())
        .ok_or_else(|| AppError::Invalid("responses must be a non-empty array.".into()))?;
    responses
        .iter()
        .map(|response| {
            let request = response["requestId"]
                .as_str()
                .ok_or_else(|| AppError::Invalid("Each response needs a requestId.".into()))?;
            let answer = response["optionId"]
                .as_str()
                .or(response["text"].as_str())
                .ok_or_else(|| AppError::Invalid("Answer with optionId or text.".into()))?;
            let (key, prefix) = match scope {
                Some(ask) => (format!("{ask}\n{request}\n{answer}"), "mcp-teammate-answer"),
                None => (format!("{request}\n{answer}"), "mcp-answer"),
            };
            let digest = format!("{:x}", Sha256::digest(key.as_bytes()));
            Ok((
                request.to_owned(),
                answer.to_owned(),
                format!("{prefix}-{}", &digest[..32]),
            ))
        })
        .collect()
}

/// The ask a teammate's call names, when it is not their own.
fn routed(args: &Value) -> AppResult<Uuid> {
    args["invocationId"]
        .as_str()
        .and_then(|v| Uuid::parse_str(v).ok())
        .ok_or_else(|| AppError::Invalid("invocationId is required.".into()))
}

/// Someone else's ask as the teammate it asked sees it: only the questions routed to them,
/// never the ask's messages, progress or result. `NotFound` unless a live route names them.
async fn teammate_view(
    state: &AppState,
    grant: &Grant,
    id: Uuid,
    outcomes: bool,
) -> AppResult<Value> {
    let requests = if outcomes {
        crate::intelligence::presentation::stored_routed_requests(
            state,
            grant.actor_id,
            grant.project_id,
            id,
        )
        .await?
    } else {
        crate::intelligence::presentation::routed_requests(
            state,
            grant.actor_id,
            grant.project_id,
            id,
        )
        .await?
    };
    let answered = if outcomes {
        crate::intelligence::presentation::routed_outcomes(
            state,
            grant.actor_id,
            grant.project_id,
            id,
        )
        .await?
    } else {
        Vec::new()
    };
    // No private conversation status or result is disclosed by a question outcome.
    if requests.is_empty() && answered.is_empty() {
        return Err(AppError::NotFound);
    }
    let requests: serde_json::Map<String, Value> = requests
        .into_iter()
        .filter_map(|r| Some((r["requestId"].as_str()?.to_owned(), r)))
        .collect();
    Ok(json!({
        "invocationId": id,
        "status": if requests.is_empty() { "answered" } else { "input_required" },
        "teammateAsk": true,
        "inputRequests": requests,
        "answeredRequests": answered,
    }))
}

/// Most asks `read discovery/requests` lists: well above what one member answers in a day.
const WAITING_LIMIT: i64 = 50;

/// Teammates' asks that wait for this member's answer in the grant's project, each as
/// `teammate_view` shows it: only the questions routed to them. A member finds these without
/// knowing the ask's ID, with or without an event webhook.
async fn waiting(state: &AppState, grant: &Grant) -> AppResult<Value> {
    // Live, uncancelled routes naming this member, as `store::changed_invocations` selects them.
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT r.resource_id FROM intelligence_events r WHERE r.org_id=$1 AND r.producer='studio:teammate-outreach' AND r.direction='observe' AND r.kind='teammate.mcp-route' AND r.payload->>'respondentId'=$2::text AND r.payload->>'projectId'=$3::text AND (r.payload->>'expiresAt')::timestamptz>now() AND NOT EXISTS(SELECT 1 FROM intelligence_events x WHERE x.org_id=r.org_id AND x.producer=r.producer AND x.direction='observe' AND x.kind='teammate.cancelled' AND x.operation_id='teammate.cancelled:'||r.id::text) GROUP BY r.resource_id ORDER BY max(r.created_at) DESC LIMIT $4")
        .bind(grant.org_id)
        .bind(grant.actor_id)
        .bind(grant.project_id)
        .bind(WAITING_LIMIT)
        .fetch_all(&state.pool)
        .await?;
    let mut asks = Vec::new();
    for id in ids {
        // `teammate_view` re-checks the route and answers `NotFound` once nothing waits.
        match teammate_view(state, grant, id, false).await {
            Ok(ask) => asks.push(ask),
            Err(AppError::NotFound | AppError::Forbidden | AppError::Unavailable(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(json!({ "asks": asks }))
}

/// The ask's turn in the transcript: from the event that records its delivery (`ask`,
/// Eve's delivery ID) to the one that records the next delivery (`later`). `None` until the
/// agent records receiving it, so a just-sent follow-up never reports an earlier answer.
/// Transcripts without delivery IDs use the latest received message, once there are as
/// many as Studio delivered (`delivered`).
fn turn_range(
    events: &[Value],
    ask: Option<&str>,
    later: &[&str],
    delivered: usize,
) -> Option<(usize, usize)> {
    let records = |e: &Value, id: &str| {
        matches!(
            e["type"].as_str(),
            Some("message.received" | "turn.started")
        ) && e["meta"]["deliveryIds"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|v| v == id))
    };
    let tagged = events.iter().any(|e| e["meta"]["deliveryIds"].is_array());
    match ask.filter(|_| tagged) {
        Some(id) => {
            let start = events.iter().rposition(|e| records(e, id))?;
            let end = events[start + 1..]
                .iter()
                .position(|e| later.iter().any(|l| records(e, l)))
                .map_or(events.len(), |at| start + 1 + at);
            Some((start, end))
        }
        None => {
            let received = events
                .iter()
                .filter(|e| e["type"] == "message.received")
                .count();
            if received < delivered {
                return None;
            }
            let start = events
                .iter()
                .rposition(|e| e["type"] == "message.received")?;
            Some((start, events.len()))
        }
    }
}

/// Most older history pages (2 MiB each) a read loads to reach the ask's turn.
const OLDER_PAGES: usize = 16;

/// Whether `events` reach back far enough to find the ask's turn: they hold the ask's own
/// delivery ID, or, where the agent mints its IDs or stamps none, as many received messages
/// as Studio delivered (so the n-th delivery is the n-th received message).
fn reaches_ask(
    events: &[Value],
    deliveries: &liveness::Deliveries,
    ask: Option<&liveness::Delivery>,
) -> bool {
    let Some(ask) = ask else {
        return true;
    };
    let received = received_ids(events);
    if received.contains(&ask.eve.as_str()) {
        return true;
    }
    if received
        .iter()
        .any(|id| id.starts_with("eve:browser:eve:op:"))
    {
        return false;
    }
    let messages = events
        .iter()
        .filter(|e| e["type"] == "message.received")
        .count();
    received.len().max(messages) >= deliveries.accepted.len()
}

/// Delivery IDs admitted by the agent, including a turn that fails before recording its message.
fn received_ids(events: &[Value]) -> Vec<&str> {
    let mut ids = Vec::new();
    for id in events
        .iter()
        .filter(|e| {
            matches!(
                e["type"].as_str(),
                Some("message.received" | "turn.started")
            )
        })
        .flat_map(|e| e["meta"]["deliveryIds"].as_array().into_iter().flatten())
        .filter_map(Value::as_str)
    {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

/// How long a follow-up's hold lasts without renewal. Its holder renews it every third of
/// this while the start runs (`Continuing`), so a slow start keeps it and a stopped Studio's
/// hold ends within this long.
static CONTINUING_LEASE_SECONDS: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(90);
/// How long a holder renews at most. A live start is confirmed or refused well within this
/// (`CHIEF_START_CONFIRM_MIN` and the settle wait), so a start that hangs while its Studio
/// stays up gives the conversation back within this plus one lease.
static CONTINUING_RENEW_SECONDS: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(120);

/// Shortens the lease and the renewal limit for a test, until the guard is dropped.
#[cfg(test)]
pub(crate) struct ContinuingTimesForTest;

#[cfg(test)]
impl ContinuingTimesForTest {
    pub(crate) fn set(lease: u32, renew: u32) -> Self {
        CONTINUING_LEASE_SECONDS.store(lease, std::sync::atomic::Ordering::SeqCst);
        CONTINUING_RENEW_SECONDS.store(renew, std::sync::atomic::Ordering::SeqCst);
        Self
    }
}

#[cfg(test)]
impl Drop for ContinuingTimesForTest {
    fn drop(&mut self) {
        CONTINUING_LEASE_SECONDS.store(90, std::sync::atomic::Ordering::SeqCst);
        CONTINUING_RENEW_SECONDS.store(120, std::sync::atomic::Ordering::SeqCst);
    }
}

fn continuing_lease() -> f64 {
    f64::from(CONTINUING_LEASE_SECONDS.load(std::sync::atomic::Ordering::SeqCst))
}

fn continuing_renewal_limit() -> Duration {
    Duration::from_secs(u64::from(
        CONTINUING_RENEW_SECONDS.load(std::sync::atomic::Ordering::SeqCst),
    ))
}

/// A follow-up's hold on its conversation from its idle check until its message is recorded.
/// Two follow-ups with different keys (a new Slack DM and a reply in an older root, or two MCP
/// calls) would otherwise both read "finished" and both start a turn. While held it renews its
/// lease in the background; dropping it stops the renewal and releases the hold in the
/// background, so neither ever delays the turn.
pub(crate) struct Continuing {
    pool: sqlx::PgPool,
    conversation: Uuid,
    token: String,
    renewal: tokio::task::JoinHandle<()>,
}

impl Continuing {
    /// Keeps a hold this caller has just taken (`token` in `continuing_operation`).
    pub(crate) fn kept(pool: &sqlx::PgPool, conversation: Uuid, token: String) -> Self {
        let renewal = {
            let pool = pool.clone();
            let token = token.clone();
            studio_core::db_pool::spawn("follow-up hold", async move {
                let until = Instant::now() + continuing_renewal_limit();
                loop {
                    tokio::time::sleep(Duration::from_secs_f64(continuing_lease() / 3.0)).await;
                    if Instant::now() >= until {
                        tracing::warn!(%conversation, "follow-up start still running; its hold is no longer renewed");
                        return;
                    }
                    match sqlx::query("UPDATE agent_conversations SET continuing_until=now()+make_interval(secs=>$3) WHERE id=$1 AND continuing_operation=$2")
                        .bind(conversation)
                        .bind(&token)
                        .bind(continuing_lease())
                        .execute(&pool)
                        .await
                    {
                        Ok(done) if done.rows_affected() == 1 => {}
                        // Another follow-up took over after this one's delivery was recorded.
                        Ok(_) => return,
                        Err(error) => {
                            tracing::warn!(%error, %conversation, "follow-up hold not renewed; it may expire");
                        }
                    }
                }
            })
        };
        Self {
            pool: pool.clone(),
            conversation,
            token,
            renewal,
        }
    }
}

impl Drop for Continuing {
    fn drop(&mut self) {
        self.renewal.abort();
        let pool = self.pool.clone();
        let conversation = self.conversation;
        let token = std::mem::take(&mut self.token);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            // The lease ends on its own; until then a follow-up hears that the conversation is
            // busy or recovering (`continuation`).
            if let Err(error) = sqlx::query("UPDATE agent_conversations SET continuing_operation=NULL,continuing_until=NULL WHERE id=$1 AND continuing_operation=$2")
                .bind(conversation)
                .bind(&token)
                .execute(&pool)
                .await
            {
                tracing::warn!(%error, %conversation, "follow-up hold not released; it expires");
            }
        });
    }
}

/// The conversation a follow-up continues: the caller's own earlier ask, which must have
/// finished unless this key already sent the follow-up (a retry delivers it at most once).
/// A new follow-up also holds the conversation (`Continuing`) until its message is recorded.
/// The hold is taken in the same statement as the retry check, so it adds no round trip, and
/// it comes before the idle check: a second follow-up either finds the hold or finds the first
/// one's delivery and its working turn. A hold whose follow-up already has its delivery
/// recorded protects nothing more, so it passes on before its background release lands.
async fn continuation(
    state: &AppState,
    grant: &Grant,
    args: &Value,
    send: &str,
) -> AppResult<(Uuid, bool, Option<Continuing>)> {
    let (id, participant) = followed(state, grant, args).await?;
    let token = format!("{}:{send}", grant.actor_id);
    let (retried, claimed): (bool, bool) = sqlx::query_as(
        "WITH prior AS (SELECT EXISTS(SELECT 1 FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND resource_id=$4) AS retried),
         claim AS (UPDATE agent_conversations SET continuing_operation=$5,continuing_until=now()+make_interval(secs=>$6)
                   WHERE id=$4 AND NOT (SELECT retried FROM prior)
                     AND (continuing_until IS NULL OR continuing_until<now() OR continuing_operation=$5
                          OR EXISTS(SELECT 1 FROM backend_operations o WHERE o.org_id=$1
                                    AND o.actor_id=split_part(continuing_operation,':',1)::uuid
                                    AND o.operation_id=substr(continuing_operation,38) AND o.resource_id=$4))
                   RETURNING 1)
         SELECT (SELECT retried FROM prior), EXISTS(SELECT 1 FROM claim)",
    )
    .bind(grant.org_id)
    .bind(grant.actor_id)
    .bind(send)
    .bind(id)
    .bind(&token)
    .bind(continuing_lease())
    .fetch_one(&state.pool)
    .await?;
    // A second call with the same key also passes here (`continuing_operation=$5`). Its send
    // then meets the first one's reservation in `operations::begin`, which refuses a lease
    // still being dispatched, or returns the finished receipt: the message is delivered once.
    let hold = claimed.then(|| Continuing::kept(&state.pool, id, token));
    if !retried {
        if hold.is_none() {
            return Err(AppError::Conflict(
                r#"That conversation is starting another follow-up, or recovering from one that did not finish. Wait for it (read discovery/<invocationId>) and continue in a minute."#.into(),
            ));
        }
        if liveness::deliveries(state, id).await?.unconfirmed() {
            return Err(AppError::Conflict(
                "An earlier message in that conversation is not confirmed yet. Retry that ask with its own path, key and body, then continue.".into(),
            ));
        }
        // A new follow-up is execution demand, even before its fresh status preflight.
        super::super::conversations::authorized(state, grant.actor_id, id, "comment").await?;
        crate::team_work::workspace::route(state, id).await?;
        let earlier = invocation(state, grant, id, None).await?;
        if matches!(
            earlier["status"].as_str(),
            Some("working" | "input_required")
        ) {
            return Err(AppError::Conflict(
                r#"That ask has not finished. Wait for it (read discovery/<invocationId>) or answer it (update discovery/<invocationId>/requests/<requestId>) before continuing its conversation."#.into(),
            ));
        }
    }
    Ok((id, participant, hold))
}

/// Reduce one ask's turn (from `turn_range`) to an invocation status. A follow-up
/// (`continueInvocationId`) is a new turn in the same conversation. A failed turn's error is
/// its typed failure (`TurnFailure`): the message says what failed and what to do, and
/// `failure` carries the code, whether sending again can help and the error id. The event's
/// own `message` is the agent's, may be a provider's upstream text, and is never shown.
pub(super) fn status(turn: &[Value], requests: &[Value]) -> (&'static str, Option<Value>) {
    // A failed turn ends the ask even though the session stays open for the next message.
    if let Some(failed) = TurnFailure::latest(turn) {
        return ("failed", Some(failed_error(&failed)));
    }
    if !requests.is_empty() {
        return ("input_required", None);
    }
    let waiting = turn.last().is_some_and(|e| {
        e["type"] == "session.waiting" && e["data"]["wait"] == "next-user-message"
    });
    if !waiting {
        return ("working", None);
    }
    match ending(turn) {
        Some(Ending::Answered(text)) => ("completed", Some(json!(text))),
        Some(Ending::Card) => {
            let text = turn.iter().rev().find_map(written);
            (
                "completed",
                Some(json!(text.unwrap_or("The next step is yours."))),
            )
        }
        Some(Ending::Unanswered(code)) => {
            let event =
                json!({"type":"turn.failed","data":{"failure":{"code":code,"retryable":true}}});
            let failed = TurnFailure::from_event(&event).expect("a failed turn");
            ("failed", Some(failed_error(&failed)))
        }
        // It waits for a person, or for something else than its next message.
        None => match turn.iter().rev().find_map(written) {
            Some(text) => ("completed", Some(json!(text))),
            None => ("working", None),
        },
    }
}

/// How an ask's turn ended.
enum Ending<'a> {
    Answered(&'a str),
    /// It showed a card that the person can act on, and added no words: the card is the answer.
    Card,
    /// The code of the failure to report (`turn-failures.json`).
    Unanswered(&'static str),
}

/// The text of a `message.completed` event, unless it is blank.
fn written(event: &Value) -> Option<&str> {
    (event["type"] == "message.completed")
        .then(|| event["data"]["message"].as_str())
        .flatten()
        .filter(|text| !text.trim().is_empty())
}

/// How the turn of an ask that waits for its next message ended; `None` when it did not end but
/// waits for a person. The turn is read in runs, each up to a `session.waiting`: a finished task
/// can add one after the answer. A question keeps its run open, so a run counts from its last
/// answered question. The answer is the last text of a run that ended. The harness marks text
/// before a tool call `tool-calls`: that is no answer. It completes only whole texts, so a
/// `stop` text is the answer also when the turn was stopped right after it.
fn ending(turn: &[Value]) -> Option<Ending<'_>> {
    let has = |run: &[Value], kinds: &[&str]| {
        run.iter()
            .any(|e| e["type"].as_str().is_some_and(|kind| kinds.contains(&kind)))
    };
    let stopped = |run: &[Value]| has(run, &["turn.cancelled"]);
    let finished = |run: &[Value]| {
        has(run, &["turn.completed"])
            && !stopped(run)
            && !has(run, &["input.requested", "authorization.required"])
    };
    let runs: Vec<&[Value]> = turn
        .split(|e| e["type"] == "session.waiting")
        .map(|run| {
            let resolved = run.iter().rposition(|e| e["type"] == "input.resolved");
            &run[resolved.map_or(0, |at| at + 1)..]
        })
        .filter(|run| !run.is_empty())
        .collect();
    let last = runs.last()?;
    if !stopped(last) && !finished(last) {
        return None;
    }
    let answer = runs
        .iter()
        .rev()
        .filter(|run| finished(run) || stopped(run))
        .find_map(|run| {
            let mut said = run
                .iter()
                .rev()
                .filter(|e| e["type"] == "message.completed");
            if stopped(run) {
                said.next().filter(|e| e["data"]["finishReason"] == "stop")
            } else {
                said.find(|e| e["data"]["finishReason"] != "tool-calls")
            }
            .and_then(written)
        });
    let card = || {
        runs.iter()
            .any(|run| finished(run) && inline_card(run).is_some_and(|card| can_act(&card)))
    };
    Some(match answer {
        Some(text) => Ending::Answered(text),
        None if card() => Ending::Card,
        None if stopped(last) => Ending::Unanswered("turn_stopped"),
        None => Ending::Unanswered("model_reply_empty"),
    })
}

/// Whether the person can act on an inline card, such as a proposal to accept or GitHub to
/// connect. A card that only reports or links is no answer.
fn can_act(card: &Value) -> bool {
    let source = card["kind"]
        .as_str()
        .and_then(crate::cards::CardKind::parse)
        == Some(crate::cards::CardKind::Source);
    if source {
        return card["provider"] != "our_git"
            && (card["sourceReady"] == false || card["openPicker"] == true);
    }
    card["data"]["canApprove"] == true
        || card["actions"]
            .as_array()
            .is_some_and(|actions| actions.iter().any(|action| action["allowed"] == true))
}

/// The text Chief wrote before asking a question in this turn: the last non-empty
/// `message.completed` after the last `input.resolved`, so a second question never repeats an
/// earlier preface.
pub(super) fn input_preface(turn: &[Value]) -> Option<String> {
    let start = turn
        .iter()
        .rposition(|e| e["type"] == "input.resolved")
        .map_or(0, |index| index + 1);
    turn[start..]
        .iter()
        .rev()
        .filter(|e| e["type"] == "message.completed")
        .find_map(|e| {
            e["data"]["message"]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
        })
}

/// The failure of a failed ask whose turn says nothing Studio can read.
fn unknown() -> TurnFailure {
    TurnFailure::from_event(&json!({"type":"turn.failed"})).expect("a failed turn")
}

/// A failed ask's `error`: the failure's sentence with its error id, and its machine fields.
pub(super) fn failed_error(failed: &TurnFailure) -> Value {
    json!({"code":-32000,"message":failed.sentence_with_id(),"failure":failed.to_json()})
}

/// Whether the failed ask's sentence depends on who reads it or on the installation's
/// connections, so [`model_error`] must complete it.
fn needs_settings(failed: &TurnFailure) -> bool {
    failed.refused_key.is_some()
        || crate::provider_models::rate_limit_hint::link_text(failed).is_some()
}

/// The `error` of a failed ask that a change in Settings helps. A rate limit's model is named as
/// Settings names it, and `failure` has the absolute link (`settings`, `{"label","url"}`) to the
/// model choice its sentence names, so an agent can give it to the person and Slack can draw it.
/// A key the model server refused is named by its connection.
async fn model_error(
    state: &AppState,
    actor: Uuid,
    conversation: Uuid,
    mut failed: TurnFailure,
) -> Value {
    if failed.refused_key.is_some() {
        // A failed check reads as a member: an admin can always help.
        let admin = crate::auth::identity::installation_administrator(&state.pool, actor)
            .await
            .unwrap_or(false);
        let reader = crate::provider_models::refused_key::Reader { id: actor, admin };
        crate::provider_models::refused_key::name(state, Some(reader), conversation, &mut failed)
            .await;
    }
    crate::provider_models::rate_limit_hint::name_model(&mut failed).await;
    let link = crate::provider_models::rate_limit_hint::settings_link(
        state,
        actor,
        state.config.origin(),
        conversation,
        &mut failed,
    )
    .await;
    with_settings_link(failed_error(&failed), link)
}

/// `error` with the failure's Settings link, when it has one.
fn with_settings_link(mut error: Value, link: Option<Value>) -> Value {
    if let Some(link) = link {
        error["failure"]["settings"] = link;
    }
    error
}

/// Tool calls declared by one transcript event: either streaming argument deltas
/// (`action.input.appended`) or complete tool requests (`actions.requested`, which Adam emits
/// even for zero-argument tools and non-streaming providers).
fn event_tools(event: &Value) -> Vec<(&str, Option<&Value>)> {
    match event["type"].as_str() {
        Some("action.input.appended") => event["data"]["name"]
            .as_str()
            .or(event["data"]["toolName"].as_str())
            .map(|tool| vec![(tool, None)])
            .unwrap_or_default(),
        Some("actions.requested") => event["data"]["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|action| {
                let tool = if action["kind"].as_str() == Some("load-skill") {
                    "load_skill"
                } else {
                    action["toolName"].as_str().or(action["name"].as_str())?
                };
                Some((tool, action.get("input")))
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// What a working turn has done so far, so a client that gets `working` back still learns
/// the ask was accepted and is moving: completed steps and the most recent tools run.
/// Tool names are Studio's identifiers, not agent-written text.
pub(super) fn progress(turn: &[Value]) -> Value {
    let steps = turn
        .iter()
        .filter(|e| e["type"] == "step.completed")
        .count();
    let mut calls: Vec<(&str, Option<&Value>)> = Vec::new();
    for event in turn {
        for (tool, input) in event_tools(event) {
            // Avoid duplicating a tool when both `action.input.appended` and `actions.requested`
            // describe the same call; keep the input from `actions.requested`.
            if let Some(last) = calls.last_mut()
                && last.0 == tool
                && last.1.is_none()
                && input.is_some()
            {
                last.1 = input;
                continue;
            }
            calls.push((tool, input));
        }
    }
    let recent: Vec<&str> = calls
        .iter()
        .rev()
        .take(3)
        .map(|(tool, _)| *tool)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let last = calls.last().copied();
    let mut summary = match (!turn.is_empty(), last) {
        (false, _) => "Chief has your ask and is starting on it.".to_owned(),
        (true, None) => "Chief is thinking about your ask.".to_owned(),
        (true, Some((tool, input))) if steps == 0 => {
            format!("Chief is {}.", activity_for(tool, input))
        }
        (true, Some((tool, input))) => format!(
            "Chief is {}, {steps} {} in.",
            activity_for(tool, input),
            if steps == 1 { "step" } else { "steps" }
        ),
    };
    summary.push_str(&so_far(turn));
    // The plain-words activity alone, for a short status line such as Slack's working status.
    let activity = last.map(|(tool, input)| activity_for(tool, input));
    json!({"summary": summary, "stepsCompleted": steps, "recentTools": recent, "activity": activity})
}

/// What a tool the agent runs is doing, in plain words.
pub(crate) fn activity_for(tool: &str, input: Option<&Value>) -> String {
    let name = tool.trim_start_matches("system_");
    if name == "context" {
        return match input.and_then(|v| v["kind"].as_str()) {
            Some("threads") => "reading open threads".into(),
            Some("thread") => "reading thread details".into(),
            Some("project") => "checking project details".into(),
            Some("document" | "revision") => "reading a project document".into(),
            Some("events") => "checking recent activity".into(),
            _ => "checking your team's existing decisions".into(),
        };
    }
    match name {
        "orient" => "reading your project to get oriented".into(),
        "load_skill" => "reading its guide for this kind of work".into(),
        "knowledge_context" => "searching project knowledge".into(),
        "decisions_list" | "decision_record" => "checking your team's existing decisions".into(),
        "feature_context" | "knowledge_neighbors" => "reading related knowledge".into(),
        "knowledge_files" => "reading and publishing your project's knowledge".into(),
        "media_files" => "inspecting attached media".into(),
        "create_prototype" => "building an interactive prototype".into(),
        "write_file" | "edit_file" => "drafting documents".into(),
        "read_file" | "list_files" | "glob" | "grep" => "reading files".into(),
        "memory_search" | "memory_remember" | "memory_forget" => "checking team memory".into(),
        "search" => "searching your team's records".into(),
        "recent_work" => "reading your team's recent work".into(),
        "read_hit" => "reading a thread or document".into(),
        "source_changes_list" | "source_change_get" => "checking code changes".into(),
        "research_list" => "checking your project's repositories".into(),
        "research_search" => "searching your project's code".into(),
        "research_read" => "reading your project's code".into(),
        "research_fetch" | "fetch_url" => "reading a registered source".into(),
        "search_web" => "searching the web".into(),
        "source_readiness"
        | "source_repositories_list"
        | "source_repositories_select"
        | "source_repositories_new" => "checking your project's repositories".into(),
        "people_list" | "teammate_prepare" => "checking who is on your team".into(),
        "conversation_readers" => "letting a teammate open this conversation".into(),
        "terminology_check" | "vocabulary_correct" => "checking your team's terms".into(),
        "repositories_list" | "repository_checkout" => "looking at your code".into(),
        "team_question" | "ask_question" => "preparing a question for you".into(),
        "create_thread" => "starting a thread for the work".into(),
        "message_thread" => "messaging the thread".into(),
        "comment_thread" => "commenting on the thread".into(),
        "stop_thread" => "stopping the thread".into(),
        "team_status" | "pickup_comment" => "checking thread status".into(),
        "clock" => "checking the current time".into(),
        "bash" => "working in its workspace".into(),
        "signals_inspect" | "signals_investigate" => "checking your project's telemetry".into(),
        "signals_lookup_error" => "looking up an error record".into(),
        "incidents_list" | "incident_get" => "checking your project's incidents".into(),
        other => format!("using its {} tool", other.replace('_', " ")),
    }
}

/// The documents and threads the turn produced so far, as a sentence: empty when none.
fn so_far(turn: &[Value]) -> String {
    use crate::integrations::conversations::summary::{Output, outputs};
    let produced = outputs(turn);
    let titles: Vec<&str> = produced
        .iter()
        .filter_map(|o| match o {
            Output::Document { title, .. } => Some(title.as_str()),
            Output::Thread(_) => None,
        })
        .collect();
    let threads = produced.len() - titles.len();
    let mut parts = Vec::new();
    if !titles.is_empty() {
        let shown = titles
            .iter()
            .take(4)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        let more = titles.len().saturating_sub(4);
        parts.push(match (titles.len(), more) {
            (1, _) => format!("1 document ({shown})"),
            (n, 0) => format!("{n} documents ({shown})"),
            (n, more) => format!("{n} documents ({shown} and {more} more)"),
        });
    }
    match threads {
        0 => {}
        1 => parts.push("started 1 thread".into()),
        n => parts.push(format!("started {n} threads")),
    }
    match parts.as_slice() {
        [] => String::new(),
        [only] if threads > 0 && titles.is_empty() => format!(" So far it has {only}."),
        [docs] => format!(" So far it has published {docs}."),
        [docs, started] => format!(" So far it has published {docs} and {started}."),
        _ => String::new(),
    }
}

/// How long the ask has run, and how long asks like it usually take.
fn elapsed(asked_at: chrono::DateTime<chrono::Utc>, now: chrono::DateTime<chrono::Utc>) -> String {
    let minutes = (now - asked_at).num_minutes();
    let ran = match minutes {
        m if m < 1 => "under a minute".to_owned(),
        1 => "about a minute".to_owned(),
        m => format!("about {m} minutes"),
    };
    let usual = if minutes < 5 {
        "Asks like this usually take 2 to 5 minutes."
    } else {
        "This one is taking longer than most; it has not failed."
    };
    format!(" It has worked for {ran}. {usual}")
}

/// What a turn that failed had done before it stopped: its steps, its most recent tools and
/// how many delivery threads it started. A failed ask is not an ask that never ran, and a
/// client that reads only "failed" asks again and starts the work a second time.
fn stopped(turn: &[Value], origin: &str) -> (Value, Vec<Value>) {
    let mut report = progress(turn);
    let steps = report["stepsCompleted"].as_u64().unwrap_or(0);
    let started = started_threads(turn, origin);
    let threads = match started.len() {
        0 => String::new(),
        1 => " It had started 1 thread.".to_owned(),
        count => format!(" It had started {count} threads."),
    };
    report["summary"] = json!(match (
        steps,
        report["recentTools"]
            .as_array()
            .and_then(|tools| tools.last())
    ) {
        (0, _) => format!("Chief stopped before it completed a step.{threads}"),
        (_, Some(last)) => format!(
            "Chief stopped after {steps} step(s), most recently {}.{threads}",
            last.as_str().unwrap_or_default()
        ),
        _ => format!("Chief stopped after {steps} step(s).{threads}"),
    });
    (report, started)
}

/// Delivery threads a turn started, from the results of its `create_thread` calls. The IDs
/// and states are Studio's own, not agent-written text, and each link is built here from
/// Studio's origin: Chief is never left to compose one. A retry that returned a thread the
/// turn already started is the same thread, listed once with its latest state.
fn started_threads(turn: &[Value], origin: &str) -> Vec<Value> {
    let mut threads: Vec<Value> = Vec::new();
    for result in turn
        .iter()
        .filter(|e| e["type"] == "action.result")
        .map(|e| &e["data"]["result"])
        .filter(|result| result["toolName"] == "create_thread")
    {
        let Some(thread) = result["output"]["threadId"].as_str() else {
            continue;
        };
        let mut started = json!({"threadId": thread, "state": result["output"]["state"]});
        if let Some(title) = result["output"]["title"]
            .as_str()
            .map(str::trim)
            .filter(|title| !title.is_empty())
        {
            started["title"] = json!(title);
        }
        if let Ok(id) = Uuid::parse_str(thread) {
            started["studioUrl"] = json!(links::thread(origin, &id.to_string()));
        }
        match threads.iter_mut().find(|t| t["threadId"] == thread) {
            Some(earlier) => *earlier = started,
            None => threads.push(started),
        }
    }
    threads
}

/// Every thread the invocation started, each with its Studio link and the state Studio
/// observes now. Studio's own records of what the invocation started come first, in the order
/// it started them; a `create_thread` result of the turn that they do not hold follows, so a
/// thread is listed once whichever way it is known. A tool result is what the call saw, not
/// what exists: reading only it reported one thread while eight had been created.
pub(crate) async fn observed_threads(
    state: &AppState,
    org: Uuid,
    invocation: Uuid,
    turn: &[Value],
    origin: &str,
) -> AppResult<Vec<Value>> {
    let mut started = Vec::new();
    let thread_ids = crate::team_work::started_by(&state.pool, org, invocation).await?;
    let titles: std::collections::HashMap<Uuid, String> = if thread_ids.is_empty() {
        std::collections::HashMap::new()
    } else {
        sqlx::query_as::<_, (Uuid, String)>(
            "SELECT id, title FROM workspace_threads WHERE id = ANY($1)",
        )
        .bind(&thread_ids)
        .fetch_all(&state.pool)
        .await?
        .into_iter()
        .collect()
    };
    for thread in thread_ids {
        let mut entry = json!({
            "threadId": thread,
            "state": crate::team_work::observed_state(&state.pool, thread).await?,
            "studioUrl": links::thread(origin, &thread.to_string()),
        });
        if let Some(title) = titles
            .get(&thread)
            .map(|title| title.trim())
            .filter(|title| !title.is_empty())
        {
            entry["title"] = json!(title);
        }
        started.push(entry);
    }
    for reported in started_threads(turn, origin) {
        if !started
            .iter()
            .any(|s| s["threadId"] == reported["threadId"])
        {
            started.push(reported);
        }
    }
    Ok(started)
}

/// The project a completed turn's telemetry setup guide offered Set it up for, if any, and the
/// full guide when the answer was short, for a Slack reply that cannot show the button. The
/// Slack reply checks access itself.
fn telemetry_setup(turn: &[Value]) -> Option<Value> {
    turn.iter()
        .filter(|event| event["type"] == "action.result")
        .map(|event| &event["data"]["result"])
        .filter(|result| result["isError"] != true)
        .map(|result| &result["output"])
        .filter(|output| output["topic"] == "telemetry")
        .filter_map(offered_setup)
        .next_back()
}

/// The setup card one telemetry guide offers, if any.
pub(crate) fn offered_setup(guide: &Value) -> Option<Value> {
    let project = Uuid::parse_str(guide["setUp"]["projectId"].as_str()?).ok()?;
    let mut setup = json!({ "projectId": project });
    for key in ["repository", "newApplication", "another"] {
        if !guide["setUp"][key].is_null() {
            setup[key] = guide["setUp"][key].clone();
        }
    }
    if let Some(full) = crate::telemetry::full_answer_if_short(guide) {
        setup["guide"] = json!(full);
    }
    Some(setup)
}

/// The latest inline card a completed turn's tool calls produced, mirroring the web app's
/// `inlineCardOf` projection so chat providers like Slack can render matching action buttons
/// or a safe link fallback. Carries only non-secret state fields (never OAuth URLs, tokens, or
/// widget-only `_meta` keys).
fn inline_card(turn: &[Value]) -> Option<Value> {
    let mut latest: Option<(crate::cards::CardKind, Value)> = None;
    for event in turn {
        if matches!(
            event["type"].as_str(),
            Some("input.requested" | "authorization.required")
        ) {
            if latest
                .as_ref()
                .is_some_and(|(kind, _)| *kind == crate::cards::CardKind::Threads)
            {
                latest = None;
            }
            continue;
        }
        if event["type"] != "action.result" {
            continue;
        }
        let result = &event["data"]["result"];
        let tool_name = result["toolName"].as_str().unwrap_or_default();
        // A `threads` list card is a transient read-list lookup: if any subsequent non-housekeeping
        // tool call runs after it in the same turn (including an empty/silent `threads` lookup that
        // returns a raw JSON array, or an errored follow-up tool), that earlier thread list was an
        // intermediate research step and must not trail the reply.
        if latest
            .as_ref()
            .is_some_and(|(kind, _)| *kind == crate::cards::CardKind::Threads)
            && !matches!(tool_name, "clock" | "load_skill")
        {
            latest = None;
        }
        let output = &result["output"];
        if result["isError"] == true || !output.is_object() || output.get("error").is_some() {
            continue;
        }
        let declared = &output["card"];
        let raw_kind = declared["kind"].as_str().or(match tool_name {
            "source_readiness"
            | "source_repositories_list"
            | "source_repositories_select"
            | "source_repositories_new" => Some("github"),
            _ => None,
        });
        let parsed_kind = raw_kind.and_then(crate::cards::CardKind::parse);
        let Some(parsed_kind) = parsed_kind else {
            continue;
        };
        if parsed_kind == crate::cards::CardKind::Source {
            let mut card = serde_json::Map::new();
            card.insert(
                "kind".into(),
                json!(raw_kind.map(str::trim).unwrap_or("github")),
            );
            if let Some(project_id) = declared["projectId"]
                .as_str()
                .or_else(|| output["projectId"].as_str())
                .filter(|id| Uuid::parse_str(id).is_ok())
            {
                card.insert("projectId".into(), json!(project_id));
            }
            let provider = output["provider"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(provider) = provider {
                card.insert("provider".into(), json!(provider));
            }
            for key in [
                "sourceReady",
                "githubConnected",
                "mustConnectGitHub",
                "appConfigured",
                "canConfigure",
            ] {
                if let Some(val) = output[key].as_bool() {
                    card.insert(key.into(), json!(val));
                }
            }
            if provider != Some("our_git")
                && output["sourceReady"] != true
                && let Some(val) = declared["ourGitCreationAvailable"]
                    .as_bool()
                    .or_else(|| output["ourGitCreationAvailable"].as_bool())
            {
                card.insert("ourGitCreationAvailable".into(), json!(val));
            }
            if let Some(open_picker) = declared["openPicker"].as_bool() {
                card.insert("openPicker".into(), json!(open_picker));
            }
            if declared["newRepository"].is_object() {
                card.insert("newRepository".into(), json!(true));
            }
            latest = Some((parsed_kind, Value::Object(card)));
        } else if let Some(projected) =
            crate::cards::chief::sanitize_projected_card(parsed_kind, declared)
        {
            latest = Some((parsed_kind, projected));
        }
    }
    latest.map(|(_, card)| card)
}

/// Documents a turn published, from the results of its `knowledge_files` calls that published.
/// A saved draft (`published: false`) has no `publication` and is not one. One entry per
/// document, from the turn's latest publication of it, in the order the turn first published
/// them: a later revision supersedes the earlier one. The IDs, revisions and links are Studio's
/// own receipt, not agent-written text; the agent-chosen paths stay out.
fn published(turn: &[Value]) -> Vec<Value> {
    let mut documents: Vec<Value> = Vec::new();
    for event in turn.iter().filter(|e| {
        e["type"] == "action.result" && e["data"]["result"]["toolName"] == "knowledge_files"
    }) {
        let receipt = &event["data"]["result"]["output"]["publication"];
        for document in receipt["changed"].as_array().into_iter().flatten() {
            let Some(id) = document["id"].as_str() else {
                continue;
            };
            let entry = json!({
                "documentId": id,
                "revision": receipt["revision"],
                "studioUrl": document["studioUrl"],
            });
            match documents.iter_mut().find(|known| known["documentId"] == id) {
                Some(known) => *known = entry,
                None => documents.push(entry),
            }
        }
    }
    documents
}

/// Interactive prototypes created during a turn, from the results of its `create_prototype`
/// calls. IDs and URLs are validated and rebuilt from Studio's origin so Chief cannot forge
/// links. Deduplicated by `mediaId`, preserving first-seen order with the latest metadata.
pub(crate) fn created_media(turn: &[Value], origin: &str) -> Vec<Value> {
    let base = origin.trim_end_matches('/');
    let mut items: Vec<Value> = Vec::new();
    for event in turn.iter().filter(|e| {
        e["type"] == "action.result" && e["data"]["result"]["toolName"] == "create_prototype"
    }) {
        let result = &event["data"]["result"];
        if result["isError"] == true {
            continue;
        }
        let output = &result["output"];
        let Some(id_str) = output["mediaId"].as_str() else {
            continue;
        };
        let Ok(id) = Uuid::parse_str(id_str) else {
            continue;
        };
        let Some(caption) = output["caption"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let kind = output["kind"].as_str().unwrap_or("html");
        let url = format!("{base}/api/v1/media/{id}");
        let preview_url = output["previewUrl"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|_| format!("{base}/api/v1/media/{id}/preview"));
        let targets: Vec<String> = output["targets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let mut entry = json!({
            "mediaId": id.to_string(),
            "kind": kind,
            "caption": caption,
            "url": url,
        });
        if let Some(preview_url) = preview_url {
            entry["previewUrl"] = json!(preview_url);
        }
        if !targets.is_empty() {
            entry["targets"] = json!(targets);
        }
        match items
            .iter_mut()
            .find(|known| known["mediaId"] == id.to_string())
        {
            Some(known) => *known = entry,
            None => items.push(entry),
        }
    }
    items
}

/// A failed ask's fields: its error with the recovery that fits what the turn had done, what it
/// had done (`progress`), what it published, and the delivery threads it started.
fn failure(turn: &[Value], origin: &str, error: Option<Value>) -> serde_json::Map<String, Value> {
    let (report, started) = stopped(turn, origin);
    let mut fields = serde_json::Map::new();
    fields.insert("status".into(), json!("failed"));
    fields.insert(
        "error".into(),
        error.unwrap_or_else(|| failed_error(&unknown())),
    );
    fields.insert("progress".into(), report);
    fields.insert("published".into(), json!(published(turn)));
    if !started.is_empty() {
        fields.insert("startedThreads".into(), json!(started));
    }
    let fresh_try_fails = fields["error"]["failure"]["retryable"] == false;
    let recovery =
        done_recovery(&Value::Object(fields.clone()), "its turn failed").unwrap_or_else(|| {
            if fresh_try_fails {
                NOT_RETRYABLE
            } else {
                ASK_AGAIN
            }
            .to_owned()
        });
    fields["error"]["recovery"] = json!(recovery);
    fields
}

/// An ask the liveness rules declared failed (`error` from `liveness::verdict`), with what its
/// turn had published. Its own recovery stands unless the turn did work that must not be
/// repeated.
fn lost(turn: &[Value], mut error: Value) -> serde_json::Map<String, Value> {
    let mut fields = serde_json::Map::new();
    fields.insert("status".into(), json!("failed"));
    fields.insert("published".into(), json!(published(turn)));
    if let Some(recovery) = done_recovery(
        &Value::Object(fields.clone()),
        "the ask stopped before Chief answered (error.message says why)",
    ) {
        error["recovery"] = json!(recovery);
    }
    fields.insert("error".into(), error);
    fields
}

/// The recovery for a failed ask that did work that must not be repeated, decided by the one
/// predicate the `discovery.updated` event uses (`observe::worked`); `None` when it did none.
/// A saved document is named first: a new ask would save it a second time.
fn done_recovery(ask: &Value, how: &str) -> Option<String> {
    if !crate::system_mcp::events::observe::worked(ask) {
        return None;
    }
    let saved = ask["published"]
        .as_array()
        .is_some_and(|documents| !documents.is_empty());
    Some(if saved {
        format!(
            "Chief saved the documents listed in published, then {how}. Do not ask again with a new key: a new ask would save them a second time. Read each one (read knowledge/<documentId>) and tell the person where it stands. To go on with this ask, follow up in the same conversation (message discovery/<invocationId>?key=<key>)."
        )
    } else {
        CONTINUE.to_owned()
    })
}

/// For a turn that failed after Chief had worked on the ask.
const CONTINUE: &str = r#"Chief received this ask and worked on it, so do not ask again: a new ask starts the work a second time. Continue it in the same conversation (message discovery/<invocationId>?key=<key>), for example with "Continue"."#;
/// For a turn that failed before Chief did anything, where the same ask fails the same way.
const NOT_RETRYABLE: &str = r#"Chief did no work on this ask, and asking again fails the same way until the cause in error.message is fixed. Tell the person error.message as written. Ask again (create discovery?key=<key>) with a new key only after they say it is fixed."#;
/// For a turn that failed before Chief did anything.
const ASK_AGAIN: &str = r#"Chief did no work on this ask. Ask again (create discovery?key=<key>) with a new key, or follow up in the same conversation (message discovery/<invocationId>?key=<key>)."#;

/// The final reply as a result object. A caller that wants JSON asks for it in the body and
/// parses `text` itself. A Studio link in it on another origin is one the model composed, so
/// it leaves on Studio's own origin (`links::pin_origin`).
fn result(reply: Value, origin: &str) -> Value {
    let text = reply
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| reply.to_string());
    json!({ "text": links::pin_origin(&text, origin) })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadMode {
    /// Interactive read (`read discovery/<id>`): copies fresh events from the active harness,
    /// falling back to stored records only while the workspace is starting or failed to start.
    Live,
    /// Stop must remain available even if the question has no verifiable respondent.
    Cancel,
    /// Background event sweep read (`events::sweep`): reads Studio's stored transcript without
    /// contacting the harness or bumping workspace activity.
    Stored,
}

/// One ask's status. `operation` names the ask's delivery when a key is retried; otherwise
/// the conversation's latest ask is reported.
pub(crate) async fn invocation(
    state: &AppState,
    grant: &Grant,
    id: Uuid,
    operation: Option<&str>,
) -> AppResult<Value> {
    invocation_with(state, grant, id, operation, ReadMode::Live).await
}

async fn invocation_with(
    state: &AppState,
    grant: &Grant,
    id: Uuid,
    operation: Option<&str>,
    mode: ReadMode,
) -> AppResult<Value> {
    // While the workspace starts, or after its start failed, the ask is read from Studio's
    // records: an ask Studio accepted is answered, never refused. Background sweeps always read
    // Studio's stored records directly so unreachable sandboxes cannot stall sweeps or freeze
    // subscription cursors.
    let (history, starting) = match mode {
        ReadMode::Stored => (
            super::super::conversations::stored_history(state, grant.actor_id, id).await?,
            false,
        ),
        ReadMode::Live | ReadMode::Cancel => {
            match super::super::conversations::history_as(state, grant.actor_id, id).await {
                Err(error)
                    if crate::team_work::workspace::is_starting(&error)
                        || matches!(error, AppError::WorkspaceStartFailed(_)) =>
                {
                    (
                        super::super::conversations::stored_history(state, grant.actor_id, id)
                            .await?,
                        true,
                    )
                }
                history => (history?, false),
            }
        }
    };
    let mut all = history["events"].as_array().cloned().unwrap_or_default();
    let deliveries = liveness::deliveries(state, id).await?;
    let ask = deliveries.ask(operation);
    // History is the newest 2 MiB of events. A long turn outgrows that, and its start (which
    // names the ask's delivery) falls off the page; the ask then read as "starting" and was
    // called lost an hour later although Chief had answered. Read back to the ask's turn.
    let mut before = history["before"].as_str().map(str::to_owned);
    for _ in 0..OLDER_PAGES {
        let Some(cursor) = before
            .take()
            .filter(|_| !reaches_ask(&all, &deliveries, ask))
        else {
            break;
        };
        let page = super::super::conversations::transcripts::events(&state.pool, id, Some(&cursor))
            .await?;
        all = super::super::conversations::transcripts::joined(page.events, all);
        before = page.before;
    }
    let received = received_ids(&all);
    let later: Vec<String> = ask
        .map(|a| deliveries.later(a))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|d| deliveries.recorded(d, &received))
        .collect();
    let later: Vec<&str> = later.iter().map(String::as_str).collect();
    let range = match ask.map(|a| deliveries.recorded(a, &received)) {
        // The transcript names its deliveries and this one is not among them yet.
        Some(None) if !received.is_empty() => None,
        recorded => turn_range(
            &all,
            recorded.flatten().as_deref(),
            &later,
            deliveries.accepted.len(),
        ),
    };
    // The ask's turn; empty until the agent records receiving it.
    let events = range.map_or(&[][..], |(start, end)| &all[start..end]);
    let mut requests = match mode {
        ReadMode::Stored => {
            crate::intelligence::presentation::channel_requests_from_history(
                state,
                grant.actor_id,
                id,
                &history,
            )
            .await?
        }
        ReadMode::Live | ReadMode::Cancel if starting => {
            // Before its first session an ask has no questions.
            match crate::intelligence::presentation::stored_channel_requests(
                state,
                grant.actor_id,
                id,
            )
            .await
            {
                Err(AppError::Unavailable(_)) => Vec::new(),
                requests => requests?,
            }
        }
        ReadMode::Live | ReadMode::Cancel => {
            match crate::intelligence::presentation::channel_requests(state, grant.actor_id, id)
                .await
            {
                Err(AppError::QuestionResponderUnavailable) if mode == ReadMode::Cancel => {
                    Vec::new()
                }
                requests => requests?,
            }
        }
    };
    crate::intelligence::outreach::question_delivery(state, grant.actor_id, id, &mut requests)
        .await?;
    let row =
        sqlx::query("SELECT created_at,creation_operation FROM agent_conversations WHERE id=$1")
            .bind(id)
            .fetch_one(&state.pool)
            .await?;
    let created: chrono::DateTime<chrono::Utc> = row.get("created_at");
    let mut value = json!({
        "invocationId": id,
        "createdAt": liveness::asked_at(ask, created).to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    });
    // Questions from a session that ended: no longer answerable, listed until dismissed.
    let ended =
        super::super::conversations::questions::ended(&state.pool, id, grant.actor_id).await?;
    // The turn stopped on a question that has since ended: nothing runs and nothing waits, so
    // the ask is finished; its reason says why and what to do, instead of reading as working.
    // It is finished for everyone in the conversation, not only for the person it asked.
    let asked: Vec<&str> = events
        .iter()
        .filter(|e| e["type"] == "input.requested")
        .filter_map(|e| e["data"]["requests"].as_array())
        .flatten()
        .filter_map(|r| r["requestId"].as_str())
        .collect();
    let parked_on_ended = requests.is_empty()
        && !asked.is_empty()
        && super::super::conversations::questions::any_ended(&state.pool, id, &asked).await?;
    let ended_reason = ended
        .first()
        .and_then(|q| q["reason"].as_str())
        .map(str::to_owned);
    if !ended.is_empty() {
        value["endedQuestions"] = json!(
            ended
                .into_iter()
                .map(|mut q| {
                    let request = q["requestId"].as_str().unwrap_or_default().to_owned();
                    q["dismissWith"] = json!({"tool":"update","arguments":{"path":format!("discovery/{id}/requests/{request}/dismissal")}});
                    q
                })
                .collect::<Vec<_>>()
        );
    }
    let mut cancelled = match ask {
        Some(ask) => cancel::recorded(&state.pool, id, &ask.operation).await?,
        None => None,
    };
    let mut outcome = status(events, &requests);
    // A cancel stops the turn first and records itself after, under the send lock. While the
    // lock is held the turn may be one being cancelled, so it is not a failure yet.
    if let Some(ask) = ask
        && cancelled.is_none()
        && outcome.0 == "failed"
        && TurnFailure::latest(events).is_none()
    {
        let settled: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1,0))")
                .bind(format!("agent-send:{id}"))
                .fetch_one(&state.pool)
                .await?;
        if settled {
            cancelled = cancel::recorded(&state.pool, id, &ask.operation).await?;
        } else {
            outcome = ("working", None);
        }
    }
    match outcome {
        // A cancelled ask reads cancelled however its turn ended.
        _ if cancelled.is_some() => {
            let cancellation = cancelled.as_ref().expect("checked above");
            for (field, content) in
                cancel::fields(events, state.config.origin(), cancellation, grant.actor_id)
            {
                value[field] = content;
            }
        }
        _ if parked_on_ended => {
            value["status"] = json!("completed");
            value["result"] = json!({"text": format!("Chief asked a question. {} Send a follow-up to carry on.", ended_reason.as_deref().unwrap_or("It can no longer be answered."))});
            value["published"] = json!(published(events));
        }
        ("failed", error) => {
            let error = match TurnFailure::latest(events) {
                Some(failed) if needs_settings(&failed) => {
                    Some(model_error(state, grant.actor_id, id, failed).await)
                }
                _ => error,
            };
            for (field, content) in failure(events, state.config.origin(), error) {
                value[field] = content;
            }
            // It ended without an answer: what it wrote and the card it showed on the way stay
            // with the reason, and Slack's setup guide still needs the setup that it found.
            if TurnFailure::latest(events).is_none() {
                if let Some(text) = events.iter().rev().find_map(written) {
                    value["result"] = result(json!(text), state.config.origin());
                }
                if let Some(card) = inline_card(events) {
                    value["card"] = card;
                }
                if let Some(setup) = telemetry_setup(events) {
                    value["telemetrySetup"] = setup;
                }
            }
            let _ = crate::provider_models::fallback::attach_to_failed_ask(
                state,
                id,
                grant.actor_id,
                &mut value,
            )
            .await;
        }
        ("input_required", _) => {
            value["status"] = json!("input_required");
            value["inputRequests"] = json!(
                requests
                    .iter()
                    .filter_map(|r| Some((r["requestId"].as_str()?.to_owned(), r.clone())))
                    .collect::<serde_json::Map<String, Value>>()
            );
            if let Some(preface) = input_preface(events) {
                value["preface"] = json!(preface);
            }
        }
        ("completed", reply) => {
            value["status"] = json!("completed");
            value["result"] = result(reply.unwrap_or(Value::Null), state.config.origin());
            value["published"] = json!(published(events));
            if let Some(card) = inline_card(events) {
                value["card"] = card;
            }
            if let Some(setup) = telemetry_setup(events) {
                value["telemetrySetup"] = setup;
            }
            // The delivery runs on after this answer: the client offers updates now.
            // `startedThreads` is filled below, from what the invocation started.
        }
        _ => {
            let facts = liveness::facts(
                state,
                id,
                &deliveries,
                ask,
                events,
                range.is_some(),
                created,
            )
            .await?;
            match liveness::verdict(&facts, chrono::Utc::now()) {
                liveness::Verdict::Failed(error) => {
                    for (field, content) in lost(events, error) {
                        value[field] = content;
                    }
                }
                liveness::Verdict::Working {
                    last_activity,
                    stalled,
                } => {
                    let mut report = progress(events);
                    if !facts.queued {
                        let line = format!(
                            "{}{}",
                            report["summary"].as_str().unwrap_or_default(),
                            elapsed(facts.asked_at, chrono::Utc::now())
                        );
                        report["summary"] = json!(line);
                    }
                    if facts.queued {
                        report["summary"] = json!(match (&facts.waiting, &facts.delivery) {
                            (Some(why), _) => liveness::workspace_waiting_summary(why),
                            (None, Some((_, at))) => liveness::workspace_starting_summary(
                                chrono::Utc::now() - (*at).max(facts.asked_at)
                            ),
                            (None, None) => liveness::WORKSPACE_STARTING.to_owned(),
                        });
                    }
                    report["lastActivityAt"] =
                        json!(last_activity.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
                    if let Some(stalled) = stalled {
                        report["stalled"] = stalled;
                    }
                    value["status"] = json!("working");
                    value["progress"] = report;
                    value["pollAfterMs"] = json!(POLL_AFTER_MS);
                }
            }
        }
    }
    if matches!(
        value["status"].as_str(),
        Some("completed" | "failed" | "cancelled")
    ) {
        let started =
            observed_threads(state, grant.org_id, id, events, state.config.origin()).await?;
        if !started.is_empty() {
            value["startedThreads"] = json!(started);
        }
        let mut media_items = created_media(events, state.config.origin());
        if !media_items.is_empty() {
            let ids: Vec<Uuid> = media_items
                .iter()
                .filter_map(|item| item["mediaId"].as_str()?.parse().ok())
                .collect();
            let member_links = crate::media::issue_member_links(state, grant.id, &ids)
                .await
                .unwrap_or_default();
            for item in &mut media_items {
                if let Some(media_id) = item["mediaId"]
                    .as_str()
                    .and_then(|s| Uuid::parse_str(s).ok())
                    && let Some(link) = member_links.iter().find(|l| l.media_id == media_id)
                {
                    item["memberUrl"] = json!(link.url);
                    if let Some(preview) = &link.preview_url {
                        item["memberPreviewUrl"] = json!(preview);
                    }
                }
            }
            value["media"] = json!(media_items);
        }
    }
    Ok(value)
}

/// A held call that ends with the ask still working tells the person where it stands and
/// how to get the answer: its progress in plain words, the read that follows it, and whether
/// the answer is also pushed to this connection (`receiving`) or how to set that up.
pub(super) fn with_follow(mut value: Value, receiving: bool) -> Value {
    if value["status"] != "working" {
        return value;
    }
    let Some(id) = value["invocationId"].as_str().map(str::to_owned) else {
        return value;
    };
    let progress = value["progress"]["summary"]
        .as_str()
        .unwrap_or("Chief is working on your ask.")
        .to_owned();
    value["follow"] = json!({
        "progress": progress,
        "read": format!("discovery/{id}"),
        "detail": FOLLOW,
        "updates": if receiving { RECEIVING } else { NOT_RECEIVING },
    });
    value
}

/// What a client does with an ask still working when the call returns.
const FOLLOW: &str = "Tell the person follow.progress in your own plain words, and that they can \
    ask you again or you can follow the ask to get the result. Do not ask again. To follow it, read \
    follow.read: the read waits up to about 50 seconds and returns as soon as the ask completes, \
    fails or asks a question, with fresh progress while it is still working.";
/// The answer is pushed to this connection as well.
const RECEIVING: &str =
    "This connection receives updates: the answer also arrives there when it is ready.";
/// This connection receives no pushed updates: one line on how to set them up.
const NOT_RECEIVING: &str = "This connection receives no pushed updates, so the person hears the \
    answer only when you follow the ask. Offer once to set up updates: read help and follow its \
    steps for setting up message delivery (a webhook or an events subscription).";

/// Whether `grant`'s connection receives `discovery.updated` events by webhook or subscription.
pub(super) async fn receives_updates(state: &AppState, grant: &Grant) -> bool {
    match crate::system_mcp::events::store::held(&state.pool, grant.id).await {
        Ok(held) => held
            .iter()
            .any(|(event, _, _)| event == crate::system_mcp::events::DISCOVERY_UPDATED),
        Err(error) => {
            tracing::warn!(%error, "could not read this connection's update receivers");
            false
        }
    }
}

/// What the live read of an ask's session saw since the last step.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Signal {
    /// New events; `decisive` when one can change the reported status, `activity` naming the
    /// tool the agent most recently started.
    Moved {
        decisive: bool,
        activity: Option<String>,
    },
    /// A heartbeat or reconnect: the session is alive and nothing changed.
    Quiet,
    /// The session is gone; its generation has ended.
    Lost,
}

/// Classifies newly read harness events. Tool names are Studio's identifiers, not agent text.
pub(super) fn signal(events: &[Value]) -> Signal {
    let decisive = events
        .iter()
        .any(|e| e["type"].as_str().is_some_and(|t| DECISIVE.contains(&t)));
    let activity = events
        .iter()
        .rev()
        .find_map(|e| event_tools(e).into_iter().next_back())
        .map(|(tool, _)| format!("Chief is running {tool}."));
    Signal::Moved { decisive, activity }
}

/// Wait for a working ask to settle by reading its session as it runs. `next` yields what the
/// live read saw; the ask is re-read (fresh grant, authorization and stored status) only when
/// an event can change its status, when the session is lost, or every `ASK_REVALIDATE` while
/// the agent is quiet, so a revocation still takes effect promptly. `report` sends progress:
/// the running tool when it changes, and again (as a keep-alive) on quiet steps. Every step and re-read is
/// bounded by `deadline`; a failed read or re-read ends the wait with the last result, and the
/// client continues with `read discovery/<invocationId>`.
pub(super) async fn settle<N, NF, R, RF, P, PF>(
    mut current: Value,
    deadline: Instant,
    mut next: N,
    mut reread: R,
    mut report: P,
) -> Value
where
    N: FnMut() -> NF,
    NF: Future<Output = AppResult<Signal>>,
    R: FnMut() -> RF,
    RF: Future<Output = AppResult<Value>>,
    P: FnMut(Option<String>) -> PF,
    PF: Future<Output = ()>,
{
    let mut checked = Instant::now();
    let mut activity: Option<String> = None;
    while current["status"] == "working" && Instant::now() < deadline {
        let signal = match tokio::time::timeout_at(deadline, next()).await {
            Err(_) => break,
            Ok(Ok(signal)) => signal,
            Ok(Err(error)) => {
                tracing::warn!(%error, "returning a working Discovery ask for the client to poll");
                break;
            }
        };
        let lost = signal == Signal::Lost;
        let recheck = match signal {
            Signal::Lost => true,
            Signal::Moved {
                decisive,
                activity: latest,
            } => {
                if latest.is_some() && latest != activity {
                    activity = latest;
                    report(activity.clone()).await;
                }
                decisive
            }
            Signal::Quiet => {
                report(activity.clone()).await;
                checked.elapsed() >= ASK_REVALIDATE
            }
        };
        if recheck {
            match tokio::time::timeout_at(deadline, reread()).await {
                Err(_) => break,
                Ok(Ok(next)) => current = next,
                Ok(Err(error)) => {
                    tracing::warn!(%error, "returning a working Discovery ask for the client to poll");
                    break;
                }
            }
            checked = Instant::now();
        }
        if lost {
            break;
        }
    }
    current
}

pub(super) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    match operation {
        "chief.start" => {
            let key = args["idempotencyKey"]
                .as_str()
                .ok_or_else(|| AppError::Invalid("idempotencyKey is required.".into()))?;
            let (create, send) = operations(grant.project_id, key)?;
            let text = message(args)?;
            let media_ids = crate::media::payload_ids(args)?;
            let coding_agent = crate::team_work::coding_agent(args)?;
            let continued = args
                .get("continueInvocationId")
                .is_some_and(|v| !v.is_null());
            // Held until this arm ends: past the send, whose delivery then blocks the next.
            let mut _continuing = None;
            let mut participant = false;
            let conversation = match args.get("continueInvocationId").filter(|v| !v.is_null()) {
                Some(earlier) => {
                    let (id, followed_by_participant, hold) =
                        continuation(state, grant, &json!({ "invocationId": earlier }), &send)
                            .await?;
                    _continuing = hold;
                    participant = followed_by_participant;
                    id
                }
                None => {
                    let id = super::super::conversations::ensure(
                        state,
                        grant.actor_id,
                        grant.org_id,
                        None,
                        Some(grant.project_id),
                        &create,
                    )
                    .await?;
                    super::super::conversations::summary::started_by_agent(
                        &state.pool,
                        id,
                        grant.id,
                    )
                    .await?;
                    id
                }
            };
            // The ask's coding agent reaches the threads it starts (`team_work::delegate`): a
            // new ask without one clears it, a follow-up without one keeps it.
            if coding_agent.is_some() || !continued {
                sqlx::query("UPDATE agent_conversations SET coding_agent=$2 WHERE id=$1")
                    .bind(conversation)
                    .bind(coding_agent)
                    .execute(&state.pool)
                    .await?;
            }
            // A participant holds no grant on the starter's conversation: `followed` kept it
            // to the connection's project, and sending opens it as theirs (`readers`).
            if !participant {
                scoped(state, grant, conversation).await?;
            }
            if !crate::team_work::workspace::placed(state, conversation).await?
                && let Err(error) =
                    crate::team_work::workspace::ensure(state, grant.project_id).await
            {
                tracing::warn!(project=%grant.project_id, %error, "Chief workspace request pending");
            }
            // Delivery goes through the team workspace route, as any Chief message does. An ask
            // queued while the workspace started (`queue`) is Studio's dispatcher's to send: a
            // repeat with its key only reads it.
            // A chat app says where its message came from (`chat`), kept out of the words. One that
            // does not say is still marked as a chat app's, so it never passes for an MCP agent's.
            let placeless = json!({});
            let chat = args
                .get("chat")
                .filter(|c| c.is_object())
                .or(Some(&placeless))
                .filter(|_| crate::chat::Provider::parse(&grant.client_id).is_some());
            // A follow-up from outside the chat app (another agent, over MCP) in a conversation
            // from a Slack channel thread stays that thread's, as one typed in Hamster does:
            // it reads `Name: words`, and Chief's answer posts in the thread too.
            let from_slack = if chat.is_none() && continued {
                super::super::conversations::from_slack_thread(state, grant.actor_id, conversation)
                    .await?
            } else {
                None
            };
            let hamster_chat = from_slack
                .as_deref()
                .map(|speaker| json!({"place":"hamster","speaker":speaker}));
            let text = match from_slack.as_deref() {
                Some(speaker) => crate::chat::addressee::said(speaker, &text, &[]),
                None => text,
            };
            let chat = chat.or(hamster_chat.as_ref());
            let send_result = if media_ids.is_empty() && chat.is_none() {
                super::super::conversations::send(state, grant.actor_id, conversation, &send, &text)
                    .await
            } else {
                const MEDIA_PREVIEW_BUDGET: usize = 1_500_000;
                let mut budget = MEDIA_PREVIEW_BUDGET;
                let files =
                    crate::media::agent_parts(state, grant.actor_id, &media_ids, &mut budget)
                        .await?;
                match chat {
                    Some(chat) => {
                        super::super::conversations::send_chat(
                            state,
                            grant.actor_id,
                            conversation,
                            &send,
                            &text,
                            &files,
                            &media_ids,
                            chat,
                        )
                        .await
                    }
                    None => {
                        super::super::conversations::send_with_provenance(
                            state,
                            grant.actor_id,
                            conversation,
                            &send,
                            &text,
                            &files,
                            &media_ids,
                            None,
                        )
                        .await
                    }
                }
            };
            if let Err(error) = send_result {
                let queued = matches!(error, AppError::Unavailable(_))
                    && super::super::conversations::admission::queued(
                        state,
                        grant.org_id,
                        grant.actor_id,
                        &send,
                    )
                    .await?;
                if !queued {
                    return Err(error);
                }
            } else if from_slack.is_some()
                && let Err(error) =
                    crate::chat::worker::follow_hamster_turn(state, conversation, &send).await
            {
                tracing::warn!(%error, %conversation, "the answer to an agent's follow-up will not post in its Slack thread");
            }
            invocation(state, grant, conversation, Some(&send)).await
        }
        "chief.get" if args["requestId"].is_string() => {
            let id = routed(args)?;
            let request = args["requestId"].as_str().unwrap_or_default();
            let view = teammate_view(state, grant, id, true).await?;
            let question = view["inputRequests"]
                .get(request)
                .cloned()
                .or_else(|| {
                    view["answeredRequests"]
                        .as_array()?
                        .iter()
                        .find(|q| q["requestId"] == request)
                        .cloned()
                })
                .ok_or(AppError::NotFound)?;
            Ok(json!({"invocationId":id,"question":question}))
        }
        "chief.get" => match followed(state, grant, args).await {
            Ok((id, _)) => invocation(state, grant, id, None).await,
            Err(AppError::NotFound) => {
                teammate_view(
                    state,
                    grant,
                    routed(args)?,
                    args["questionOutcomes"] == true,
                )
                .await
            }
            Err(error) => Err(error),
        },
        "chief.waiting" => waiting(state, grant).await,
        "chief.list" => {
            let filter = super::super::conversations::summary::Filter {
                words: super::super::conversations::summary::Filter::words(args["q"].as_str()),
                started_by: args["startedBy"].as_str().map(str::to_owned),
                waiting: args["waiting"] == "true",
                limit: args["limit"].as_i64().unwrap_or(25),
            };
            crate::intelligence::presentation::end_stale_questions(
                state,
                grant.actor_id,
                grant.org_id,
            )
            .await;
            let conversations = super::super::conversations::summary::list(
                &state.pool,
                grant.org_id,
                grant.project_id,
                grant.actor_id,
                &filter,
                state.config.origin(),
            )
            .await?;
            Ok(json!({ "conversations": conversations }))
        }
        "chief.dismiss" => {
            let id = owned(state, grant, args).await?;
            let request = args["requestId"]
                .as_str()
                .ok_or_else(|| AppError::Invalid("requestId is required.".into()))?;
            super::super::conversations::questions::dismiss(
                &state.pool,
                id,
                request,
                grant.actor_id,
            )
            .await
        }
        "chief.update" => {
            match followed(state, grant, args).await {
                Ok((id, participant)) => {
                    let responses = answers(args, participant.then_some(id))?;
                    if responses.len() > 1 {
                        let given: Vec<(&str, &str)> = responses
                            .iter()
                            .map(|(request, answer, _)| (request.as_str(), answer.as_str()))
                            .collect();
                        crate::intelligence::presentation::check_typed(
                            state,
                            grant.actor_id,
                            id,
                            &given,
                        )
                        .await?;
                    }
                    for (request, answer, operation) in &responses {
                        crate::intelligence::presentation::channel_reply(
                            state,
                            grant.actor_id,
                            id,
                            request,
                            operation,
                            answer,
                        )
                        .await?;
                    }
                    // Internal chat prompt clicks discard the invocation summary; skipping it
                    // avoids two synchronous transcripts::sync calls before updating the Slack card.
                    if args["skipSummary"] == true {
                        return Ok(json!({"invocationId": id, "answered": true}));
                    }
                    // An answer from outside Slack: the question's record there closes, as after
                    // an answer on the page. Left open, it takes the thread's next message for a
                    // late answer.
                    if let Err(error) =
                        crate::chat::prompts::answered_outside_slack(state, id).await
                    {
                        tracing::warn!(conversation=%id, %error, "Slack question card not updated");
                    }
                    invocation(state, grant, id, None).await
                }
                Err(AppError::NotFound) => {
                    let id = routed(args)?;
                    let answers = answers(args, Some(id))?;
                    let given: Vec<crate::intelligence::presentation::RoutedAnswer> = answers
                        .iter()
                        .map(|(request, answer, operation)| {
                            crate::intelligence::presentation::RoutedAnswer {
                                request_id: request,
                                operation,
                                answer,
                            }
                        })
                        .collect();
                    let replies = crate::intelligence::presentation::routed_replies(
                        state,
                        grant.actor_id,
                        grant.project_id,
                        id,
                        &given,
                    )
                    .await?;
                    let held = replies.iter().any(|reply| reply["state"] == "held");
                    let already_answered =
                        replies.iter().any(|reply| reply["alreadyAnswered"] == true);
                    let outcomes = crate::intelligence::presentation::routed_outcomes(
                        state,
                        grant.actor_id,
                        grant.project_id,
                        id,
                    )
                    .await?;
                    let answered: Vec<&String> = answers.iter().map(|(r, _, _)| r).collect();
                    // A held answer waits for the other teammates asked in the same batch.
                    let summary = if already_answered {
                        "This question already has a committed answer. Your later response did not replace it or resume the work again."
                    } else if held {
                        "Your answer is saved. It goes to Chief when the other teammates it asked have answered."
                    } else {
                        "Your answer reached Chief. The teammate who asked continues the work."
                    };
                    Ok(json!({
                        "invocationId": id,
                        "teammateAsk": true,
                        "answered": answered,
                        "held": held,
                        "alreadyAnswered": already_answered,
                        "answeredRequests": outcomes,
                        "summary": summary,
                    }))
                }
                Err(error) => Err(error),
            }
        }
        "chief.cancel" => {
            let (id, asker) = cancellable(state, grant, args).await?;
            // An admin acts on another member's ask, which this connection's own scope does
            // not show: `cancellable` checked the admin and the ask's project, so the ask is
            // read and stopped as its asker would.
            let unscoped;
            let state = if asker.actor_id == grant.actor_id {
                state
            } else {
                unscoped = AppState {
                    authz: std::sync::Arc::new(state.authz.across_projects()),
                    ..state.clone()
                };
                &unscoped
            };
            cancel_ask(
                state,
                &asker,
                grant.actor_id,
                id,
                args["operationId"].as_str(),
            )
            .await
        }
        _ => Err(AppError::Invalid("Unsupported Chief operation.".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Foundry, 11 November 2026: an ask ran 29 steps and started a delivery thread, then a
    /// model call was cut off. The client was told only "failed" with the model error's text
    /// and the call that starts a new ask, so it asked again.
    #[test]
    fn a_turn_that_failed_reports_what_it_had_done() {
        let turn = [
            json!({"type":"message.received"}),
            json!({"type":"action.input.appended","data":{"toolName":"research_search"}}),
            json!({"type":"step.completed"}),
            json!({"type":"action.input.appended","data":{"toolName":"create_thread"}}),
            json!({"type":"action.result","data":{"result":{"toolName":"create_thread","output":{"threadId":"13bd2396-7067-497c-9191-b55055d70eae","state":"queued"}}}}),
            json!({"type":"action.result","data":{"result":{"toolName":"team_status","output":{"threadId":"not-a-start"}}}}),
            json!({"type":"step.completed"}),
            json!({"type":"turn.failed","data":{"message":"A model call was interrupted before it finished and was not repeated, so this turn stopped."}}),
        ];
        assert_eq!(status(&turn, &[]).0, "failed");
        let (report, started) = stopped(&turn, "https://studio.example");
        assert_eq!(report["stepsCompleted"], 2);
        assert_eq!(
            report["summary"],
            "Chief stopped after 2 step(s), most recently create_thread. It had started 1 thread."
        );
        assert_eq!(
            started,
            vec![
                json!({"threadId":"13bd2396-7067-497c-9191-b55055d70eae","state":"queued","studioUrl":"https://studio.example/threads/13bd2396-7067-497c-9191-b55055d70eae"})
            ]
        );
        // A turn that failed before any step started nothing, and says so.
        let (report, started) = stopped(
            &[
                json!({"type":"message.received"}),
                json!({"type":"turn.failed","data":{"message":"boom"}}),
            ],
            "https://studio.example",
        );
        assert_eq!(
            report["summary"],
            "Chief stopped before it completed a step."
        );
        assert!(started.is_empty());
        assert!(CONTINUE.contains("do not ask again") && ASK_AGAIN.contains("Ask again"));
    }

    /// A thread a turn started carries the link Studio builds from its configured origin,
    /// whatever that origin is, and none when the ID is not a thread ID.
    #[test]
    fn a_started_thread_carries_a_link_from_the_configured_origin() {
        let id = "13bd2396-7067-497c-9191-b55055d70eae";
        let turn = [
            json!({"type":"action.result","data":{"result":{"toolName":"create_thread","output":{"threadId":id,"state":"queued"}}}}),
            json!({"type":"action.result","data":{"result":{"toolName":"create_thread","output":{"threadId":"../x","state":"queued"}}}}),
        ];
        for origin in [
            "https://acme.example",
            "http://127.0.0.1:17310",
            "http://localhost:3000",
        ] {
            let started = started_threads(&turn, origin);
            assert_eq!(started[0]["studioUrl"], format!("{origin}/threads/{id}"));
            assert!(started[1].get("studioUrl").is_none());
        }
    }

    /// A create_thread retry that returned the thread the turn already started counts once,
    /// at its latest state.
    #[test]
    fn a_retried_thread_start_counts_once() {
        let id = "13bd2396-7067-497c-9191-b55055d70eae";
        let result = |state: &str| json!({"type":"action.result","data":{"result":{"toolName":"create_thread","output":{"threadId":id,"state":state}}}});
        let turn = [result("queued"), result("queued"), result("running")];
        let started = started_threads(&turn, "https://acme.example");
        assert_eq!(started.len(), 1);
        assert_eq!(started[0]["state"], "running");
    }

    /// A reply's Studio link on the wrong host leaves on Studio's origin; the rest of the
    /// reply is untouched.
    #[test]
    fn a_reply_never_links_a_studio_page_on_another_host() {
        let id = "5762b87d-ca6c-4753-bea9-5a0d96b50a00";
        let origin = "https://foundry.example";
        let text = format!(
            "Thread: https://invented.example/#thread={id}. Right: {origin}/#thread={id}. Docs: https://docs.example/#thread=notes and https://other.example/page."
        );
        assert_eq!(
            result(json!(text), origin)["text"],
            format!(
                "Thread: {origin}/#thread={id}. Right: {origin}/#thread={id}. Docs: https://docs.example/#thread=notes and https://other.example/page."
            )
        );
    }

    /// A capture's card says "saved" only from what the turn published: each changed document
    /// of a `knowledge_files` publication, with Studio's revision and link. A saved draft
    /// (`published: false`), another tool's result, or a turn with no call publishes nothing.
    #[test]
    fn a_turn_reports_only_the_documents_it_published() {
        let document = "7b3a0c1e-2f4d-4a6b-8c9d-0e1f2a3b4c5d";
        let draft = json!({"type":"action.result","data":{"result":{"toolName":"knowledge_files","output":{"draftCheckpoint":{"checkpointId":"c"},"published":false,"baseRevision":"r0"}}}});
        let publication = json!({"type":"action.result","data":{"result":{"toolName":"knowledge_files","output":{"publication":{"revision":"r1","manifest":{},"studioUrl":"https://s/#knowledge","changed":[{"id":document,"path":"decisions/csv.md","studioUrl":"https://s/#knowledge&doc=d"}]},"accepted":false}}}});
        let other = json!({"type":"action.result","data":{"result":{"toolName":"team_status","output":{"publication":{"revision":"r2","changed":[{"id":"x","studioUrl":"u"}]}}}}});
        assert_eq!(
            published(&[draft.clone(), publication, other.clone()]),
            vec![
                json!({"documentId":document,"revision":"r1","studioUrl":"https://s/#knowledge&doc=d"})
            ]
        );
        assert!(published(&[draft, other]).is_empty());
        assert!(published(&[json!({"type":"message.received"})]).is_empty());
    }

    #[test]
    fn telemetry_setup_names_only_the_project_of_a_successful_guide() {
        let project = Uuid::new_v4();
        let guide = |is_error: bool, set_up: Value| {
            json!({"type":"action.result","data":{"result":{
                "toolName":"workspace_setup_help","isError":is_error,
                "output":{"topic":"telemetry","envLines":["OTEL_SERVICE_NAME=<your app>"],"setUp":set_up}}}})
        };
        assert_eq!(
            telemetry_setup(&[guide(false, json!({"projectId": project}))]),
            Some(json!({"projectId": project}))
        );
        // The card and its dialog need the application the person named.
        let named = json!({"projectId": project, "another": "offer",
            "newApplication": {"name": "shop-worker", "environment": "production"}});
        assert_eq!(telemetry_setup(&[guide(false, named.clone())]), Some(named));
        assert_eq!(
            telemetry_setup(&[guide(true, json!({"projectId": project}))]),
            None
        );
        assert_eq!(telemetry_setup(&[guide(false, Value::Null)]), None);
        assert_eq!(telemetry_setup(&[json!({"type":"message.received"})]), None);
    }

    #[test]
    fn inline_card_extracts_latest_github_card_without_secrets() {
        let project = Uuid::new_v4();
        let readiness = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "source_readiness",
                    "output": {
                        "projectId": project,
                        "provider": "github",
                        "sourceReady": false,
                        "githubConnected": false,
                        "appConfigured": true,
                        "connectUrl": "https://github.com/apps/x/installations/new?state=secret",
                        "card": {"kind": "github", "projectId": project}
                    }
                }
            }
        });
        let picker = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "source_repositories_list",
                    "output": {
                        "projectId": project,
                        "provider": "github",
                        "sourceReady": false,
                        "githubConnected": true,
                        "mustConnectGitHub": false,
                        "card": {"kind": "github", "projectId": project, "openPicker": true}
                    }
                }
            }
        });
        let other = json!({
            "type": "action.result",
            "data": {"result": {"toolName": "team_status", "output": {"projectId": project}}}
        });

        let first = inline_card(std::slice::from_ref(&readiness)).expect("readiness card");
        assert_eq!(first["kind"], "github");
        assert_eq!(first["projectId"], project.to_string());
        assert_eq!(first["sourceReady"], false);
        assert_eq!(first["githubConnected"], false);
        assert!(
            first.get("connectUrl").is_none(),
            "never forward OAuth URLs"
        );

        let latest = inline_card(&[readiness, picker, other.clone()]).expect("latest card wins");
        assert_eq!(latest["openPicker"], true);
        assert_eq!(latest["githubConnected"], true);

        let failed = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "source_repositories_list",
                    "isError": true,
                    "output": {"error": "Other people read this conversation."}
                }
            }
        });
        assert!(inline_card(&[failed]).is_none());
        assert!(inline_card(&[other]).is_none());
        assert!(inline_card(&[json!({"type": "message.received"})]).is_none());

        // Generic link-only card kind projects only non-secret title/summary/safe link.
        let decision = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "knowledge_files",
                    "output": {
                        "card": {
                            "kind": "decision",
                            "title": "Card parity",
                            "summary": "Proposal waiting for a decision.",
                            "link": {"url": "https://foundry.tryhamster.com/knowledge/doc-1", "label": "Review in Hamster"},
                            "supabuild/approval": {"token": "secret"}
                        }
                    }
                }
            }
        });
        let projected = inline_card(&[decision]).expect("generic decision card");
        assert_eq!(projected["kind"], "decision");
        assert_eq!(
            projected["link"]["url"],
            "https://foundry.tryhamster.com/knowledge/doc-1"
        );
        assert!(projected.get("supabuild/approval").is_none());
    }

    #[test]
    fn inline_card_preserves_earlier_card_when_later_list_lookup_is_empty() {
        let decision = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "knowledge_files",
                    "output": {
                        "card": {
                            "kind": "decision",
                            "title": "[System] Use unified descriptor",
                            "summary": "Proposal waiting for a decision.",
                            "link": {"url": "https://foundry.tryhamster.com/knowledge/doc-1", "label": "Open in Hamster"}
                        }
                    }
                }
            }
        });
        // Tool result with no card attached (as produced when build_threads returns None).
        let empty_threads_no_card = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "team_status",
                    "output": {"threads": [], "truncated": false}
                }
            }
        });
        // Even a legacy/explicit empty list card payload must not clobber the earlier decision card.
        let empty_threads_legacy_card = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "system_context",
                    "output": {
                        "threads": [],
                        "card": {
                            "kind": "threads",
                            "title": "Threads",
                            "status": {"label": "0 threads", "tone": "neutral"},
                            "summary": "No threads found.",
                            "link": {"url": "https://foundry.tryhamster.com/#threads", "label": "Open in Hamster"},
                            "data": {"items": [], "total": 0, "truncated": false}
                        }
                    }
                }
            }
        });
        let empty_guidance_legacy_card = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "knowledge_context",
                    "output": {
                        "card": {
                            "kind": "guidance",
                            "title": "Project guidance",
                            "status": {"label": "No binding rules", "tone": "info"},
                            "link": {"url": "https://foundry.tryhamster.com/#knowledge", "label": "Open in Hamster"},
                            "data": {"decisions": [], "methods": [], "decisionsCount": 0, "methodsCount": 0}
                        }
                    }
                }
            }
        });
        let empty_decisions_legacy_card = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "decisions_list",
                    "output": {
                        "card": {
                            "kind": "decisions",
                            "title": "Decisions",
                            "status": {"label": "All caught up", "tone": "success"},
                            "link": {"url": "https://foundry.tryhamster.com/#knowledge", "label": "Open in Hamster"},
                            "data": {"items": [], "total": 0, "mineCount": 0, "waitingCount": 0, "recentCount": 0}
                        }
                    }
                }
            }
        });

        let preserved = inline_card(&[
            decision,
            empty_threads_no_card,
            empty_threads_legacy_card.clone(),
            empty_guidance_legacy_card.clone(),
            empty_decisions_legacy_card.clone(),
        ])
        .expect("earlier decision card must be preserved");
        assert_eq!(preserved["kind"], "decision");
        assert_eq!(preserved["title"], "[System] Use unified descriptor");

        // Empty list cards alone produce no inline card.
        assert!(inline_card(&[empty_threads_legacy_card]).is_none());
        assert!(inline_card(&[empty_guidance_legacy_card]).is_none());
        assert!(inline_card(&[empty_decisions_legacy_card]).is_none());
    }

    #[test]
    fn inline_card_drops_intermediate_threads_list_card_when_later_tool_runs() {
        let threads_lookup = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "list_threads",
                    "output": {
                        "threads": [{"id": "t1", "title": "Unrelated thread"}],
                        "card": {
                            "kind": "threads",
                            "title": "Threads",
                            "status": {"label": "3 threads", "tone": "neutral"},
                            "summary": "3 thread(s) in this project.",
                            "link": {"url": "https://foundry.tryhamster.com/#threads", "label": "Open in Hamster"},
                            "data": {"items": [{"id": "t1", "title": "Unrelated thread"}], "total": 3, "truncated": false}
                        }
                    }
                }
            }
        });
        let later_project_read = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "projects_read",
                    "output": {"ok": true}
                }
            }
        });
        let housekeeping_clock = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "clock",
                    "output": {"now": "2026-12-12T00:00:00Z"}
                }
            }
        });

        // Standalone threads lookup (or followed only by housekeeping) still projects the card.
        let kept = inline_card(&[threads_lookup.clone(), housekeeping_clock])
            .expect("terminal threads lookup keeps its card");
        assert_eq!(kept["kind"], "threads");

        // Intermediate threads lookup followed by another real tool call must not leak onto the reply.
        assert!(
            inline_card(&[threads_lookup.clone(), later_project_read]).is_none(),
            "intermediate list_threads card must be cleared by subsequent tool calls"
        );

        // An empty subsequent threads lookup (e.g. second project with 0 threads) also clears the earlier one.
        let empty_threads_lookup = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "list_threads",
                    "output": {
                        "threads": [],
                        "card": {
                            "kind": "threads",
                            "title": "Threads",
                            "status": {"label": "0 threads", "tone": "neutral"},
                            "summary": "No threads found.",
                            "link": {"url": "https://foundry.tryhamster.com/#threads", "label": "Open in Hamster"},
                            "data": {"items": [], "total": 0, "truncated": false}
                        }
                    }
                }
            }
        });
        assert!(
            inline_card(&[threads_lookup.clone(), empty_threads_lookup]).is_none(),
            "subsequent empty list_threads lookup must clear earlier Threads card"
        );

        // An ask_question / input.requested after a pre-flight threads lookup also clears it.
        let input_requested = json!({
            "type": "input.requested",
            "data": {"requests": [{"requestId": "req-1"}]}
        });
        assert!(
            inline_card(&[threads_lookup.clone(), input_requested]).is_none(),
            "input.requested after pre-flight threads lookup must clear earlier Threads card"
        );

        // A real workspace.context(kind: "threads", q: "...") returning a raw JSON array `[]`
        // (or silent: true returning `[...]`) also clears the earlier Threads card.
        let raw_array_threads_lookup = json!({
            "type": "action.result",
            "data": {
                "result": {
                    "toolName": "context",
                    "output": []
                }
            }
        });
        assert!(
            inline_card(&[threads_lookup, raw_array_threads_lookup]).is_none(),
            "raw-array follow-up context(kind: threads) must clear earlier Threads card"
        );
    }

    /// A `knowledge_files` publication receipt changing the given documents.
    fn publication(revision: &str, documents: &[&str]) -> Value {
        let changed: Vec<Value> = documents
            .iter()
            .map(|id| json!({"id":id,"path":"p.md","studioUrl":format!("https://s/#knowledge&doc={id}&rev={revision}")}))
            .collect();
        json!({"type":"action.result","data":{"result":{"toolName":"knowledge_files","output":{"publication":{"revision":revision,"changed":changed},"accepted":false}}}})
    }

    #[test]
    fn a_document_published_twice_is_listed_once_at_its_latest_revision() {
        let turn = [
            publication("r1", &["a"]),
            publication("r2", &["b"]),
            publication("r3", &["a"]),
        ];
        assert_eq!(
            published(&turn),
            vec![
                json!({"documentId":"a","revision":"r3","studioUrl":"https://s/#knowledge&doc=a&rev=r3"}),
                json!({"documentId":"b","revision":"r2","studioUrl":"https://s/#knowledge&doc=b&rev=r2"}),
            ]
        );
    }

    #[test]
    fn a_failed_ask_says_what_its_turn_published() {
        let failed = json!({"type":"turn.failed","data":{"message":"model call aborted"}});
        let error = || Some(json!({"code":-32000,"message":"model call aborted"}));
        // Published, then failed before any step completed.
        let after_publishing = failure(
            &[
                json!({"type":"message.received"}),
                publication("r1", &["a"]),
                failed.clone(),
            ],
            "https://studio.example",
            error(),
        );
        assert_eq!(after_publishing["status"], "failed");
        assert_eq!(after_publishing["progress"]["stepsCompleted"], 0);
        assert_eq!(
            after_publishing["published"],
            json!([{"documentId":"a","revision":"r1","studioUrl":"https://s/#knowledge&doc=a&rev=r1"}])
        );
        // The document is saved, so the recovery says so and never says to ask again with a new key.
        assert_eq!(
            after_publishing["error"]["recovery"],
            "Chief saved the documents listed in published, then its turn failed. Do not ask again with a new key: a new ask would save them a second time. Read each one (read knowledge/<documentId>) and tell the person where it stands. To go on with this ask, follow up in the same conversation (message discovery/<invocationId>?key=<key>)."
        );
        // Worked without saving anything: continue, as before.
        let worked = failure(
            &[
                json!({"type":"message.received"}),
                json!({"type":"step.completed"}),
                failed.clone(),
            ],
            "https://studio.example",
            error(),
        );
        assert_eq!(worked["error"]["recovery"], CONTINUE);
        let before_anything = failure(
            &[json!({"type":"message.received"}), failed],
            "https://studio.example",
            error(),
        );
        assert_eq!(before_anything["published"], json!([]));
        assert_eq!(before_anything["error"]["recovery"], ASK_AGAIN);
    }

    #[test]
    fn an_ask_whose_session_ended_after_publishing_says_not_to_ask_again() {
        // What `liveness::verdict` returns for a session that ended.
        let ended = || json!({"code":-32000,"reason":"session_ended","message":"Chief's session ended before it answered.","recovery":"Ask again (create discovery?key=<key>) with a new key; to keep this conversation's context, follow up instead (message discovery/<invocationId>?key=<key>)."});
        let saved = lost(
            &[
                json!({"type":"message.received"}),
                publication("r1", &["a"]),
            ],
            ended(),
        );
        assert_eq!(saved["status"], "failed");
        assert_eq!(saved["published"][0]["documentId"], "a");
        assert_eq!(saved["error"]["reason"], "session_ended");
        assert_eq!(
            saved["error"]["recovery"],
            "Chief saved the documents listed in published, then the ask stopped before Chief answered (error.message says why). Do not ask again with a new key: a new ask would save them a second time. Read each one (read knowledge/<documentId>) and tell the person where it stands. To go on with this ask, follow up in the same conversation (message discovery/<invocationId>?key=<key>)."
        );
        // Without a publication the liveness recovery stands as it was.
        let nothing = lost(&[json!({"type":"message.received"})], ended());
        assert_eq!(nothing["published"], json!([]));
        assert_eq!(nothing["error"], ended());
    }

    #[test]
    fn a_working_ask_reports_its_progress() {
        let events = vec![
            json!({"type":"message.received"}),
            json!({"type":"action.input.appended","data":{"name":"orient"}}),
            json!({"type":"step.completed"}),
            json!({"type":"action.input.appended","data":{"name":"create_thread"}}),
            json!({"type":"step.completed"}),
            json!({"type":"step.started"}),
        ];
        let progress = progress(&events);
        assert_eq!(progress["stepsCompleted"], 2);
        assert_eq!(progress["recentTools"], json!(["orient", "create_thread"]));
        assert_eq!(
            progress["summary"],
            "Chief is starting a thread for the work, 2 steps in."
        );
        assert_eq!(
            super::progress(&[])["summary"],
            "Chief has your ask and is starting on it."
        );
        let first = [
            json!({"type":"message.received"}),
            json!({"type":"action.input.appended","data":{"name":"orient"}}),
        ];
        assert_eq!(
            super::progress(&first)["summary"],
            "Chief is reading your project to get oriented."
        );
        // What the turn published so far is named, so the person knows what is coming.
        let published = |path: &str| json!({"type":"action.result","data":{"result":{"toolName":"knowledge_files","output":{"publication":{"changed":[{"id":uuid::Uuid::new_v4().to_string(),"path":path}]}}}}});
        let drafting = vec![
            json!({"type":"message.received"}),
            published("decisions/water-by-bed.md"),
            published("notes/harvest-window.md"),
            json!({"type":"action.input.appended","data":{"name":"knowledge_files"}}),
            json!({"type":"step.completed"}),
        ];
        assert_eq!(
            super::progress(&drafting)["summary"],
            "Chief is reading and publishing your project's knowledge, 1 step in. So far it has published 2 documents (Water by bed, Harvest window)."
        );
        // Zero-arg tools and non-streaming providers emit `actions.requested` without
        // `action.input.appended`; `context` uses its `kind` to describe what it is reading.
        let requested = vec![
            json!({"type":"message.received"}),
            json!({"type":"actions.requested","data":{"actions":[{"kind":"tool-call","toolName":"orient","input":{}}]}}),
            json!({"type":"step.completed"}),
            json!({"type":"action.input.appended","data":{"toolName":"context"}}),
            json!({"type":"actions.requested","data":{"actions":[{"kind":"tool-call","toolName":"context","input":{"kind":"threads"}}]}}),
        ];
        let requested_progress = super::progress(&requested);
        assert_eq!(
            requested_progress["recentTools"],
            json!(["orient", "context"])
        );
        assert_eq!(
            requested_progress["summary"],
            "Chief is reading open threads, 1 step in."
        );
        let load_skill = vec![
            json!({"type":"message.received"}),
            json!({"type":"actions.requested","data":{"actions":[{"kind":"load-skill","input":{"name":"triage"}}]}}),
        ];
        assert_eq!(
            super::progress(&load_skill)["summary"],
            "Chief is reading its guide for this kind of work."
        );
    }

    #[test]
    fn elapsed_names_how_long_it_ran_and_what_is_usual() {
        let now = chrono::Utc::now();
        assert_eq!(
            elapsed(now - chrono::Duration::seconds(20), now),
            " It has worked for under a minute. Asks like this usually take 2 to 5 minutes."
        );
        assert_eq!(
            elapsed(now - chrono::Duration::minutes(3), now),
            " It has worked for about 3 minutes. Asks like this usually take 2 to 5 minutes."
        );
        assert!(elapsed(now - chrono::Duration::minutes(9), now).contains("longer than most"));
    }

    /// A working ask says where it stands and how to follow it, and nudges toward updates only
    /// when this connection has no receiver for them.
    #[test]
    fn a_working_ask_says_where_it_stands_and_how_to_hear_the_answer() {
        let working = json!({"invocationId":"i","status":"working","progress":{"summary":"Chief is reading files, 3 steps in."}});
        let silent = with_follow(working.clone(), false);
        assert_eq!(
            silent["follow"]["progress"],
            "Chief is reading files, 3 steps in."
        );
        assert_eq!(silent["follow"]["read"], "discovery/i");
        assert!(
            silent["follow"]["updates"]
                .as_str()
                .unwrap()
                .contains("read help")
        );
        let pushed = with_follow(working, true);
        assert!(
            !pushed["follow"]["updates"]
                .as_str()
                .unwrap()
                .contains("read help")
        );
        assert!(
            pushed["follow"]["updates"]
                .as_str()
                .unwrap()
                .contains("also arrives")
        );
        let done = json!({"invocationId":"i","status":"completed"});
        assert!(with_follow(done, false).get("follow").is_none());
    }

    #[test]
    fn a_failed_turn_fails_the_ask_while_the_session_waits() {
        // The sequence a Chief turn records when its model call fails. The ask's error is
        // never the event's message (here a provider's upstream text): it is the typed
        // failure's sentence, with its code, whether sending again helps and its error id.
        let failed = |data: Value| {
            status(
                &[
                    json!({"type":"message.received"}),
                    json!({"type":"step.started"}),
                    json!({"type":"step.failed","data":data.clone()}),
                    json!({"type":"turn.failed","meta":{"id":"01JDXV"},"data":data}),
                    json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
                ],
                &[],
            )
        };
        let (state, error) = failed(json!({"code":"MODEL_CALL_FAILED",
            "message":"Upstream 429 from api.provider.example: org-7f3a quota exceeded"}));
        assert_eq!(state, "failed");
        let error = error.unwrap();
        assert_eq!(error["code"], -32000);
        assert_eq!(
            error["message"],
            "A model call failed. The work before it stands. Send a message to continue. (Error 01JDXV)"
        );
        assert_eq!(error["failure"]["code"], "model_call_failed");
        assert_eq!(error["failure"]["errorId"], "01JDXV");
        // Foundry, 25 November 2026: admission did not start the call. The ask says Hamster
        // failed, that sending it again will not help, and carries the error id.
        let (_, error) = failed(json!({"code":"MODEL_CALL_FAILED",
            "message":"Hosted model broker is unavailable.",
            "failure":{"code":"model_call_not_started","effect":"none","retryable":false,
                "reason":"The model call did not start.","next":"Send a message."}}));
        let error = error.unwrap();
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .starts_with("Hamster could not start the model call, so the model was not asked.")
        );
        assert_eq!(error["failure"]["retryable"], false);
        let refused = crate::error::ModelRefusal::ConversationModelBudgetUsed;
        let (_, error) = failed(json!({"code":"MODEL_CALL_FAILED","message":"anything",
            "details":{"personFacingReason":refused.code(),"retryable":true}}));
        let error = error.unwrap();
        assert_eq!(
            error["message"],
            format!("{} (Error 01JDXV)", refused.sentence())
        );
        assert_eq!(error["failure"]["code"], refused.code());
        // A failed session carries the reason the same way.
        let session = [
            json!({"type":"message.received"}),
            json!({"type":"session.failed","data":{"code":"MODEL_CALL_FAILED","message":"anything",
                "details":{"personFacingReason":refused.code()}}}),
        ];
        assert_eq!(
            status(&session, &[]).1.unwrap()["message"],
            refused.sentence()
        );
        // An agent from before agent-harness level 2 sends Studio's sentence as the message.
        let (_, error) = failed(json!({"code":"MODEL_CALL_FAILED","message":refused.sentence()}));
        assert!(
            error.unwrap()["message"]
                .as_str()
                .unwrap()
                .starts_with(refused.sentence())
        );
    }

    /// A failure that fails the same way again tells the agent not to ask again blindly.
    #[test]
    fn a_failure_that_will_not_pass_on_retry_says_so() {
        let turn = [
            json!({"type":"message.received"}),
            json!({"type":"turn.failed","data":{"code":"MODEL_CALL_FAILED",
                "failure":{"code":"model_call_not_started","retryable":false}}}),
        ];
        let (_, error) = status(&turn, &[]);
        let fields = failure(&turn, "https://studio.example", error);
        assert_eq!(fields["error"]["recovery"], NOT_RETRYABLE);
        let retryable = [
            json!({"type":"message.received"}),
            json!({"type":"turn.failed","data":{"code":"MODEL_CALL_FAILED",
                "failure":{"code":"model_reply_empty","retryable":true}}}),
        ];
        let (_, error) = status(&retryable, &[]);
        let fields = failure(&retryable, "https://studio.example", error);
        assert_eq!(fields["error"]["recovery"], ASK_AGAIN);
    }

    #[test]
    fn each_ask_reports_its_own_turn() {
        let turn = |id: &str, answer: &str| {
            vec![
                json!({"type":"message.received","meta":{"deliveryIds":[id]}}),
                json!({"type":"message.completed","data":{"message":answer}}),
                json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
            ]
        };
        let first = turn("d1", "First");
        let (a, b) = turn_range(&first, Some("d1"), &[], 1).unwrap();
        assert_eq!(
            status(&first[a..b], &[]),
            ("completed", Some(json!("First")))
        );
        // A follow-up delivered but not yet recorded is working, never the earlier answer.
        assert_eq!(turn_range(&first, Some("d2"), &[], 2), None);
        assert_eq!(status(&[], &[]).0, "working");
        let both = [first.clone(), turn("d2", "Second")].concat();
        let (a, b) = turn_range(&both, Some("d2"), &[], 2).unwrap();
        assert_eq!(
            status(&both[a..b], &[]),
            ("completed", Some(json!("Second")))
        );
        // Retrying the first ask's key still reports the first answer.
        let (a, b) = turn_range(&both, Some("d1"), &["d2"], 2).unwrap();
        assert_eq!(
            status(&both[a..b], &[]),
            ("completed", Some(json!("First")))
        );
        // Without delivery IDs, a follow-up waits until the agent records as many messages
        // as Studio delivered.
        let plain = vec![
            json!({"type":"message.received"}),
            json!({"type":"message.completed","data":{"message":"Old"}}),
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        ];
        assert_eq!(turn_range(&plain, Some("d2"), &[], 2), None);
        assert_eq!(turn_range(&plain, Some("d1"), &[], 1), Some((0, 3)));
    }

    /// Adam stamps events with delivery IDs it mints, not the one Studio sent (seen on the
    /// local stack): Studio's deliveries are matched to them in the order received.
    #[test]
    fn asks_find_their_turn_by_order_when_the_agent_mints_delivery_ids() {
        let delivery = |operation: &str| liveness::Delivery {
            actor: Uuid::nil(),
            operation: operation.into(),
            state: "complete".into(),
            at: chrono::Utc::now(),
            eve: format!("eve:browser:eve:op:{operation}"),
            queued: false,
            waiting: None,
            withdrawn: false,
        };
        let mut deliveries = liveness::Deliveries {
            accepted: vec![delivery("first")],
            refused: false,
        };
        let failed = vec![
            json!({"type":"turn.started","meta":{"deliveryIds":["u1"]}}),
            json!({"type":"message.received","meta":{"deliveryIds":["u1"]}}),
            json!({"type":"turn.failed","data":{"message":"model call failed"},"meta":{"deliveryIds":["u1"]}}),
            json!({"type":"session.waiting","data":{"wait":"next-user-message"},"meta":{"deliveryIds":["u1"]}}),
        ];
        let received = received_ids(&failed);
        assert_eq!(received, ["u1"]);
        let first = deliveries.recorded(&deliveries.accepted[0], &received);
        assert_eq!(first.as_deref(), Some("u1"));
        let (a, b) = turn_range(&failed, first.as_deref(), &[], 1).unwrap();
        assert_eq!(status(&failed[a..b], &[]).0, "failed");
        // A follow-up the agent has not received yet has no ID, so it is not the old turn.
        deliveries.accepted.insert(0, delivery("second"));
        assert_eq!(
            deliveries.recorded(&deliveries.accepted[0], &received),
            None
        );
        // Once received (here steered into one turn with the first), each keeps its own ID.
        let steered = [
            &failed[..],
            &[json!({"type":"message.received","meta":{"deliveryIds":["u1","u2"]}})],
        ]
        .concat();
        let received = received_ids(&steered);
        assert_eq!(received, ["u1", "u2"]);
        let ids: Vec<_> = deliveries
            .accepted
            .iter()
            .map(|d| deliveries.recorded(d, &received))
            .collect();
        assert_eq!(ids, [Some("u2".into()), Some("u1".into())]);
        // A native input-response turn is not the next user message. A pending
        // follow-up must not report that earlier turn's completed result.
        assert_eq!(
            deliveries.recorded(
                &deliveries.accepted[0],
                &[
                    "eve:browser:eve:op:first",
                    "eve:browser:eve:op:input-response",
                ],
            ),
            None
        );
        // Eve's own stamping, the ID Studio derived, is matched exactly.
        let eve = deliveries.accepted[1].eve.clone();
        assert_eq!(
            deliveries.recorded(&deliveries.accepted[1], &["other", &eve]),
            Some(eve)
        );
    }

    /// A read loads older history only until it holds the ask's own turn start.
    #[test]
    fn a_read_reaches_back_to_the_asks_turn() {
        let delivery = |eve: &str| liveness::Delivery {
            actor: Uuid::nil(),
            operation: eve.into(),
            state: "complete".into(),
            at: chrono::Utc::now(),
            eve: eve.into(),
            queued: false,
            waiting: None,
            withdrawn: false,
        };
        let ask = delivery("eve:browser:eve:op:first");
        let deliveries = liveness::Deliveries {
            accepted: vec![ask.clone()],
            refused: false,
        };
        let start = json!({"type":"message.received","meta":{"deliveryIds":[ask.eve]}});
        let step = json!({"type":"step.completed","meta":{"deliveryIds":[ask.eve]}});
        // The newest page begins after the turn's start: read back.
        assert!(!reaches_ask(
            std::slice::from_ref(&step),
            &deliveries,
            Some(&ask)
        ));
        assert!(reaches_ask(&[start, step.clone()], &deliveries, Some(&ask)));
        // A later native turn with another Eve ID does not stand in for the ask.
        let other = json!({"type":"turn.started","meta":{"deliveryIds":["eve:browser:eve:op:x"]}});
        assert!(!reaches_ask(&[other], &deliveries, Some(&ask)));
        // Minted or missing IDs: as many received messages as deliveries.
        let minted = liveness::Deliveries {
            accepted: vec![delivery("a"), delivery("b")],
            refused: false,
        };
        let received = |id: &str| json!({"type":"message.received","meta":{"deliveryIds":[id]}});
        assert!(!reaches_ask(
            &[received("u2")],
            &minted,
            minted.accepted.first()
        ));
        assert!(reaches_ask(
            &[received("u1"), received("u2")],
            &minted,
            minted.accepted.first()
        ));
        let plain = json!({"type":"message.received"});
        assert!(!reaches_ask(
            std::slice::from_ref(&plain),
            &minted,
            minted.accepted.first()
        ));
        assert!(reaches_ask(
            &[plain.clone(), plain],
            &minted,
            minted.accepted.first()
        ));
        assert!(reaches_ask(&[step], &deliveries, None));
    }

    #[test]
    fn failed_followup_before_message_receipt_is_not_left_working() {
        let events = vec![
            json!({"type":"message.received","meta":{"deliveryIds":["first"]}}),
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
            json!({"type":"turn.started","meta":{"deliveryIds":["followup"]}}),
            json!({"type":"turn.started","meta":{"deliveryIds":["followup"]}}),
            json!({"type":"session.failed","data":{"message":"context forbidden"}}),
        ];
        let received = received_ids(&events);
        assert_eq!(received, ["first", "followup"]);
        let (start, end) = turn_range(&events, Some(received[1]), &[], 2).unwrap();
        let (state, error) = status(&events[start..end], &[]);
        assert_eq!(state, "failed");
        assert_eq!(
            error.unwrap()["message"],
            "Hamster stopped before it finished. Send a message to continue."
        );
    }

    #[test]
    fn transcript_reduces_to_invocation_status() {
        let working = vec![
            json!({"type":"message.received"}),
            json!({"type":"actions.requested"}),
        ];
        assert_eq!(status(&working, &[]).0, "working");
        let done = vec![
            json!({"type":"message.received"}),
            json!({"type":"message.completed","data":{"message":"Answer"}}),
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        ];
        assert_eq!(status(&done, &[]), ("completed", Some(json!("Answer"))));
        let asking = vec![
            json!({"type":"message.received"}),
            json!({"type":"input.requested"}),
        ];
        assert_eq!(
            status(&asking, &[json!({"requestId":"q"})]).0,
            "input_required"
        );
        let failed = vec![
            json!({"type":"message.received"}),
            json!({"type":"session.failed","data":{"error":{"message":"boom"}}}),
        ];
        assert_eq!(
            status(&failed, &[]).1.unwrap()["message"],
            "Hamster stopped before it finished. Send a message to continue."
        );
    }

    /// The events the harness records for a turn that ends without an answer. Blank text gets no
    /// `message.completed`, and text before a tool call finishes with `tool-calls`.
    #[test]
    fn a_turn_that_ended_without_an_answer_fails_the_ask() {
        let received = json!({"type":"message.received"});
        let said = |text: Value, finish: &str| json!({"type":"message.completed","data":{"message":text,"finishReason":finish}});
        let line = said(json!("Let me look."), "tool-calls");
        let answer = said(json!("Ship on Friday."), "stop");
        let nothing = said(Value::Null, "stop");
        let completed = json!({"type":"turn.completed"});
        let cancelled = json!({"type":"turn.cancelled"});
        let asked = json!({"type":"input.requested","data":{"requests":[{"requestId":"q"}]}});
        let sign_in = json!({"type":"authorization.required"});
        let resolved = json!({"type":"input.resolved"});
        let waiting = json!({"type":"session.waiting","data":{"wait":"next-user-message"}});
        let code = |events: &[&Value]| {
            let turn: Vec<Value> = events.iter().map(|e| (*e).clone()).collect();
            let (state, detail) = status(&turn, &[]);
            assert_eq!(state, "failed", "{turn:?}");
            let error = detail.unwrap();
            assert_eq!(error["failure"]["retryable"], true);
            assert!(!error["message"].as_str().unwrap().contains("Chief"));
            error["failure"]["code"].as_str().unwrap().to_owned()
        };
        for empty in [
            vec![&received, &completed, &waiting],
            vec![&received, &nothing, &completed, &waiting],
            vec![&received, &line, &completed, &waiting],
            // The person answered a question, which kept the turn open, then it said nothing.
            vec![&received, &asked, &resolved, &completed, &waiting],
            vec![&received, &line, &asked, &resolved, &completed, &waiting],
            // The same, where the question ended the turn.
            vec![
                &received, &line, &asked, &completed, &waiting, &resolved, &completed, &waiting,
            ],
        ] {
            assert_eq!(code(&empty), "model_reply_empty");
        }
        for stopped in [
            vec![&received, &cancelled, &waiting],
            vec![&received, &line, &cancelled, &waiting],
            vec![
                &received, &asked, &completed, &waiting, &cancelled, &waiting,
            ],
        ] {
            assert_eq!(code(&stopped), "turn_stopped");
        }

        let reads = |events: &[&Value]| {
            let turn: Vec<Value> = events.iter().map(|e| (*e).clone()).collect();
            status(&turn, &[])
        };
        let answered = ("completed", Some(json!("Ship on Friday.")));
        assert_eq!(
            reads(&[&received, &line, &answer, &completed, &waiting]),
            answered
        );
        assert_eq!(
            reads(&[
                &received, &line, &asked, &resolved, &answer, &completed, &waiting
            ]),
            answered
        );
        // Stopped after its whole answer was written.
        assert_eq!(
            reads(&[&received, &line, &answer, &cancelled, &waiting]),
            answered
        );
        // A second question still waits after the first is answered.
        assert_eq!(
            reads(&[&received, &asked, &resolved, &asked, &completed, &waiting]),
            ("working", None)
        );
        // A card that the person can act on is the answer. Hidden tool calls, a card that only
        // reports, and a card of a stopped turn are not.
        let tool = |name: &str, output: Value| json!({"type":"action.result","data":{"result":{"toolName":name,"output":output}}});
        let connect = tool(
            "source_readiness",
            json!({"provider":"github","sourceReady":false,"githubConnected":false}),
        );
        let ready = tool(
            "source_readiness",
            json!({"provider":"github","sourceReady":true}),
        );
        let hidden = tool("knowledge_files", json!({"documents":[]}));
        let decision = |allowed: bool| {
            tool(
                "knowledge_get",
                json!({"card":{"kind":"decision","title":"Ship on Friday","summary":"Waiting for a decision.",
                    "link":{"url":"https://studio.example/knowledge/1","label":"Open"},
                    "actions":[{"id":"accept","label":"Accept","style":"primary","operation":"knowledge.decide","needs":"decide","allowed":allowed}]}}),
            )
        };
        let (open, closed) = (decision(true), decision(false));
        for card in [&connect, &open] {
            assert_eq!(
                reads(&[&received, &line, card, &completed, &waiting]),
                ("completed", Some(json!("Let me look.")))
            );
            assert_eq!(
                reads(&[&received, card, &completed, &waiting]),
                ("completed", Some(json!("The next step is yours.")))
            );
            assert_eq!(
                code(&[&received, card, &cancelled, &waiting]),
                "turn_stopped"
            );
        }
        for silent in [&hidden, &ready, &closed] {
            assert_eq!(
                code(&[&received, &line, silent, &completed, &waiting]),
                "model_reply_empty"
            );
        }
        // A later turn of the same ask that had nothing to add leaves the answer.
        assert_eq!(
            reads(&[
                &received, &answer, &completed, &waiting, &nothing, &completed, &waiting
            ]),
            answered
        );
        // A turn that waits for a person has not ended, also for a reader who is not asked.
        assert_eq!(
            reads(&[&received, &asked, &completed, &waiting]),
            ("working", None)
        );
        assert_eq!(
            reads(&[&received, &sign_in, &completed, &waiting]),
            ("working", None)
        );
        // Still running.
        assert_eq!(reads(&[&received, &line]), ("working", None));
        assert_eq!(reads(&[&received, &completed]), ("working", None));
    }

    #[test]
    fn input_preface_picks_last_message_after_last_input_resolved() {
        let none = vec![
            json!({"type":"message.received"}),
            json!({"type":"input.requested"}),
        ];
        assert_eq!(input_preface(&none), None);

        let before_question = vec![
            json!({"type":"message.received"}),
            json!({"type":"message.completed","data":{"message":"  First draft  "}}),
            json!({"type":"message.completed","data":{"message":"  Here is what I found.  "}}),
            json!({"type":"input.requested"}),
        ];
        assert_eq!(
            input_preface(&before_question).as_deref(),
            Some("Here is what I found.")
        );

        let after_resolved_without_new_text = vec![
            json!({"type":"message.completed","data":{"message":"Old findings"}}),
            json!({"type":"input.requested"}),
            json!({"type":"input.resolved"}),
            json!({"type":"message.completed","data":{"message":"   "}}),
            json!({"type":"input.requested"}),
        ];
        assert_eq!(input_preface(&after_resolved_without_new_text), None);

        let after_resolved_with_new_text = vec![
            json!({"type":"message.completed","data":{"message":"Old findings"}}),
            json!({"type":"input.requested"}),
            json!({"type":"input.resolved"}),
            json!({"type":"message.completed","data":{"message":"Updated findings"}}),
            json!({"type":"input.requested"}),
        ];
        assert_eq!(
            input_preface(&after_resolved_with_new_text).as_deref(),
            Some("Updated findings")
        );
    }

    /// Drive `settle` with scripted live-read signals and re-read results. A missing signal
    /// is silence (the read never returns); a missing re-read never returns either.
    async fn settle_with(
        first: Value,
        signals: Vec<AppResult<Signal>>,
        rereads: Vec<AppResult<Value>>,
        wait: Duration,
    ) -> (Value, usize, Vec<Option<String>>) {
        let signals = std::sync::Mutex::new(signals.into_iter());
        let rereads = std::sync::Mutex::new(rereads.into_iter());
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let reports = std::sync::Mutex::new(Vec::new());
        let settled = settle(
            first,
            Instant::now() + wait,
            || async {
                let next = signals.lock().unwrap().next();
                match next {
                    Some(signal) => signal,
                    None => std::future::pending().await,
                }
            },
            || async {
                reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let next = rereads.lock().unwrap().next();
                match next {
                    Some(value) => value,
                    None => std::future::pending().await,
                }
            },
            |message| {
                reports.lock().unwrap().push(message);
                async {}
            },
        )
        .await;
        (settled, reads.into_inner(), reports.into_inner().unwrap())
    }

    fn moved(decisive: bool, tool: Option<&str>) -> AppResult<Signal> {
        Ok(Signal::Moved {
            decisive,
            activity: tool.map(|t| format!("Chief is running {t}.")),
        })
    }

    fn working() -> Value {
        json!({"invocationId":"i","status":"working","pollAfterMs":POLL_AFTER_MS})
    }

    #[tokio::test]
    async fn held_ask_returns_on_the_event_that_settles_it() {
        let done = json!({"invocationId":"i","status":"completed","result":{"text":"Answer"}});
        let (value, reads, reports) = settle_with(
            working(),
            vec![
                moved(false, Some("orient")),
                moved(false, Some("orient")),
                moved(true, None),
            ],
            vec![Ok(done.clone())],
            Duration::from_secs(5),
        )
        .await;
        assert_eq!(
            (value, reads),
            (done, 1),
            "only the decisive event re-reads"
        );
        assert_eq!(
            reports,
            [Some("Chief is running orient.".to_owned())],
            "a running tool is reported once"
        );
        for state in ["failed", "input_required"] {
            let end = json!({"invocationId":"i","status":state});
            let (value, reads, _) = settle_with(
                working(),
                vec![moved(true, None)],
                vec![Ok(end.clone())],
                Duration::from_secs(5),
            )
            .await;
            assert_eq!((value, reads), (end, 1));
        }
    }

    #[tokio::test]
    async fn settled_or_retried_asks_return_without_waiting() {
        let done = json!({"invocationId":"i","status":"completed","result":{"text":"A"}});
        let (value, reads, reports) =
            settle_with(done.clone(), vec![], vec![], Duration::from_secs(5)).await;
        assert_eq!((value, reads, reports.len()), (done, 0, 0));
    }

    #[tokio::test]
    async fn the_deadline_bounds_a_silent_read_and_a_hanging_reread() {
        for (signals, rereads) in [
            (vec![], vec![]),
            (vec![moved(true, None)], vec![]),
            (vec![moved(false, None), Ok(Signal::Quiet)], vec![]),
        ] {
            let started = Instant::now();
            let (value, _, _) =
                settle_with(working(), signals, rereads, Duration::from_millis(50)).await;
            assert!(started.elapsed() < Duration::from_secs(1));
            assert_eq!(value, working());
        }
    }

    #[tokio::test]
    async fn quiet_steps_keep_progress_alive_without_rereading() {
        let (value, reads, reports) = settle_with(
            working(),
            vec![Ok(Signal::Quiet), Ok(Signal::Quiet)],
            vec![],
            Duration::from_millis(50),
        )
        .await;
        assert_eq!((value, reads), (working(), 0));
        assert_eq!(reports, [None, None]);
    }

    #[tokio::test]
    async fn a_lost_session_rereads_once_and_stops() {
        let failed =
            json!({"invocationId":"i","status":"failed","error":{"reason":"session_ended"}});
        let (value, reads, _) = settle_with(
            working(),
            vec![Ok(Signal::Lost)],
            vec![Ok(failed.clone())],
            Duration::from_secs(5),
        )
        .await;
        assert_eq!((value, reads), (failed, 1));
        let started = Instant::now();
        let (value, reads, _) = settle_with(
            working(),
            vec![Ok(Signal::Lost), Ok(Signal::Lost)],
            vec![Ok(working()), Ok(working())],
            Duration::from_secs(5),
        )
        .await;
        assert_eq!((value, reads), (working(), 1));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn a_failed_read_or_reread_returns_the_last_working_result() {
        let (value, reads, _) = settle_with(
            working(),
            vec![Err(AppError::Unavailable("gone".into()))],
            vec![],
            Duration::from_secs(5),
        )
        .await;
        assert_eq!((value, reads), (working(), 0));
        let (value, reads, _) = settle_with(
            working(),
            vec![moved(true, None)],
            vec![Err(AppError::Unauthorized)],
            Duration::from_secs(5),
        )
        .await;
        assert_eq!((value, reads), (working(), 1));
    }

    #[test]
    fn events_are_classified_by_whether_they_can_settle_the_ask() {
        assert_eq!(
            signal(&[
                json!({"type":"step.started"}),
                json!({"type":"action.input.appended","data":{"toolName":"orient"}}),
                json!({"type":"message.appended","data":{"messageDelta":"Hel"}}),
            ]),
            Signal::Moved {
                decisive: false,
                activity: Some("Chief is running orient.".into())
            }
        );
        assert_eq!(
            signal(&[
                json!({"type":"step.started"}),
                json!({"type":"actions.requested","data":{"actions":[{"kind":"tool-call","toolName":"source_readiness","input":{}}]}}),
            ]),
            Signal::Moved {
                decisive: false,
                activity: Some("Chief is running source_readiness.".into())
            }
        );
        for decisive in ["session.waiting", "turn.failed", "input.requested"] {
            assert!(matches!(
                signal(&[json!({"type":decisive})]),
                Signal::Moved {
                    decisive: true,
                    activity: None
                }
            ));
        }
    }

    #[test]
    fn the_held_ask_stays_below_client_tool_timeouts() {
        assert!(ASK_WAIT < Duration::from_secs(60) && ASK_REVALIDATE < ASK_WAIT);
    }

    #[test]
    fn keys_map_to_stable_bounded_operations() {
        let project = Uuid::new_v4();
        let (a, b) = operations(project, "task-123").unwrap();
        assert_eq!(
            operations(project, "task-123").unwrap(),
            (a.clone(), b.clone())
        );
        assert_ne!(operations(Uuid::new_v4(), "task-123").unwrap().0, a);
        assert!(a.starts_with("mcp-invocation-") && b.ends_with("-start"));
        assert!(operations(project, "").is_err() && operations(project, &"x".repeat(129)).is_err());
        assert!(operations(project, &"x".repeat(128)).is_ok());
    }

    #[test]
    fn results_are_the_reply_text() {
        assert_eq!(
            result(json!("plain"), "https://studio.example"),
            json!({"text":"plain"})
        );
        assert_eq!(
            result(json!("{\"ok\":1}"), "https://studio.example"),
            json!({"text":"{\"ok\":1}"}),
            "a reply that looks like JSON stays text, whatever the body asked for"
        );
    }

    /// A rate-limited ask's error names the model as Settings names it and carries the absolute
    /// link to the model choice, so an agent (or Slack) can give it to the person.
    #[test]
    fn a_rate_limited_ask_names_the_model_and_carries_the_settings_link() {
        let mut failed = TurnFailure::latest(&[
            json!({"type":"step.started","data":{"turnId":"t","modelId":"bedrock/us.anthropic.claude-sonnet-4-6"}}),
            json!({"type":"turn.failed","meta":{"id":"e1"},"data":{"turnId":"t","code":"MODEL_CALL_FAILED",
                "details":{"personFacingReason":"model_provider_rate_limited","errorId":"e1"}}}),
        ])
        .unwrap();
        failed.name_model("Anthropic: Claude Sonnet 4.6");
        let link = crate::provider_models::rate_limit_hint::link_on(
            "https://studio.example",
            true,
            crate::provider_models::rate_limit_hint::LINK_TEXT,
        );
        let error = with_settings_link(failed_error(&failed), Some(link));
        assert_eq!(
            error["message"],
            "The model provider is rate limiting Claude Sonnet 4.6, so the model was not asked. Try again in a few minutes, or choose another model in Settings. (Error e1)"
        );
        assert_eq!(
            error["failure"]["settings"],
            json!({"label":"choose another model in Settings",
                "url":"https://studio.example/#settings/instance-inference?tab=models"})
        );
        assert!(with_settings_link(failed_error(&failed), None)["failure"]["settings"].is_null());
    }

    /// An ask that does not fit in the model's context carries the same link, for the words of
    /// its own sentence.
    #[test]
    fn an_ask_that_does_not_fit_carries_the_settings_link() {
        let failed = TurnFailure::from_event(&json!({"type":"turn.failed","data":{
            "failure":{"code":"conversation_too_long","retryable":false}}}))
        .unwrap();
        let label = crate::provider_models::rate_limit_hint::link_text(&failed).unwrap();
        let link =
            crate::provider_models::rate_limit_hint::link_on("https://studio.example", true, label);
        let error = with_settings_link(failed_error(&failed), Some(link));
        assert!(error["message"].as_str().unwrap().contains(label));
        assert_eq!(
            error["failure"]["settings"],
            json!({"label":"choose a model with a larger context in Settings",
                "url":"https://studio.example/#settings/instance-inference?tab=models"})
        );
    }
}
