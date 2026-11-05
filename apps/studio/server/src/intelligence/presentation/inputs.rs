//! Durable native input references and exact same-session replies.
use super::{snapshot_readable, visible};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    integrations::{
        clients::{Clients, json_response},
        conversations, operations,
    },
    intelligence::{ExecutionContext, browser_context, sources},
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Row, postgres::PgRow};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;
/// Read the authoritative stream through the owning conversation binding, never browser claims.
#[rustfmt::skip]
pub async fn capture_native_inputs(state:&AppState,context:&ExecutionContext)->AppResult<()> {
    let id=context.conversation_id.ok_or(AppError::Invalid("Select a conversation.".into()))?;
    let conversation=conversations::load(state,context.actor_id,id,"read").await?;
    if conversation.org!=context.organization_id {return Err(AppError::Forbidden);}
    let Some(session)=conversation.session.as_deref() else{return Ok(())};
    let history=conversations::history_as(state,context.actor_id,id).await?;
    let events=history["events"].as_array().ok_or(AppError::Unavailable("Native input history is unavailable.".into()))?;
    let (pending,resolved)=reduce_inputs(events)?;
    for (request_id,request) in pending {
        let original:Option<Value>=sqlx::query_scalar("SELECT native_request FROM intelligence_native_inputs WHERE conversation_id=$1 AND session_id=$2 AND input_request_id=$3").bind(id).bind(session).bind(&request_id).fetch_optional(&state.pool).await?;
        if let Some(original)=original {
            if original!=request {return Err(AppError::Conflict("A native request identity changed its question.".into()));}
            continue;
        }
        let event=native_request_event(events,&request_id)?;
        let routed=match crate::intelligence::outreach::respondent_for_request(state,&conversation,&request,event).await {
            // A teammate's lapsed private route holds back only its own question, never the asker's conversation.
            Err(AppError::Forbidden|AppError::NotFound|AppError::Unavailable(_)) if crate::intelligence::outreach::names_private_route(state,&request).await? => continue,
            routed=>routed?,
        };
        let respondent=match &routed {Some(routed)=>routed.actor_id,None=>native_respondent(state,&conversation,events,&request_id,&request).await?};
        let event_id=event["meta"]["id"].as_str().filter(|id|!id.is_empty()&&id.len()<=256).ok_or(AppError::Unavailable("The native request has no durable event identity.".into()))?;
        let deliveries:Vec<String>=event["meta"]["deliveryIds"].as_array().into_iter().flatten().filter_map(|value|value.as_str().map(str::to_owned)).collect();
        let target=conversation.thread.unwrap_or(id);
        let private=routed.as_ref().is_some_and(|routed|routed.private);
        let mut scoped=if private {private_respondent_context(state,respondent,&conversation).await?} else {browser_context(state,respondent,conversation.org,Some(target)).await?};
        scoped.conversation_id=Some(id);
        if routed.is_some() {scoped.audience=vec![respondent];}
        sources::revalidate(state,&scoped).await?;
        let mut tx=state.pool.begin().await?;
        let revision:i64=sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1 FOR SHARE").bind(conversation.org).fetch_one(&mut *tx).await?;
        if revision!=scoped.policy_revision {return Err(AppError::Forbidden);}
        let version:i64=sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2 FOR SHARE").bind(conversation.org).bind(target).fetch_one(&mut *tx).await?;
        let snapshot=super::runtime_limits::capture(state,&mut tx,&scoped,&conversation,&request).await?;
        sqlx::query("INSERT INTO intelligence_native_inputs(id,org_id,conversation_id,session_id,input_request_id,respondent_id,target_id,target_version,audience,policy_revision,native_request,source_snapshot,input_event_id,delivery_ids) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14) ON CONFLICT(conversation_id,session_id,input_request_id) DO NOTHING").bind(Uuid::new_v4()).bind(conversation.org).bind(id).bind(session).bind(&request_id).bind(respondent).bind(target).bind(version).bind(&scoped.audience).bind(scoped.policy_revision).bind(&request).bind(snapshot).bind(event_id).bind(deliveries).execute(&mut *tx).await?;
        let input_id:Uuid=sqlx::query_scalar("SELECT id FROM intelligence_native_inputs WHERE conversation_id=$1 AND session_id=$2 AND input_request_id=$3").bind(id).bind(session).bind(&request_id).fetch_one(&mut *tx).await?;
        crate::intelligence::outreach::attach_input_in_tx(state,&mut tx,input_id).await?;
        tx.commit().await?;
    }
    for request_id in resolved {
        sqlx::query("UPDATE intelligence_native_inputs SET state='resolved' WHERE conversation_id=$1 AND session_id=$2 AND input_request_id=$3").bind(id).bind(session).bind(request_id).execute(&state.pool).await?;
    }
    // A read is when answers held behind a lapsed teammate route can go.
    if let Err(error)=flush_held(state,&conversation).await {
        tracing::warn!(conversation=%id,%error,"held teammate answers not sent yet");
    }
    Ok(())
}

/// The respondent's context for a question routed from a private Chief conversation: the
/// respondent's own membership and policy revision, with the conversation as the target but no
/// read of it. Audience `[respondent]`, so only sources they may read stand behind it.
async fn private_respondent_context(
    state: &AppState,
    respondent: Uuid,
    conversation: &conversations::Conversation,
) -> AppResult<ExecutionContext> {
    let mut context = browser_context(state, respondent, conversation.org, None).await?;
    context.conversation_id = Some(conversation.id);
    context.resource_id = Some(conversation.id);
    context.project_id = conversation.project;
    Ok(context)
}

