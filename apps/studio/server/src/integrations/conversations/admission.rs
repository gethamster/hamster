//! Browser Chief admission is durable before a workspace or session is ready.
//! Failed starts retain saved input without erasing an earlier uncertain delivery.
//! A bot's `create discovery` ask that found Chief's workspace starting waits in the same
//! queue (`queue_ask`), bounded and under its connection's authority.
use super::*;
use crate::integrations::external_agents::{LOST_AFTER, NOT_DELIVERED, NOT_SENT, UNCONFIRMED};
use axum::http::HeaderMap;
use std::sync::LazyLock;
use tokio::sync::Notify;

/// Process-local wakeup for the Chief message dispatcher so a newly queued browser or bot
/// message dispatches right away instead of waiting up to 1 s for the next polling tick.
/// Multi-pod deployments still rely on the 1 s poll as a fallback.
static DISPATCH_WAKE: LazyLock<Notify> = LazyLock::new(Notify::new);
/// Process-local wakeup for `observe(?wait=true)` long-polls once `dispatch_one` settles a
/// queued message, eliminating up to 1 s of post-delivery polling latency before streaming opens.
static SETTLED_WAKE: LazyLock<Notify> = LazyLock::new(Notify::new);

pub fn dispatch_wake() -> &'static Notify {
    &DISPATCH_WAKE
}

fn settled_wake() -> &'static Notify {
    &SETTLED_WAKE
}

const QUEUED_AT: &str = "queuedAt";
const BROWSER: &str = "browserAdmission";
/// The connection of a bot's queued ask, whose authority is checked again at dispatch.
const GRANT: &str = "grantId";
const OBSERVE_SECONDS: u64 = 25;
/// When Studio found that no session received this delivered message. Set once, so the
/// message is recovered once.
const UNRECEIVED: &str = "unreceivedAt";
/// How long a session has to receive a message it accepted. It receives one within
/// seconds; after this, an accepted message without `message.received` did not arrive.
const UNRECEIVED_AFTER_SECONDS: f64 = 60.0;
const NOT_RECEIVED: &str = "Chief did not receive this message. Send it again.";
/// The result code of a queued message whose workspace waits to start (`waiting`).
pub(crate) const WAITING: &str = "workspace_waiting";
/// Why an ask is refused before it is queued: with no model, Chief's workspace never answers.
pub(crate) const NO_MODEL: &str = "Chief has no model yet. Open Settings → Inference under Instance, connect one on Connections, then choose Chief's model on Models.";

async fn refuse_without_model(state: &AppState) -> AppResult<()> {
    if crate::provider_models::chief_has_model(&state.pool).await? {
        Ok(())
    } else {
        Err(AppError::Invalid(NO_MODEL.into()))
    }
}

/// SQL for "the conversation's stored events show that a session received the browser
/// message of operation row `alias`".
fn received(alias: &str) -> String {
    format!(
        "EXISTS(SELECT 1 FROM conversation_events e WHERE e.conversation_id={alias}.resource_id AND e.event->>'type'='message.received' AND e.event->'data'->>'kind' IS NULL AND e.event->'meta'->'deliveryIds' @> jsonb_build_array({alias}.request->>'eventDeliveryId'))"
    )
}

pub(super) fn requested(headers: &HeaderMap) -> bool {
    headers
        .get_all("prefer")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .any(|value| {
            value
                .split(',')
                .any(|preference| preference.trim().eq_ignore_ascii_case("respond-async"))
        })
}

async fn personal(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    action: &str,
) -> AppResult<Conversation> {
    let conversation = authorized(state, actor, id, action).await?;
    let eligible: bool = sqlx::query_scalar("SELECT creator_id=$2 AND application_id='system-agent' AND thread_id IS NULL AND project_id IS NOT NULL AND NOT isolated AND NOT EXISTS(SELECT 1 FROM intelligence_external_native_sessions WHERE conversation_id=$1) FROM agent_conversations WHERE id=$1")
        .bind(id).bind(actor).fetch_one(&state.pool).await?;
    if !eligible || state.authz.external_grant_id().is_some() {
        return Err(AppError::Forbidden);
    }
    Ok(conversation)
}

