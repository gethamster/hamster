//! Private native transport broker. Its signed capabilities are never model tools.
use super::{ExecutionContext, channels, coordination as c, events, routines};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::Digest;
use sqlx::Row;
use uuid::Uuid;
#[path = "broker/completion.rs"]
mod completion;
#[path = "broker/invocations.rs"]
mod invocations;
#[path = "broker/observations.rs"]
mod observations;
#[path = "broker/routines.rs"]
mod scheduled;
#[path = "broker/signals.rs"]
mod signals;
const CAPABILITIES: &[&str] = &[
    "conversation.work",
    "model.selection",
    "budget.policy",
    "budget.reserve",
    "budget.settle",
    "notification.lookup",
    "notification.bind",
    "notification.claim",
    "notification.authorize",
    "notification.complete",
    "notification.reply",
    "channel.admit",
    "channel.email.stage",
    "channel.email.ready",
    "channel.dispatching",
    "channel.ingress",
    "channel.reconcile",
    "channel.authorize",
    "channel.reply",
    "channel.pending",
    "channel.context",
    "channel.cursor",
    "channel.reject",
    "channel.bind",
    "channel.deliveries",
    "invocation.completions",
    "invocation.claim",
    "invocation.transport",
    "invocation.bind",
    "invocation.recover",
    "invocation.dispatching",
    "invocation.dispatched",
    "invocation.execute",
    "invocation.reconcile",
    "invocation.observe",
    "invocation.status",
    "invocation.cancellations",
    "invocation.cancelled",
    "routine.claim",
    "routine.bind",
    "routine.complete",
    "signals.ingest",
    "event.enqueue",
    "event.lease",
    "event.complete",
];
#[derive(Deserialize)]
struct Claims {
    capability: String,
    #[serde(default)]
    runtime_url: Option<String>,
    #[serde(default)]
    application_id: Option<String>,
    #[serde(default)]
    application_revision: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Operation {
    capability: String,
    arguments: Value,
}
fn verify(
    headers: &HeaderMap,
    capability: &str,
    principal: &system_identity::Principal,
) -> AppResult<Option<super::runtime_affinity::RuntimeOwner>> {
    if !CAPABILITIES.contains(&capability) {
        return Err(AppError::Forbidden);
    }
    let secret = studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")
        .map_err(|_| AppError::Unauthorized)?;
    if secret.len() < 32 {
        return Err(AppError::Unauthorized);
    }
    let token = headers
        .get("x-system-broker-assertion")
        .and_then(|h| h.to_str().ok())
        .filter(|s| s.len() <= 4096)
        .ok_or(AppError::Unauthorized)?;
    let now = Utc::now().timestamp().max(0) as u64;
    let key = system_identity::proof::SigningKey::derive(&secret, "agent-to-system")
        .map_err(|_| AppError::Unauthorized)?;
    let claims: Claims =
        system_identity::proof::verify(token, &key.public_key(), principal, "studio-broker", now)
            .map_err(|_| AppError::Unauthorized)?;
    if claims.capability != capability {
        return Err(AppError::Unauthorized);
    }
    match (
        claims.runtime_url,
        claims.application_id,
        claims.application_revision,
    ) {
        (Some(runtime_url), Some(application_id), Some(application_revision)) => Ok(Some(
            super::runtime_affinity::RuntimeOwner {
                runtime_url,
                application_id,
                application_revision,
            }
            .validate()?,
        )),
        (None, None, None) => Ok(None),
        _ => Err(AppError::Forbidden),
    }
}
pub fn router() -> Router<AppState> {
    Router::new().route("/internal/agent/broker", post(operation))
}
async fn operation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut input): Json<Operation>,
) -> AppResult<Json<Value>> {
    let principal = crate::agent_access::service_auth(&state, &headers).await?;
    let owner = verify(&headers, &input.capability, &principal)?;
    if serde_json::to_vec(&input.arguments).map_or(true, |b| b.len() > 160000) {
        return Err(AppError::Invalid(
            "Broker request exceeds its bounds.".into(),
        ));
    }
    input
        .arguments
        .as_object_mut()
        .ok_or(AppError::Forbidden)?
        .insert("_runtimeOwner".into(), json!(owner));
    Ok(Json(
        execute(&state, &input.capability, input.arguments).await?,
    ))
}
async fn session_context(state: &AppState, scope: &Value) -> AppResult<ExecutionContext> {
    let org = c::id(scope, "organizationId")?;
    let conversation = c::id(scope, "conversationId")?;
    let actor = c::id(scope, "actorId")?;
    let session = c::text(scope, "sessionId", 256)?;
    let mut scoped = state.clone();
    if let Some(id) = scope["externalGrantId"].as_str() {
        let id = id.parse().map_err(|_| AppError::Forbidden)?;
        let grant = crate::agent_access::active_grant(state, id).await?;
        if grant.actor_id != actor || grant.org_id != org {
            return Err(AppError::Forbidden);
        }
        scoped.authz =
            std::sync::Arc::new(state.authz.within_project(org, grant.project_id, grant.id));
    }
    let state = &scoped;
    let row=sqlx::query("SELECT thread_id,creator_id,automation_grant_id FROM agent_conversations WHERE id=$1 AND org_id=$2 AND harness_session_id=$3 AND application_id='system-agent'").bind(conversation).bind(org).bind(session).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
    let target: Option<Uuid> = row.get("thread_id");
    let mut context = super::browser_context(state, actor, org, target).await?;
    state
        .authz
        .check(actor, org, conversation, "comment")
        .await?;
    context.external_grant_id = state.authz.external_grant_id();
    context.conversation_id = Some(conversation);
    context.initiating_actor_id = row.get("creator_id");
    context.automation_grant_id = row.get("automation_grant_id");

    if let Some(grant) = context.automation_grant_id {
        let invocation=sqlx::query("SELECT * FROM intelligence_invocations WHERE org_id=$1 AND grant_id=$2 AND work_ref->>'conversationId'=$3 AND state='running' ORDER BY created_at DESC LIMIT 1").bind(org).bind(grant).bind(conversation.to_string()).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
        context.audience = invocation.get("audience");
        let mut tx = state.pool.begin().await?;
        c::grant_authorized(
            state,
            &mut tx,
            &context,
            grant,
            invocation.get("target_id"),
            &invocation.get::<String, _>("action"),
        )
        .await?;
        tx.commit().await?;
    }
    let mut effective = if context.automation_grant_id.is_some() {
        AppState {
            authz: std::sync::Arc::new(state.authz.within_resource(
                context.organization_id,
                context.resource_id.ok_or(AppError::Forbidden)?,
            )),
            ..state.clone()
        }
    } else {
        state.clone()
    };
    if let Some(grant) = context.automation_grant_id {
        let mut tx = effective.pool.begin().await?;
        effective = super::guidance::with_automation_read_sources_in_tx(
            &effective, &mut tx, &context, grant,
        )
        .await?;
        tx.commit().await?;
    }
    channels::validate_native_context(&effective, &context).await?;
    super::sources::revalidate(&effective, &context).await?;
    Ok(context)
}
async fn event_channel_context(
    state: &AppState,
    context: &ExecutionContext,
    connection: Uuid,
    key: &str,
) -> AppResult<Value> {
    let config = channels::configured(connection)?;
    if config.organization_id != context.organization_id
        || context.resource_id != Some(config.resource_id)
    {
        return Err(AppError::Forbidden);
    }
    let args = json!({"connectionId":connection,"threadKey":key,"conversationId":context.conversation_id,"actorId":context.actor_id});
    let live = channels::channel_context(state, &args).await?;
    if live.audience != context.audience {
        return Err(AppError::Forbidden);
    }
    let row=sqlx::query("SELECT quiet_until FROM intelligence_channel_threads WHERE org_id=$1 AND connection_id=$2 AND provider_workspace=$3 AND thread_key=$4").bind(config.organization_id).bind(connection).bind(&config.provider_workspace).bind(key).fetch_one(&state.pool).await?;
    Ok(
        json!({"provider":config.provider,"providerWorkspace":config.provider_workspace,"suppressed":row.get::<Option<DateTime<Utc>>,_>("quiet_until").is_some_and(|t|t>Utc::now())}),
    )
}
async fn enqueue(state: &AppState, mut args: Value) -> AppResult<Value> {
    let scope = args
        .as_object_mut()
        .and_then(|o| o.remove("scope"))
        .ok_or(AppError::Forbidden)?;
    let input: events::Envelope =
        serde_json::from_value(args).map_err(|e| AppError::Invalid(e.to_string()))?;
    if input.direction == "observe" {
        return observations::enqueue(state, &scope, &input).await;
    }
    let context = session_context(state, &scope).await?;
    if input.direction != "outbox"
        || input.producer != "system-agent:human-channel"
        || input.kind != "channel.message"
        || Some(input.resource_id) != context.resource_id
        || input.provider_message_id.is_some()
    {
        return Err(AppError::Forbidden);
    }
    let connection = input.connection_id.ok_or(AppError::Forbidden)?;
    let key = input.thread_key.as_deref().ok_or(AppError::Forbidden)?;
    let channel = event_channel_context(state, &context, connection, key).await?;
    if input.payload["provider"] != channel["provider"] {
        return Err(AppError::Forbidden);
    }
    match channel["provider"].as_str() {
        Some("slack") => {
            let workspace = channel["providerWorkspace"]
                .as_str()
                .ok_or(AppError::Forbidden)?;
            let channel_id = c::text(&input.payload, "channelId", 100)?;
            let ts = c::text(&input.payload, "threadTs", 100)?;
            if key != format!("{workspace}:{channel_id}:{ts}") {
                return Err(AppError::Forbidden);
            }
        }
        Some("email") => {
            let recipient = c::text(&input.payload, "recipient", 300)?;
            let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_events WHERE org_id=$1 AND connection_id=$2 AND thread_key=$3 AND direction='inbox' AND payload->>'externalMemberId'=$4 AND payload->>'conversationId'=$5)").bind(context.organization_id).bind(connection).bind(key).bind(recipient).bind(context.conversation_id.map(|v|v.to_string())).fetch_one(&state.pool).await?;
            if !exists {
                return Err(AppError::Forbidden);
            }
        }
        _ => return Err(AppError::Forbidden),
    }
    let expected = hex::encode(sha2::Sha256::digest(input.payload.to_string().as_bytes()));
    if input.body_digest.as_deref() != Some(&expected) {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    c::authorize(state, &mut tx, &context, input.resource_id, "execute").await?;
    let result = events::enqueue_in_tx(&mut tx, context.organization_id, &input).await?;
    let id = c::id(&result, "id")?;
    let stored: Value =
        sqlx::query_scalar("SELECT context FROM intelligence_events WHERE id=$1 FOR UPDATE")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    let immutable =
        json!({"scope":scope,"audience":context.audience,"policyRevision":context.policy_revision});
    if stored != json!({}) && stored != immutable {
        return Err(AppError::Conflict(
            "Outbound event already has another immutable runtime scope.".into(),
        ));
    }
    sqlx::query("UPDATE intelligence_events SET context=$2 WHERE id=$1")
        .bind(id)
        .bind(immutable)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(result)
}
async fn ingress_context(
    state: &AppState,
    event: Uuid,
) -> AppResult<(ExecutionContext, sqlx::postgres::PgRow)> {
    let row=sqlx::query("SELECT * FROM intelligence_events WHERE id=$1 AND direction='inbox' AND kind='channel.message'").bind(event).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
    let config = channels::configured(
        row.get::<Option<Uuid>, _>("connection_id")
            .ok_or(AppError::Forbidden)?,
    )?;
    let payload: Value = row.get("payload");
    if row.get::<Uuid, _>("org_id") != config.organization_id
        || payload["providerWorkspace"] != config.provider_workspace
    {
        return Err(AppError::Forbidden);
    }
    let connection = config.connection_id;
    let actor = c::id(&payload, "actorId")?;
    let active:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_channel_bindings WHERE org_id=$1 AND connection_id=$2 AND provider=$3 AND provider_workspace=$4 AND external_member_id=$5 AND actor_id=$6 AND resource_id=$7 AND revoked_at IS NULL)").bind(config.organization_id).bind(connection).bind(&config.provider).bind(&config.provider_workspace).bind(c::text(&payload,"externalMemberId",300)?).bind(actor).bind(config.resource_id).fetch_one(&state.pool).await?;
    if !active {
        return Err(AppError::Forbidden);
    }
    let args = json!({"connectionId":connection,"threadKey":row.get::<Option<String>,_>("thread_key"),"conversationId":payload["conversationId"],"actorId":actor});
    Ok((channels::channel_context(state, &args).await?, row))
}
fn valid_lease(row: &sqlx::postgres::PgRow, actor: Uuid, lease: Uuid) -> AppResult<()> {
    if row.get::<Option<Uuid>, _>("lease_id") != Some(lease)
        || row.get::<Option<Uuid>, _>("lease_owner") != Some(actor)
    {
        return Err(AppError::Conflict(
            "Delivery lease identity is stale.".into(),
        ));
    }
    Ok(())
}
pub(super) async fn ingress_receipt(
    state: &AppState,
    args: &Value,
    bind: bool,
) -> AppResult<Value> {
    let id = c::id(args, "id")?;
    let lease = c::id(args, "leaseId")?;
    let (context, _) = ingress_context(state, id).await?;
    super::runtime_affinity::require_conversation(
        state,
        args,
        context.conversation_id.ok_or(AppError::Forbidden)?,
    )
    .await?;
    let mut tx = state.pool.begin().await?;
    c::authorize(
        state,
        &mut tx,
        &context,
        context.resource_id.ok_or(AppError::Forbidden)?,
        "comment",
    )
    .await?;
    let row = sqlx::query("SELECT * FROM intelligence_events WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    valid_lease(&row, context.actor_id, lease)?;
    let mut receipt = if bind {
        json!({"sessionId":c::text(args,"sessionId",256)?,"bound":true})
    } else {
        args["receipt"].clone()
    };
    if let Some(previous) = row.get::<Option<Value>, _>("receipt")
        && !previous["nativeDispatch"].is_null()
    {
        if receipt["sessionId"] != previous["sessionId"] {
            return Err(AppError::Conflict(
                "Original ingress session changed.".into(),
            ));
        }
        if bind {
            receipt = previous;
        } else {
            receipt["nativeDispatch"] = previous["nativeDispatch"].clone();
        }
    }
    let session = c::text(&receipt, "sessionId", 256)?;
    if let Some(supplied) = args["conversationId"].as_str()
        && supplied
            != context
                .conversation_id
                .ok_or(AppError::Forbidden)?
                .to_string()
    {
        return Err(AppError::Forbidden);
    }
    if let Some(supplied) = args["connectionId"].as_str()
        && Some(supplied.to_owned())
            != row
                .get::<Option<Uuid>, _>("connection_id")
                .map(|v| v.to_string())
    {
        return Err(AppError::Forbidden);
    }
    if let Some(supplied) = args["threadKey"].as_str()
        && Some(supplied.to_owned()) != row.get::<Option<String>, _>("thread_key")
    {
        return Err(AppError::Forbidden);
    }
    let conversation = context.conversation_id.ok_or(AppError::Forbidden)?;
    if !bind && args["state"] != "complete" {
        return Err(AppError::Invalid(
            "Ingress completes only after confirmed native dispatch.".into(),
        ));
    }
    if row.get::<String, _>("state") == "complete" {
        if row.get::<Option<Value>, _>("receipt").as_ref() != Some(&receipt) {
            return Err(AppError::Conflict(
                "Ingress completion receipt differs.".into(),
            ));
        }
        tx.commit().await?;
        return Ok(json!({"id":id,"state":"complete","conversationId":conversation}));
    }
    if row
        .get::<Option<DateTime<Utc>>, _>("lease_until")
        .is_none_or(|t| t <= Utc::now())
    {
        return Err(AppError::Conflict(
            "Ingress lease expired; reconcile its original session.".into(),
        ));
    }
    let changed=sqlx::query("UPDATE agent_conversations SET harness_session_id=$2 WHERE id=$1 AND application_id='system-agent' AND (harness_session_id IS NULL OR harness_session_id=$2)").bind(conversation).bind(session).execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(AppError::Conflict(
            "Ingress owns a different native session; reconcile it.".into(),
        ));
    }
    if bind {
        sqlx::query("UPDATE intelligence_events SET receipt=$2,updated_at=now() WHERE id=$1")
            .bind(id)
            .bind(&receipt)
            .execute(&mut *tx)
            .await?;
    } else {
        sqlx::query("UPDATE intelligence_events SET state='complete',receipt=$2,lease_until=NULL,updated_at=now() WHERE id=$1").bind(id).bind(&receipt).execute(&mut *tx).await?;
        let config = channels::configured(
            row.get::<Option<Uuid>, _>("connection_id")
                .ok_or(AppError::Forbidden)?,
        )?;
        if config.provider == "email" {
            let payload: Value = row.get("payload");
            let expected = &payload["authenticationEvidence"];
            let validity = receipt["uidValidity"].as_i64().ok_or(AppError::Forbidden)?;
            let uid = receipt["uid"].as_i64().ok_or(AppError::Forbidden)?;
            if validity <= 0
                || uid <= 0
                || receipt["uidValidity"] != expected["uidValidity"]
                || receipt["uid"] != expected["uid"]
            {
                return Err(AppError::Forbidden);
            }
            sqlx::query("INSERT INTO intelligence_channel_cursors(org_id,connection_id,uid_validity,after_uid) VALUES($1,$2,$3,0) ON CONFLICT DO NOTHING").bind(config.organization_id).bind(config.connection_id).bind(validity).execute(&mut *tx).await?;
            let cursor=sqlx::query("SELECT uid_validity,after_uid FROM intelligence_channel_cursors WHERE org_id=$1 AND connection_id=$2 FOR UPDATE").bind(config.organization_id).bind(config.connection_id).fetch_one(&mut *tx).await?;
            if cursor.get::<i64, _>("uid_validity") != validity {
                return Err(AppError::Conflict(
                    "Mailbox UID validity changed; reconcile its cursor.".into(),
                ));
            }
            // UID gaps can be deleted mail. Advance over completed known records only, never past an admitted pending record.
            let completed:Option<i64>=sqlx::query_scalar("SELECT max((payload->'authenticationEvidence'->>'uid')::bigint) FROM intelligence_events WHERE org_id=$1 AND connection_id=$2 AND direction='inbox' AND (payload->'authenticationEvidence'->>'uidValidity')::bigint=$3 AND state='complete' AND (payload->'authenticationEvidence'->>'uid')::bigint < COALESCE((SELECT min((p.payload->'authenticationEvidence'->>'uid')::bigint) FROM intelligence_events p WHERE p.org_id=$1 AND p.connection_id=$2 AND p.direction='inbox' AND (p.payload->'authenticationEvidence'->>'uidValidity')::bigint=$3 AND p.state!='complete' AND (p.payload->'authenticationEvidence'->>'uid')::bigint>$4),9223372036854775807)").bind(config.organization_id).bind(config.connection_id).bind(validity).bind(cursor.get::<i64,_>("after_uid")).fetch_one(&mut *tx).await?;
            if let Some(completed) = completed {
                sqlx::query("UPDATE intelligence_channel_cursors SET after_uid=GREATEST(after_uid,$3) WHERE org_id=$1 AND connection_id=$2").bind(config.organization_id).bind(config.connection_id).bind(completed).execute(&mut *tx).await?;
            }
        }
    }
    tx.commit().await?;
    Ok(
        json!({"id":id,"conversationId":conversation,"sessionId":session,"state":if bind{"bound"}else{"complete"}}),
    )
}
pub async fn execute(state: &AppState, operation: &str, args: Value) -> AppResult<Value> {
    // The signed broker owns these scope attributes; model arguments never reach this route.
    // Retaining already committed metadata creates no execution or source-read authority.
    if operation == "budget.settle"
        || operation == "event.enqueue" && args["direction"] == "observe"
    {
        return execute_scoped(state, operation, args).await;
    }
    let scope = &args["scope"];
    let grant_id = scope["externalGrantId"]
        .as_str()
        .map(str::parse::<Uuid>)
        .transpose()
        .map_err(|_| AppError::Forbidden)?;
    if let Some(id) = grant_id {
        let guard = crate::agent_access::operation_guard(state, id).await?;
        let grant = crate::agent_access::active_grant(state, id).await?;
        if grant.actor_id != c::id(scope, "actorId")?
            || grant.org_id != c::id(scope, "organizationId")?
        {
            return Err(AppError::Forbidden);
        }
        let scoped = AppState {
            authz: std::sync::Arc::new(state.authz.within_project(
                grant.org_id,
                grant.project_id,
                grant.id,
            )),
            ..state.clone()
        };
        let result = execute_scoped(&scoped, operation, args).await?;
        guard.commit().await?;
        Ok(result)
    } else {
        execute_scoped(state, operation, args).await
    }
}
async fn execute_scoped(state: &AppState, operation: &str, mut args: Value) -> AppResult<Value> {
    let conversation_profile = if let Some(id) = args["conversationId"]
        .as_str()
        .or(args["scope"]["conversationId"].as_str())
    {
        Some(
            super::runtime_affinity::require_conversation(
                state,
                &args,
                id.parse().map_err(|_| AppError::Forbidden)?,
            )
            .await?,
        )
    } else {
        None
    };
    if operation == "channel.context"
        && matches!(args["provider"].as_str(), Some("invocation" | "routine"))
    {
        super::runtime_affinity::require_invocation(state, &args, c::id(&args, "invocationId")?)
            .await?;
    }
    // Runtime metadata is a transport assertion, never a semantic operation argument.
    if !operation.starts_with("invocation.")
        && !operation.starts_with("routine.")
        && !operation.starts_with("notification.")
        && !matches!(
            operation,
            "channel.admit"
                | "channel.email.stage"
                | "channel.email.ready"
                | "channel.reject"
                | "channel.bind"
                | "channel.reconcile"
                | "signals.ingest"
                | "channel.ingress"
                | "channel.deliveries"
        )
        && !(operation == "event.complete" && args.get("scope").is_none())
        && let Some(map) = args.as_object_mut()
    {
        map.remove("_runtimeOwner");
    }
    match operation {
        "invocation.transport" => invocations::transport(state, args).await,
        "conversation.work" => {
            let profile = conversation_profile.as_ref().ok_or(AppError::Forbidden)?;
            let org: Uuid =
                sqlx::query_scalar("SELECT org_id FROM agent_conversations WHERE id=$1")
                    .bind(c::id(&args, "conversationId")?)
                    .fetch_one(&state.pool)
                    .await?;
            let mut result = crate::integrations::conversations::work::broker(state, args).await?;
            result["runtimeOwner"] = super::runtime_affinity::result(org, profile)?;
            Ok(result)
        }
        "notification.lookup"
        | "notification.bind"
        | "notification.claim"
        | "notification.authorize"
        | "notification.complete"
        | "notification.reply" => super::outreach::broker(state, operation, args).await,
        "invocation.completions" => completion::pending(state, &args).await,
        "model.selection" => {
            let (scoped, context) = super::budgets::scoped(state, &args["scope"]).await?;
            crate::provider_models::native(
                &scoped,
                &context,
                &args,
                args["scope"]["specialist"].as_str(),
            )
            .await
        }
        "budget.policy" | "budget.reserve" | "budget.settle" => {
            crate::intelligence::budgets::execute(state, operation, args).await
        }
        "invocation.claim"
        | "invocation.bind"
        | "invocation.recover"
        | "invocation.dispatching"
        | "invocation.dispatched"
        | "invocation.execute"
        | "invocation.reconcile"
        | "invocation.observe"
        | "invocation.status"
        | "invocation.cancellations"
        | "invocation.cancelled" => invocations::execute(state, operation, args).await,
        "channel.email.stage" | "channel.email.ready" => {
            super::runtime_affinity::require_channel_admission(state, &args).await?;
            if operation == "channel.email.stage" {
                channels::email_confirmations::stage(state, args).await
            } else {
                channels::email_confirmations::ready(state, &args).await
            }
        }
        "channel.admit" => {
            super::runtime_affinity::require_channel_admission(state, &args).await?;
            let owner = args.clone();
            args.as_object_mut()
                .ok_or(AppError::Forbidden)?
                .remove("_runtimeOwner");
            let mut result = channels::admit(state, args).await?;
            if matches!(
                result["rejection"].as_str(),
                Some("sender-authorization" | "channel-context")
            ) {
                return Ok(result);
            }
            let profile = super::runtime_affinity::require_conversation(
                state,
                &owner,
                c::id(&result, "conversationId")?,
            )
            .await?;
            result["runtimeOwner"] = super::runtime_affinity::result(
                sqlx::query_scalar("SELECT org_id FROM agent_conversations WHERE id=$1")
                    .bind(c::id(&result, "conversationId")?)
                    .fetch_one(&state.pool)
                    .await?,
                &profile,
            )?;
            Ok(result)
        }
        "channel.dispatching" => channels::ingress_recovery::dispatching(state, args).await,
        "channel.ingress" => channels::ingress_recovery::scan(state, &args).await,
        "channel.reconcile" => channels::ingress_recovery::reconcile(state, &args).await,
        "channel.authorize" => {
            session_context(state, &args["scope"]).await?;
            channels::authorize_slack(state, &args).await
        }
        "channel.reply" => {
            args["pendingOnly"] = json!(false);
            channels::reply_slack(state, &args).await
        }
        "channel.pending" => {
            args["pendingOnly"] = json!(true);
            channels::reply_slack(state, &args).await
        }
        "channel.reject" => {
            super::runtime_affinity::require_channel_admission(state, &args).await?;
            channels::reject_email(state, &args).await
        }
        "channel.cursor" => channels::cursor(state, &args).await,
        "channel.deliveries" => deliveries(state, &args).await,
        "channel.context" => {
            let context = if args["provider"] == "invocation" {
                invocations::context_for_dispatch(state, &args).await?
            } else if args["provider"] == "routine" {
                let (context, row) =
                    scheduled::routine_context(state, c::id(&args, "invocationId")?).await?;
                valid_lease(&row, context.actor_id, c::id(&args, "leaseId")?)?;
                if c::id(&args, "actorId")? != context.actor_id
                    || Some(c::id(&args, "conversationId")?) != context.conversation_id
                {
                    return Err(AppError::Forbidden);
                }
                context
            } else {
                channels::channel_context(state, &args).await?
            };
            Ok(serde_json::to_value(context).map_err(anyhow::Error::from)?)
        }
        "channel.bind" => ingress_receipt(state, &args, true).await,
        "routine.claim" => scheduled::routine_claim(state, &args).await,
        "routine.bind" => scheduled::routine_receipt(state, &args, true).await,
        "routine.complete" => scheduled::routine_receipt(state, &args, false).await,
        "signals.ingest" => signals::ingest(state, args).await,
        "event.enqueue" => enqueue(state, args).await,
        "event.lease" | "event.complete" => {
            if args.get("scope").is_none() {
                if operation != "event.complete" {
                    return Err(AppError::Forbidden);
                }
                return ingress_receipt(state, &args, false).await;
            }
            let scope = args
                .as_object_mut()
                .and_then(|o| o.remove("scope"))
                .ok_or(AppError::Forbidden)?;
            let context = session_context(state, &scope).await?;
            let id = c::id(&args, "id")?;
            let row=sqlx::query("SELECT connection_id,thread_key,resource_id,context FROM intelligence_events WHERE id=$1 AND org_id=$2 AND direction='outbox' AND producer='system-agent:human-channel'").bind(id).bind(context.organization_id).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
            let immutable: Value = row.get("context");
            if immutable["scope"] != scope
                || immutable["audience"] != json!(context.audience)
                || immutable["policyRevision"] != context.policy_revision
            {
                return Err(AppError::Forbidden);
            }
            if Some(row.get::<Uuid, _>("resource_id")) != context.resource_id {
                return Err(AppError::Forbidden);
            }
            let channel = event_channel_context(
                state,
                &context,
                row.get::<Option<Uuid>, _>("connection_id")
                    .ok_or(AppError::Forbidden)?,
                row.get::<Option<String>, _>("thread_key")
                    .as_deref()
                    .ok_or(AppError::Forbidden)?,
            )
            .await?;
            let mut receipt =
                events::execute_channel_delivery(state, &context, operation, args).await?;
            if operation == "event.lease" {
                receipt["suppressed"] = channel["suppressed"].clone();
            }
            Ok(receipt)
        }
        _ => Err(AppError::Forbidden),
    }
}

