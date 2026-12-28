//! Questions a private Chief conversation routes to teammates' own agent connections: what the
//! teammate sees and answers, and how answers in one `input.requested` batch reach the asker's
//! session together. The agent runtime resolves a whole batch on its first response and marks
//! the rest "ignored", so a batch that includes a teammate's question is sent once, complete.
use super::*;
use crate::{agent_access, intelligence::outreach};

/// The respondent's context for a question routed from a private Chief conversation: the
/// respondent's own membership and policy revision, with the conversation as the target but no
/// read of it. Audience `[respondent]`, so only sources they may read stand behind it.
pub(super) async fn private_respondent_context(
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

/// The other questions still pending in `row`'s batch.
async fn siblings_with_lock(
    conn: &mut sqlx::PgConnection,
    row: &PgRow,
    for_update: bool,
) -> AppResult<Vec<PgRow>> {
    let sql = if for_update {
        "SELECT * FROM intelligence_native_inputs WHERE conversation_id=$1 AND session_id=$2 AND input_event_id=$3 AND id<>$4 AND state='pending' ORDER BY id FOR UPDATE"
    } else {
        "SELECT * FROM intelligence_native_inputs WHERE conversation_id=$1 AND session_id=$2 AND input_event_id=$3 AND id<>$4 AND state='pending' ORDER BY id"
    };
    Ok(sqlx::query(sql)
        .bind(row.get::<Uuid, _>("conversation_id"))
        .bind(row.get::<String, _>("session_id"))
        .bind(row.get::<String, _>("input_event_id"))
        .bind(row.get::<Uuid, _>("id"))
        .fetch_all(&mut *conn)
        .await?)
}

/// The other questions still pending in `row`'s batch, locked in deterministic `id` order.
async fn siblings(conn: &mut sqlx::PgConnection, row: &PgRow) -> AppResult<Vec<PgRow>> {
    siblings_with_lock(conn, row, true).await
}

/// Whether an unanswered question in `row`'s batch can still be answered: another open question
/// for the same respondent in this batch, or a teammate's on a live private route. Non-question
/// batches without a private route keep the runtime's usual first-answer behaviour.
async fn waiting_in(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    row: &PgRow,
    for_update: bool,
) -> AppResult<bool> {
    let siblings = siblings_with_lock(conn, row, for_update).await?;
    let row_request: Value = row.get("native_request");
    let row_is_question = row_request["kind"] == "question";
    let row_respondent: Uuid = row.get("respondent_id");
    let mut routed = outreach::names_private_route(conn, &row_request).await?;
    let mut open = Vec::new();
    for sibling in &siblings {
        let request: Value = sibling.get("native_request");
        let private = outreach::names_private_route(conn, &request).await?;
        routed |= private;
        if sibling
            .get::<Option<String>, _>("reply_operation_id")
            .is_none()
        {
            if row_is_question
                && !private
                && request["kind"] == "question"
                && sibling.get::<Uuid, _>("respondent_id") == row_respondent
            {
                return Ok(true);
            }
            open.push((sibling.get::<Uuid, _>("id"), private));
        }
    }
    if !routed {
        return Ok(false);
    }
    for (id, private) in open {
        if !private || outreach::private_route_live_in_tx(state, conn, id).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// While another question in the batch can still be answered, an answer is held.
pub(super) async fn batch_waiting(state: &AppState, row: &PgRow) -> AppResult<bool> {
    let mut tx = state.pool.begin().await?;
    let waiting = waiting_in(state, &mut tx, row, true).await?;
    tx.commit().await?;
    Ok(waiting)
}

/// Whether `row` is an already-frozen pending answer held for an open sibling in its batch.
pub(super) async fn is_held(state: &AppState, row: &PgRow) -> AppResult<bool> {
    if row.get::<String, _>("state") != "pending"
        || row.get::<Option<String>, _>("reply_operation_id").is_none()
    {
        return Ok(false);
    }
    let mut tx = state.pool.begin().await?;
    let waiting = waiting_in(state, &mut tx, row, false).await?;
    tx.commit().await?;
    Ok(waiting)
}

/// What one send carries for `row`'s batch: `row`'s own response plus every held answer in the
/// batch that may still go (a teammate's needs their live route), and the asker's own
/// connection when the batch has a private route.
pub(super) struct Batch {
    pub responses: Vec<Value>,
    pub ids: Vec<Uuid>,
    /// Chief's own questions answered by someone other than their turn's sender: who, and the
    /// question.
    pub answered: Vec<(Uuid, Value)>,
    pub asker_grant: Option<Option<Uuid>>,
}

pub(super) async fn held_batch(
    state: &AppState,
    tx: &mut sqlx::PgConnection,
    conversation: &conversations::Conversation,
    row: &PgRow,
    response: &Value,
) -> AppResult<Batch> {
    let by_another = |row: &PgRow| -> Option<(Uuid, Value)> {
        let request: Value = row.get("native_request");
        let by = row
            .get::<Option<Uuid>, _>("replied_by")
            .filter(|by| *by != row.get::<Uuid, _>("respondent_id"))?;
        super::super::runtime_limits::ordinary_question(conversation, &request)
            .then_some((by, request))
    };
    let mut batch = Batch {
        responses: vec![response.clone()],
        ids: vec![row.get("id")],
        answered: by_another(row).into_iter().collect(),
        asker_grant: outreach::private_asker_grant(tx, &row.get("native_request")).await?,
    };
    for sibling in siblings(tx, row).await? {
        let request: Value = sibling.get("native_request");
        let grant = outreach::private_asker_grant(tx, &request).await?;
        batch.asker_grant = batch.asker_grant.or(grant);
        let Some(value) = sibling.get::<Option<Value>, _>("reply_value") else {
            continue;
        };
        let id: Uuid = sibling.get("id");
        if grant.is_some() && !outreach::private_route_live_in_tx(state, tx, id).await? {
            continue;
        }
        batch.responses.push(native_response(
            &request,
            &sibling.get::<String, _>("input_request_id"),
            &value,
        )?);
        batch.ids.push(id);
        batch.answered.extend(by_another(&sibling));
    }
    Ok(batch)
}

/// Saved answers that nothing else will send, each sent as its replier. Runs on live reads, and
/// only finds work when there is such an answer:
/// - answers held behind a teammate route that lapsed unanswered, once nothing else in their
///   batch can be answered;
/// - an answer whose send was interrupted ([`unfinished`]), with the answers held for it. The
///   read does not wait for these.
///
/// A question whose answer was refused before Studio ended such questions ends now instead.
pub(super) async fn flush_held(
    state: &AppState,
    conversation: &conversations::Conversation,
) -> AppResult<()> {
    if let Some(session) = conversation.session.as_deref() {
        questions::end_refused(&state.pool, conversation.id, session).await?;
    }
    // Held answers in a batch where a routed teammate question is still unanswered.
    let held = sqlx::query("SELECT i.* FROM intelligence_native_inputs i WHERE i.conversation_id=$1 AND i.session_id=$2 AND i.state='pending' AND i.reply_operation_id IS NOT NULL AND EXISTS(SELECT 1 FROM intelligence_native_inputs s WHERE s.conversation_id=i.conversation_id AND s.session_id=i.session_id AND s.input_event_id=i.input_event_id AND s.id<>i.id AND s.state='pending' AND s.reply_operation_id IS NULL AND s.native_request->'action'->'input' ? 'teammateRouteId') ORDER BY i.created_at LIMIT 20")
        .bind(conversation.id).bind(&conversation.session).fetch_all(&state.pool).await?;
    let unfinished = unfinished(state, conversation).await?;
    if held.is_empty() && unfinished.is_empty() {
        return Ok(());
    }
    let creator: Uuid =
        sqlx::query_scalar("SELECT creator_id FROM agent_conversations WHERE id=$1")
            .bind(conversation.id)
            .fetch_one(&state.pool)
            .await?;
    for row in &held {
        if !batch_waiting(state, row).await?
            && let Err(failure) = send_saved(state, conversation, creator, row).await
        {
            not_sent(row, &failure.error);
        }
    }
    if !unfinished.is_empty() {
        // The agent may take over a minute, and nobody who opens the conversation waits for it.
        let (state, conversation) = (state.clone(), conversation.clone());
        studio_core::db_pool::spawn("unfinished sends", async move {
            for row in &unfinished {
                if let Err(error) = finish_send(&state, &conversation, creator, row).await {
                    not_sent(row, &error);
                }
            }
        });
    }
    Ok(())
}

fn not_sent(row: &PgRow, error: &AppError) {
    let input: Uuid = row.get("id");
    if matches!(error, AppError::TooMany(_)) {
        tracing::debug!(%input, "saved answer waits for a later read: others are being sent");
    } else {
        tracing::warn!(%input, %error, "saved answer not sent");
    }
}

/// Answers whose send ended without an outcome: the person closed the page, or Studio stopped,
/// so nobody was told to try again. Also an answer whose outcome is unknown: the question takes
/// no other answer, so the conversation goes on only with this one. It gets half a minute first,
/// while its person may be trying again. The agent takes each delivery once, so sending it again
/// is safe.
async fn unfinished(
    state: &AppState,
    conversation: &conversations::Conversation,
) -> AppResult<Vec<PgRow>> {
    Ok(sqlx::query("SELECT i.* FROM intelligence_native_inputs i JOIN backend_operations o ON o.org_id=i.org_id AND o.actor_id=i.replied_by AND o.operation_id=i.reply_operation_id WHERE i.conversation_id=$1 AND i.session_id=$2 AND i.state='pending' AND o.action='agent_input' AND ((o.state='dispatching' AND o.lease_until<=now()) OR (o.state='unknown' AND o.updated_at<=now()-interval '30 seconds')) ORDER BY i.created_at LIMIT 20")
        .bind(conversation.id).bind(&conversation.session).fetch_all(&state.pool).await?)
}

/// Sends an [`unfinished`] answer and records its outcome. A failure that decides nothing
/// leaves the operation to lapse, so a later read tries again. A final one ends the question.
async fn finish_send(
    state: &AppState,
    conversation: &conversations::Conversation,
    creator: Uuid,
    row: &PgRow,
) -> AppResult<()> {
    if batch_waiting(state, row).await? {
        return Ok(());
    }
    let (replier, operation): (Uuid, String) =
        (row.get("replied_by"), row.get("reply_operation_id"));
    let Some(lease) = operations::take_over(state, conversation.org, replier, &operation).await?
    else {
        return Ok(());
    };
    let result = send_saved(state, conversation, creator, row).await;
    let decided = match &result {
        Ok(_) => true,
        Err(failure) => failure.is_final(),
    };
    if let Err(failure) = &result {
        end_if_final(state, row, failure).await?;
    }
    let result = result.map_err(|failure| failure.error);
    // Its Slack card then names the answer and who gave it.
    if result.is_ok()
        && let Err(error) =
            crate::chat::prompts::answered_outside_slack(state, conversation.id).await
    {
        tracing::warn!(conversation=%conversation.id, %error, "Slack question card not updated");
    }
    if decided {
        operations::finish(
            state,
            conversation.org,
            replier,
            &operation,
            &lease,
            &result,
        )
        .await?;
    }
    result.map(|_| ())
}

/// The state a saved answer is sent in: over the connection it was given over, never over that
/// of the person whose read sends it. An answer without a record is sent as before.
async fn given_over(
    state: &AppState,
    conversation: &conversations::Conversation,
    replier: Uuid,
    operation: &str,
) -> AppResult<AppState> {
    let recorded =
        operations::recorded_connection(state, conversation.org, replier, operation).await?;
    let Some(connection) = recorded else {
        return Ok(state.clone());
    };
    let page = AppState {
        authz: std::sync::Arc::new(state.authz.across_projects()),
        ..state.clone()
    };
    let Some(connection) = connection else {
        return Ok(page);
    };
    let project = match conversation.project {
        Some(project) => project,
        None => sqlx::query_scalar("SELECT project_id FROM agent_connections WHERE id=$1")
            .bind(connection)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::Forbidden)?,
    };
    let grant =
        agent_access::active_grant_for_chat_link(&page, connection, project, conversation.id)
            .await?;
    if grant.actor_id != replier || grant.org_id != conversation.org {
        return Err(AppError::Forbidden);
    }
    Ok(AppState {
        authz: std::sync::Arc::new(page.authz.within_project(
            grant.org_id,
            grant.project_id,
            grant.id,
        )),
        ..page
    })
}

/// Sends the answer saved in `row` with its replier's access of today. When the agent refuses it
/// because its session ended, Studio ends the session too, as for an answer given now.
async fn send_saved(
    state: &AppState,
    conversation: &conversations::Conversation,
    creator: Uuid,
    row: &PgRow,
) -> Result<Value, DispatchFailure> {
    let replier: Uuid = row.get("replied_by");
    let operation: String = row.get("reply_operation_id");
    let state = &given_over(state, conversation, replier, &operation).await?;
    let request: Value = row.get("native_request");
    let mut held = conversation.clone();
    held.reader = false;
    held.steers = false;
    let mut context = if conversation.thread.is_some() {
        // A member of the thread answered it there.
        held = conversations::authorized(state, replier, conversation.id, "comment").await?;
        input_context(state, replier, &held, false).await?
    } else if replier == creator {
        browser_context(state, replier, conversation.org, Some(conversation.id)).await?
    } else if super::super::runtime_limits::ordinary_question(conversation, &request) {
        // Another member of the shared conversation answered Chief's own question.
        held.reader = true;
        let steers = conversations::readers::steers(
            state,
            replier,
            conversation.org,
            conversation.id,
            conversation.project,
        )
        .await?;
        // Slack failed, which says nothing about the person: a later read tries again.
        if steers == Err(conversations::readers::Refusal::ChannelUnverified) {
            return Err(
                AppError::Unavailable("Slack channel members are unavailable.".into()).into(),
            );
        }
        held.steers = steers.is_ok();
        input_context(state, replier, conversation, true).await?
    } else {
        private_respondent_context(state, replier, conversation).await?
    };
    context.conversation_id = Some(conversation.id);
    let response = native_response(
        &request,
        &row.get::<String, _>("input_request_id"),
        &row.get::<Value, _>("reply_value"),
    )?;
    let result = dispatch_reply(state, &context, &held, row, &operation, &response).await;
    if matches!(
        &result,
        Err(DispatchFailure {
            error: AppError::AnswerSessionEnded,
            ..
        })
    ) {
        end_refused_session(state, &held, replier).await?;
    }
    result
}

/// The asker's private conversation as the routed teammate `actor` sees it: the conversation
/// record (loaded with the asker's authority, never shown) and `actor`'s own context. Questions
/// are captured as the asker, whose conversation it is. `NotFound` without a live route.
async fn private_routed(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    id: Uuid,
    refresh: bool,
) -> AppResult<(conversations::Conversation, ExecutionContext)> {
    let asker = outreach::private_asker(state, id, actor, project)
        .await?
        .ok_or(AppError::NotFound)?;
    let conversation = if refresh {
        let conversation = conversations::load(state, asker, id, "read").await?;
        let mut owner = browser_context(state, asker, conversation.org, Some(id)).await?;
        owner.conversation_id = Some(id);
        capture_native_inputs(state, &owner, &conversation).await?;
        conversation
    } else {
        conversations::authorized(state, asker, id, "read").await?
    };
    let context = private_respondent_context(state, actor, &conversation).await?;
    Ok((conversation, context))
}

/// Questions routed to teammate `actor` from someone else's private Chief conversation that
/// still wait for their answer: each native request alone, nothing else from the conversation.
/// An answer already given (sent or held for its batch) is not offered again.
pub(crate) async fn routed_requests(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Vec<Value>> {
    routed_requests_with(state, actor, project, id, true).await
}

/// Read persisted routed questions with live authorization, without contacting their agent.
pub(crate) async fn stored_routed_requests(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Vec<Value>> {
    routed_requests_with(state, actor, project, id, false).await
}

async fn routed_requests_with(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    id: Uuid,
    refresh: bool,
) -> AppResult<Vec<Value>> {
    let (conversation, context) = private_routed(state, actor, project, id, refresh).await?;
    let rows = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE org_id=$1 AND conversation_id=$2 AND session_id=$3 AND respondent_id=$4 AND state='pending' AND reply_operation_id IS NULL ORDER BY input_request_id")
        .bind(conversation.org).bind(id).bind(&conversation.session).bind(actor).fetch_all(&state.pool).await?;
    let mut requests = vec![];
    for row in rows {
        if input_reason(state, &context, &conversation, &row)
            .await?
            .is_none()
        {
            // The question alone: never its tool-call input.
            let request: Value = row.get("native_request");
            requests.push(json!({"requestId":request["requestId"],"kind":request["kind"],"prompt":request["prompt"],"options":request["options"],"allowFreeform":freeform_allowed(&request)}));
        }
    }
    Ok(requests)
}

/// A previously shared question and its committed answer, never the private ask's result.
/// Reuse the live route/source checks even after the input is resolved.
pub(crate) async fn routed_outcomes(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Vec<Value>> {
    let (conversation, context) = private_routed(state, actor, project, id, false).await?;
    let rows = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE org_id=$1 AND conversation_id=$2 AND session_id=$3 AND respondent_id=$4 AND reply_value IS NOT NULL ORDER BY created_at,input_request_id")
        .bind(conversation.org).bind(id).bind(&conversation.session).bind(actor).fetch_all(&state.pool).await?;
    let mut outcomes = Vec::new();
    for row in rows {
        let reason = input_reason(state, &context, &conversation, &row).await?;
        if reason.is_none() || reason == Some("This question has already been answered.") {
            outcomes.push(question_outcome(&row));
        }
    }
    Ok(outcomes)
}

fn question_outcome(row: &PgRow) -> Value {
    let request: Value = row.get("native_request");
    json!({"requestId":row.get::<String,_>("input_request_id"),"state":"answered",
        "prompt":request["prompt"],"answer":row.get::<Option<Value>,_>("reply_value"),
        "respondentId":row.get::<Uuid,_>("respondent_id"),"repliedBy":row.get::<Option<Uuid>,_>("replied_by"),
        "repliedAt":row.get::<Option<chrono::DateTime<chrono::Utc>>,_>("replied_at"),
        "deliveryState":row.get::<String,_>("state")})
}

/// One answer a teammate gives: request ID, idempotent operation ID, and the answer text.
pub(crate) struct RoutedAnswer<'a> {
    pub request_id: &'a str,
    pub operation: &'a str,
    pub answer: &'a str,
}

/// Answer questions routed to teammate `actor` from someone else's private Chief conversation,
/// Use captured questions so completed receipts remain recoverable without a running agent.
pub(crate) async fn routed_replies(
    state: &AppState,
    actor: Uuid,
    project: Uuid,
    id: Uuid,
    answers: &[RoutedAnswer<'_>],
) -> AppResult<Vec<Value>> {
    // The client is answering a persisted request. Refreshing agent history here would
    // make even a completed receipt depend on runtime availability.
    let (conversation, context) = private_routed(state, actor, project, id, false).await?;
    let mut results = Vec::new();
    for answer in answers {
        let request:Value=sqlx::query_scalar("SELECT native_request FROM intelligence_native_inputs WHERE conversation_id=$1 AND org_id=$2 AND session_id=$3 AND input_request_id=$4 AND respondent_id=$5").bind(id).bind(conversation.org).bind(&conversation.session).bind(answer.request_id).bind(actor).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
        let value = if request["options"]
            .as_array()
            .is_some_and(|options| options.iter().any(|o| o["id"] == answer.answer))
        {
            json!({"optionId":answer.answer})
        } else {
            json!({"text":answer.answer})
        };
        let reply = reply_in(
            state,
            &context,
            &conversation,
            Reply {
                input_request_id: answer.request_id.into(),
                operation_id: answer.operation.into(),
                value,
            },
        )
        .await;
        match reply {
            Ok(reply) => results.push(reply),
            Err(error @ AppError::Conflict(_)) => {
                let outcome = routed_outcomes(state, actor, project, id)
                    .await?
                    .into_iter()
                    .find(|outcome| outcome["requestId"] == answer.request_id);
                let Some(outcome) = outcome else {
                    return Err(error);
                };
                results.push(json!({"alreadyAnswered":true,"outcome":outcome}));
            }
            Err(error) => return Err(error),
        }
    }
    Ok(results)
}
