//! Durable native input references and exact same-session replies.
use super::{snapshot_readable, visible};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    integrations::{
        clients::{Clients, json_response},
        conversations::{self, questions, summary, transcripts},
        operations,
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
/// `conversation` is the one `conversations::load`ed for `read` as `context`'s actor.
#[rustfmt::skip]
pub async fn capture_native_inputs(state:&AppState,context:&ExecutionContext,conversation:&conversations::Conversation)->AppResult<()> {
    if conversation.org!=context.organization_id {return Err(AppError::Forbidden);}
    let Some(_)=conversation.session.as_deref() else{return Ok(())};
    let history=conversations::history_of(state,context.actor_id,conversation).await?;
    capture_native_inputs_from_history(state,context,conversation,&history,true).await
}

/// The viewer has already passed conversations::load. Capture can run on someone
/// else's read, so check the actual respondent independently in that case.
async fn input_context(
    state: &AppState,
    actor: Uuid,
    conversation: &conversations::Conversation,
    participant: bool,
) -> AppResult<ExecutionContext> {
    let mut context = browser_context(
        state,
        actor,
        conversation.org,
        (!participant).then_some(conversation.thread.unwrap_or(conversation.id)),
    )
    .await?;
    context.conversation_id = Some(conversation.id);
    if participant {
        crate::intelligence::participant_audience(
            state,
            &mut context,
            conversation.id,
            conversation.creator,
            conversation.project,
        )
        .await?;
    }
    Ok(context)
}

/// Captures native inputs from an already-read `history` snapshot without contacting the harness.
#[rustfmt::skip]
async fn capture_native_inputs_from_history(state:&AppState,context:&ExecutionContext,conversation:&conversations::Conversation,history:&Value,flush_held:bool)->AppResult<()> {
    let id=conversation.id;
    if conversation.org!=context.organization_id {return Err(AppError::Forbidden);}
    let Some(session)=conversation.session.as_deref() else{return Ok(())};
    let events=history["events"].as_array().ok_or(AppError::Unavailable("Native input history is unavailable.".into()))?;
    let (pending,resolved)=reduce_inputs(events)?;
    // A question whose sender cannot be confirmed holds back only itself. Its reason is returned
    // when no other question is open, so a person waiting for it is told.
    let (mut unconfirmed,mut open)=(None,false);
    for (request_id,request) in pending {
        let original:Option<(Value,bool)>=sqlx::query_as("SELECT native_request,state='pending' AND reply_operation_id IS NULL FROM intelligence_native_inputs WHERE conversation_id=$1 AND session_id=$2 AND input_request_id=$3").bind(id).bind(session).bind(&request_id).fetch_optional(&state.pool).await?;
        if let Some((original,unanswered))=original {
            if original!=request {return Err(AppError::Conflict("A native request identity changed its question.".into()));}
            open|=unanswered;
            continue;
        }
        // The history also holds what earlier sessions asked. This session never asked it, so it
        // cannot take its answer, and who was asked can no longer be confirmed from its messages.
        if questions::asked_by_ended_session(&state.pool,id,&request_id).await? {continue;}
        let event=native_request_event(events,&request_id)?;
        let routed=match crate::intelligence::outreach::respondent_for_request(state,conversation,&request,event).await {
            // A teammate's lapsed private route holds back only its own question, never the asker's conversation.
            Err(AppError::Forbidden|AppError::NotFound|AppError::Unavailable(_)|AppError::Conflict(_)) if crate::intelligence::outreach::names_private_route(&mut *state.pool.acquire().await?,&request).await? => continue,
            routed=>routed?,
        };
        let respondent=match &routed {Some(routed)=>routed.actor_id,None=>match native_respondent(state,conversation,events,&request_id,&request).await {
            Err(error @ AppError::QuestionResponderUnavailable)=>{unconfirmed.get_or_insert(error);continue}
            respondent=>respondent?,
        }};
        let event_id=event["meta"]["id"].as_str().filter(|id|!id.is_empty()&&id.len()<=256).ok_or(AppError::Unavailable("The native request has no durable event identity.".into()))?;
        let deliveries:Vec<String>=event["meta"]["deliveryIds"].as_array().into_iter().flatten().filter_map(|value|value.as_str().map(str::to_owned)).collect();
        let target=conversation.thread.unwrap_or(id);
        let private=routed.is_some();
        let mut scoped=if private {
            routed::private_respondent_context(state,respondent,conversation).await?
        } else {
            let participant=conversation.thread.is_none() && respondent!=conversation.creator && super::runtime_limits::ordinary_question(conversation,&request);
            if participant && !(context.actor_id==respondent && conversation.steers) {
                match conversations::readers::steers(state,respondent,conversation.org,id,conversation.project).await? {
                    Ok(())=>{}
                    Err(refusal)=>{
                        tracing::info!(conversation=%id,refusal=refusal.code(),"question skipped: its sender is not confirmed");
                        // Slack failed: the next read tries this question again, before any is given up.
                        if refusal==conversations::readers::Refusal::ChannelUnverified {
                            unconfirmed=Some(AppError::Unavailable("Slack channel members are unavailable.".into()));
                        } else {
                            unconfirmed.get_or_insert(AppError::QuestionResponderUnavailable);
                        }
                        continue
                    }
                }
            }
            match input_context(state,respondent,conversation,participant).await {
                Err(AppError::Forbidden|AppError::NotFound) if participant=>{unconfirmed.get_or_insert(AppError::QuestionResponderUnavailable);continue}
                context=>context?,
            }
        };
        scoped.conversation_id=Some(id);
        if routed.is_some() {scoped.audience=vec![respondent];}
        sources::revalidate(state,&scoped).await?;
        let mut tx=state.pool.begin().await?;
        let revision=crate::authz::share_organization(&mut tx,conversation.org).await?.ok_or(sqlx::Error::RowNotFound)?;
        if revision!=scoped.policy_revision {return Err(AppError::Forbidden);}
        let version:i64=sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2 FOR SHARE").bind(conversation.org).bind(target).fetch_one(&mut *tx).await?;
        let (snapshot,drifted)=match super::runtime_limits::capture(state,&mut tx,&scoped,conversation,&request).await? {
            super::snapshots::CapturedSnapshot::Current(snapshot)=>(snapshot,false),
            // A source read before the question changed: an ordinary question stays answerable.
            super::snapshots::CapturedSnapshot::Drifted(snapshot) if request["kind"]=="question"=>(snapshot,!super::runtime_limits::ordinary_question(conversation,&request)),
            super::snapshots::CapturedSnapshot::Drifted(_)=>return Err(AppError::Forbidden),
        };
        sqlx::query("INSERT INTO intelligence_native_inputs(id,org_id,conversation_id,session_id,input_request_id,respondent_id,target_id,target_version,audience,policy_revision,native_request,source_snapshot,input_event_id,delivery_ids) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14) ON CONFLICT(conversation_id,session_id,input_request_id) DO NOTHING").bind(Uuid::new_v4()).bind(conversation.org).bind(id).bind(session).bind(&request_id).bind(respondent).bind(target).bind(version).bind(&scoped.audience).bind(scoped.policy_revision).bind(&request).bind(snapshot).bind(event_id).bind(deliveries).execute(&mut *tx).await?;
        let input_id:Uuid=sqlx::query_scalar("SELECT id FROM intelligence_native_inputs WHERE conversation_id=$1 AND session_id=$2 AND input_request_id=$3").bind(id).bind(session).bind(&request_id).fetch_one(&mut *tx).await?;
        crate::intelligence::outreach::attach_input_in_tx(state,&mut tx,input_id).await?;
        if drifted {
            sqlx::query("INSERT INTO conversation_question_endings(conversation_id,input_request_id,reason) VALUES($1,$2,$3) ON CONFLICT DO NOTHING").bind(id).bind(&request_id).bind(questions::Ending::SourceGone.code()).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        open|=!drifted;
    }
    for request_id in resolved {
        sqlx::query("UPDATE intelligence_native_inputs SET state='resolved' WHERE conversation_id=$1 AND session_id=$2 AND input_request_id=$3").bind(id).bind(session).bind(request_id).execute(&state.pool).await?;
    }
    // A live read is when answers held behind a lapsed teammate route can go.
    if flush_held && let Err(error)=routed::flush_held(state,conversation).await {
        tracing::warn!(conversation=%id,%error,"held teammate answers not sent yet");
    }
    match unconfirmed {
        Some(error) if !open=>Err(error),
        _=>Ok(())
    }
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
    if ids.is_empty() || ids.len()>100 {return Err(AppError::QuestionResponderUnavailable);}
    let principal=crate::agent_access::local_principal().map_err(|_|AppError::Unavailable("The native question's exact human responder is unavailable.".into()))?;
    let mut actors=BTreeSet::new();
    let mut unmatched:BTreeSet<&str>=ids.iter().copied().collect();
    // A participant's agent message counts only with the completed receipt for the
    // same Slack event, linked member, channel thread and session. Agent text alone
    // never identifies a human. Use the existing receipt read for all three cases.
    let messages=sqlx::query(
        "SELECT o.actor_id,o.operation_id FROM backend_operations o
         JOIN agent_conversations c ON c.id=o.resource_id AND c.org_id=o.org_id
         WHERE o.org_id=$1 AND o.resource_id=$2 AND o.action='agent_message'
           AND COALESCE(o.request->'provenance','null'::jsonb)='null'::jsonb
           AND o.state IN('dispatching','complete','unknown')
           AND (o.request->>'sourceKind'='human' OR
             (o.request->>'sourceKind'='external_agent' AND c.creation_operation LIKE 'mcp-invocation-%'
              AND (c.creator_id=o.actor_id OR
                ($3 AND c.thread_id IS NULL AND NOT c.isolated AND o.state='complete'
                 AND o.result->>'agentSessionId'=c.harness_session_id AND EXISTS(
                   SELECT 1 FROM chat_ask_origins r
                   JOIN chat_installs i ON i.id=r.install_id AND i.org_id=c.org_id AND i.provider='slack'
                   JOIN chat_events e ON e.install_id=i.id AND e.event_id=o.request->'chat'->>'eventId'
                   JOIN chat_ask_participants p ON p.install_id=i.id AND p.conversation_id=r.conversation_id
                     AND p.thread_id=r.thread_id AND p.external_user_id=e.envelope->'event'->>'user'
                   JOIN chat_links l ON l.install_id=i.id AND l.external_user_id=p.external_user_id AND l.actor_id=p.member_id
                   JOIN chat_asks a ON a.install_id=i.id AND a.conversation_id=r.conversation_id AND a.thread_id=r.thread_id
                     AND a.invocation_id=c.id AND a.link_id=l.id
                   WHERE r.agent_conversation_id=c.id AND p.member_id=o.actor_id AND l.revoked_at IS NULL
                     AND e.envelope->'event'->>'channel'=r.conversation_id
                     AND coalesce(e.envelope->'event'->>'thread_ts',e.envelope->'event'->>'ts')=r.thread_id
                 )))))
         ORDER BY o.updated_at DESC LIMIT 500")
        .bind(conversation.org).bind(conversation.id).bind(super::runtime_limits::ordinary_question(conversation,request))
        .fetch_all(&state.pool).await?;
    for message in messages {
        let actor:Uuid=message.get("actor_id");
        let delivery=conversations::turns::message_delivery(&principal,conversation.org,conversation.id,conversation.session_actor(actor),actor,message.get("operation_id"));
        if unmatched.remove(delivery.as_str()) {actors.insert(actor);}
    }
    let replies=sqlx::query("SELECT * FROM intelligence_native_inputs WHERE org_id=$1 AND conversation_id=$2 AND session_id=$3 AND reply_operation_id IS NOT NULL").bind(conversation.org).bind(conversation.id).bind(&conversation.session).fetch_all(&state.pool).await?;
    for reply in replies {
        let actor=crate::intelligence::outreach::recorded_reply_actor(&mut *state.pool.acquire().await?,&reply).await?;
        let delivery=eve_delivery(&principal,conversation.org,conversation.id,conversation.session_actor(actor),&format!("studio-input:{}",reply.get::<Uuid,_>("id")));
        if unmatched.remove(delivery.as_str()) {actors.insert(actor);}
    }
    for name in ids {
        let Some(delivery)=name.parse::<Uuid>().ok() else{continue};
        let actor:Option<Uuid>=sqlx::query_scalar("SELECT (e.payload->>'actorId')::uuid FROM intelligence_events e WHERE e.id=$1 AND e.org_id=$2 AND e.direction='inbox' AND e.kind='channel.message' AND e.payload->>'conversationId'=$3").bind(delivery).bind(conversation.org).bind(conversation.id.to_string()).fetch_optional(&state.pool).await?;
        if let Some(actor)=actor {unmatched.remove(name);actors.insert(actor);}
    }
    if actors.len()!=1 || (conversation.thread.is_none() && !actors.contains(&conversation.creator) && !unmatched.is_empty()) {
        return Err(AppError::QuestionResponderUnavailable);
    }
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

/// Pending native input requests by ID, and the IDs resolved, from a conversation's events.
pub(crate) fn reduce_inputs(events: &[Value]) -> AppResult<(BTreeMap<String, Value>, Vec<String>)> {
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
    let conversation = conversations::load(&state, user.user_id, id, "read").await?;
    Ok(Json(
        json!({"inputs":native_inputs(&state,user.user_id,&conversation).await?,"endedQuestions":questions::ended(&state.pool,id,user.user_id).await?}),
    ))
}

/// The conversation's native input cards for `actor`, who `load`ed `conversation` for `read`.
pub(super) async fn native_inputs(
    state: &AppState,
    actor: Uuid,
    conversation: &conversations::Conversation,
) -> AppResult<Vec<Value>> {
    let context = input_context(state, actor, conversation, conversation.steers).await?;
    capture_native_inputs(state, &context, conversation).await?;
    stored_inputs(state, actor, conversation, &context).await
}

/// The cards of the questions Studio copied before, for a conversation whose agent does not run
/// now: they still wait for an answer, and nothing is asked of the agent.
pub(super) async fn copied_inputs(
    state: &AppState,
    actor: Uuid,
    conversation: &conversations::Conversation,
) -> AppResult<Vec<Value>> {
    let context = input_context(state, actor, conversation, conversation.steers).await?;
    stored_inputs(state, actor, conversation, &context).await
}

async fn stored_inputs(
    state: &AppState,
    actor: Uuid,
    conversation: &conversations::Conversation,
    context: &ExecutionContext,
) -> AppResult<Vec<Value>> {
    let id = conversation.id;
    if let Err(error) = questions::end_moot(&state.pool, conversation.org, actor).await {
        tracing::warn!(conversation=%id, %error, "moot questions not ended yet");
    }
    // A question whose session ended is listed apart (`endedQuestions`), never as answerable.
    let rows=sqlx::query(&format!("SELECT * FROM intelligence_native_inputs i WHERE i.conversation_id=$1 AND i.org_id=$2 AND {} ORDER BY i.created_at DESC LIMIT 100",questions::open())).bind(id).bind(conversation.org).fetch_all(&state.pool).await?;
    let mut result = vec![];
    for row in rows {
        let request: Value = row.get("native_request");
        if conversation.reader {
            if !conversation.steers
                || !super::runtime_limits::ordinary_question(conversation, &request)
            {
                continue;
            }
        } else if !visible(state, context, row.get("target_id"), "read").await? {
            continue;
        }
        let sensitive = contains_private_fields(&request["action"]["input"]);
        let reason = if sensitive {
            Some("This action contains private fields and cannot be reviewed here.")
        } else {
            input_reason(state, context, conversation, &row).await?
        };
        if conversation.reader && reason.is_some() {
            continue;
        }
        // A question that can never be answered again ends, with its reason, instead of waiting.
        if request["kind"] == "question" && reason.is_some_and(source_gone) {
            questions::end(
                &state.pool,
                id,
                &row.get::<String, _>("input_request_id"),
                questions::Ending::SourceGone,
            )
            .await?;
            continue;
        }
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
            if request["kind"] == "question" {
                questions::end(
                    &state.pool,
                    id,
                    &row.get::<String, _>("input_request_id"),
                    questions::Ending::SourceGone,
                )
                .await?;
            }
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
        let held = routed::is_held(state, &row).await?;
        // A person who may only pick an option is offered the options alone.
        let mut tx = state.pool.begin().await?;
        let untyped = typed_refusal(state, &mut tx, actor, conversation, &row).await?;
        tx.commit().await?;
        let (freeform, reason) = match untyped {
            None => (request["allowFreeform"].clone(), reason),
            Some(ASK_AN_EDITOR) => (json!(false), reason.or(untyped)),
            Some(_) => (json!(false), reason),
        };
        result.push(json!({"id":row.get::<Uuid,_>("id"),"conversationId":id,"sessionId":row.get::<String,_>("session_id"),"inputEventId":row.get::<String,_>("input_event_id"),"inputRequestId":row.get::<String,_>("input_request_id"),"respondentId":row.get::<Uuid,_>("respondent_id"),"targetId":row.get::<Uuid,_>("target_id"),"targetVersion":row.get::<i64,_>("target_version"),"audience":row.get::<Vec<Uuid>,_>("audience"),"policyRevision":row.get::<i64,_>("policy_revision"),"expiresAt":null,"title":request["prompt"],"prompt":request["prompt"],"question":request["prompt"].as_str().map(summary::question_line),"details":request["prompt"].as_str().and_then(|prompt|summary::question_details(prompt,request["action"]["input"]["context"].as_str())),"links":summary::waiting_question(&json!({"links":request["action"]["input"]["links"]}))["links"],"kind":request["kind"],"display":request["display"],"options":request["options"],"allowFreeform":freeform,"action":action,"schema":response_schema(&request),"state":row.get::<String,_>("state"),"operationId":row.get::<Option<String>,_>("reply_operation_id"),"held":held,"canReply":reason.is_none()||retrying,"unavailableReason":if retrying{None}else{reason}}));
    }
    Ok(result)
}

/// Whether an input's unavailable reason is permanent: what it was about changed or can no
/// longer be read, so no later read can make it answerable.
fn source_gone(reason: &str) -> bool {
    matches!(
        reason,
        "A source changed or is no longer accessible." | "The target changed."
    )
}

/// Ends `actor`'s open questions in `org` that can never be answered: their thread moved on, or
/// what they were about changed or is gone. Lists that count what waits for the person (Cmd+K,
/// `read discovery`, `read decisions`) run it first, so a stale question never counts as waiting.
/// It reads Studio's records only and never wakes Chief's workspace; a failure is logged and the
/// list still loads.
pub(crate) async fn end_stale_questions(state: &AppState, actor: Uuid, org: Uuid) {
    if let Err(error) = end_stale(state, actor, org).await {
        tracing::warn!(%actor, %error, "stale questions not ended yet");
    }
}

async fn end_stale(state: &AppState, actor: Uuid, org: Uuid) -> AppResult<()> {
    questions::end_moot(&state.pool, org, actor).await?;
    let rows = sqlx::query(&format!("SELECT * FROM intelligence_native_inputs i WHERE i.org_id=$1 AND i.respondent_id=$2 AND i.state='pending' AND i.reply_operation_id IS NULL AND i.native_request->>'kind'='question' AND {} ORDER BY i.created_at DESC LIMIT 25", questions::open()))
        .bind(org)
        .bind(actor)
        .fetch_all(&state.pool)
        .await?;
    for row in rows {
        let id: Uuid = row.get("conversation_id");
        let conversation = match conversations::load(state, actor, id, "read").await {
            Ok(conversation) => conversation,
            Err(AppError::Forbidden | AppError::NotFound) => continue,
            Err(error) => return Err(error),
        };
        let context = match input_context(state, actor, &conversation, conversation.steers).await {
            Ok(context) => context,
            Err(AppError::Forbidden | AppError::NotFound) => continue,
            Err(error) => return Err(error),
        };
        // Only the session that asked can read the answer; a replaced session's question is the
        // session ending, which `questions::ENDED` reads from the session itself.
        if conversation.session.as_deref() != Some(row.get::<String, _>("session_id").as_str()) {
            continue;
        }
        let gone = input_reason(state, &context, &conversation, &row)
            .await?
            .is_some_and(source_gone);
        let scoped = ExecutionContext {
            audience: row.get("audience"),
            ..context.clone()
        };
        let mut tx = state.pool.begin().await?;
        let readable =
            snapshot_readable(state, &mut tx, &scoped, &row.get("source_snapshot")).await?;
        tx.commit().await?;
        if gone || !readable {
            questions::end(
                &state.pool,
                id,
                &row.get::<String, _>("input_request_id"),
                questions::Ending::SourceGone,
            )
            .await?;
        }
    }
    Ok(())
}

/// Why a question takes no answer now. Each says what changed since Chief asked and the one step.
const CONVERSATION_MOVED_ON: &str =
    "This conversation has moved on since Chief asked. Send a new message to ask again.";
const RULES_CHANGED: &str =
    "Access rules changed since Chief asked. Send a new message to ask again.";
const READERS_CHANGED: &str = "The people who can read this conversation changed since Chief asked. Send a new message to ask again.";

async fn input_reason(
    state: &AppState,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    row: &PgRow,
) -> AppResult<Option<&'static str>> {
    // Only reads. A reply checks again in the transaction that records it.
    let state = &state.sharing_revision();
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
    {
        return Ok(Some(CONVERSATION_MOVED_ON));
    }
    if audience.is_empty() || audience.len() > 500 {
        return Ok(Some(READERS_CHANGED));
    }
    // Anyone who may send a message here may answer Chief's question. Approvals, budget
    // prompts and private teammate questions stay with the person they name.
    let respondent: Uuid = row.get("respondent_id");
    let ordinary =
        super::runtime_limits::ordinary_question(conversation, &row.get("native_request"));
    if conversation.reader
        && !(conversation.steers && ordinary)
        && !crate::intelligence::outreach::names_route(&row.get("native_request"))
    {
        return Ok(Some("You cannot reply to this question."));
    }
    // The answerer or the turn's sender takes part through the Slack thread: they have project
    // access, not a grant on the starter's conversation.
    let shared = ordinary
        && conversation.thread.is_none()
        && (conversation.reader || respondent != conversation.creator);
    // A live private teammate route stands in for its respondent's access to the conversation.
    // Rows that name no route skip the lookup.
    let private =
        crate::intelligence::outreach::names_route(&row.get::<Value, _>("native_request"))
            && crate::intelligence::outreach::private_route_live_in_tx(state, conn, row.get("id"))
                .await?;
    // A routed teammate question survives unrelated authorization changes, such
    // as creating another conversation. Its live route rechecks both members,
    // connections and sources; the checks below still bind the exact question.
    // An ordinary question or canonical token-budget response approves no artifact
    // or grant. It may
    // use freshly checked authority after an unrelated policy revision, while
    // all audience/source/respondent checks below still apply. Other inputs
    // retain their original review-authority revision requirement.
    let captured_policy: i64 = row.get("policy_revision");
    if !private
        && captured_policy != context.policy_revision
        && (captured_policy >= context.policy_revision
            || (!current_question_review(conn, context, conversation, &row.get("native_request"))
                .await?
                && !super::runtime_limits::current_policy_review(
                    conn,
                    context,
                    conversation,
                    &row.get("native_request"),
                )
                .await?))
    {
        return Ok(Some(RULES_CHANGED));
    }
    // Both people need the project today, the conversation's starter included: owning the
    // conversation does not show it.
    if shared {
        let project = conversation.project.ok_or(AppError::Forbidden)?;
        for (actor, refusal) in [
            (context.actor_id, "You cannot reply to this question."),
            (respondent, SENDER_GONE),
        ] {
            match state
                .authz
                .check_in_tx(conn, actor, context.organization_id, project, "read")
                .await
            {
                Ok(()) => {}
                Err(AppError::Forbidden | AppError::NotFound) => return Ok(Some(refusal)),
                Err(e) => return Err(e),
            }
        }
    }
    for actor in audience.iter().filter(|_| !private) {
        // The channel audience has project access, not individual grants on the
        // starter's conversation. Recheck that access in the reply transaction.
        let resource = if shared && *actor != conversation.creator {
            conversation.project.ok_or(AppError::Forbidden)?
        } else {
            target
        };
        match state
            .authz
            .check_in_tx(conn, *actor, context.organization_id, resource, "read")
            .await
        {
            Ok(()) => {}
            Err(AppError::Forbidden | AppError::NotFound) => {
                return Ok(Some(READERS_CHANGED));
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
    if shared
        && sender_connection(conn, context.organization_id, conversation.id, respondent)
            .await?
            .is_none()
    {
        return Ok(Some(SENDER_GONE));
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
    if respondent != context.actor_id && !ordinary {
        return Ok(Some("This question is assigned to another person."));
    }
    // The answerer may send here, and so may the person whose turn the answer continues.
    for (actor, refusal) in [
        (context.actor_id, "You cannot reply to this question."),
        (respondent, SENDER_GONE),
    ] {
        if private || (shared && actor != conversation.creator) {
            continue;
        }
        for resource in [conversation.id, target] {
            match state
                .authz
                .check_in_tx(conn, actor, context.organization_id, resource, "comment")
                .await
            {
                Ok(()) => {}
                Err(AppError::Forbidden | AppError::NotFound) => return Ok(Some(refusal)),
                Err(e) => return Err(e),
            }
        }
    }
    if row.get::<String, _>("state") != "pending" {
        return Ok(Some("This question has already been answered."));
    }
    Ok(None)
}

/// Why nobody can answer a question whose turn can no longer continue as its sender.
pub(crate) const SENDER_GONE: &str = "The person who asked no longer has access here, so an answer cannot continue their work. Send a new message to ask again.";

/// How a late answer's refusal starts; the name of the person who answered follows.
pub(crate) const ANSWERED_BY: &str = "This was already answered by ";

/// Why a person who may only read the project cannot answer in their own words.
pub(crate) const CHOOSE_OR_ASK: &str = "You can choose one of the options, or ask someone with edit access to this project to answer in their own words.";
pub(crate) const ASK_AN_EDITOR: &str =
    "Ask someone with edit access to this project to answer this question.";

/// Why `actor` may not answer the question `row` in their own words. The words go into
/// a turn that acts with its sender's rights, so anyone else who types them needs the right to
/// start work in the project; an option Chief offered needs only the right to answer.
async fn typed_refusal(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    actor: Uuid,
    conversation: &conversations::Conversation,
    row: &PgRow,
) -> AppResult<Option<&'static str>> {
    let request: Value = row.get("native_request");
    if row.get::<Uuid, _>("respondent_id") == actor
        || !super::runtime_limits::ordinary_question(conversation, &request)
    {
        return Ok(None);
    }
    let resource = conversation.project.unwrap_or_else(|| row.get("target_id"));
    match state
        .authz
        .check_in_tx(conn, actor, conversation.org, resource, "execute")
        .await
    {
        Ok(()) => Ok(None),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(Some(
            if request["options"].as_array().is_some_and(|o| !o.is_empty()) {
                CHOOSE_OR_ASK
            } else {
                ASK_AN_EDITOR
            },
        )),
        Err(error) => Err(error),
    }
}

/// How a refusal starts that is about the person's own answer, which is recorded.
pub(crate) const YOUR_ANSWER: &str = "Your answer ";

/// What a person hears whose answer is recorded and could not be sent yet.
pub(crate) use studio_core::error::ANSWER_SAVED as SAVED;

/// The refusal of `actor`'s answer to a question that already has one.
async fn already_answered(pool: &sqlx::PgPool, input: Uuid, actor: Uuid) -> AppResult<AppError> {
    let (by, name, waits, given): (Option<Uuid>, Option<String>, bool, Option<String>) = sqlx::query_as(
        "SELECT i.replied_by,NULLIF(btrim(u.name),''),i.state='pending', \
           coalesce((SELECT o->>'label' FROM jsonb_array_elements(CASE WHEN jsonb_typeof(i.native_request->'options')='array' THEN i.native_request->'options' ELSE '[]' END) o \
             WHERE o->>'id'=i.reply_value->>'optionId' LIMIT 1),i.reply_value->>'text') \
         FROM intelligence_native_inputs i LEFT JOIN users u ON u.id=i.replied_by WHERE i.id=$1",
    )
    .bind(input)
    .fetch_one(pool)
    .await?;
    Ok(AppError::Conflict(if by == Some(actor) {
        match given {
            Some(given) if waits => {
                format!("{YOUR_ANSWER}\u{201c}{given}\u{201d} is saved and on its way to Chief.")
            }
            _ => "You already answered this.".into(),
        }
    } else {
        format!(
            "{ANSWERED_BY}{}.",
            name.as_deref().unwrap_or("someone else")
        )
    }))
}

/// The live Slack connection of `sender`, who sent a turn in the shared conversation, while its
/// thread still follows that conversation. Another person's answer continues the turn with this
/// connection, never with their own.
async fn sender_connection(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    conversation: Uuid,
    sender: Uuid,
) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT g.id FROM chat_ask_origins r
         JOIN chat_installs i ON i.id=r.install_id AND i.org_id=$1 AND i.revoked_at IS NULL
         JOIN chat_asks a ON a.install_id=i.id AND a.conversation_id=r.conversation_id AND a.thread_id=r.thread_id AND a.invocation_id=$2
         JOIN chat_links l ON l.install_id=i.id AND l.actor_id=$3 AND l.revoked_at IS NULL
         JOIN agent_connections g ON g.id=l.connection_id AND g.org_id=$1 AND g.actor_id=$3 AND g.revoked_at IS NULL AND g.expires_at>now()
         WHERE r.agent_conversation_id=$2 AND r.continued_elsewhere_at IS NULL
         ORDER BY l.created_at DESC LIMIT 1",
    )
    .bind(org)
    .bind(conversation)
    .bind(sender)
    .fetch_optional(conn)
    .await?)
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

/// The member's questions whose session ended, from Studio's records alone: reading them never
/// wakes Chief's workspace.
pub(super) async fn ended_questions(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    conversations::authorized(&state, user.user_id, id, "read").await?;
    Ok(Json(
        json!({"endedQuestions":questions::ended(&state.pool,id,user.user_id).await?}),
    ))
}

/// Dismisses one of the member's questions whose session ended.
pub(super) async fn dismiss(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((id, request)): Path<(Uuid, String)>,
) -> AppResult<Json<Value>> {
    conversations::load(&state, user.user_id, id, "comment").await?;
    questions::dismiss(&state.pool, id, &request, user.user_id)
        .await
        .map(Json)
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
    // Its session will never read the answer; a message in the conversation carries it on.
    conversations::authorized(state, actor, id, "comment").await?;
    if questions::closed(&state.pool, id, &input.input_request_id).await? {
        return Err(AppError::AnswerSessionEnded);
    }
    let conversation = conversations::load(state, actor, id, "comment").await?;
    let context = input_context(state, actor, &conversation, conversation.steers).await?;
    let readable = conversations::load(state, actor, id, "read").await?;
    capture_native_inputs(state, &context, &readable).await?;
    // The read may have found that the woken workspace no longer has the session.
    if questions::closed(&state.pool, id, &input.input_request_id).await? {
        return Err(AppError::AnswerSessionEnded);
    }
    let receipt = reply_in(state, &context, &conversation, input).await?;
    // The question's Slack card shows the answer and who gave it, as after a click there.
    if let Err(error) = crate::chat::prompts::answered_outside_slack(state, id).await {
        tracing::warn!(conversation=%id, %error, "Slack question card not updated");
    }
    Ok(receipt)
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
    // The turn goes on as its sender, who must still take part in the Slack thread. The answerer
    // was checked when the conversation was loaded.
    let sender: Uuid = row.get("respondent_id");
    if sender != actor
        && sender != conversation.creator
        && conversation.thread.is_none()
        && super::runtime_limits::ordinary_question(conversation, &row.get("native_request"))
    {
        match conversations::readers::steers(
            state,
            sender,
            conversation.org,
            id,
            conversation.project,
        )
        .await?
        {
            Ok(()) => {}
            Err(conversations::readers::Refusal::ChannelUnverified) => {
                return Err(AppError::Unavailable(
                    "Slack channel members are unavailable.".into(),
                ));
            }
            Err(conversations::readers::Refusal::ChannelTooLarge) => {
                return Err(AppError::Conflict("This channel has too many members for Hamster to confirm that the person who asked is still in it. Send a new message to ask again.".into()));
            }
            Err(_) => return Err(AppError::Conflict(SENDER_GONE.into())),
        }
    }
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
            return Err(already_answered(&state.pool, row.get("id"), actor).await?);
        }
    } else if row.get::<String, _>("state") != "pending" {
        return Err(AppError::Conflict(
            "The native input is no longer pending.".into(),
        ));
    }
    if response["text"].is_string() {
        let mut tx = state.pool.begin().await?;
        let refusal = typed_refusal(state, &mut tx, actor, conversation, &row).await?;
        tx.commit().await?;
        if let Some(refusal) = refusal {
            return Err(AppError::Invalid(refusal.into()));
        }
    }
    // Wait before anything is recorded: a person told that another answer is still being sent
    // finds the question open, and one who closes the page while waiting leaves nothing behind.
    let turn = Turn::wait(batch_key(conversation, &row), Patience::PERSON).await?;
    let sends_now =
        row.get::<String, _>("state") == "pending" && !routed::batch_waiting(state, &row).await?;
    let hold = if sends_now {
        Hold::Sender(turn.sender(&state.pool).await?)
    } else {
        Hold::Turn(turn)
    };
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
    let input_id: Uuid = row.get("id");
    // An answer that goes now is recorded together with its last checks, so a refused one leaves
    // the question open. The runtime route is resolved before either, so cold-start or
    // unavailable-route errors do not hide the undelivered question from
    // `stored_channel_requests`.
    let first = if sends_now {
        match resolve_destination(state, conversation).await {
            Ok(destination) => Some(First {
                destination,
                value: &input.value,
            }),
            Err(error) => {
                let result = Err(error);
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
        }
    } else {
        let recorded = async {
            let mut conn = state.pool.acquire().await?;
            record_answer(
                state,
                &mut conn,
                context,
                input_id,
                &input.operation_id,
                &input.value,
            )
            .await
        };
        if let Err(error) = recorded.await {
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
        None
    };
    // A concurrent response may have been recorded while this caller acquired its lease.
    // Never report a different losing answer as held or dispatch it to the runtime.
    if first.is_none() && !answer_recorded(state, input_id, actor, &input.operation_id).await? {
        let result = Err(already_answered(&state.pool, input_id, actor).await?);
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
    if first.is_none() && routed::batch_waiting(state, &row).await? {
        let result = Ok(
            json!({"id":input_id,"inputRequestId":row.get::<String,_>("input_request_id"),"operationId":input.operation_id,"state":"held"}),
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
    let dispatch = dispatch_reply_with(
        state,
        context,
        conversation,
        &row,
        &input.operation_id,
        &response,
        first,
        hold,
    )
    .await;
    // The question takes no other answer once this one is recorded, so a failure of its send
    // either ends the question or leaves the answer to be sent later.
    let mut undecided = false;
    if let Err(failure) = &dispatch
        && answer_recorded(state, input_id, actor, &input.operation_id).await?
    {
        undecided = !failure.is_final();
        end_if_final(state, &row, failure).await?;
    }
    let mut result: AppResult<Value> = dispatch.map_err(|failure| failure.error);
    // A teammate's refused private answer (`AgentSessionEnded`) changes nothing: they cannot carry
    // the asker's conversation on.
    if matches!(result, Err(AppError::AnswerSessionEnded))
        && let Err(error) = end_refused_session(state, conversation, actor).await
    {
        result = Err(error);
    }
    if undecided {
        // An agent that starts is waited for, so that reason stays.
        result = result.map_err(|error| {
            if crate::team_work::workspace::is_starting(&error) {
                error
            } else {
                AppError::Unavailable(SAVED.into())
            }
        });
        // The next one who opens the conversation sends it again.
        operations::finish_as(
            state,
            conversation.org,
            actor,
            &input.operation_id,
            &lease,
            "unknown",
            None,
        )
        .await?;
    } else {
        operations::finish(
            state,
            conversation.org,
            actor,
            &input.operation_id,
            &lease,
            &result,
        )
        .await?;
    }
    if result.is_ok() {
        sqlx::query("UPDATE intelligence_native_inputs SET state=CASE WHEN state='resolved' THEN state ELSE 'submitted' END,replied_at=coalesce(replied_at,now()) WHERE id=$1").bind(input_id).execute(&state.pool).await?;
    }
    result
}

#[derive(Debug)]
struct DispatchFailure {
    error: AppError,
    pre_dispatch: bool,
}

/// Why an answer waits: a role or a share changed between its checks. The next try checks again.
pub(crate) const AUTHORITY_CHANGED: &str =
    "Someone's access changed just now, so your answer was not recorded. Answer again.";

/// A check before the send refused.
impl From<AppError> for DispatchFailure {
    fn from(error: AppError) -> Self {
        Self::pre(error)
    }
}

impl DispatchFailure {
    fn pre(error: AppError) -> Self {
        Self {
            error,
            pre_dispatch: true,
        }
    }

    fn post(error: AppError) -> Self {
        Self {
            error,
            pre_dispatch: false,
        }
    }

    /// Whether sending the same answer again can never work. Studio's own checks decide that,
    /// unless the access rules changed while they ran. A refusal by the agent can pass, for
    /// example while it restarts or changes its version, unless its session ended or it cannot
    /// read the answer.
    fn is_final(&self) -> bool {
        match &self.error {
            AppError::AgentSessionEnded | AppError::AnswerSessionEnded | AppError::Invalid(_) => {
                true
            }
            AppError::Conflict(reason) if reason == AUTHORITY_CHANGED => false,
            error if crate::intelligence::knowledge::access_rules_changed(error) => false,
            AppError::Conflict(_)
            | AppError::ConflictWithRecovery { .. }
            | AppError::Unauthorized
            | AppError::Forbidden
            | AppError::ForbiddenBecause(_)
            | AppError::NotFound => self.pre_dispatch,
            _ => false,
        }
    }
}

/// Ends the question of `row`, and those asked with it, when `failure` says that its recorded
/// answer can never be sent, so that a message carries the conversation on. A session that ended
/// has ended its questions already.
async fn end_if_final(state: &AppState, row: &PgRow, failure: &DispatchFailure) -> AppResult<()> {
    let session_ended = matches!(
        failure.error,
        AppError::AgentSessionEnded | AppError::AnswerSessionEnded
    );
    if session_ended || !failure.is_final() {
        return Ok(());
    }
    questions::end_unsent(
        &state.pool,
        row.get("conversation_id"),
        &row.get::<String, _>("session_id"),
        &row.get::<String, _>("input_event_id"),
    )
    .await
}

async fn resolve_destination(
    state: &AppState,
    conversation: &conversations::Conversation,
) -> AppResult<conversations::Conversation> {
    let mut destination = conversation.clone();
    if destination.minion.is_none() {
        destination.minion = match crate::team_work::minion::route(state, conversation.id).await? {
            Some(route) => Some(route),
            None => crate::team_work::workspace::route(state, conversation.id).await?,
        };
    }
    Ok(destination)
}

/// The agent refused an answer because its session ended, which guarantees it took nothing, and
/// the person can carry the conversation on with a message, which opens a new one. Studio keeps
/// the session's transcript and ends it, as a refused message does (`send_upstream_once`), so its
/// questions count as ended from now on.
async fn end_refused_session(
    state: &AppState,
    conversation: &conversations::Conversation,
    actor: Uuid,
) -> AppResult<()> {
    let Some(session) = conversation.session.as_deref() else {
        return Ok(());
    };
    let destination = resolve_destination(state, conversation).await?;
    transcripts::sync(state, &destination, conversation.session_actor(actor)).await?;
    let ended = transcripts::SESSION_ENDED;
    transcripts::end_refused(&state.pool, &destination, session, ended).await?;
    Ok(())
}

/// The first try of an answer that goes at once: it is recorded only when its checks pass.
struct First<'a> {
    destination: conversations::Conversation,
    value: &'a Value,
}

/// Records `value` as the answer of `context`'s actor, unless the question has one. The
/// operation keeps the connection this answer was given over, for a later send of it.
async fn record_answer(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    input: Uuid,
    operation: &str,
    value: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query("WITH given AS (UPDATE backend_operations SET request=jsonb_set(request,'{connection}',$6) WHERE org_id=$5 AND actor_id=$4 AND operation_id=$2) UPDATE intelligence_native_inputs SET reply_operation_id=$2,reply_value=$3,replied_by=$4,replied_at=now() WHERE id=$1 AND reply_operation_id IS NULL")
        .bind(input)
        .bind(operation)
        .bind(value)
        .bind(context.actor_id)
        .bind(context.organization_id)
        .bind(json!(state.authz.external_grant_id()))
        .execute(conn)
        .await?;
    Ok(())
}

/// Whether the question's answer is the one `actor` gave as `operation`. Two people who pick the
/// same answer share its operation id, so the person must match as well.
async fn answer_recorded(
    state: &AppState,
    input: Uuid,
    actor: Uuid,
    operation: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_native_inputs WHERE id=$1 AND reply_operation_id=$2 AND replied_by=$3)")
        .bind(input)
        .bind(operation)
        .bind(actor)
        .fetch_one(&state.pool)
        .await?)
}

/// Sends a recorded answer if nothing else is being sent now; otherwise it stays as it is.
async fn dispatch_reply(
    state: &AppState,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    row: &PgRow,
    operation: &str,
    response: &Value,
) -> Result<Value, DispatchFailure> {
    let turn = Turn::wait(batch_key(conversation, row), Patience::READ).await?;
    dispatch_reply_with(
        state,
        context,
        conversation,
        row,
        operation,
        response,
        None,
        Hold::Turn(turn),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_reply_with(
    state: &AppState,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    row: &PgRow,
    operation: &str,
    response: &Value,
    first: Option<First<'_>>,
    hold: Hold,
) -> Result<Value, DispatchFailure> {
    let sender = hold
        .sender(&state.pool)
        .await
        .map_err(DispatchFailure::pre)?;
    let result = dispatch_as_sender(
        state,
        context,
        conversation,
        row,
        operation,
        response,
        first,
    )
    .await;
    // The answer's outcome is decided; a lock that fails to end closes with its connection.
    if let Err(error) = sender.release().await {
        tracing::warn!(conversation=%conversation.id, %error, "The answer's send lock did not end cleanly");
    }
    result
}

/// Names a batch for [`Turn`]. An older Studio locks the same name while it sends.
fn batch_key(conversation: &conversations::Conversation, row: &PgRow) -> String {
    format!(
        "native-batch:{}:{}",
        conversation.id,
        row.get::<String, _>("input_event_id")
    )
}

/// What the checks of an answer decide: it already went with its batch, or it goes now.
enum Checked {
    Sent(Value),
    Send(Box<Outgoing>),
}

/// A checked answer, ready for the agent.
struct Outgoing {
    session: String,
    body: Value,
    /// Every question this send answers.
    questions: Vec<Uuid>,
    actor: Uuid,
    external_grant: Option<Uuid>,
    /// Whether it resumes someone else's private session.
    resumes_asker: bool,
}

/// Checks the answer and sends it, as its batch's one sender. The checks hold the
/// organization's row, which every guarded change waits for, and end before the agent is
/// called: an agent may take over a minute. An access change made during the call finds the
/// answer on its way, as it did when it waited for the call to end.
async fn dispatch_as_sender(
    state: &AppState,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    row: &PgRow,
    operation: &str,
    response: &Value,
    first: Option<First<'_>>,
) -> Result<Value, DispatchFailure> {
    let value = first.as_ref().map(|first| first.value);
    let checked = check_dispatch(
        state,
        context,
        conversation,
        row,
        operation,
        response,
        value,
    )
    .await
    .map_err(DispatchFailure::pre)?;
    let outgoing = match checked {
        Checked::Sent(receipt) => return Ok(receipt),
        Checked::Send(outgoing) => outgoing,
    };
    let clients = Clients::configured(conversation.org).map_err(DispatchFailure::pre)?;
    // Persisted question reads deliberately omit the runtime route. Resolve it only
    // for an actual dispatch, after completed receipts have already returned.
    let destination = match first {
        Some(first) => first.destination,
        None => resolve_destination(state, conversation)
            .await
            .map_err(DispatchFailure::pre)?,
    };
    let request = clients
        .conversation_request(
            reqwest::Method::POST,
            &["eve", "v1", "session", &outgoing.session],
            &destination,
            outgoing.actor,
            outgoing.external_grant,
        )
        .map_err(DispatchFailure::pre)?;
    let receipt = json_response(request.json(&outgoing.body).send().await)
        .await
        .map_err(|error| {
            DispatchFailure::post(match error {
                // The asker's conversation continues: an ordinary message opens a new session seeded
                // with the transcript. A teammate cannot send into the asker's private session, so
                // they keep the refusal as it is.
                AppError::AgentSessionEnded if !outgoing.resumes_asker => {
                    AppError::AnswerSessionEnded
                }
                error => error,
            })
        })?;
    if receipt["sessionId"].as_str() != Some(outgoing.session.as_str()) {
        return Err(DispatchFailure::post(AppError::Unavailable(
            "The harness did not confirm the owning input session.".into(),
        )));
    }
    sqlx::query("UPDATE intelligence_native_inputs SET state=CASE WHEN state='resolved' THEN state ELSE 'submitted' END,replied_at=coalesce(replied_at,now()) WHERE id=ANY($1)")
        .bind(&outgoing.questions)
        .execute(&state.pool)
        .await
        .map_err(|e| DispatchFailure::post(AppError::Database(e)))?;
    Ok(
        json!({"id":row.get::<Uuid,_>("id"),"inputRequestId":row.get::<String,_>("input_request_id"),"operationId":operation,"state":"submitted","receipt":receipt}),
    )
}

/// Every check of an answer under today's authority, in one transaction that has ended when this
/// returns. It writes only `first`, the value of an answer that is not recorded yet, and only when
/// every check passes.
async fn check_dispatch(
    state: &AppState,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    row: &PgRow,
    operation: &str,
    response: &Value,
    first: Option<&Value>,
) -> AppResult<Checked> {
    let mut tx = state.pool.begin().await?;
    let revision = crate::authz::share_organization(&mut tx, conversation.org)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    if revision != context.policy_revision {
        return Err(AppError::Conflict(AUTHORITY_CHANGED.into()));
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
    if let Some(value) = first {
        record_answer(state, &mut tx, context, row.get("id"), operation, value).await?;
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
        if first.is_some() {
            // Another answer was recorded while this one waited.
            tx.rollback().await?;
            return Err(already_answered(&state.pool, row.get("id"), context.actor_id).await?);
        }
        return Err(AppError::Conflict("Native reply identity changed.".into()));
    }
    // Already sent with its batch by the batch's last answer.
    if current.get::<String, _>("state") != "pending" {
        return Ok(Checked::Sent(
            json!({"id":row.get::<Uuid,_>("id"),"inputRequestId":row.get::<String,_>("input_request_id"),"operationId":operation,"state":"submitted"}),
        ));
    }
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2 FOR SHARE")
            .bind(context.organization_id)
            .bind(current.get::<Uuid, _>("target_id"))
            .fetch_one(&mut *tx)
            .await?;
    if version != current.get::<i64, _>("target_version") {
        return Err(AppError::Conflict("The input target changed.".into()));
    }
    // Checks the question's sources too, for its whole audience, on this same row.
    if let Some(reason) =
        input_reason_in_connection(state, &mut tx, context, conversation, &current).await?
        && reason != "This question has already been answered."
    {
        return Err(AppError::Conflict(reason.into()));
    }
    if response["text"].is_string()
        && let Some(refusal) =
            typed_refusal(state, &mut tx, context.actor_id, conversation, &current).await?
    {
        return Err(AppError::Invalid(refusal.into()));
    }
    let session = conversation
        .session
        .as_deref()
        .ok_or_else(|| AppError::Conflict("The native session is unavailable.".into()))?;
    // This stable delivery ID is frozen locally before the harness sees the callback.
    let delivery = format!("studio-input:{}", row.get::<Uuid, _>("id"));
    let continuation = crate::intelligence::outreach::resume_identity_in_tx(
        state,
        &mut tx,
        row.get("id"),
        context.actor_id,
    )
    .await?;
    // The answer continues the turn as the person who sent it, whoever gave the answer.
    let sender =
        if super::runtime_limits::ordinary_question(conversation, &current.get("native_request")) {
            current.get("respondent_id")
        } else {
            context.actor_id
        };
    let execution_actor = continuation
        .as_ref()
        .map_or(sender, |identity| identity.actor_id);
    let batch = routed::held_batch(state, &mut tx, conversation, &current, response).await?;
    // In a batch with a private teammate route, every answer resumes the asker's session with
    // the asker's own connection, never the grant of whoever caused this send.
    let external_grant = match continuation
        .as_ref()
        .and_then(|identity| identity.asker_external_grant)
        .or(batch.asker_grant)
    {
        Some(grant) => grant,
        None if sender == context.actor_id => state.authz.external_grant_id(),
        None if conversation.thread.is_some() => None,
        None => Some(
            sender_connection(&mut tx, conversation.org, conversation.id, sender)
                .await?
                .ok_or_else(|| AppError::Conflict(SENDER_GONE.into()))?,
        ),
    };
    let answered_by = answered_by(&mut tx, sender, &batch.answered).await?;
    let (responses, sent) = (batch.responses, batch.ids);
    let mut body = json!({"deliveryId":delivery,"inputResponses":responses});
    if let Some(answered_by) = answered_by {
        body["context"] = json!([answered_by]);
    }
    tx.commit().await?;
    Ok(Checked::Send(Box::new(Outgoing {
        session: session.to_owned(),
        body,
        questions: sent,
        actor: execution_actor,
        external_grant,
        resumes_asker: continuation.is_some(),
    })))
}

/// What Chief is told about the people behind `answers`, `(who answered, the question)`, when
/// they are not `sender`, the person whose turn the answers continue.
async fn answered_by(
    conn: &mut sqlx::PgConnection,
    sender: Uuid,
    answers: &[(Uuid, Value)],
) -> Result<Option<String>, sqlx::Error> {
    if answers.is_empty() {
        return Ok(None);
    }
    let mut people: Vec<Uuid> = answers.iter().map(|(by, _)| *by).collect();
    people.push(sender);
    let names: BTreeMap<Uuid, String> = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT id,coalesce(name,'') FROM users WHERE id=ANY($1)",
    )
    .bind(&people)
    .fetch_all(conn)
    .await?
    .into_iter()
    .collect();
    let name = |id: &Uuid| names.get(id).cloned().unwrap_or_default();
    let answers: Vec<(String, String)> = answers
        .iter()
        .map(|(by, request)| {
            let question = request["prompt"].as_str().unwrap_or_default();
            (summary::question_line(question), name(by))
        })
        .collect();
    Ok(conversations::host_context::answered_by(
        &answers,
        &name(&sender),
    ))
}

#[path = "answer_sender.rs"]
mod answer_sender;
use answer_sender::{Hold, Patience, Turn};
#[path = "routed.rs"]
mod routed;
pub(crate) use routed::{
    RoutedAnswer, routed_outcomes, routed_replies, routed_requests, stored_routed_requests,
};

/// Ordinary questions return a person's answer, not an artifact approval or grant.
/// Recheck the owning session and current policy; the caller still checks the
/// exact target, source versions, audience, respondent and comment permission.
/// Anyone who may comment on a thread answers there as themselves, so their own
/// context names them and not the person who started the conversation.
async fn current_question_review(
    conn: &mut sqlx::PgConnection,
    context: &ExecutionContext,
    conversation: &conversations::Conversation,
    request: &Value,
) -> AppResult<bool> {
    if request["kind"] != "question"
        || request["action"]["kind"] != "tool-call"
        || request["action"]["toolName"] != "ask_question"
        || conversation.application_id != "system-agent"
        || conversation.native_external_grant.is_some()
        || context.external_grant_id.is_some()
        || context.conversation_id != Some(conversation.id)
        || context.organization_id != conversation.org
    {
        return Ok(false);
    }
    let own_context = context.initiating_actor_id == context.actor_id;
    let starter = if conversation.thread.is_some() && own_context {
        conversation.creator
    } else {
        context.initiating_actor_id
    };
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_conversations c JOIN organizations o ON o.id=c.org_id WHERE c.id=$1 AND c.org_id=$2 AND c.creator_id=$3 AND c.harness_session_id=$4 AND c.application_id='system-agent' AND c.application_revision IS NOT DISTINCT FROM $5 AND o.auth_revision=$6 AND NOT EXISTS(SELECT 1 FROM intelligence_external_native_sessions e WHERE e.conversation_id=c.id))")
        .bind(conversation.id).bind(context.organization_id).bind(starter)
        .bind(&conversation.session).bind(&conversation.application_revision)
        .bind(context.policy_revision).fetch_one(&mut *conn).await?)
}

#[cfg(test)]
#[path = "answer_send_smoke.rs"]
mod answer_send_smoke;
#[cfg(test)]
#[path = "answer_sources_smoke.rs"]
mod answer_sources_smoke;
#[cfg(test)]
#[path = "ended_session_answer_smoke.rs"]
mod ended_session_answer_smoke;
#[cfg(test)]
#[path = "history_smoke.rs"]
mod history_smoke;
#[cfg(test)]
#[path = "runtime_limits_smoke.rs"]
pub(crate) mod runtime_limit_smoke;
#[cfg(test)]
#[path = "teammate_question_smoke.rs"]
mod teammate_question_smoke;

/// Refuses `answers`, `(request, answer)` to questions of one conversation, when `actor` may not
/// give one of them in their own words, so none of them is recorded.
pub(crate) async fn check_typed(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    answers: &[(&str, &str)],
) -> AppResult<()> {
    let conversation = conversations::authorized(state, actor, id, "comment").await?;
    let mut tx = state.pool.begin().await?;
    for (request, answer) in answers {
        let row = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE org_id=$1 AND conversation_id=$2 AND session_id=$3 AND input_request_id=$4 AND reply_operation_id IS NULL")
            .bind(conversation.org).bind(id).bind(&conversation.session).bind(request)
            .fetch_optional(&mut *tx).await?;
        let Some(row) = row.filter(|row| !offers(&row.get("native_request"), answer)) else {
            continue;
        };
        if let Some(refusal) = typed_refusal(state, &mut tx, actor, &conversation, &row).await? {
            return Err(AppError::Invalid(refusal.into()));
        }
    }
    tx.commit().await?;
    Ok(())
}

/// Whether `answer` is the id of an option `request` offers.
fn offers(request: &Value, answer: &str) -> bool {
    request["options"]
        .as_array()
        .is_some_and(|options| options.iter().any(|o| o["id"] == answer))
}

/// Authorized channels may answer questions and exact ordinary runtime budget prompts.
/// Product approvals retain their separate approval path.
pub(crate) async fn channel_reply(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    request_id: &str,
    operation: &str,
    answer: &str,
) -> AppResult<Value> {
    // An ended question is looked up by question, not by the current session, and before the
    // workspace is woken: it says it ended instead of not being found or still starting.
    conversations::authorized(state, actor, id, "comment").await?;
    if questions::closed(&state.pool, id, request_id).await? {
        return Err(AppError::AnswerSessionEnded);
    }
    let conversation = conversations::load(state, actor, id, "comment").await?;
    let context = input_context(state, actor, &conversation, conversation.steers).await?;
    // Avoid a redundant transcripts::sync round-trip when the pending request was already
    // captured into Postgres (the common case for Slack/chat button clicks).
    let mut request: Option<Value> = sqlx::query_scalar(
        "SELECT native_request FROM intelligence_native_inputs WHERE conversation_id=$1 AND org_id=$2 AND session_id=$3 AND input_request_id=$4",
    )
    .bind(id)
    .bind(conversation.org)
    .bind(&conversation.session)
    .bind(request_id)
    .fetch_optional(&state.pool)
    .await?;
    if request.is_none() {
        let readable = conversations::load(state, actor, id, "read").await?;
        capture_native_inputs(state, &context, &readable).await?;
        request = sqlx::query_scalar(
            "SELECT native_request FROM intelligence_native_inputs WHERE conversation_id=$1 AND org_id=$2 AND session_id=$3 AND input_request_id=$4",
        )
        .bind(id)
        .bind(conversation.org)
        .bind(&conversation.session)
        .bind(request_id)
        .fetch_optional(&state.pool)
        .await?;
        // As in `reply_as`: the read may have ended the session.
        if questions::closed(&state.pool, id, request_id).await? {
            return Err(AppError::AnswerSessionEnded);
        }
    }
    let request = request.ok_or(AppError::NotFound)?;
    let question = request["kind"] == "question" && request["action"]["toolName"] == "ask_question";
    let budget = conversation.native_external_grant.is_none()
        && conversation
            .session
            .as_deref()
            .is_some_and(|session| super::runtime_limits::canonical(&request, session));
    if !question && !budget {
        return Err(AppError::Forbidden);
    }
    let value = if offers(&request, answer) {
        json!({"optionId":answer})
    } else {
        json!({"text":answer})
    };
    let mut result = reply_in(
        state,
        &context,
        &conversation,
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

/// The harness's unresolved input requests for a conversation, exactly as it emitted them.
/// Read already recorded questions without routing, synchronizing or resuming the agent.
pub(crate) async fn stored_channel_requests(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
) -> AppResult<Vec<Value>> {
    let conversation = conversations::authorized(state, actor, id, "read").await?;
    if conversation.session.is_none() {
        return Err(AppError::Unavailable(
            "Recorded questions await recovery of their Discovery session.".into(),
        ));
    }
    Ok(sqlx::query_scalar(&format!("SELECT native_request FROM intelligence_native_inputs i WHERE i.conversation_id=$1 AND i.session_id=$2 AND i.state='pending' AND i.reply_operation_id IS NULL AND {} ORDER BY i.input_request_id",questions::open()))
        .bind(id).bind(&conversation.session).fetch_all(&state.pool).await?)
}

/// For a participant's read, the state its starter's question records are checked in: the
/// starter's own permissions, outside the participant's connection, which is scoped to the
/// participant and may cover fewer projects than the conversation read. `None` otherwise.
fn as_starter(state: &AppState, conversation: &conversations::Conversation) -> Option<AppState> {
    conversation.reader.then(|| {
        let mut starter = state.clone();
        starter.authz = std::sync::Arc::new(state.authz.across_projects());
        starter
    })
}

pub(crate) async fn channel_requests(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
) -> AppResult<Vec<Value>> {
    let conversation = conversations::load(state, actor, id, "read").await?;
    // The respondent may differ from the caller. Use their own permissions,
    // outside the reader's connection, and retain the steering check from load.
    let starter = as_starter(state, &conversation);
    let recorder = starter.as_ref().unwrap_or(state);
    let viewer = if conversation.steers {
        actor
    } else {
        conversation.session_actor(actor)
    };
    let context = input_context(recorder, viewer, &conversation, conversation.steers).await?;
    capture_native_inputs(recorder, &context, &conversation).await?;
    Ok(sqlx::query_scalar(&format!("SELECT native_request FROM intelligence_native_inputs i WHERE i.conversation_id=$1 AND i.session_id=$2 AND i.state='pending' AND {} ORDER BY i.input_request_id",questions::open()))
        .bind(id).bind(&conversation.session).fetch_all(&state.pool).await?)
}

/// Like [`channel_requests`], but reads from an already-fetched stored `history` snapshot without
/// contacting the harness or touching workspace activity. Used by background event sweeps.
pub(crate) async fn channel_requests_from_history(
    state: &AppState,
    actor: Uuid,
    id: Uuid,
    history: &Value,
) -> AppResult<Vec<Value>> {
    let conversation = conversations::authorized(state, actor, id, "read").await?;
    let Some(session) = conversation.session.as_deref() else {
        return Ok(Vec::new());
    };
    // The respondent may differ from the caller. Use their own permissions,
    // outside the reader's connection, and retain the steering check from load.
    let starter = as_starter(state, &conversation);
    let recorder = starter.as_ref().unwrap_or(state);
    let viewer = if conversation.steers {
        actor
    } else {
        conversation.session_actor(actor)
    };
    let context = input_context(recorder, viewer, &conversation, conversation.steers).await?;
    capture_native_inputs_from_history(recorder, &context, &conversation, history, false).await?;
    Ok(sqlx::query_scalar(&format!("SELECT native_request FROM intelligence_native_inputs i WHERE i.conversation_id=$1 AND i.session_id=$2 AND i.state='pending' AND {} ORDER BY i.input_request_id",questions::open()))
        .bind(id).bind(session).fetch_all(&state.pool).await?)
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