pub(super) async fn accept(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    input: &Message,
    chat: Option<&Value>,
) -> AppResult<Response> {
    if input.text.trim().is_empty() || input.text.len() > MESSAGE_MAX {
        return Err(AppError::Invalid(
            "Enter a message of at most 32,000 bytes.".into(),
        ));
    }
    let conversation = personal(state, actor, id, "comment").await?;
    refuse_without_model(state).await?;
    // A reply carries the conversation on: its ended questions leave the person's list.
    super::questions::clear_on_reply(&state.pool, id, actor).await?;
    let mut payload = json!({"text":input.text,"sourceKind":"human"});
    // Where the message came from, told to Chief as host context when it is sent.
    if let Some(chat) = chat {
        payload["chat"] = chat.clone();
    }
    let mut payload = super::stored_order(payload);
    let mut tx = state.pool.begin().await?;
    // Admission changes no policy. Share the dispatch guard so another runtime
    // request cannot delay acknowledgement, while revocation still waits for commit.
    crate::authz::share_organization(&mut tx, conversation.org)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    state
        .authz
        .check(actor, conversation.org, id, "comment")
        .await?;
    // The timestamp is assigned under this lock, so retries never reorder admissions.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("chief-admit:{id}"))
        .execute(&mut *tx)
        .await?;
    // A browser retry from before async admission keeps its original payload hash.
    let prior: Option<Value> = sqlx::query_scalar("SELECT request FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND actor_id=$3 AND operation_id=$4 AND action='agent_message'")
        .bind(conversation.org).bind(id).bind(actor).bind(&input.operation_id).fetch_optional(&mut *tx).await?;
    if prior.is_some_and(|request| request.get("sourceKind").is_none()) {
        payload
            .as_object_mut()
            .expect("message payload is an object")
            .remove("sourceKind");
    }
    let row = operations::reserve_in_tx(
        &mut tx,
        conversation.org,
        id,
        actor,
        &input.operation_id,
        "agent_message",
        &payload,
    )
    .await?;
    let mut status: String = row.get("state");
    let mut result: Option<Value> = row.get("result");
    if status == "complete" {
        tx.commit().await?;
        if row.get::<Value, _>("request")[BROWSER] == true {
            let delivery = row.get::<Value, _>("request")["eventDeliveryId"].clone();
            return Ok(Json(json!({"conversationId":id,"operationId":input.operation_id,"deliveryId":delivery,"state":status,"result":result})).into_response());
        }
        return Ok(Json(result).into_response());
    }
    if status == "rejected" && row.get::<Value, _>("request")[BROWSER] != true {
        sqlx::query("UPDATE backend_operations SET state='pending',result=NULL WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3")
            .bind(conversation.org).bind(actor).bind(&input.operation_id).execute(&mut *tx).await?;
        status = "pending".into();
        result = None;
    }
    if row.get::<Value, _>("request")[BROWSER] != true
        && row.get::<Option<bool>, _>("leased") == Some(true)
    {
        return Err(AppError::Unavailable(
            "This message is already being delivered. Retry with the same operation ID.".into(),
        ));
    }
    sqlx::query("UPDATE backend_operations SET request=request||jsonb_build_object('browserAdmission',true,'queuedAt',clock_timestamp()) WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND NOT request ? 'queuedAt'")
        .bind(conversation.org).bind(actor).bind(&input.operation_id).execute(&mut *tx).await?;
    tx.commit().await?;
    dispatch_wake().notify_one();
    Ok((StatusCode::ACCEPTED, [("preference-applied", "respond-async")], Json(json!({"conversationId":id,"operationId":input.operation_id,"state":status,"result":result}))).into_response())
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct ObserveQuery {
    #[serde(default)]
    wait: bool,
}

/// Long-polls only the submitted operation. Runtime events retain their own stream.
pub(super) async fn observe(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((id, operation)): Path<(Uuid, String)>,
    Query(query): Query<ObserveQuery>,
) -> AppResult<Json<Value>> {
    operations::validate_operation(&operation)?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(OBSERVE_SECONDS);
    loop {
        // Register the wakeup before querying Postgres so a settlement that commits between
        // our query and the select cannot be missed (`notify_waiters` only wakes enabled waiters).
        let settled = settled_wake().notified();
        tokio::pin!(settled);
        settled.as_mut().enable();
        if !crate::auth::session_active(&state, user.session_id, user.user_id).await? {
            return Err(AppError::Unauthorized);
        }
        let conversation = personal(&state, user.user_id, id, "read").await?;
        let row = sqlx::query("SELECT state,result,request->>'eventDeliveryId' AS event_delivery FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND actor_id=$3 AND operation_id=$4 AND action='agent_message' AND request->>'browserAdmission'='true'")
            .bind(conversation.org).bind(id).bind(user.user_id).bind(&operation).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
        let status: String = row.get("state");
        let result: Option<Value> = row.get("result");
        let delivery: Option<String> = row.get("event_delivery");
        if !query.wait
            || matches!(status.as_str(), "complete" | "rejected")
            || tokio::time::Instant::now() >= deadline
            || result
                .as_ref()
                .is_some_and(|value| value["code"] == "workspace_start_failed")
        {
            return Ok(Json(
                json!({"conversationId":id,"operationId":operation,"deliveryId":delivery,"state":status,"result":result}),
            ));
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            _ = &mut settled => {}
        }
    }
}

pub(super) async fn pending(
    state: &AppState,
    conversation: &Conversation,
    actor: Uuid,
) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(&format!("SELECT o.operation_id,o.request->>'text' AS text,o.request->>'eventDeliveryId' AS event_delivery,o.state,o.result FROM backend_operations o WHERE o.org_id=$1 AND o.resource_id=$2 AND o.actor_id=$3 AND o.action='agent_message' AND o.request->>'browserAdmission'='true' AND NOT {} ORDER BY (o.request->>'queuedAt')::timestamptz,o.operation_id LIMIT 50", received("o")))
        .bind(conversation.org).bind(conversation.id).bind(actor).fetch_all(&state.pool).await?;
    Ok(rows.into_iter().map(|row| {
        let operation: String = row.get("operation_id");
        json!({"operationId":operation,"deliveryId":row.get::<Option<String>,_>("event_delivery").unwrap_or_else(||format!("{actor}:{operation}")),"text":row.get::<String,_>("text"),"state":row.get::<String,_>("state"),"result":row.get::<Option<Value>,_>("result")})
    }).collect())
}