/// Eve's server-issued delivery ID binds exact native events to authenticated local
/// receipts. It is Adam's `eve:create-session:v2` identity for a Studio service message: the
/// invocation owner (Studio's service principal and the message's organization, conversation
/// and sending actor, as `channels` sends them) and the operation.
pub(crate) fn eve_delivery(
    principal: &system_identity::Principal,
    org: Uuid,
    conversation: Uuid,
    actor: Uuid,
    operation: &str,
) -> String {
    let owner = json!([
        [
            "studio-service",
            principal.issuer(),
            "service",
            principal.gateway_subject(),
            principal.subject()
        ],
        org.to_string(),
        conversation.to_string(),
        actor.to_string()
    ]);
    let owner = hex::encode(Sha256::digest(owner.to_string().as_bytes()));
    let identity = json!(["eve:create-session:v2", owner, operation]);
    let digest = hex::encode(Sha256::digest(identity.to_string().as_bytes()));
    format!("eve:browser:eve:op:{}", &digest[..32])
}

#[rustfmt::skip]
async fn native_respondent(state:&AppState,conversation:&conversations::Conversation,events:&[Value],request_id:&str,request:&Value)->AppResult<Uuid> {
    let event=native_request_event(events,request_id)?;
    let event_id=event["meta"]["id"].as_str().ok_or(AppError::Forbidden)?;
    let proof:Option<Value>=sqlx::query_scalar("SELECT context FROM intelligence_events WHERE org_id=$1 AND resource_id=$2 AND producer='system-agent:committed-runtime' AND direction='observe' AND kind='input.requested' AND operation_id=$3 AND state='complete'").bind(conversation.org).bind(conversation.id).bind(event_id).fetch_optional(&state.pool).await?;
    if let Some(proof)=proof.filter(|proof|proof["authority"]=="emitting-step") {
        let scope=&proof["scope"];
        if scope["organizationId"]!=conversation.org.to_string() || scope["conversationId"]!=conversation.id.to_string() || scope["sessionId"]!=conversation.session.clone().unwrap_or_default() || proof["eventId"]!=event_id || !proof["inputRequestIds"].as_array().is_some_and(|ids|ids.iter().any(|id|id==request_id)) {return Err(AppError::Forbidden);}
        let actor=proof["respondentId"].as_str().and_then(|s|s.parse::<Uuid>().ok()).ok_or(AppError::Forbidden)?;
        let target=conversation.thread.unwrap_or(conversation.id);
        let mut current=browser_context(state,actor,conversation.org,Some(target)).await?;
        current.conversation_id=Some(conversation.id);
        let version:i64=sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2").bind(conversation.org).bind(target).fetch_one(&state.pool).await?;
        if proof["targetId"]!=target.to_string() || proof["targetVersion"]!=version || proof["audience"]!=json!(current.audience) {return Err(AppError::Conflict("The question's authority or target changed; request a new question.".into()));}
        if proof["policyRevision"]!=current.policy_revision {
            let mut tx=state.pool.begin().await?;
            let unchanged=event["data"]["requests"].as_array().is_some_and(|requests|requests.iter().any(|original|original==request && original["requestId"]==request_id));
            let allowed=unchanged && super::runtime_limits::rebind_initial_review(state,&mut tx,&current,conversation,request,&proof).await?;
            tx.commit().await?;
            if !allowed {return Err(AppError::Conflict("The question's authority or target changed; request a new question.".into()));}
        }
        return Ok(actor);
    }
    let ids:Vec<&str>=event["meta"]["deliveryIds"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    if ids.is_empty() || ids.len()>100 {return Err(AppError::Unavailable("The native request has no exact human delivery binding.".into()));}
    let principal=crate::agent_access::local_principal().map_err(|_|AppError::Unavailable("The native question's exact human responder is unavailable.".into()))?;
    let mut actors=BTreeSet::new();
    // A person's own message binds them. So does the message their MCP client sent to start
    // their own ask: an `external_agent` message from the member who created an MCP
    // invocation conversation. Agent text still never counts as the person elsewhere.
    let messages=sqlx::query("SELECT o.actor_id,o.operation_id FROM backend_operations o WHERE o.org_id=$1 AND o.resource_id=$2 AND o.action='agent_message' AND (o.request->>'sourceKind'='human' OR (o.request->>'sourceKind'='external_agent' AND EXISTS(SELECT 1 FROM agent_conversations c WHERE c.id=o.resource_id AND c.org_id=o.org_id AND c.creator_id=o.actor_id AND c.creation_operation LIKE 'mcp-invocation-%'))) AND COALESCE(o.request->'provenance','null'::jsonb)='null'::jsonb AND o.state IN('dispatching','complete','unknown') ORDER BY o.updated_at DESC LIMIT 500").bind(conversation.org).bind(conversation.id).fetch_all(&state.pool).await?;
    for message in messages {
        let actor:Uuid=message.get("actor_id");
        let delivery=eve_delivery(&principal,conversation.org,conversation.id,actor,&format!("{actor}:{}",message.get::<String,_>("operation_id")));
        if ids.contains(&delivery.as_str()) {actors.insert(actor);}
    }
    let replies=sqlx::query("SELECT id,respondent_id FROM intelligence_native_inputs WHERE org_id=$1 AND conversation_id=$2 AND reply_operation_id IS NOT NULL").bind(conversation.org).bind(conversation.id).fetch_all(&state.pool).await?;
    for reply in replies {
        let delivery=eve_delivery(&principal,conversation.org,conversation.id,reply.get::<Uuid,_>("respondent_id"),&format!("studio-input:{}",reply.get::<Uuid,_>("id")));
        if ids.contains(&delivery.as_str()) {actors.insert(reply.get::<Uuid,_>("respondent_id"));}
    }
    for delivery in ids {
        let Some(delivery)=delivery.parse::<Uuid>().ok() else{continue};
        let actor:Option<Uuid>=sqlx::query_scalar("SELECT (e.payload->>'actorId')::uuid FROM intelligence_events e WHERE e.id=$1 AND e.org_id=$2 AND e.direction='inbox' AND e.kind='channel.message' AND e.payload->>'conversationId'=$3").bind(delivery).bind(conversation.org).bind(conversation.id.to_string()).fetch_optional(&state.pool).await?;
        if let Some(actor)=actor {actors.insert(actor);}
        let issuer:Option<Uuid>=sqlx::query_scalar("SELECT g.issuer_id FROM intelligence_invocations i JOIN intelligence_automation_grants g ON g.id=i.grant_id WHERE i.id=$1 AND i.org_id=$2 AND i.work_ref->>'conversationId'=$3 AND g.revoked_at IS NULL AND g.expires_at>now()").bind(delivery).bind(conversation.org).bind(conversation.id.to_string()).fetch_optional(&state.pool).await?;
        if let Some(issuer)=issuer {actors.insert(issuer);}
    }
    if actors.len()!=1 {return Err(AppError::Unavailable("The native question's exact human responder is unavailable.".into()));}
    Ok(*actors.first().unwrap())
}

fn native_request_event<'a>(events: &'a [Value], request_id: &str) -> AppResult<&'a Value> {
    events
        .iter()
        .find(|event| {
            event["type"] == "input.requested"
                && event["data"]["requests"]
                    .as_array()
                    .is_some_and(|requests| {
                        requests
                            .iter()
                            .any(|request| request["requestId"] == request_id)
                    })
        })
        .ok_or(AppError::NotFound)
}

