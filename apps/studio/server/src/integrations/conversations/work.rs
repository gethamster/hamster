//! Same-invocation human continuation. The original dispatch fence remains immutable.
use super::*;
use crate::intelligence::{ExecutionContext, coordination as c};
use chrono::{DateTime, Utc};

pub struct Identity {
    pub attributes: Value,
    pub context: ExecutionContext,
    pub invocation: sqlx::postgres::PgRow,
}
pub async fn identity(
    state: &AppState,
    actor: Uuid,
    conversation: &Conversation,
    execution: bool,
) -> AppResult<Option<Identity>> {
    let grant: Option<Uuid> = sqlx::query_scalar(
        "SELECT automation_grant_id FROM agent_conversations WHERE id=$1 AND org_id=$2",
    )
    .bind(conversation.id)
    .bind(conversation.org)
    .fetch_one(&state.pool)
    .await?;
    let Some(grant) = grant else {
        return Ok(None);
    };
    if conversation.application_id != "system-agent"
        || conversation.native_external_grant.is_some()
        || state.authz.external_grant_id().is_some()
    {
        return Err(AppError::Forbidden);
    }
    let rows = sqlx::query("SELECT i.*,g.issuer_id FROM intelligence_invocations i JOIN intelligence_automation_grants g ON g.id=i.grant_id AND g.org_id=i.org_id WHERE i.org_id=$1 AND i.grant_id=$2 AND i.work_ref->>'conversationId'=$3 AND i.work_ref->>'sessionId'=$4")
        .bind(conversation.org).bind(grant).bind(conversation.id.to_string()).bind(conversation.session.as_deref()).fetch_all(&state.pool).await?;
    if rows.len() != 1 {
        return Err(AppError::Forbidden);
    }
    let row = rows.into_iter().next().unwrap();
    if row.get::<Uuid, _>("actor_id") != actor
        || row.get::<Value, _>("work_ref")["dispatchAccepted"] != true
        || row.get::<Value, _>("work_ref")["externalGrantId"].is_string()
    {
        return Err(AppError::Forbidden);
    }
    let mut context = crate::intelligence::browser_context(
        state,
        actor,
        conversation.org,
        Some(row.get("target_id")),
    )
    .await?;
    context.conversation_id = Some(conversation.id);
    context.automation_grant_id = Some(grant);
    context.initiating_actor_id = row.get("issuer_id");
    context.audience = row.get("audience");
    let mut tx = state.pool.begin().await?;
    if execution {
        state
            .authz
            .check_in_tx(&mut tx, actor, conversation.org, conversation.id, "comment")
            .await?;
        c::grant_authorized(
            state,
            &mut tx,
            &context,
            grant,
            row.get("target_id"),
            &row.get::<String, _>("action"),
        )
        .await?;
    }
    let row = if execution {
        sqlx::query("SELECT i.*,g.issuer_id FROM intelligence_invocations i JOIN intelligence_automation_grants g ON g.id=i.grant_id AND g.org_id=i.org_id WHERE i.id=$1 AND i.org_id=$2 AND i.grant_id=$3 AND i.actor_id=$4 AND i.work_ref->>'conversationId'=$5 AND i.work_ref->>'sessionId'=$6 AND coalesce((i.work_ref->>'dispatchAccepted')::boolean,false) FOR SHARE OF i")
        .bind(row.get::<Uuid,_>("id")).bind(conversation.org).bind(grant).bind(actor).bind(conversation.id.to_string()).bind(conversation.session.as_deref()).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?
    } else {
        row
    };
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2 FOR SHARE")
            .bind(row.get::<Uuid, _>("target_id"))
            .bind(conversation.org)
            .fetch_one(&mut *tx)
            .await?;
    if execution && version != row.get::<i64, _>("target_version") {
        return Err(AppError::Conflict(
            "The original invocation target changed.".into(),
        ));
    }
    let identity = Identity {
        attributes: json!({"automationGrantId":grant,"invocationId":row.get::<Uuid,_>("id"),"initiatingActorId":context.initiating_actor_id}),
        context,
        invocation: row,
    };
    if execution {
        may_send(&identity)?;
    }
    tx.commit().await?;
    Ok(Some(identity))
}
fn may_send(identity: &Identity) -> AppResult<()> {
    let row = &identity.invocation;
    if row.get::<String, _>("state") != "running"
        || row.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || !row.get::<Value, _>("work_ref")["nativeRuntimeTerminal"].is_null()
        || row.get::<Value, _>("work_ref")["cancelConfirmed"] == true
        || !row.get::<Value, _>("work_ref")["completionRequest"].is_null()
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
/// Called only by the signed native broker, never exposed as a model capability.
pub async fn broker(state: &AppState, args: Value) -> AppResult<Value> {
    let actor = c::id(&args, "actorId")?;
    let mode = c::text(&args, "mode", 32)?;
    let conversation = load(
        state,
        actor,
        c::id(&args, "conversationId")?,
        if mode == "history" { "read" } else { "comment" },
    )
    .await?;
    let identity = identity(state, actor, &conversation, mode != "history")
        .await?
        .ok_or(AppError::Forbidden)?;
    if args["organizationId"] != conversation.org.to_string()
        || args["sessionId"].as_str() != conversation.session.as_deref()
        || args["attributes"] != identity.attributes
    {
        return Err(AppError::Forbidden);
    }
    let mut auth =
        crate::intelligence::channels::auth(state, &identity.context, conversation.id).await?;
    // Keep the immutable original work principal; continuation metadata does not change ownership.
    auth["attributes"]["foundry_invocation_id"] = identity.attributes["invocationId"].clone();
    auth["attributes"]["foundry_initiating_actor_id"] =
        identity.attributes["initiatingActorId"].clone();
    if mode == "context" || mode == "history" {
        return Ok(json!({"auth":auth,"attributes":identity.attributes}));
    }
    may_send(&identity)?;
    if mode == "validate" {
        return Ok(json!({"auth":auth,"attributes":identity.attributes}));
    }
    if mode != "fence" {
        return Err(AppError::Forbidden);
    }
    let operation = c::text(&args, "operationId", 128)?;
    operations::validate_operation(operation)?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR SHARE")
        .bind(conversation.org)
        .fetch_one(&mut *tx)
        .await?;
    c::grant_authorized(
        state,
        &mut tx,
        &identity.context,
        identity.invocation.get("grant_id"),
        identity.invocation.get("target_id"),
        &identity.invocation.get::<String, _>("action"),
    )
    .await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, conversation.org, conversation.id, "comment")
        .await?;
    let locked = sqlx::query("SELECT * FROM intelligence_invocations WHERE id=$1 FOR UPDATE")
        .bind(identity.invocation.get::<Uuid, _>("id"))
        .fetch_one(&mut *tx)
        .await?;
    if locked.get::<String, _>("state") != "running"
        || locked.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        || locked.get::<Value, _>("work_ref") != identity.invocation.get::<Value, _>("work_ref")
    {
        return Err(AppError::Forbidden);
    }
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2 FOR SHARE")
            .bind(locked.get::<Uuid, _>("target_id"))
            .bind(conversation.org)
            .fetch_one(&mut *tx)
            .await?;
    if version != locked.get::<i64, _>("target_version") {
        return Err(AppError::Forbidden);
    }
    let row=sqlx::query("SELECT request,state FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND actor_id=$3 AND operation_id=$4 AND action='agent_message' FOR UPDATE")
        .bind(conversation.org).bind(conversation.id).bind(actor).bind(operation).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
    let request: Value = row.get("request");
    if request["sourceKind"] != "human"
        || request.get("provenance").is_some()
        || args["text"] != request["text"]
        || args["commandId"] != format!("{actor}:{operation}")
    {
        return Err(AppError::Forbidden);
    }
    if args["input"]["message"] != request["text"]
        || args["input"].as_object().is_none_or(|o| {
            o.len() != 2 || !o.contains_key("context") || !o.contains_key("message")
        })
        || args["input"]["context"]
            .as_array()
            .is_none_or(|a| a.len() > 10 || a.iter().any(|v| !v.is_string()))
    {
        return Err(AppError::Forbidden);
    }
    let prior = &request["workContinuation"];
    if !prior.is_null() {
        return Ok(json!({"sendAllowed":false,"fence":prior,"auth":auth}));
    }
    let calls: i64 =
        sqlx::query_scalar("SELECT count(*) FROM intelligence_model_calls WHERE invocation_id=$1")
            .bind(identity.invocation.get::<Uuid, _>("id"))
            .fetch_one(&mut *tx)
            .await?;
    let pending:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_model_calls WHERE invocation_id=$1 AND state!='settled')").bind(identity.invocation.get::<Uuid,_>("id")).fetch_one(&mut *tx).await?;
    if pending || calls >= i64::from(identity.invocation.get::<i32, _>("max_model_calls")) {
        return Err(AppError::Forbidden);
    }
    let delivery = &args["delivery"];
    let delivery_id = delivery["deliveryId"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or(AppError::Forbidden)?;
    if delivery["channelKind"] != "channel:work" || delivery["channelName"] != "work" {
        return Err(AppError::Forbidden);
    }
    let fence = json!({"sessionId":conversation.session,"invocationId":identity.attributes["invocationId"],"grantId":identity.attributes["automationGrantId"],"commandId":args["commandId"],"inputHash":c::digest(&args["input"] )?,"delivery":delivery,"deliveryId":delivery_id,"policyRevision":identity.context.policy_revision});
    sqlx::query("UPDATE backend_operations SET request=jsonb_set(request,'{workContinuation}',$5),updated_at=now() WHERE org_id=$1 AND resource_id=$2 AND actor_id=$3 AND operation_id=$4")
        .bind(conversation.org).bind(conversation.id).bind(actor).bind(operation).bind(&fence).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"sendAllowed":true,"fence":fence,"auth":auth}))
}