/// Recovers this person's messages that a session accepted and never received: its run
/// belongs to a build no worker claims, or its sandbox went away before the message ran.
/// The caller has just copied the session's events, so a message they lack did not arrive.
///
/// The message goes back to the queue under its own delivery identity. A session that did
/// receive it ignores the repeat, and one that cannot run it refuses it, which starts the
/// conversation's next session. When a later message of the person has already arrived, the
/// lost one is not answered out of order: it is reported as not received.
pub(super) async fn recover_unreceived(
    state: &AppState,
    conversation: &Conversation,
    actor: Uuid,
) -> AppResult<()> {
    let later = "((l.request->>'queuedAt')::timestamptz,l.operation_id)>((u.request->>'queuedAt')::timestamptz,u.operation_id)";
    let recovered: Vec<String> = sqlx::query_scalar(&format!(
        "UPDATE backend_operations o SET state=CASE WHEN x.overtaken THEN 'rejected' ELSE 'pending' END,result=CASE WHEN x.overtaken THEN $5::jsonb END,lease_until=NULL,updated_at=now(),request=o.request||jsonb_build_object('{UNRECEIVED}',clock_timestamp()) \
         FROM (SELECT u.operation_id,EXISTS(SELECT 1 FROM backend_operations l WHERE l.org_id=u.org_id AND l.resource_id=u.resource_id AND l.actor_id=u.actor_id AND l.action='agent_message' AND l.request->>'browserAdmission'='true' AND {later} AND {}) AS overtaken \
         FROM backend_operations u WHERE u.org_id=$1 AND u.resource_id=$2 AND u.actor_id=$3 AND u.action='agent_message' AND u.request->>'browserAdmission'='true' AND u.state='complete' AND u.request ? 'eventDeliveryId' AND NOT u.request ? '{GRANT}' AND NOT u.request ? '{UNRECEIVED}' AND u.updated_at<=now()-make_interval(secs=>$4) AND NOT {}) x \
         WHERE o.org_id=$1 AND o.actor_id=$3 AND o.operation_id=x.operation_id AND o.state='complete' AND NOT o.request ? '{UNRECEIVED}' RETURNING o.state",
        received("l"),
        received("u"),
    ))
    .bind(conversation.org)
    .bind(conversation.id)
    .bind(actor)
    .bind(UNRECEIVED_AFTER_SECONDS)
    .bind(json!({"error":NOT_RECEIVED,"code":"not_received"}))
    .fetch_all(&state.pool)
    .await?;
    if !recovered.is_empty() {
        let resent = recovered.iter().filter(|state| *state == "pending").count();
        tracing::info!(
            conversation = %conversation.id,
            resent,
            reported = recovered.len() - resent,
            "No session received a delivered Chief message; recovering it"
        );
    }
    Ok(())
}