async fn deliveries(state: &AppState, args: &Value) -> AppResult<Value> {
    let connection = channels::configured(c::id(args, "connectionId")?)?;
    let limit = args["limit"].as_i64().unwrap_or(10);
    if !(1..=20).contains(&limit) {
        return Err(AppError::Invalid(
            "Delivery batch exceeds its bounds.".into(),
        ));
    }
    let (owner, legacy) = super::runtime_affinity::selection(args)?;
    let filter = super::runtime_affinity::conversation_selector("ac", 4, 5);
    let rows=sqlx::query(&format!("SELECT e.* FROM intelligence_events e JOIN agent_conversations ac ON ac.id::text=e.context->'scope'->>'conversationId' AND ac.org_id=e.org_id WHERE {filter} AND e.org_id=$1 AND e.connection_id=$2 AND e.direction='outbox' AND e.producer='system-agent:human-channel' AND e.state IN('queued','leased','unknown') AND (e.lease_until IS NULL OR e.lease_until<=now()) AND e.attempts<5 ORDER BY e.cursor LIMIT $3")).bind(connection.organization_id).bind(connection.connection_id).bind(limit).bind(owner).bind(legacy).fetch_all(&state.pool).await?;
    let mut deliveries = Vec::new();
    for row in rows {
        let persisted: Value = row.get("context");
        let scope = &persisted["scope"];
        match super::runtime_affinity::require_conversation(
            state,
            args,
            c::id(scope, "conversationId")?,
        )
        .await
        {
            Ok(_) => {}
            Err(AppError::Forbidden | AppError::NotFound) => continue,
            Err(e) => return Err(e),
        }
        let context = match session_context(state, scope).await {
            Ok(c) => c,
            Err(AppError::Forbidden | AppError::Conflict(_) | AppError::Invalid(_)) => continue,
            Err(e) => return Err(e),
        };
        if persisted["audience"] != json!(context.audience)
            || persisted["policyRevision"] != context.policy_revision
        {
            continue;
        }
        let id: Uuid = row.get("id");
        let lease = match Box::pin(execute(
            state,
            "event.lease",
            json!({"id":id,"leaseSeconds":120,"scope":scope,"_runtimeOwner":args["_runtimeOwner"]}),
        ))
        .await
        {
            Ok(v) => v,
            Err(AppError::Unavailable(_) | AppError::Forbidden | AppError::Conflict(_)) => continue,
            Err(e) => return Err(e),
        };
        if lease["leaseId"].is_null() {
            continue;
        }
        let mut entry = lease;
        entry["scope"] = scope.clone();
        entry["payload"] = row.get("payload");
        entry["threadKey"] = json!(row.get::<Option<String>, _>("thread_key"));
        deliveries.push(entry)
    }
    Ok(json!({"deliveries":deliveries}))
}

#[cfg(test)]
#[path = "broker_smoke.rs"]
mod smoke;

/// Model-visible only through the authenticated native context, never through a broker claim.
pub async fn finish(state: &AppState, context: &ExecutionContext, args: Value) -> AppResult<Value> {
    completion::request(state, context, args).await
}

pub(super) async fn work_callback(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    conversation: Uuid,
    session: &str,
    args: Value,
) -> AppResult<Value> {
    invocations::callback(state, org, actor, conversation, session, args).await
}
