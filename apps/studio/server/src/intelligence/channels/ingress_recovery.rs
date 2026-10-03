//! Original Slack ingress receipts only. Recovery never sends input or creates a conversation.
use super::*;
use crate::integrations::conversations;
use sqlx::postgres::PgRow;

async fn authorized(state: &AppState, args: &Value) -> AppResult<(ExecutionContext, PgRow)> {
    let event = c::id(args, "eventId")?;
    let connection = c::id(args, "connectionId")?;
    let config = configured(connection)?;
    let key = c::text(args, "threadKey", 500)?;
    let conversation = c::id(args, "conversationId")?;
    if config.provider != "slack" {
        return Err(AppError::Forbidden);
    }
    let row = sqlx::query("SELECT * FROM intelligence_events WHERE id=$1 AND org_id=$2 AND connection_id=$3 AND direction='inbox' AND kind='channel.message'")
        .bind(event).bind(config.organization_id).bind(connection).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
    let payload: Value = row.get("payload");
    if row.get::<Option<Uuid>, _>("lease_id") != Some(c::id(args, "leaseId")?)
        || row.get::<Option<String>, _>("thread_key").as_deref() != Some(key)
        || payload["conversationId"] != conversation.to_string()
        || !["leased", "unknown"].contains(&row.get::<String, _>("state").as_str())
        || row
            .get::<Option<DateTime<Utc>>, _>("lease_until")
            .is_none_or(|t| t <= Utc::now())
    {
        return Err(AppError::Forbidden);
    }
    let actor = c::id(&payload, "actorId")?;
    if row.get::<Option<Uuid>, _>("lease_owner") != Some(actor) {
        return Err(AppError::Forbidden);
    }
    let context = channel_context(state,&json!({"connectionId":connection,"threadKey":key,"conversationId":conversation,"actorId":actor})).await?;
    let owning = conversations::load(state, actor, conversation, "comment").await?;
    let receipt: Option<Value> = row.get("receipt");
    if owning.application_id != "system-agent"
        || owning.org != context.organization_id
        || owning.session.as_deref() != receipt.as_ref().and_then(|r| r["sessionId"].as_str())
    {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    let audience =
        super::slack::audience_in_tx(state, &mut tx, &config, key, &args["audienceProof"]).await?;
    let member = c::text(&payload, "externalMemberId", 100)?;
    let mapped:Option<Uuid> = sqlx::query_scalar("SELECT actor_id FROM intelligence_channel_bindings WHERE org_id=$1 AND connection_id=$2 AND provider='slack' AND provider_workspace=$3 AND external_member_id=$4 AND resource_id=$5 AND revoked_at IS NULL")
        .bind(config.organization_id).bind(connection).bind(&config.provider_workspace).bind(member).bind(config.resource_id).fetch_optional(&mut *tx).await?;
    if mapped != Some(actor)
        || audience != context.audience
        || !args["audienceProof"]["members"]
            .as_array()
            .is_some_and(|m| m.iter().any(|v| v == member))
    {
        return Err(AppError::Forbidden);
    }
    c::authorize(state, &mut tx, &context, config.resource_id, "comment").await?;
    tx.commit().await?;
    Ok((context, row))
}

pub(in crate::intelligence) async fn dispatching(
    state: &AppState,
    mut args: Value,
) -> AppResult<Value> {
    args["eventId"] = args["id"].clone();
    let (context, row) = authorized(state, &args).await?;
    let event = c::id(&args, "eventId")?;
    let session = c::text(&args, "sessionId", 256)?;
    let receipt: Value = row
        .get::<Option<Value>, _>("receipt")
        .ok_or(AppError::Forbidden)?;
    let input = &args["input"];
    if input.as_object().is_none_or(|fields| {
        fields.len() != 2
            || fields
                .keys()
                .any(|key| !["message", "context"].contains(&key.as_str()))
    }) {
        return Err(AppError::Forbidden);
    }
    let payload: Value = row.get("payload");
    let provider_message: String = row
        .get::<Option<String>, _>("provider_message_id")
        .ok_or(AppError::Forbidden)?;
    let timestamp = provider_message
        .rsplit(':')
        .next()
        .ok_or(AppError::Forbidden)?;
    let expected = json!({"senderId":payload["externalMemberId"],"text":payload["text"],"providerMessageId":timestamp});
    let message: Value =
        serde_json::from_str(input["message"].as_str().ok_or(AppError::Forbidden)?)
            .map_err(|_| AppError::Forbidden)?;
    let delivery = &args["delivery"];
    if args["commandId"] != event.to_string()
        || receipt["sessionId"] != session
        || message != expected
        || !input["context"]
            .as_array()
            .is_some_and(|v| v.len() <= 10 && v.iter().all(Value::is_string))
        || args["inputHash"] != c::digest(input)?
        || delivery["channelName"] != "slack"
        || delivery["channelKind"] != "channel:slack"
        || c::id(delivery, "deliveryId").is_err()
        || delivery.as_object().is_none_or(|m| {
            m.keys()
                .any(|k| !["channelName", "channelKind", "deliveryId"].contains(&k.as_str()))
        })
    {
        return Err(AppError::Forbidden);
    }
    let fence =
        json!({"commandId":args["commandId"],"inputHash":args["inputHash"],"delivery":delivery});
    let mut tx = state.pool.begin().await?;
    c::authorize(
        state,
        &mut tx,
        &context,
        context.resource_id.ok_or(AppError::Forbidden)?,
        "comment",
    )
    .await?;
    let locked = sqlx::query(
        "SELECT receipt,state,lease_id,lease_until FROM intelligence_events WHERE id=$1 FOR UPDATE",
    )
    .bind(event)
    .fetch_one(&mut *tx)
    .await?;
    if locked.get::<Option<Uuid>, _>("lease_id") != Some(c::id(&args, "leaseId")?)
        || locked
            .get::<Option<DateTime<Utc>>, _>("lease_until")
            .is_none_or(|t| t <= Utc::now())
    {
        return Err(AppError::Forbidden);
    }
    let mut stored: Value = locked
        .get::<Option<Value>, _>("receipt")
        .ok_or(AppError::Forbidden)?;
    if stored["sessionId"] != session {
        return Err(AppError::Forbidden);
    }
    if !stored["nativeDispatch"].is_null() {
        if stored["nativeDispatch"] != fence {
            return Err(AppError::Conflict(
                "Original ingress dispatch identity changed.".into(),
            ));
        }
        return Ok(
            json!({"sendAllowed":false,"sessionId":session,"commandId":fence["commandId"],"inputHash":fence["inputHash"],"delivery":fence["delivery"]}),
        );
    }
    if locked.get::<String, _>("state") != "leased" {
        return Err(AppError::Conflict(
            "Unfenced ingress is uncertain; do not resend.".into(),
        ));
    }
    stored["nativeDispatch"] = fence.clone();
    sqlx::query(
        "UPDATE intelligence_events SET state='unknown',receipt=$2,updated_at=now() WHERE id=$1",
    )
    .bind(event)
    .bind(stored)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(
        json!({"sendAllowed":true,"sessionId":session,"commandId":fence["commandId"],"inputHash":fence["inputHash"],"delivery":fence["delivery"]}),
    )
}

pub(in crate::intelligence) async fn scan(state: &AppState, args: &Value) -> AppResult<Value> {
    let config = configured(c::id(args, "connectionId")?)?;
    if config.provider != "slack" {
        return Err(AppError::Forbidden);
    }
    let limit = args["limit"].as_i64().unwrap_or(20).clamp(1, 20);
    let mut tx = state.pool.begin().await?;
    let (owner, legacy) = super::super::runtime_affinity::selection(args)?;
    let filter = super::super::runtime_affinity::conversation_selector("ac", 4, 5);
    let rows = sqlx::query(&format!("SELECT e.id,e.payload,e.thread_key FROM intelligence_events e JOIN agent_conversations ac ON ac.id::text=e.payload->>'conversationId' AND ac.org_id=e.org_id WHERE {filter} AND e.org_id=$1 AND e.connection_id=$2 AND e.direction='inbox' AND e.kind='channel.message' AND e.state IN ('leased','unknown') AND (e.lease_until IS NULL OR e.lease_until<=now()) AND e.receipt->'nativeDispatch'->'delivery'->>'deliveryId' IS NOT NULL AND e.attempts<5 ORDER BY e.updated_at,e.id LIMIT $3 FOR UPDATE OF e SKIP LOCKED"))
        .bind(config.organization_id).bind(config.connection_id).bind(limit).bind(owner).bind(legacy).fetch_all(&mut *tx).await?;
    let mut claims = Vec::new();
    for row in rows {
        let id: Uuid = row.get("id");
        let payload: Value = row.get("payload");
        if !super::super::runtime_affinity::matches_conversation_in_tx(
            &mut tx,
            args,
            config.organization_id,
            c::id(&payload, "conversationId")?,
        )
        .await?
        {
            continue;
        }
        let lease = Uuid::new_v4();
        let actor = c::id(&payload, "actorId")?;
        sqlx::query("UPDATE intelligence_events SET state='unknown',lease_id=$2,lease_owner=$3,lease_until=now()+interval '120 seconds',attempts=attempts+1,updated_at=now() WHERE id=$1")
            .bind(id).bind(lease).bind(actor).execute(&mut *tx).await?;
        claims.push(json!({"eventId":id,"leaseId":lease,"connectionId":config.connection_id,"threadKey":row.get::<Option<String>,_>("thread_key"),"conversationId":payload["conversationId"]}));
    }
    tx.commit().await?;
    Ok(json!({"ingress":claims}))
}

pub(in crate::intelligence) async fn reconcile(state: &AppState, args: &Value) -> AppResult<Value> {
    let (context, row) = authorized(state, args).await?;
    let event = c::id(args, "eventId")?;
    let receipt: Value = row
        .get::<Option<Value>, _>("receipt")
        .ok_or(AppError::Forbidden)?;
    let conversation = c::id(args, "conversationId")?;
    let Some(delivery) = receipt["nativeDispatch"]["delivery"]["deliveryId"].as_str() else {
        return Ok(json!({"eventId":event,"state":"unknown","reconciled":false}));
    };
    if receipt["nativeDispatch"]["commandId"] != event.to_string() {
        return Err(AppError::Forbidden);
    }
    let history = conversations::history_as(state, context.actor_id, conversation).await?;
    if history["agentSessionId"] != receipt["sessionId"] {
        return Err(AppError::Forbidden);
    }
    let accepted = history["events"]
        .as_array()
        .ok_or(AppError::Forbidden)?
        .iter()
        .any(|e| accepted(e, delivery));
    if !accepted {
        return Ok(json!({"eventId":event,"state":"unknown","reconciled":false}));
    }
    // The awaited owning read can overlap membership, audience or source revocation.
    let (_, live) = authorized(state, args).await?;
    if live.get::<Option<Value>, _>("receipt").as_ref() != Some(&receipt) {
        return Err(AppError::Forbidden);
    }
    let result = super::super::broker::ingress_receipt(state,&json!({"id":event,"leaseId":args["leaseId"],"connectionId":args["connectionId"],"threadKey":args["threadKey"],"conversationId":conversation,"state":"complete","_runtimeOwner":args["_runtimeOwner"],"receipt":{"sessionId":receipt["sessionId"],"conversationId":conversation}}),false).await?;
    Ok(json!({"eventId":event,"state":result["state"],"reconciled":true}))
}

fn accepted(event: &Value, delivery: &str) -> bool {
    matches!(
        event["type"].as_str(),
        Some("message.received" | "turn.started")
    ) && event["meta"]["deliveryIds"]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|v| v == delivery))
}
