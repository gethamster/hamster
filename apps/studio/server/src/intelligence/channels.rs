//! Verified human transports. Provider identity is configured server-side; mentions never grant access.
use super::{ExecutionContext, coordination as c, events};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;
pub mod email_confirmations;
pub(super) mod ingress_recovery;
mod slack;
pub use slack::{authorize as authorize_slack, reply as reply_slack};

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Connection {
    pub connection_id: Uuid,
    pub organization_id: Uuid,
    pub provider: String,
    pub provider_workspace: String,
    pub resource_id: Uuid,
    #[serde(default)]
    pub quiet_seconds: u32,
    #[serde(default)]
    pub trusted_mta: Option<String>,
}
pub fn configured(id: Uuid) -> AppResult<Connection> {
    let raw = studio_core::env::var("STUDIO_CHANNEL_CONNECTIONS_JSON")
        .map_err(|_| AppError::Unavailable("Human channels are not configured.".into()))?;
    let entries: Vec<Connection> = serde_json::from_str(&raw)
        .map_err(|_| AppError::Unavailable("Human channel configuration is invalid.".into()))?;
    let matches: Vec<_> = entries
        .into_iter()
        .filter(|c| c.connection_id == id)
        .collect();
    if matches.len() != 1 {
        return Err(AppError::Forbidden);
    }
    let item = matches.into_iter().next().ok_or(AppError::Forbidden)?;
    if !["slack", "email"].contains(&item.provider.as_str())
        || item.provider_workspace.is_empty()
        || item.provider_workspace.len() > 300
        || item.quiet_seconds > 86400
    {
        return Err(AppError::Unavailable(
            "Human channel configuration is invalid.".into(),
        ));
    }
    Ok(item)
}
pub fn require_signer() -> AppResult<()> {
    if studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")
        .ok()
        .is_none_or(|s| s.len() < 32)
    {
        return Err(AppError::Unavailable(
            "Native channel authentication is unavailable.".into(),
        ));
    }
    Ok(())
}
pub async fn auth(
    state: &AppState,
    context: &ExecutionContext,
    conversation: Uuid,
) -> AppResult<Value> {
    require_signer()?;
    let mut tx = state.pool.begin().await?;
    let owner =
        super::runtime_affinity::conversation_in_tx(&mut tx, context.organization_id, conversation)
            .await?;
    tx.commit().await?;
    let execution = owner.execution();
    let mut attrs = json!({"studio_organization_id":context.organization_id.to_string(),"studio_actor_id":context.actor_id.to_string(),"studio_conversation_id":conversation.to_string(),"studio_tenant_id":execution.tenant_id,"studio_project_id":execution.project_id});
    if let Some(grant) = context.external_grant_id {
        attrs["studio_external_grant_id"] = json!(grant.to_string());
    }
    if let Some(grant) = context.automation_grant_id {
        attrs["studio_automation_grant_id"] = json!(grant.to_string())
    }
    let principal = crate::agent_access::local_principal()?;
    Ok(
        json!({"attributes":attrs,"authenticator":"studio-service","issuer":principal.issuer(),"principalId":principal.gateway_subject(),"principalType":"service","subject":principal.subject()}),
    )
}
#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Inbound {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confirmation_id: Option<Uuid>,
    connection_id: Uuid,
    provider: String,
    provider_workspace: String,
    external_member_id: String,
    thread_key: String,
    provider_message_id: String,
    body_digest: String,
    text: String,
    authentication_evidence: Value,
}
fn evidence(input: &Inbound, connection: &Connection) -> AppResult<()> {
    if input.provider != connection.provider
        || input.provider_workspace != connection.provider_workspace
        || input.text.trim().is_empty()
        || input.text.len() > 64000
        || input.external_member_id.is_empty()
        || input.external_member_id.len() > 300
        || input.thread_key.is_empty()
        || input.thread_key.len() > 500
        || input.provider_message_id.is_empty()
        || input.provider_message_id.len() > 500
        || input.body_digest != hex::encode(Sha256::digest(input.text.as_bytes()))
    {
        return Err(AppError::Forbidden);
    }
    let e = &input.authentication_evidence;
    let valid = match input.provider.as_str() {
        "slack" => {
            e["verifiedSlackSignature"] == true
                && e["workspaceId"].as_str() == Some(connection.provider_workspace.as_str())
        }
        "email" => {
            e["dmarcAlignedPass"] == true
                && connection
                    .trusted_mta
                    .as_ref()
                    .is_some_and(|m| !m.is_empty() && e["trustedMta"].as_str() == Some(m.as_str()))
                && e["uidValidity"]
                    .as_u64()
                    .is_some_and(|n| n > 0 && n <= u32::MAX as u64)
                && e["uid"]
                    .as_u64()
                    .is_some_and(|n| n > 0 && n <= u32::MAX as u64)
        }
        _ => false,
    };
    if !valid {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
/// Browser operations register existing, authorized teammates; they never confer a role.
pub async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    c::authorize(
        state,
        &mut tx,
        context,
        context.organization_id,
        "manage_org",
    )
    .await?;
    let result = match operation {
        "channelbinding.create" => {
            let input: events::ChannelBinding =
                serde_json::from_value(args).map_err(|e| AppError::Invalid(e.to_string()))?;
            let config = configured(input.connection_id)?;
            if config.organization_id != context.organization_id
                || config.provider != input.provider
                || config.provider_workspace != input.provider_workspace
                || config.resource_id != input.resource_id
            {
                return Err(AppError::Forbidden);
            }
            let id = events::bind_channel_in_tx(state, &mut tx, context, &input).await?;
            json!({"id":id,"active":true})
        }
        "channelbinding.revoke" => {
            let id = c::id(&args, "id")?;
            let row=sqlx::query("UPDATE intelligence_channel_bindings SET revoked_at=COALESCE(revoked_at,now()) WHERE id=$1 AND org_id=$2 RETURNING resource_id,connection_id").bind(id).bind(context.organization_id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
            events::emit_in_tx(
                &mut tx,
                context.organization_id,
                row.get("resource_id"),
                "channel.binding.revoked",
                &id.to_string(),
                json!({"id":id}),
            )
            .await?;
            json!({"id":id,"active":false})
        }
        _ => {
            return Err(AppError::Invalid(
                "Unknown channel binding operation.".into(),
            ));
        }
    };
    tx.commit().await?;
    Ok(result)
}
pub async fn admit(state: &AppState, args: Value) -> AppResult<Value> {
    require_signer()?;
    let input: Inbound =
        serde_json::from_value(args).map_err(|e| AppError::Invalid(e.to_string()))?;
    let connection = configured(input.connection_id)?;
    evidence(&input, &connection)?;
    let mut tx = state.pool.begin().await?;
    let confirmed_actor = if input.provider == "email" {
        Some(email_confirmations::validate(state, &mut tx, &input).await?)
    } else {
        None
    };
    if input.provider == "slack" {
        if !input.authentication_evidence["audienceProof"]["members"]
            .as_array()
            .is_some_and(|members| members.iter().any(|m| m == &input.external_member_id))
        {
            return Err(AppError::Forbidden);
        }
        slack::audience_in_tx(
            state,
            &mut tx,
            &connection,
            &input.thread_key,
            &input.authentication_evidence["audienceProof"],
        )
        .await?;
    }
    let admitted = events::admit_channel_in_tx(
        state,
        &mut tx,
        connection.organization_id,
        input.connection_id,
        &input.provider,
        &input.provider_workspace,
        &input.external_member_id,
        connection.resource_id,
        &input.thread_key,
    )
    .await;
    let admitted = match admitted {
        Err(AppError::Forbidden) if input.provider == "email" => {
            // No event or native dispatch exists at this initial admission boundary.
            return Ok(json!({"accepted":false,"rejection":"sender-authorization"}));
        }
        Err(AppError::Conflict(_)) if input.provider == "email" => {
            // A retained thread's audience no longer matches. This UID has not dispatched.
            return Ok(json!({"accepted":false,"rejection":"channel-context"}));
        }
        other => other?,
    };

    if input.provider == "slack" {
        let evidence = &input.authentication_evidence;
        let starting = evidence["explicitMention"] == true || evidence["isDirectMessage"] == true;
        if !starting {
            let existing:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_channel_threads WHERE org_id=$1 AND connection_id=$2 AND provider_workspace=$3 AND thread_key=$4 AND conversation_id IS NOT NULL)").bind(connection.organization_id).bind(input.connection_id).bind(&input.provider_workspace).bind(&input.thread_key).fetch_one(&mut *tx).await?;
            if evidence["isThreadReply"] != true || !existing {
                return Err(AppError::Forbidden);
            }
        }
    }
    let actor = c::id(&admitted, "actorId")?;
    if confirmed_actor.is_some_and(|(expected, _, _)| expected != actor) {
        return Err(AppError::Forbidden);
    }
    let operation = format!(
        "channel:{}",
        c::digest(&json!([
            input.connection_id,
            input.provider_workspace,
            input.thread_key
        ]))?
    );
    // Commit authorization before the isolated conversation helper takes its own organization lock.
    tx.commit().await?;
    let conversation = if let Some(existing) = admitted["conversationId"].as_str() {
        let id = existing.parse::<Uuid>().map_err(|_| AppError::Forbidden)?;
        let owning = crate::integrations::conversations::load(state, actor, id, "comment").await?;
        if owning.org != connection.organization_id
            || owning.thread != Some(connection.resource_id)
            || owning.application_id != "system-agent"
        {
            return Err(AppError::Forbidden);
        }
        id
    } else {
        // The persisted thread initiator gives all concurrent participants one creation identity.
        let initiator = c::id(&admitted, "initiatingActorId")?;
        crate::integrations::conversations::ensure_isolated(
            state,
            initiator,
            connection.organization_id,
            Some(connection.resource_id),
            None,
            &operation,
        )
        .await?
    };
    let mut tx = state.pool.begin().await?;
    if input.provider == "email" {
        email_confirmations::validate(state, &mut tx, &input).await?;
    }
    let live = events::admit_channel_in_tx(
        state,
        &mut tx,
        connection.organization_id,
        input.connection_id,
        &input.provider,
        &input.provider_workspace,
        &input.external_member_id,
        connection.resource_id,
        &input.thread_key,
    )
    .await?;
    events::correlate_channel_in_tx(
        &mut tx,
        connection.organization_id,
        input.connection_id,
        &input.provider_workspace,
        &input.thread_key,
        conversation,
    )
    .await?;
    let mut context = super::browser_context(
        state,
        actor,
        connection.organization_id,
        Some(connection.resource_id),
    )
    .await?;
    context.conversation_id = Some(conversation);
    context.initiating_actor_id = c::id(&live, "initiatingActorId")?;
    let mut payload = json!({"conversationId":conversation,"actorId":actor,"externalMemberId":input.external_member_id,"providerWorkspace":input.provider_workspace,"text":input.text,"authenticationEvidence":input.authentication_evidence});
    if let Some((actor, binding, epoch)) = confirmed_actor {
        payload["confirmedActorId"] = json!(actor);
        payload["confirmedBindingId"] = json!(binding);
        payload["confirmedBindingEpoch"] = json!(epoch);
    }
    let event = events::enqueue_in_tx(
        &mut tx,
        connection.organization_id,
        &events::Envelope {
            resource_id: connection.resource_id,
            producer: format!("system-agent:channel:{}", input.provider),
            operation_id: format!(
                "ingress:{}",
                c::digest(&json!([input.connection_id, input.provider_message_id]))?
            ),
            direction: "inbox".into(),
            kind: "channel.message".into(),
            connection_id: Some(input.connection_id),
            provider_message_id: Some(input.provider_message_id.clone()),
            thread_key: Some(input.thread_key.clone()),
            body_digest: Some(input.body_digest.clone()),
            payload,
        },
    )
    .await?;
    let id = c::id(&event, "id")?;
    if input.provider == "email" {
        email_confirmations::consume(&mut tx, &input, id).await?;
    }
    let row = sqlx::query("SELECT * FROM intelligence_events WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    let status: String = row.get("state");
    if ["complete", "suppressed"].contains(&status.as_str()) {
        tx.commit().await?;
        return Ok(
            json!({"accepted":false,"eventId":id,"conversationId":conversation,"reconcileOnly":true,"completed":true}),
        );
    }
    if row
        .get::<Option<DateTime<Utc>>, _>("lease_until")
        .is_some_and(|t| t > Utc::now())
    {
        return Err(AppError::Unavailable(
            "This ingress is already reserved; reconcile its original identity.".into(),
        ));
    }
    if row.get::<i32, _>("attempts") >= 5 {
        return Err(AppError::Conflict("Ingress retry budget exhausted.".into()));
    }
    let reconcile = status != "queued";
    let lease = Uuid::new_v4();
    sqlx::query("UPDATE intelligence_events SET state=$2,attempts=attempts+1,lease_id=$3,lease_owner=$4,lease_until=now()+interval '120 seconds',updated_at=now() WHERE id=$1").bind(id).bind(if reconcile{"unknown"}else{"leased"}).bind(lease).bind(actor).execute(&mut *tx).await?;
    sqlx::query("UPDATE intelligence_channel_threads SET quiet_until=now()+make_interval(secs=>$5::double precision) WHERE org_id=$1 AND connection_id=$2 AND provider_workspace=$3 AND thread_key=$4").bind(connection.organization_id).bind(connection.connection_id).bind(&connection.provider_workspace).bind(&input.thread_key).bind(connection.quiet_seconds as f64).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(
        json!({"accepted":true,"auth":auth(state,&context,conversation).await?,"conversationId":conversation,"eventId":id,"leaseId":lease,"reconcileOnly":reconcile,"context":context}),
    )
}
/// Validate a server-owned channel correlation before prewarming or dispatching a session.
pub async fn channel_context(state: &AppState, args: &Value) -> AppResult<ExecutionContext> {
    let connection = configured(c::id(args, "connectionId")?)?;
    let key = c::text(args, "threadKey", 500)?;
    let conversation = c::id(args, "conversationId")?;
    let actor = c::id(args, "actorId")?;
    let row=sqlx::query("SELECT t.resource_id,t.initiating_actor_id,t.audience FROM intelligence_channel_threads t WHERE org_id=$1 AND connection_id=$2 AND provider_workspace=$3 AND thread_key=$4 AND conversation_id=$5 AND EXISTS(SELECT 1 FROM intelligence_channel_bindings b WHERE b.org_id=t.org_id AND b.connection_id=t.connection_id AND b.resource_id=t.resource_id AND b.provider_workspace=t.provider_workspace AND b.provider=$7 AND b.actor_id=$6 AND b.revoked_at IS NULL)").bind(connection.organization_id).bind(connection.connection_id).bind(&connection.provider_workspace).bind(key).bind(conversation).bind(actor).bind(&connection.provider).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
    if connection.provider == "email" {
        email_confirmations::require_context(state, connection.connection_id, conversation, actor)
            .await?;
    }
    let mut context = super::browser_context(
        state,
        actor,
        connection.organization_id,
        Some(connection.resource_id),
    )
    .await?;
    if context.audience != row.get::<Vec<Uuid>, _>("audience") {
        return Err(AppError::Forbidden);
    }
    state
        .authz
        .check(
            actor,
            connection.organization_id,
            connection.resource_id,
            "comment",
        )
        .await?;
    context.conversation_id = Some(conversation);
    context.initiating_actor_id = row.get("initiating_actor_id");
    Ok(context)
}
pub async fn cursor(state: &AppState, args: &Value) -> AppResult<Value> {
    let config = configured(c::id(args, "connectionId")?)?;
    if config.provider != "email" || args["provider"] != "email" {
        return Err(AppError::Forbidden);
    }
    let row=sqlx::query("SELECT uid_validity,after_uid FROM intelligence_channel_cursors WHERE org_id=$1 AND connection_id=$2").bind(config.organization_id).bind(config.connection_id).fetch_optional(&state.pool).await?;
    Ok(row.map(|r|json!({"uidValidity":r.get::<i64,_>("uid_validity"),"afterUid":r.get::<i64,_>("after_uid")})).unwrap_or_else(||json!({"uidValidity":null,"afterUid":0})))
}
/// A terminal transport rejection records only the UID and bounded reason, never mail content.
/// The signed owning runtime supplies this outcome before advancing to the next polled UID.
pub(super) async fn reject_email(state: &AppState, args: &Value) -> AppResult<Value> {
    let config = configured(c::id(args, "connectionId")?)?;
    let reason = c::text(args, "reason", 40)?;
    let number = |key| args[key].as_u64().filter(|n| *n <= u32::MAX as u64);
    let validity = number("uidValidity")
        .filter(|n| *n > 0)
        .ok_or(AppError::Forbidden)? as i64;
    let uid = number("uid")
        .filter(|n| *n > 0)
        .ok_or(AppError::Forbidden)? as i64;
    let after = number("afterUid").ok_or(AppError::Forbidden)? as i64;
    if config.provider != "email"
        || args["provider"] != "email"
        || args["providerWorkspace"] != config.provider_workspace
        || uid <= after
        || ![
            "message-too-large",
            "invalid-message",
            "sender-authentication",
            "sender-authorization",
            "channel-context",
            "confirmation-limit",
        ]
        .contains(&reason)
    {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO intelligence_channel_cursors(org_id,connection_id,uid_validity,after_uid) VALUES($1,$2,$3,0) ON CONFLICT DO NOTHING")
        .bind(config.organization_id).bind(config.connection_id).bind(validity).execute(&mut *tx).await?;
    let cursor = sqlx::query("SELECT uid_validity,after_uid FROM intelligence_channel_cursors WHERE org_id=$1 AND connection_id=$2 FOR UPDATE")
        .bind(config.organization_id).bind(config.connection_id).fetch_one(&mut *tx).await?;
    if cursor.get::<i64, _>("uid_validity") != validity {
        return Err(AppError::Conflict(
            "Mailbox UID validity changed; reconcile its cursor.".into(),
        ));
    }
    let input = events::Envelope {
        resource_id: config.resource_id,
        producer: "system-agent:email-rejections".into(),
        operation_id: format!("email-rejected:{}:{validity}:{uid}", config.connection_id),
        direction: "inbox".into(),
        kind: "channel.rejected".into(),
        payload: json!({"authenticationEvidence":{"uidValidity":validity,"uid":uid},"reason":reason}),
        connection_id: Some(config.connection_id),
        provider_message_id: Some(format!("{validity}:{uid}")),
        thread_key: None,
        body_digest: None,
    };
    let current = cursor.get::<i64, _>("after_uid");
    if current >= uid {
        let replay: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_events WHERE org_id=$1 AND producer=$2 AND operation_id=$3 AND state='complete' AND payload=$4)")
            .bind(config.organization_id).bind(&input.producer).bind(&input.operation_id).bind(&input.payload).fetch_one(&mut *tx).await?;
        if !replay {
            return Err(AppError::Conflict("Email rejection cursor changed.".into()));
        }
        tx.commit().await?;
        return Ok(json!({"afterUid":current,"rejected":true}));
    }
    if current != after {
        return Err(AppError::Conflict(
            "Email cursor changed; poll again.".into(),
        ));
    }
    // Never conceal a possibly dispatched message under a rejection, or skip a pending earlier UID.
    let pending: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_events WHERE org_id=$1 AND connection_id=$2 AND direction='inbox' AND (payload->'authenticationEvidence'->>'uidValidity')::bigint=$3 AND (payload->'authenticationEvidence'->>'uid')::bigint>$4 AND (payload->'authenticationEvidence'->>'uid')::bigint<=$5 AND state!='suppressed' AND (state!='complete' OR (payload->'authenticationEvidence'->>'uid')::bigint=$5))")
        .bind(config.organization_id).bind(config.connection_id).bind(validity).bind(after).bind(uid).fetch_one(&mut *tx).await?;
    if pending {
        return Err(AppError::Conflict(
            "Email dispatch requires reconciliation before cursor advancement.".into(),
        ));
    }
    let event = events::enqueue_in_tx(&mut tx, config.organization_id, &input).await?;
    sqlx::query(
        "UPDATE intelligence_events SET state='complete',receipt=$2,updated_at=now() WHERE id=$1",
    )
    .bind(c::id(&event, "id")?)
    .bind(json!({"rejected":true,"reason":reason}))
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE intelligence_channel_cursors SET after_uid=$3 WHERE org_id=$1 AND connection_id=$2",
    )
    .bind(config.organization_id)
    .bind(config.connection_id)
    .bind(uid)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(json!({"afterUid":uid,"rejected":true}))
}

