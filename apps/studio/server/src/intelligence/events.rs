//! Transactional observations plus idempotent inbox/outbox delivery receipts.
use super::{ExecutionContext, coordination as c};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Envelope {
    pub resource_id: Uuid,
    pub producer: String,
    pub operation_id: String,
    pub direction: String,
    pub kind: String,
    pub payload: Value,
    #[serde(default)]
    pub connection_id: Option<Uuid>,
    #[serde(default)]
    pub provider_message_id: Option<String>,
    #[serde(default)]
    pub thread_key: Option<String>,
    #[serde(default)]
    pub body_digest: Option<String>,
}
pub async fn enqueue_in_tx(
    conn: &mut PgConnection,
    org: Uuid,
    input: &Envelope,
) -> AppResult<Value> {
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    if !["inbox", "outbox", "observe"].contains(&input.direction.as_str())
        || input.producer.is_empty()
        || input.producer.len() > 80
        || input.kind.is_empty()
        || input.kind.len() > 100
        || input
            .provider_message_id
            .as_ref()
            .is_some_and(|s| s.len() > 500)
        || input.thread_key.as_ref().is_some_and(|s| s.len() > 500)
        || input.body_digest.as_ref().is_some_and(|s| s.len() > 128)
        || input.provider_message_id.is_some() && input.connection_id.is_none()
        || serde_json::to_vec(&input.payload).map_or(true, |v| v.len() > 128000)
    {
        return Err(AppError::Invalid(
            "Event envelope exceeds its bounds.".into(),
        ));
    }
    let hash = c::digest(&json!(input))?;
    let event = Uuid::new_v4();
    sqlx::query("INSERT INTO intelligence_events(id,org_id,resource_id,producer,operation_id,direction,kind,connection_id,provider_message_id,thread_key,body_digest,payload_hash,payload,state) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14) ON CONFLICT DO NOTHING").bind(event).bind(org).bind(input.resource_id).bind(&input.producer).bind(&input.operation_id).bind(&input.direction).bind(&input.kind).bind(input.connection_id).bind(&input.provider_message_id).bind(&input.thread_key).bind(&input.body_digest).bind(&hash).bind(&input.payload).bind(if input.direction=="observe"{"complete"}else{"queued"}).execute(&mut *conn).await?;
    let row=sqlx::query("SELECT * FROM intelligence_events WHERE org_id=$1 AND ((producer=$2 AND operation_id=$3) OR (producer=$2 AND connection_id=$4 AND provider_message_id=$5)) FOR UPDATE").bind(org).bind(&input.producer).bind(&input.operation_id).bind(input.connection_id).bind(&input.provider_message_id).fetch_one(&mut *conn).await?;
    if row.get::<String, _>("payload_hash") != hash {
        return Err(AppError::Conflict(
            "This event identity already carries a different immutable envelope.".into(),
        ));
    }
    Ok(project(&row))
}
pub async fn emit_in_tx(
    conn: &mut PgConnection,
    org: Uuid,
    resource: Uuid,
    kind: &str,
    key: &str,
    payload: Value,
) -> AppResult<Value> {
    enqueue_in_tx(
        conn,
        org,
        &Envelope {
            resource_id: resource,
            producer: "studio".into(),
            operation_id: format!("hook:{}", c::digest(&json!([kind, key]))?),
            direction: "observe".into(),
            kind: kind.into(),
            payload,
            connection_id: None,
            provider_message_id: None,
            thread_key: None,
            body_digest: None,
        },
    )
    .await
}
fn project(row: &sqlx::postgres::PgRow) -> Value {
    let id: Uuid = row.get("id");
    json!({"id":id,"cursor":row.get::<i64,_>("cursor"),"resourceId":row.get::<Uuid,_>("resource_id"),"producer":row.get::<String,_>("producer"),"operationId":row.get::<String,_>("operation_id"),"direction":row.get::<String,_>("direction"),"kind":row.get::<String,_>("kind"),"payload":row.get::<Value,_>("payload"),"state":row.get::<String,_>("state"),"attempts":row.get::<i32,_>("attempts"),"leaseId":row.get::<Option<Uuid>,_>("lease_id"),"leaseUntil":row.get::<Option<DateTime<Utc>>,_>("lease_until"),"receipt":row.get::<Option<Value>,_>("receipt"),"clientMessageId":id,"mailMessageId":format!("<{id}@studio.invalid>"),"reconcileOnly":row.get::<String,_>("state")=="unknown"})
}
fn reserved_producer(producer: &str) -> bool {
    producer == "studio" || producer.starts_with("studio:") || producer.starts_with("system-agent:")
}
pub async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    execute_inner(state, context, operation, args, false).await
}
/// The signed channel broker already checked exact immutable runtime scope and provider channel.
pub(super) async fn execute_channel_delivery(
    state: &AppState,
    context: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    if !matches!(operation, "event.lease" | "event.complete") {
        return Err(AppError::Forbidden);
    }
    execute_inner(state, context, operation, args, true).await
}
async fn execute_inner(
    state: &AppState,
    context: &ExecutionContext,
    operation: &str,
    args: Value,
    owning_channel: bool,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    let result = match operation {
        "event.enqueue" => {
            let input: Envelope =
                serde_json::from_value(args).map_err(|e| AppError::Invalid(e.to_string()))?;
            // Generic actor/model operations cannot forge provider ingress or a committed domain hook.
            if input.direction != "outbox" || reserved_producer(&input.producer) {
                return Err(AppError::Forbidden);
            }
            c::authorize(state, &mut tx, context, input.resource_id, "execute").await?;
            enqueue_in_tx(&mut tx, context.organization_id, &input).await?
        }
        "event.list" => {
            let resource = c::id(&args, "resourceId")?;
            c::authorize(state, &mut tx, context, resource, "read").await?;
            let after = args["cursor"].as_i64().unwrap_or(0);
            let limit = args["limit"].as_i64().unwrap_or(100).clamp(1, 200);
            // Hosted feedback waiting to be sent is not this project's activity.
            let rows=sqlx::query("SELECT * FROM intelligence_events WHERE org_id=$1 AND resource_id=$2 AND cursor>$3 AND producer<>$5 ORDER BY cursor LIMIT $4").bind(context.organization_id).bind(resource).bind(after).bind(limit).bind(crate::tenant_activity::hosted_feedback::OUTBOX_PRODUCER).fetch_all(&mut *tx).await?;
            let events: Vec<_> = rows.iter().map(|row| {
                if reserved_producer(&row.get::<String,_>("producer")) {json!({"id":row.get::<Uuid,_>("id"),"cursor":row.get::<i64,_>("cursor"),"resourceId":row.get::<Uuid,_>("resource_id"),"producer":row.get::<String,_>("producer"),"kind":row.get::<String,_>("kind"),"direction":row.get::<String,_>("direction"),"state":row.get::<String,_>("state")})} else {project(row)}
            }).collect();
            json!({"cursor":rows.last().map(|r|r.get::<i64,_>("cursor")).unwrap_or(after),"events":events})
        }
        "event.lease" | "event.complete" => {
            let event = c::id(&args, "id")?;
            let target: Uuid = sqlx::query_scalar(
                "SELECT resource_id FROM intelligence_events WHERE id=$1 AND org_id=$2",
            )
            .bind(event)
            .bind(context.organization_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::NotFound)?;
            c::authorize(state, &mut tx, context, target, "execute").await?;
            let row = sqlx::query("SELECT * FROM intelligence_events WHERE id=$1 FOR UPDATE")
                .bind(event)
                .fetch_one(&mut *tx)
                .await?;
            let producer: String = row.get("producer");
            if reserved_producer(&producer)
                && !(owning_channel && producer == "system-agent:human-channel")
            {
                return Err(AppError::Forbidden);
            }
            let status: String = row.get("state");
            if operation == "event.lease" {
                if ["complete", "suppressed"].contains(&status.as_str()) {
                    project(&row)
                } else {
                    if row
                        .get::<Option<DateTime<Utc>>, _>("lease_until")
                        .is_some_and(|t| t > Utc::now())
                    {
                        return Err(AppError::Unavailable(
                            "This delivery is already leased.".into(),
                        ));
                    }
                    let reconciliation = status == "unknown" || status == "leased";
                    if row.get::<i32, _>("attempts") >= 5 {
                        return Err(AppError::Conflict(
                            "Delivery exhausted its bounded attempts.".into(),
                        ));
                    }
                    let seconds = args["leaseSeconds"].as_i64().unwrap_or(60);
                    if !(1..=120).contains(&seconds) {
                        return Err(AppError::Invalid(
                            "Lease must be between 1 and 120 seconds.".into(),
                        ));
                    }
                    let lease = Uuid::new_v4();
                    let until = Utc::now() + chrono::Duration::seconds(seconds);
                    sqlx::query("UPDATE intelligence_events SET state=$2,attempts=attempts+1,lease_id=$3,lease_owner=$4,lease_until=$5,updated_at=now() WHERE id=$1").bind(event).bind(if reconciliation{"unknown"}else{"leased"}).bind(lease).bind(context.actor_id).bind(until).execute(&mut *tx).await?;
                    let row = sqlx::query("SELECT * FROM intelligence_events WHERE id=$1")
                        .bind(event)
                        .fetch_one(&mut *tx)
                        .await?;
                    let mut result = project(&row);
                    result["reconcileOnly"] = json!(reconciliation);
                    result
                }
            } else {
                let lease = c::id(&args, "leaseId")?;
                let next = c::text(&args, "state", 20)?;
                let receipt = args["receipt"].clone();
                if row.get::<Option<Uuid>, _>("lease_id") == Some(lease)
                    && row.get::<Option<Uuid>, _>("lease_owner") == Some(context.actor_id)
                    && row.get::<String, _>("state") == next
                    && row.get::<Option<Value>, _>("receipt").as_ref() == Some(&receipt)
                {
                    let result = project(&row);
                    tx.commit().await?;
                    return Ok(result);
                }
                if row.get::<Option<Uuid>, _>("lease_id") != Some(lease)
                    || row.get::<Option<Uuid>, _>("lease_owner") != Some(context.actor_id)
                    || row
                        .get::<Option<DateTime<Utc>>, _>("lease_until")
                        .is_none_or(|t| t <= Utc::now())
                {
                    return Err(AppError::Conflict("This delivery lease is stale.".into()));
                }
                let next = c::text(&args, "state", 20)?;
                if !["complete", "unknown", "suppressed"].contains(&next) {
                    return Err(AppError::Invalid(
                        "Delivery must be complete, unknown, or suppressed.".into(),
                    ));
                }
                let receipt = args["receipt"].clone();
                if serde_json::to_vec(&receipt).map_or(true, |v| v.len() > 128000) {
                    return Err(AppError::Invalid("Delivery receipt is too large.".into()));
                }
                sqlx::query("UPDATE intelligence_events SET state=$2,receipt=$3,lease_until=NULL,updated_at=now() WHERE id=$1").bind(event).bind(next).bind(receipt).execute(&mut *tx).await?;
                let row = sqlx::query("SELECT * FROM intelligence_events WHERE id=$1")
                    .bind(event)
                    .fetch_one(&mut *tx)
                    .await?;
                project(&row)
            }
        }
        _ => return Err(AppError::Invalid("Unknown event capability.".into())),
    };
    tx.commit().await?;
    Ok(result)
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChannelBinding {
    pub connection_id: Uuid,
    pub provider: String,
    pub provider_workspace: String,
    pub external_member_id: String,
    pub actor_id: Uuid,
    pub resource_id: Uuid,
}
/// Called only after the connection adapter confirms the provider account/workspace.
pub async fn bind_channel_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    input: &ChannelBinding,
) -> AppResult<Uuid> {
    if input.provider != "email"
        || input.provider_workspace.is_empty()
        || input.provider_workspace.len() > 300
        || input.external_member_id.is_empty()
        || input.external_member_id.len() > 300
    {
        return Err(AppError::Invalid(
            "Provide bounded provider identity.".into(),
        ));
    }
    c::authorize(state, conn, context, input.resource_id, "manage_access").await?;
    state
        .authz
        .require_delegation_in_tx(
            conn,
            context.actor_id,
            context.organization_id,
            input.resource_id,
            &["comment".into(), "read".into()],
        )
        .await?;
    state
        .authz
        .check_in_tx(
            conn,
            input.actor_id,
            context.organization_id,
            input.resource_id,
            "comment",
        )
        .await?;
    let binding = Uuid::new_v4();
    let id:Uuid=sqlx::query_scalar("INSERT INTO intelligence_channel_bindings(id,org_id,connection_id,provider,provider_workspace,external_member_id,actor_id,resource_id,created_by) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(org_id,connection_id,provider,provider_workspace,external_member_id,resource_id) DO UPDATE SET actor_id=excluded.actor_id,created_by=excluded.created_by,revoked_at=NULL RETURNING id").bind(binding).bind(context.organization_id).bind(input.connection_id).bind(&input.provider).bind(&input.provider_workspace).bind(&input.external_member_id).bind(input.actor_id).bind(input.resource_id).bind(context.actor_id).fetch_one(&mut *conn).await?;
    emit_in_tx(
        conn,
        context.organization_id,
        input.resource_id,
        "channel.binding.changed",
        &format!("{id}:{}", context.policy_revision),
        json!({"bindingId":id,"connectionId":input.connection_id,"actorId":input.actor_id}),
    )
    .await?;
    Ok(id)
}
/// Private verified provider ingress only: never infer authority from a display name or From header.
pub async fn admit_channel_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    org: Uuid,
    connection: Uuid,
    provider: &str,
    workspace: &str,
    external_member: &str,
    target: Uuid,
    thread_key: &str,
) -> AppResult<Value> {
    let actor:Uuid=sqlx::query_scalar("SELECT actor_id FROM intelligence_channel_bindings WHERE org_id=$1 AND connection_id=$2 AND provider=$3 AND provider_workspace=$4 AND external_member_id=$5 AND resource_id=$6 AND revoked_at IS NULL").bind(org).bind(connection).bind(provider).bind(workspace).bind(external_member).bind(target).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
    state
        .authz
        .check_in_tx(conn, actor, org, target, "comment")
        .await?;
    let revision: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(org)
        .fetch_one(&mut *conn)
        .await?;
    let audience:Vec<Uuid>=sqlx::query_scalar("SELECT m.user_id FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=$1 AND m.active AND u.active AND authz_permission_valid($1,m.user_id,$2,'read',false,ARRAY[]::uuid[]) ORDER BY m.user_id LIMIT 501").bind(org).bind(target).fetch_all(&mut *conn).await?;
    if audience.len() > 500 || thread_key.is_empty() || thread_key.len() > 500 {
        return Err(AppError::Invalid(
            "Channel audience or thread key exceeds its bounds.".into(),
        ));
    }
    sqlx::query("INSERT INTO intelligence_channel_threads(org_id,connection_id,provider_workspace,thread_key,resource_id,initiating_actor_id,audience,external) VALUES($1,$2,$3,$4,$5,$6,$7,true) ON CONFLICT DO NOTHING").bind(org).bind(connection).bind(workspace).bind(thread_key).bind(target).bind(actor).bind(&audience).execute(&mut *conn).await?;
    let row=sqlx::query("SELECT * FROM intelligence_channel_threads WHERE org_id=$1 AND connection_id=$2 AND provider_workspace=$3 AND thread_key=$4 FOR UPDATE").bind(org).bind(connection).bind(workspace).bind(thread_key).fetch_one(&mut *conn).await?;
    if row.get::<Uuid, _>("resource_id") != target
        || row.get::<Vec<Uuid>, _>("audience") != audience
    {
        return Err(AppError::Conflict(
            "The channel thread target or audience changed; establish a new context.".into(),
        ));
    }
    Ok(
        json!({"actorId":actor,"initiatingActorId":row.get::<Uuid,_>("initiating_actor_id"),"resourceId":target,"conversationId":row.get::<Option<Uuid>,_>("conversation_id"),"audience":audience,"policyRevision":revision,"quietUntil":row.get::<Option<DateTime<Utc>>,_>("quiet_until")}),
    )
}
pub async fn correlate_channel_in_tx(
    conn: &mut PgConnection,
    org: Uuid,
    connection: Uuid,
    workspace: &str,
    thread_key: &str,
    conversation: Uuid,
) -> AppResult<()> {
    let matching:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_channel_threads t JOIN agent_conversations c ON c.id=$5 AND c.org_id=t.org_id AND c.thread_id=t.resource_id WHERE t.org_id=$1 AND t.connection_id=$2 AND t.provider_workspace=$3 AND t.thread_key=$4)").bind(org).bind(connection).bind(workspace).bind(thread_key).bind(conversation).fetch_one(&mut *conn).await?;
    if !matching {
        return Err(AppError::Forbidden);
    }
    let changed=sqlx::query("UPDATE intelligence_channel_threads SET conversation_id=$5 WHERE org_id=$1 AND connection_id=$2 AND provider_workspace=$3 AND thread_key=$4 AND (conversation_id IS NULL OR conversation_id=$5)").bind(org).bind(connection).bind(workspace).bind(thread_key).bind(conversation).execute(&mut *conn).await?;
    if changed.rows_affected() != 1 {
        return Err(AppError::Conflict(
            "The channel is already correlated to another session.".into(),
        ));
    }
    Ok(())
}