/// Whether this message operation waits in, or went through, the Chief message queue.
pub(crate) async fn queued(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    operation: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND action='agent_message' AND request->>'browserAdmission'='true')")
        .bind(org).bind(actor).bind(operation).fetch_one(&state.pool).await?)
}

/// Queues a bot's ask whose delivery the workspace refused while starting, in its own
/// reservation row, for `dispatch_one` to send once the route is active, and says whether it
/// did. Only a `pending` row is queued, one no attempt ever sent (`send_scoped` keeps a
/// starting refusal of a never-sent ask `pending`), and only once: an uncertain, finished,
/// failed, queued or in-flight row is left as it is, under the same row lock every delivery
/// attempt takes.
pub(crate) async fn queue_ask(
    state: &AppState,
    org: Uuid,
    conversation: Uuid,
    actor: Uuid,
    operation: &str,
    grant: Uuid,
    refused: &AppError,
) -> AppResult<bool> {
    refuse_without_model(state).await?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("chief-admit:{conversation}"))
        .execute(&mut *tx)
        .await?;
    let queued = sqlx::query("UPDATE backend_operations SET state='pending',result=$6,updated_at=now(),request=request||jsonb_build_object('browserAdmission',true,'queuedAt',clock_timestamp(),'grantId',$5::text) WHERE org_id=$1 AND resource_id=$2 AND actor_id=$3 AND operation_id=$4 AND action='agent_message' AND state='pending' AND (lease_until IS NULL OR lease_until<=now()) AND NOT request ? 'browserAdmission'")
        .bind(org).bind(conversation).bind(actor).bind(operation).bind(grant.to_string()).bind(waiting(refused))
        .execute(&mut *tx).await?.rows_affected() == 1;
    tx.commit().await?;
    if queued {
        dispatch_wake().notify_one();
    }
    Ok(queued)
}

/// What a message stores while it waits for a workspace that waits to start: why it waits,
/// for the pane and for the bot that asked.
fn waiting(error: &AppError) -> Option<Value> {
    crate::team_work::workspace::waits_to_start(error)
        .then(|| json!({"error": error.to_string(), "code": WAITING}))
}

/// Ends a queued message that can never be sent, as the person reads a message that was
/// not sent (or, once a send was attempted, one whose delivery is unconfirmed).
async fn not_sendable(state: &AppState, org: Uuid, actor: Uuid, operation: &str) -> AppResult<()> {
    let not_sent = json!({"error":NOT_SENT,"reason":"not_sent"});
    let unconfirmed = json!({"error":UNCONFIRMED,"reason":"unconfirmed"});
    sqlx::query("UPDATE backend_operations SET state='rejected',result=CASE WHEN state='pending' THEN $4 ELSE $5 END,lease_until=NULL,updated_at=now() WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3 AND action='agent_message' AND state IN ('pending','dispatching','unknown') AND (lease_until IS NULL OR lease_until<=now())")
        .bind(org)
        .bind(actor)
        .bind(operation)
        .bind(not_sent)
        .bind(unconfirmed)
        .execute(&state.pool)
        .await?;
    Ok(())
}