fn reduce_inputs(events: &[Value]) -> AppResult<(BTreeMap<String, Value>, Vec<String>)> {
    let mut pending = BTreeMap::new();
    let mut resolved = vec![];
    for event in events {
        match event["type"].as_str() {
            Some("input.requested") => {
                for request in event["data"]["requests"]
                    .as_array()
                    .ok_or(AppError::Unavailable(
                        "Native input event is malformed.".into(),
                    ))?
                {
                    let id = request["requestId"]
                        .as_str()
                        .filter(|id| !id.is_empty() && id.len() <= 512)
                        .ok_or(AppError::Unavailable(
                            "Native input identity is malformed.".into(),
                        ))?;
                    if request["prompt"].as_str().is_none()
                        || !["question", "tool-approval", "session-limit"]
                            .contains(&request["kind"].as_str().unwrap_or(""))
                        || !request["action"].is_object()
                        || serde_json::to_vec(request).map_or(true, |bytes| bytes.len() > 128000)
                    {
                        return Err(AppError::Unavailable(
                            "Native input schema is unavailable.".into(),
                        ));
                    }
                    if let Some(previous) = pending.insert(id.to_owned(), request.clone())
                        && previous != *request
                    {
                        return Err(AppError::Conflict(
                            "A native input identity was reused.".into(),
                        ));
                    }
                }
            }
            Some("input.resolved") => {
                for resolution in
                    event["data"]["resolutions"]
                        .as_array()
                        .ok_or(AppError::Unavailable(
                            "Native input resolution is malformed.".into(),
                        ))?
                {
                    if let Some(id) = resolution["requestId"].as_str() {
                        pending.remove(id);
                        resolved.push(id.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    if pending.len() > 100 {
        return Err(AppError::Unavailable(
            "Native input queue exceeds its bounded presentation.".into(),
        ));
    }
    Ok((pending, resolved))
}

pub(super) async fn inputs(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        json!({"inputs":native_inputs(&state,user.user_id,id).await?}),
    ))
}

pub(super) async fn native_inputs(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
) -> AppResult<Vec<Value>> {
    let conversation = conversations::load(state, actor, id, "read").await?;
    let mut context = browser_context(
        state,
        actor,
        conversation.org,
        conversation.thread.or(Some(id)),
    )
    .await?;
    context.conversation_id = Some(id);
    capture_native_inputs(state, &context).await?;
    let rows=sqlx::query("SELECT * FROM intelligence_native_inputs WHERE conversation_id=$1 AND org_id=$2 ORDER BY created_at DESC LIMIT 100").bind(id).bind(conversation.org).fetch_all(&state.pool).await?;
    let mut result = vec![];
    for row in rows {
        if !visible(state, &context, row.get("target_id"), "read").await? {
            continue;
        }
        let request: Value = row.get("native_request");
        let sensitive = contains_private_fields(&request["action"]["input"]);
        let reason = if sensitive {
            Some("This action contains private fields and cannot be reviewed here.")
        } else {
            input_reason(state, &context, &conversation, &row).await?
        };
        // Revalidate source access before projecting its prompt, even when replies are stale.
        let scoped = ExecutionContext {
            audience: row.get("audience"),
            ..context.clone()
        };
        let mut tx = state.pool.begin().await?;
        let readable =
            snapshot_readable(state, &mut tx, &scoped, &row.get("source_snapshot")).await?;
        tx.commit().await?;
        if !readable {
            continue;
        }
        let retrying = row.get::<String, _>("state") == "submitting"
            && row.get::<Option<Uuid>, _>("replied_by") == Some(actor)
            && reason == Some("This question has already been answered.");
        let action = if sensitive {
            json!({"callId":request["action"]["callId"],"toolName":request["action"]["toolName"],"input":null})
        } else {
            request["action"].clone()
        };
        result.push(json!({"id":row.get::<Uuid,_>("id"),"conversationId":id,"sessionId":row.get::<String,_>("session_id"),"inputRequestId":row.get::<String,_>("input_request_id"),"respondentId":row.get::<Uuid,_>("respondent_id"),"targetId":row.get::<Uuid,_>("target_id"),"targetVersion":row.get::<i64,_>("target_version"),"audience":row.get::<Vec<Uuid>,_>("audience"),"policyRevision":row.get::<i64,_>("policy_revision"),"expiresAt":null,"title":request["prompt"],"prompt":request["prompt"],"kind":request["kind"],"display":request["display"],"options":request["options"],"allowFreeform":request["allowFreeform"],"action":action,"schema":response_schema(&request),"state":row.get::<String,_>("state"),"operationId":row.get::<Option<String>,_>("reply_operation_id"),"canReply":reason.is_none()||retrying,"unavailableReason":if retrying{None}else{reason}}));
    }
    Ok(result)
}

async fn input_reason(
    state: &AppState,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    row: &PgRow,
) -> AppResult<Option<&'static str>> {
    let mut tx = state.pool.begin().await?;
    let result = input_reason_in_connection(state, &mut tx, context, conversation, row).await?;
    tx.commit().await?;
    Ok(result)
}
async fn input_reason_in_connection(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    row: &PgRow,
) -> AppResult<Option<&'static str>> {
    if contains_private_fields(&row.get::<Value, _>("native_request")["action"]["input"]) {
        return Ok(Some(
            "This action contains private fields and cannot be reviewed here.",
        ));
    }
    let target: Uuid = row.get("target_id");
    let audience: Vec<Uuid> = row.get("audience");
    if conversation.session.as_deref() != Some(row.get::<String, _>("session_id").as_str())
        || conversation.thread.unwrap_or(conversation.id) != target
        || row.get::<i64, _>("policy_revision") != context.policy_revision
    {
        return Ok(Some("The session or authority changed."));
    }
    if audience.is_empty() || audience.len() > 500 {
        return Ok(Some("The audience changed."));
    }
    // A live private teammate route stands in for its respondent's access to the conversation.
    let private =
        crate::intelligence::outreach::private_route_live_in_tx(state, conn, row.get("id")).await?;
    for actor in audience.iter().filter(|_| !private) {
        match state
            .authz
            .check_in_tx(conn, *actor, context.organization_id, target, "read")
            .await
        {
            Ok(()) => {}
            Err(AppError::Forbidden | AppError::NotFound) => {
                return Ok(Some("The audience changed."));
            }
            Err(e) => return Err(e),
        }
    }
    let version: Option<i64> =
        sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2")
            .bind(context.organization_id)
            .bind(target)
            .fetch_optional(&mut *conn)
            .await?;
    if version != Some(row.get("target_version")) {
        return Ok(Some("The target changed."));
    }
    let scoped = ExecutionContext {
        audience,
        ..context.clone()
    };
    let valid = super::runtime_limits::valid(
        state,
        conn,
        &scoped,
        conversation,
        &row.get("native_request"),
        &row.get("source_snapshot"),
    )
    .await?;
    if !valid {
        return Ok(Some("A source changed or is no longer accessible."));
    }
    if row.get::<Uuid, _>("respondent_id") != context.actor_id {
        return Ok(Some("This question is assigned to another person."));
    }
    for resource in [conversation.id, target].into_iter().filter(|_| !private) {
        match state
            .authz
            .check_in_tx(
                conn,
                context.actor_id,
                context.organization_id,
                resource,
                "comment",
            )
            .await
        {
            Ok(()) => {}
            Err(AppError::Forbidden | AppError::NotFound) => {
                return Ok(Some("You cannot reply to this question."));
            }
            Err(e) => return Err(e),
        }
    }
    if row.get::<String, _>("state") != "pending" {
        return Ok(Some("This question has already been answered."));
    }
    Ok(None)
}

fn response_schema(request: &Value) -> Value {
    let options: Vec<Value> = request["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|option| option.get("id").cloned())
        .collect();
    let text = freeform_allowed(request);
    json!({"type":"object","additionalProperties":false,"properties":{"optionId":{"type":"string","enum":options},"text":{"type":"string","maxLength":16000}},"allowFreeform":text})
}

fn freeform_allowed(request: &Value) -> bool {
    request["allowFreeform"].as_bool().unwrap_or_else(|| {
        request["kind"] == "question"
            && request["options"]
                .as_array()
                .is_none_or(|options| options.is_empty())
    })
}

fn contains_private_fields(value: &Value) -> bool {
    match value {
        Value::Object(object) => object.iter().any(|(key, value)| {
            let key = key.to_ascii_lowercase().replace(['-', '_'], "");
            [
                "password",
                "secret",
                "token",
                "apikey",
                "credential",
                "authorization",
                "cookie",
            ]
            .iter()
            .any(|field| key == *field || key.ends_with(field))
                || contains_private_fields(value)
        }),
        Value::Array(values) => values.iter().any(contains_private_fields),
        _ => false,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Reply {
    input_request_id: String,
    operation_id: String,
    value: Value,
}

fn native_response(request: &Value, id: &str, value: &Value) -> AppResult<Value> {
    let Some(object) = value.as_object() else {
        return Err(AppError::Invalid(
            "Provide a native option or text answer.".into(),
        ));
    };
    if object
        .keys()
        .any(|key| !matches!(key.as_str(), "optionId" | "text"))
    {
        return Err(AppError::Invalid(
            "Only native response fields are accepted.".into(),
        ));
    }
    let option = reply_field(object.get("optionId"), 512)?;
    let text = reply_field(object.get("text"), 16000)?;
    let options: Vec<&Value> = request["options"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    if option.is_none() && text.is_none() {
        return Err(AppError::Invalid(
            "Choose an option or provide an answer.".into(),
        ));
    }
    if option.is_some_and(|value| {
        !options
            .iter()
            .any(|option| option["id"].as_str() == Some(value))
    }) {
        return Err(AppError::Invalid(
            "Choose an option from this exact request.".into(),
        ));
    }
    if text.is_some() && !freeform_allowed(request) {
        return Err(AppError::Invalid(
            "This request does not allow freeform text.".into(),
        ));
    }
    Ok(Value::Object(
        [
            ("requestId", Some(id)),
            ("optionId", option),
            ("text", text),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key.to_owned(), json!(value))))
        .collect(),
    ))
}

fn reply_field(value: Option<&Value>, max: usize) -> AppResult<Option<&str>> {
    match value {
        None => Ok(None),
        Some(value) => value
            .as_str()
            .filter(|value| !value.trim().is_empty() && value.len() <= max)
            .map(Some)
            .ok_or(AppError::Invalid(
                "Native reply fields must be bounded nonempty strings.".into(),
            )),
    }
}

pub(super) async fn reply(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(input): Json<Reply>,
) -> AppResult<Json<Value>> {
    reply_as(&state, user.user_id, id, input).await.map(Json)
}

async fn reply_as(state: &AppState, actor: Uuid, id: Uuid, input: Reply) -> AppResult<Value> {
    operations::validate_operation(&input.operation_id)?;
    let conversation = conversations::load(state, actor, id, "comment").await?;
    let mut context = browser_context(
        state,
        actor,
        conversation.org,
        conversation.thread.or(Some(id)),
    )
    .await?;
    context.conversation_id = Some(id);
    capture_native_inputs(state, &context).await?;
    reply_in(state, &context, &conversation, input).await
}

/// Reply to one captured native input as `context`'s actor, under today's authority.
async fn reply_in(
    state: &AppState,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    input: Reply,
) -> AppResult<Value> {
    operations::validate_operation(&input.operation_id)?;
    let (actor, id) = (context.actor_id, conversation.id);
    let row=sqlx::query("SELECT * FROM intelligence_native_inputs WHERE org_id=$1 AND conversation_id=$2 AND input_request_id=$3 AND session_id=$4").bind(conversation.org).bind(id).bind(&input.input_request_id).bind(&conversation.session).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let response = native_response(
        &row.get("native_request"),
        &input.input_request_id,
        &input.value,
    )?;
    // Replay may return the receipt, but it must still satisfy today's authority.
    let reason = input_reason(state, context, conversation, &row).await?;
    if reason.is_some_and(|reason| reason != "This question has already been answered.") {
        return Err(AppError::Conflict(reason.unwrap().into()));
    }
    if let Some(previous) = row.get::<Option<String>, _>("reply_operation_id") {
        if previous != input.operation_id
            || row.get::<Option<Value>, _>("reply_value") != Some(input.value.clone())
            || row.get::<Option<Uuid>, _>("replied_by") != Some(actor)
        {
            return Err(AppError::Conflict(
                "This native request already has a different reply.".into(),
            ));
        }
    } else if row.get::<String, _>("state") != "pending" {
        return Err(AppError::Conflict(
            "The native input is no longer pending.".into(),
        ));
    }
    let payload = json!({"inputRequestId":input.input_request_id,"value":input.value,"sessionId":conversation.session});
    let lease = match operations::begin(
        state,
        conversation.org,
        id,
        actor,
        &input.operation_id,
        "agent_input",
        &payload,
    )
    .await?
    {
        operations::Reservation::Complete(receipt) => return Ok(receipt),
        operations::Reservation::Held(lease) => lease,
    };
    let frozen=sqlx::query("UPDATE intelligence_native_inputs SET reply_operation_id=$2,reply_value=$3,replied_by=$4 WHERE id=$1 AND reply_operation_id IS NULL").bind(row.get::<Uuid,_>("id")).bind(&input.operation_id).bind(&input.value).bind(actor).execute(&state.pool).await;
    if let Err(error) = frozen {
        let result = Err(AppError::Database(error));
        operations::finish(
            state,
            conversation.org,
            actor,
            &input.operation_id,
            &lease,
            &result,
        )
        .await?;
        return result;
    }
    if batch_waiting(state, &row).await? {
        let result = Ok(
            json!({"id":row.get::<Uuid,_>("id"),"inputRequestId":row.get::<String,_>("input_request_id"),"operationId":input.operation_id,"state":"held"}),
        );
        operations::finish(
            state,
            conversation.org,
            actor,
            &input.operation_id,
            &lease,
            &result,
        )
        .await?;
        return result;
    }
    let result = dispatch_reply(
        state,
        context,
        conversation,
        &row,
        &input.operation_id,
        &response,
    )
    .await;
    operations::finish(
        state,
        conversation.org,
        actor,
        &input.operation_id,
        &lease,
        &result,
    )
    .await?;
    if result.is_ok() {
        sqlx::query("UPDATE intelligence_native_inputs SET state=CASE WHEN state='resolved' THEN state ELSE 'submitted' END,replied_at=coalesce(replied_at,now()) WHERE id=$1").bind(row.get::<Uuid,_>("id")).execute(&state.pool).await?;
    }
    result
}

/// The agent runtime resolves a whole `input.requested` batch on its first response and
/// ignores the rest. So while a question in `row`'s batch that is routed to a teammate is
/// live and unanswered, an answer in that batch is held; the batch's last answer sends them
/// all together (`dispatch_reply`).
async fn batch_waiting(state: &AppState, row: &PgRow) -> AppResult<bool> {
    let mut tx = state.pool.begin().await?;
    let siblings: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM intelligence_native_inputs WHERE conversation_id=$1 AND session_id=$2 AND input_event_id=$3 AND id<>$4 AND state='pending' AND reply_operation_id IS NULL")
        .bind(row.get::<Uuid, _>("conversation_id")).bind(row.get::<String, _>("session_id")).bind(row.get::<String, _>("input_event_id")).bind(row.get::<Uuid, _>("id"))
        .fetch_all(&mut *tx).await?;
    let mut waiting = false;
    for sibling in siblings {
        if crate::intelligence::outreach::private_route_live_in_tx(state, &mut tx, sibling).await? {
            waiting = true;
            break;
        }
    }
    tx.commit().await?;
    Ok(waiting)
}

/// Held answers in a batch that has a private teammate route, once nothing in it waits for a
/// live route any more: a teammate's route lapsed after others answered. Sent as each replier,
/// under their own current authority; a reply that no longer qualifies stays unsent.
async fn flush_held(state: &AppState, conversation: &conversations::Conversation) -> AppResult<()> {
    let rows = sqlx::query("SELECT i.* FROM intelligence_native_inputs i WHERE i.conversation_id=$1 AND i.session_id=$2 AND i.state='pending' AND i.reply_operation_id IS NOT NULL AND EXISTS(SELECT 1 FROM intelligence_native_inputs s WHERE s.conversation_id=i.conversation_id AND s.session_id=i.session_id AND s.input_event_id=i.input_event_id AND s.native_request->'action'->'input' ? 'teammateRouteId') ORDER BY i.created_at LIMIT 20")
        .bind(conversation.id).bind(&conversation.session).fetch_all(&state.pool).await?;
    let creator: Uuid =
        sqlx::query_scalar("SELECT creator_id FROM agent_conversations WHERE id=$1")
            .bind(conversation.id)
            .fetch_one(&state.pool)
            .await?;
    for row in rows {
        if batch_waiting(state, &row).await? {
            continue;
        }
        let replier: Uuid = row.get("replied_by");
        let mut context = if replier == creator {
            browser_context(
                state,
                replier,
                conversation.org,
                conversation.thread.or(Some(conversation.id)),
            )
            .await?
        } else {
            private_respondent_context(state, replier, conversation).await?
        };
        context.conversation_id = Some(conversation.id);
        let response = native_response(
            &row.get("native_request"),
            &row.get::<String, _>("input_request_id"),
            &row.get::<Value, _>("reply_value"),
        )?;
        let operation: String = row.get("reply_operation_id");
        if let Err(error) =
            dispatch_reply(state, &context, conversation, &row, &operation, &response).await
        {
            tracing::warn!(input = %row.get::<Uuid, _>("id"), %error, "held teammate answer not sent");
        }
    }
    Ok(())
}

async fn dispatch_reply(
    state: &AppState,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    row: &PgRow,
    operation: &str,
    response: &Value,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    // One sender per batch: concurrent last answers must not both send it.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!(
            "native-batch:{}:{}",
            conversation.id,
            row.get::<String, _>("input_event_id")
        ))
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("native-input:{}", row.get::<Uuid, _>("id")))
        .execute(&mut *tx)
        .await?;
    let revision: i64 =
        sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1 FOR SHARE")
            .bind(conversation.org)
            .fetch_one(&mut *tx)
            .await?;
    if revision != context.policy_revision {
        return Err(AppError::Conflict("The input authority changed.".into()));
    }
    let session_binding: Option<String> = sqlx::query_scalar(
        "SELECT harness_session_id FROM agent_conversations WHERE id=$1 AND org_id=$2 FOR SHARE",
    )
    .bind(conversation.id)
    .bind(conversation.org)
    .fetch_one(&mut *tx)
    .await?;
    if session_binding != conversation.session {
        return Err(AppError::Conflict("The input session changed.".into()));
    }
    let current = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE id=$1 FOR UPDATE")
        .bind(row.get::<Uuid, _>("id"))
        .fetch_one(&mut *tx)
        .await?;
    if current
        .get::<Option<String>, _>("reply_operation_id")
        .as_deref()
        != Some(operation)
        || current.get::<Option<Uuid>, _>("replied_by") != Some(context.actor_id)
    {
        return Err(AppError::Conflict("Native reply identity changed.".into()));
    }
    // Already sent with its batch by the batch's last answer.
    if current.get::<String, _>("state") != "pending" {
        return Ok(
            json!({"id":row.get::<Uuid,_>("id"),"inputRequestId":row.get::<String,_>("input_request_id"),"operationId":operation,"state":"submitted"}),
        );
    }
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2 FOR SHARE")
            .bind(context.organization_id)
            .bind(current.get::<Uuid, _>("target_id"))
            .fetch_one(&mut *tx)
            .await?;
    let scoped = ExecutionContext {
        audience: current.get("audience"),
        ..context.clone()
    };
    if version != current.get::<i64, _>("target_version")
        || !super::runtime_limits::valid(
            state,
            &mut tx,
            &scoped,
            conversation,
            &current.get("native_request"),
            &current.get("source_snapshot"),
        )
        .await?
    {
        return Err(AppError::Conflict(
            "The input target or source changed.".into(),
        ));
    }
    if let Some(reason) =
        input_reason_in_connection(state, &mut tx, context, conversation, &current).await?
        && reason != "This question has already been answered."
    {
        return Err(AppError::Conflict(reason.into()));
    }
    let session = conversation.session.as_deref().ok_or(AppError::Conflict(
        "The native session is unavailable.".into(),
    ))?;
    let clients = Clients::configured(conversation.org)?;
    // This stable delivery ID is frozen locally before the harness sees the callback.
    let delivery = format!("studio-input:{}", row.get::<Uuid, _>("id"));
    let continuation = crate::intelligence::outreach::resume_identity_in_tx(
        state,
        &mut tx,
        row.get("id"),
        context.actor_id,
    )
    .await?;
    let execution_actor = continuation
        .as_ref()
        .map_or(context.actor_id, |identity| identity.actor_id);
    let external_grant = continuation
        .as_ref()
        .and_then(|identity| identity.asker_external_grant)
        .unwrap_or_else(|| state.authz.external_grant_id());
    // Answers held in this batch go with it: the runtime ignores any it does not get now.
    let mut responses = vec![response.clone()];
    let mut sent = vec![row.get::<Uuid, _>("id")];
    let held = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE conversation_id=$1 AND session_id=$2 AND input_event_id=$3 AND id<>$4 AND state='pending' AND reply_value IS NOT NULL FOR UPDATE")
        .bind(conversation.id).bind(session).bind(row.get::<String, _>("input_event_id")).bind(row.get::<Uuid, _>("id"))
        .fetch_all(&mut *tx).await?;
    for sibling in held {
        let request: Value = sibling.get("native_request");
        let id: Uuid = sibling.get("id");
        // A teammate's held answer still needs their live route; the asker's own needs none.
        if crate::intelligence::outreach::names_private_route(state, &request).await?
            && !crate::intelligence::outreach::private_route_live_in_tx(state, &mut tx, id).await?
        {
            continue;
        }
        responses.push(native_response(
            &request,
            &sibling.get::<String, _>("input_request_id"),
            &sibling.get::<Value, _>("reply_value"),
        )?);
        sent.push(id);
    }
    let receipt = json_response(
        clients
            .conversation_request_with_attributes(
                reqwest::Method::POST,
                &["eve", "v1", "session", session],
                conversation,
                execution_actor,
                external_grant,
                continuation
                    .as_ref()
                    .map(|identity| &identity.auth_attributes),
            )?
            .json(&json!({"deliveryId":delivery,"inputResponses":responses}))
            .send()
            .await,
    )
    .await?;
    if receipt["sessionId"].as_str() != Some(session) {
        return Err(AppError::Unavailable(
            "The harness did not confirm the owning input session.".into(),
        ));
    }
    sqlx::query("UPDATE intelligence_native_inputs SET state=CASE WHEN state='resolved' THEN state ELSE 'submitted' END,replied_at=coalesce(replied_at,now()) WHERE id=ANY($1)")
        .bind(&sent)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(
        json!({"id":row.get::<Uuid,_>("id"),"inputRequestId":row.get::<String,_>("input_request_id"),"operationId":operation,"state":"submitted","receipt":receipt}),
    )
}

#[cfg(test)]
#[path = "runtime_limits_smoke.rs"]
pub(crate) mod runtime_limit_smoke;

/// Only the signed, freshly verified channel broker may call this. Native approvals stay in UI.
pub(crate) async fn channel_reply(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    request_id: &str,
    operation: &str,
    answer: &str,
) -> AppResult<Value> {
    let conversation = conversations::load(state, actor, id, "comment").await?;
    let mut context = browser_context(
        state,
        actor,
        conversation.org,
        conversation.thread.or(Some(id)),
    )
    .await?;
    context.conversation_id = Some(id);
    capture_native_inputs(state, &context).await?;
    let request:Value=sqlx::query_scalar("SELECT native_request FROM intelligence_native_inputs WHERE conversation_id=$1 AND org_id=$2 AND session_id=$3 AND input_request_id=$4").bind(id).bind(conversation.org).bind(&conversation.session).bind(request_id).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    if request["kind"] != "question" || request["action"]["toolName"] != "ask_question" {
        return Err(AppError::Forbidden);
    }
    let value = if request["options"]
        .as_array()
        .is_some_and(|options| options.iter().any(|o| o["id"] == answer))
    {
        json!({"optionId":answer})
    } else {
        json!({"text":answer})
    };
    let mut result = reply_as(
        state,
        actor,
        id,
        Reply {
            input_request_id: request_id.into(),
            operation_id: operation.into(),
            value,
        },
    )
    .await?;
    result["sessionId"] = json!(conversation.session);
    Ok(result)
}

pub(crate) async fn channel_pending(state: &AppState, actor: Uuid, id: Uuid) -> AppResult<Value> {
    let conversation = conversations::load(state, actor, id, "read").await?;
    let mut context = browser_context(
        state,
        actor,
        conversation.org,
        conversation.thread.or(Some(id)),
    )
    .await?;
    context.conversation_id = Some(id);
    capture_native_inputs(state, &context).await?;
    let pending:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_native_inputs WHERE conversation_id=$1 AND session_id=$2 AND state!='resolved')").bind(id).bind(&conversation.session).fetch_one(&state.pool).await?;
    Ok(json!({"pending":pending,"sessionId":conversation.session}))
}