pub async fn bind_session(state: &AppState, conversation: Uuid, session: &str) -> AppResult<()> {
    if session.is_empty() || session.len() > 256 || session.chars().any(char::is_control) {
        return Err(AppError::Invalid(
            "Provide a bounded native session identity.".into(),
        ));
    }
    let changed=sqlx::query("UPDATE agent_conversations SET harness_session_id=$2 WHERE id=$1 AND application_id='system-agent' AND (harness_session_id IS NULL OR harness_session_id=$2)").bind(conversation).bind(session).execute(&state.pool).await?;
    if changed.rows_affected() != 1 {
        return Err(AppError::Conflict(
            "Conversation already owns another native session; reconcile it.".into(),
        ));
    }
    Ok(())
}

/// Every native tool call rechecks a channel session's configured connection and live member mapping.
pub async fn validate_native_context(
    state: &AppState,
    context: &ExecutionContext,
) -> AppResult<()> {
    let Some(conversation) = context.conversation_id else {
        return Ok(());
    };
    let rows=sqlx::query("SELECT connection_id,thread_key FROM intelligence_channel_threads WHERE org_id=$1 AND conversation_id=$2").bind(context.organization_id).bind(conversation).fetch_all(&state.pool).await?;
    for row in rows {
        let live=channel_context(state,&json!({"connectionId":row.get::<Uuid,_>("connection_id"),"threadKey":row.get::<String,_>("thread_key"),"conversationId":conversation,"actorId":context.actor_id})).await?;
        if live.audience != context.audience || live.resource_id != context.resource_id {
            return Err(AppError::Forbidden);
        }
    }
    Ok(())
}