/// Dispatches the oldest unsettled browser admission of one available conversation.
/// Durable timestamps and leases survive Studio restart and concurrent dispatchers.
pub async fn dispatch_one(state: &AppState) -> AppResult<bool> {
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query("SELECT o.org_id,o.resource_id,o.actor_id,o.operation_id,o.request,COALESCE(o.request ? 'grantId' AND (o.request->>'queuedAt')::timestamptz<=now()-make_interval(mins=>$1),false) AS expired FROM backend_operations o WHERE o.action='agent_message' AND o.request->>'browserAdmission'='true' AND o.state IN ('pending','dispatching','unknown') AND (o.lease_until IS NULL OR o.lease_until<=now()) AND NOT EXISTS(SELECT 1 FROM backend_operations prior WHERE prior.resource_id=o.resource_id AND prior.action='agent_message' AND prior.request->>'browserAdmission'='true' AND prior.state NOT IN ('complete','rejected') AND ((prior.request->>'queuedAt')::timestamptz,prior.operation_id)<((o.request->>'queuedAt')::timestamptz,o.operation_id)) ORDER BY o.updated_at,o.operation_id FOR UPDATE OF o SKIP LOCKED LIMIT 1")
        .bind(LOST_AFTER.num_minutes() as i32)
        .fetch_optional(&mut *tx).await?;
    let Some(row) = row else {
        return Ok(false);
    };
    let org: Uuid = row.get("org_id");
    let id: Uuid = row.get("resource_id");
    let actor: Uuid = row.get("actor_id");
    let operation: String = row.get("operation_id");
    let mut payload: Value = row.get("request");
    payload
        .as_object_mut()
        .ok_or_else(|| AppError::Invalid("Invalid stored message.".into()))?
        .remove(QUEUED_AT);
    payload
        .as_object_mut()
        .expect("validated message object")
        .remove(BROWSER);
    payload
        .as_object_mut()
        .expect("validated message object")
        .remove("eventDeliveryId");
    payload
        .as_object_mut()
        .expect("validated message object")
        .remove(UNRECEIVED);
    // A bot's queued ask: sent as the bot's words, under its connection's current
    // authority, and refused once it has waited `LOST_AFTER`.
    let grant = payload
        .as_object_mut()
        .expect("validated message object")
        .remove(GRANT)
        .and_then(|grant| grant.as_str()?.parse::<Uuid>().ok());
    let expired: bool = row.get("expired");
    let legacy = payload.get("sourceKind").is_none();
    let source = payload["sourceKind"].as_str().unwrap_or("human").to_owned();
    // Release selection before begin's operation lock. A competing worker can claim this
    // same operation, but only the worker with its live lease can dispatch it.
    tx.commit().await?;
    let lease = match operations::begin_admission(state, org, id, actor, &operation, &payload).await
    {
        Ok(operations::Reservation::Held(lease)) => lease,
        Ok(operations::Reservation::Complete(_)) | Err(AppError::Unavailable(_)) => {
            return Ok(false);
        }
        Err(AppError::Conflict(_)) => {
            // Its stored copy no longer hashes to the request it was accepted as (one queued
            // before requests were built in stored key order), so it can never be sent. Left
            // waiting, it would stay first in line and hold every later queued message.
            tracing::warn!(conversation = %id, %operation, "a queued message cannot be sent; it is marked as not sent");
            not_sendable(state, org, actor, &operation).await?;
            return Ok(true);
        }
        Err(error) => return Err(error),
    };
    if grant.is_some() && expired {
        // The bot reads this ask as failed from now on, so it is never sent later.
        let (reason, message) = if lease.was_pending() {
            ("not_sent", NOT_SENT)
        } else {
            ("unconfirmed", UNCONFIRMED)
        };
        let refused = json!({"error":message,"reason":reason});
        operations::finish_as(
            state,
            org,
            actor,
            &operation,
            &lease,
            "rejected",
            Some(&refused),
        )
        .await?;
        return Ok(false);
    }
    let text = payload["text"]
        .as_str()
        .ok_or_else(|| AppError::Invalid("Invalid stored message.".into()))?;
    let mut delivery_started = false;
    let mut authority = None;
    let result = async {
        let routed = match grant {
            Some(grant) => {
                let (scoped, guard) =
                    crate::integrations::external_agents::queued_authority(state, grant, id)
                        .await?;
                authority = Some(guard);
                scoped
            }
            None => {
                personal(state, actor, id, "comment").await?;
                state.clone()
            }
        };
        let conversation = load(&routed, actor, id, "comment").await?;
        let principal = crate::agent_access::local_principal()?;
        let delivery = crate::intelligence::presentation::eve_delivery(
            &principal,
            org,
            id,
            conversation.session_actor(actor),
            &format!("{actor}:{operation}"),
        );
        operations::record_event_delivery(state, org, actor, &operation, &lease, &delivery).await?;
        delivery_started = true;
        send_upstream(
            &routed,
            actor,
            &conversation,
            &operation,
            &json!(text),
            None,
            &source,
            legacy,
            Sending {
                dispatch: operations::Dispatch::Queued,
                wait: None,
            },
        )
        .await
    }
    .await;
    match &result {
        Ok(receipt) => {
            operations::finish_as(
                state,
                org,
                actor,
                &operation,
                &lease,
                "complete",
                Some(receipt),
            )
            .await?;
            settled_wake().notify_waiters();
            if grant.is_some() {
                crate::chat::worker::notify_invocation_updated(&state.pool, id).await;
            }
            // An ask the person's own agent relayed over MCP is their words too, for
            // vocabulary; memory takes only what they typed.
            let personal = matches!(source.as_str(), "human" | "external_agent");
            if !legacy
                && personal
                && let Some(words) =
                    super::own_words::evidence(text, payload.get("chat"), &operation)
            {
                tokio::join!(
                    async {
                        if source == "human" {
                            crate::intelligence::memory::evidence::capture_message(
                                state, org, actor, id, &operation, &words,
                            )
                            .await;
                        }
                    },
                    crate::vocabulary::evidence::capture_message(
                        state, org, actor, id, &operation, &words
                    ),
                );
            }
        }
        Err(error) => {
            let status = match error {
                AppError::Forbidden
                | AppError::Unauthorized
                | AppError::NotFound
                | AppError::Invalid(_)
                | AppError::SpeakerUnsupported => "rejected",
                AppError::Unavailable(_) if !delivery_started && lease.was_pending() => "pending",
                // A bot is told the ask failed; the browser keeps its saved message.
                AppError::WorkspaceStartFailed(_) if grant.is_some() && lease.was_pending() => {
                    "rejected"
                }
                AppError::AgentSessionStarting
                | AppError::AgentUnreachable
                | AppError::WorkspaceStartFailed(_)
                    if lease.was_pending() =>
                {
                    "pending"
                }
                _ => "unknown",
            };
            let message = match error {
                AppError::Database(_) | AppError::Internal(_) => {
                    "The message could not be delivered.".to_owned()
                }
                _ => error.to_string(),
            };
            let mut result = json!({"error":message});
            if matches!(error, AppError::WorkspaceStartFailed(_)) {
                result["code"] = json!("workspace_start_failed");
            }
            if let Some(waiting) = waiting(error) {
                result = waiting;
            }
            if grant.is_some() && status == "rejected" {
                if matches!(error, AppError::WorkspaceStartFailed(_)) {
                    result["reason"] = json!("workspace_start_failed");
                } else {
                    result = json!({"error":NOT_DELIVERED,"reason":"not_delivered"});
                    // Only a lost authority is fixed by reconnecting; anything else is asked again.
                    if matches!(
                        error,
                        AppError::Forbidden | AppError::Unauthorized | AppError::NotFound
                    ) {
                        result["recovery"] = json!(crate::system_mcp::FORBIDDEN_RECOVERY);
                    }
                }
            }
            operations::finish_as(state, org, actor, &operation, &lease, status, Some(&result))
                .await?;
            if status == "rejected" || matches!(error, AppError::WorkspaceStartFailed(_)) {
                settled_wake().notify_waiters();
                if grant.is_some() {
                    crate::chat::worker::notify_invocation_updated(&state.pool, id).await;
                }
            }
            if matches!(error, AppError::WorkspaceStartFailed(_)) {
                // The same unavailable workspace blocks later, not-yet-sent input.
                // Keep uncertain earlier sends distinct from confirmed non-delivery.
                sqlx::query("UPDATE backend_operations SET result=$4 WHERE org_id=$1 AND resource_id=$2 AND actor_id=$3 AND action='agent_message' AND request->>'browserAdmission'='true' AND state='pending'")
                    .bind(org).bind(id).bind(actor).bind(&result).execute(&state.pool).await?;
            }
        }
    }
    if let Some(guard) = authority {
        guard.commit().await?;
    }
    Ok(result.is_ok())
}