/// The harness's unresolved input requests for a conversation, exactly as it emitted them.
pub(crate) async fn channel_requests(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
) -> AppResult<Vec<Value>> {
    let conversation = conversations::load(state, actor, id, "read").await?;
    let mut context = browser_context(
        state,
        actor,
        conversation.org,
        conversation.thread.or(Some(id)),
    )
    .await?;
    context.conversation_id = Some(id);
    capture_native_inputs(state, &context).await?;
    Ok(sqlx::query_scalar("SELECT native_request FROM intelligence_native_inputs WHERE conversation_id=$1 AND session_id=$2 AND state!='resolved' ORDER BY input_request_id")
        .bind(id).bind(&conversation.session).fetch_all(&state.pool).await?)
}

/// The asker's private conversation as the routed teammate `actor` sees it: the conversation
/// record (loaded with the asker's authority, never shown) and `actor`'s own context. Questions
/// are captured as the asker, whose conversation it is. `NotFound` without a live route.
async fn private_routed(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<(conversations::Conversation, ExecutionContext)> {
    let asker = crate::intelligence::outreach::private_asker(state, id, actor, project)
        .await?
        .ok_or(AppError::NotFound)?;
    let conversation = conversations::load(state, asker, id, "read").await?;
    let mut owner = browser_context(state, asker, conversation.org, Some(id)).await?;
    owner.conversation_id = Some(id);
    capture_native_inputs(state, &owner).await?;
    let context = private_respondent_context(state, actor, &conversation).await?;
    Ok((conversation, context))
}

/// Questions routed to teammate `actor` from someone else's private Chief conversation,
/// pending and answerable now: each native request alone, nothing else from the conversation.
pub(crate) async fn routed_requests(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Vec<Value>> {
    let (conversation, context) = private_routed(state, actor, project, id).await?;
    let rows=sqlx::query("SELECT * FROM intelligence_native_inputs WHERE org_id=$1 AND conversation_id=$2 AND session_id=$3 AND respondent_id=$4 AND state='pending' ORDER BY input_request_id")
        .bind(conversation.org).bind(id).bind(&conversation.session).bind(actor).fetch_all(&state.pool).await?;
    let mut requests = vec![];
    for row in rows {
        if input_reason(state, &context, &conversation, &row)
            .await?
            .is_none()
        {
            // The question alone, as a Slack teammate DM shows it: never its tool-call input.
            let request: Value = row.get("native_request");
            requests.push(json!({"requestId":request["requestId"],"kind":request["kind"],"prompt":request["prompt"],"options":request["options"],"allowFreeform":freeform_allowed(&request)}));
        }
    }
    Ok(requests)
}

/// Answer a question routed to teammate `actor` from someone else's private Chief conversation.
pub(crate) async fn routed_reply(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    id: Uuid,
    request_id: &str,
    operation: &str,
    answer: &str,
) -> AppResult<Value> {
    let (conversation, context) = private_routed(state, actor, project, id).await?;
    let request:Value=sqlx::query_scalar("SELECT native_request FROM intelligence_native_inputs WHERE conversation_id=$1 AND org_id=$2 AND session_id=$3 AND input_request_id=$4 AND respondent_id=$5").bind(id).bind(conversation.org).bind(&conversation.session).bind(request_id).bind(actor).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let value = if request["options"]
        .as_array()
        .is_some_and(|options| options.iter().any(|o| o["id"] == answer))
    {
        json!({"optionId":answer})
    } else {
        json!({"text":answer})
    };
    reply_in(
        state,
        &context,
        &conversation,
        Reply {
            input_request_id: request_id.into(),
            operation_id: operation.into(),
            value,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    fn question() -> Value {
        json!({"requestId":"q-1","kind":"question","prompt":"Choose a color","action":{"kind":"tool-call","callId":"q-1","toolName":"ask_question","input":{}},"allowFreeform":false,"options":[{"id":"blue","label":"Blue"}]})
    }
    #[test]
    fn exact_native_option_cannot_be_replaced_or_elevated() {
        let request = question();
        assert_eq!(
            native_response(&request, "q-1", &json!({"optionId":"blue"})).unwrap(),
            json!({"requestId":"q-1","optionId":"blue"})
        );
        for invalid in [
            json!({"optionId":"approve"}),
            json!({"text":"blue"}),
            json!({"optionId":"blue","actorId":Uuid::new_v4()}),
            json!({"optionId":"blue","requestId":"another-question"}),
        ] {
            assert!(native_response(&request, "q-1", &invalid).is_err());
        }
    }
    #[test]
    fn resolved_native_requests_cannot_be_presented_as_pending() {
        let events = [
            json!({"type":"input.requested","data":{"requests":[question()]}}),
            json!({"type":"input.resolved","data":{"resolutions":[{"requestId":"q-1","outcome":"answered"}]}}),
        ];
        let (pending, resolved) = reduce_inputs(&events).unwrap();
        assert!(pending.is_empty());
        assert_eq!(resolved, vec!["q-1"]);
        let changed = [
            events[0].clone(),
            json!({"type":"input.requested","data":{"requests":[{"requestId":"q-1","kind":"question","prompt":"Different question","action":{}}]}}),
        ];
        assert!(reduce_inputs(&changed).is_err());
    }
    #[test]
    fn delivery_binding_is_exact_and_private_action_fields_are_blocked() {
        let principal =
            system_identity::Principal::new("https://issuer.example", "studio").unwrap();
        let (org, conversation) = (Uuid::new_v4(), Uuid::new_v4());
        let (alice, bob) = (Uuid::new_v4(), Uuid::new_v4());
        assert_ne!(
            eve_delivery(
                &principal,
                org,
                conversation,
                alice,
                &format!("{alice}:operation")
            ),
            eve_delivery(
                &principal,
                org,
                conversation,
                bob,
                &format!("{bob}:operation")
            )
        );
        // Adam 8e59dcc's derive_operation_continuation_token for this exact message, recorded
        // from a live stack whose question bound to it.
        let principal = system_identity::Principal::new(
            "http://127.0.0.1:32783",
            "625b9d51-792b-446a-87db-fe61842066a5",
        )
        .unwrap();
        let actor = Uuid::parse_str("31abcae2-0619-4c1d-be4a-1013abfa31b4").unwrap();
        assert_eq!(
            eve_delivery(
                &principal,
                Uuid::parse_str("82acec3e-14fb-4db9-bf49-5aad8c357d6b").unwrap(),
                Uuid::parse_str("c6391e0d-a678-403f-a972-ac0f5c2afb67").unwrap(),
                actor,
                &format!("{actor}:mcp-invocation-0abf251d8c39a92e33d02cbc9f23b5ef-start"),
            ),
            "eve:browser:eve:op:a648e1bf74366f114e9fa2376049d3ab"
        );
        assert!(contains_private_fields(
            &json!({"arguments":{"access_token":"private"}})
        ));
        assert!(!contains_private_fields(
            &json!({"maxTokens":100,"tokenBudget":200,"command":"echo hello"})
        ));
    }
}
