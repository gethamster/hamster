use super::*;
use sha2::{Digest, Sha256};
/// Transport reply authorship remains on the input receipt. These attributes authorize execution.
#[derive(Clone, Debug)]
pub struct ResumeIdentity {
    pub actor_id: Uuid,
    pub automation_grant_id: Option<Uuid>,
    pub invocation_id: Option<Uuid>,
    pub auth_attributes: Value,
    /// When execution resumes as the asker, the asker's own agent connection (or none), which
    /// replaces the caller's: a teammate's connection never acts in the asker's session.
    pub asker_external_grant: Option<Option<Uuid>>,
}
pub async fn resume_identity_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    input: Uuid,
    respondent: Uuid,
) -> AppResult<Option<ResumeIdentity>> {
    let row = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE id=$1")
        .bind(input)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(AppError::NotFound)?;
    let request: Value = row.get("native_request");
    let Some(id) = route_id(&request)? else {
        return Ok(None);
    };
    let route = routed(state, conn, id).await?;
    let ctx = route.context();
    let link = attached_in(conn, id, ctx.organization_id).await?;
    if link.input_id != input
        || respondent != route.respondent_id()
        || row.get::<Uuid, _>("respondent_id") != respondent
        || Some(row.get::<Uuid, _>("conversation_id")) != ctx.conversation_id
        || row.get::<String, _>("session_id") != route.session_id()
        || c::digest(&request)? != link.question_digest
        || !["pending", "submitted", "resolved"].contains(&row.get::<String, _>("state").as_str())
    {
        return Err(AppError::Forbidden);
    }
    let destination = ExecutionContext {
        audience: vec![respondent],
        ..ctx.clone()
    };
    if !presentation::snapshot_valid(state, conn, &destination, &row.get("source_snapshot")).await?
    {
        return Err(AppError::Forbidden);
    }
    let route = match route {
        // The private conversation is the asker's: the answer resumes it as the asker.
        Routed::Mcp(route) => {
            return Ok(Some(ResumeIdentity {
                actor_id: route.context.actor_id,
                automation_grant_id: None,
                invocation_id: None,
                auth_attributes: json!({}),
                asker_external_grant: Some(route.context.external_grant_id),
            }));
        }
        Routed::Slack(route, _) => route,
    };
    let actor = if route.context.automation_grant_id.is_some()
        || route.context.external_grant_id.is_some()
    {
        route.context.actor_id
    } else {
        respondent
    };
    let attributes = if let Some(grant) = route.context.automation_grant_id {
        json!({"automationGrantId":grant,"invocationId":route.invocation_id.ok_or(AppError::Forbidden)?,"initiatingActorId":route.context.initiating_actor_id})
    } else {
        json!({})
    };
    Ok(Some(ResumeIdentity {
        actor_id: actor,
        automation_grant_id: route.context.automation_grant_id,
        invocation_id: route.invocation_id,
        auth_attributes: attributes,
        // A Grok-started ask keeps its own grant when a Slack teammate's answer resumes it.
        asker_external_grant: route.context.external_grant_id.map(Some),
    }))
}
fn validate_answer(args: &Value, request: &str) -> AppResult<()> {
    let answer = c::text(args, "answer", 16000)?;
    let text = c::text(args, "text", 20000)?;
    if text.trim() != format!("answer {request}: {answer}")
        || args["textDigest"] != hex::encode(Sha256::digest(text.as_bytes()))
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
async fn require_no_uncertain_root(
    conn: &mut PgConnection,
    connection: &channels::Connection,
    channel: &str,
) -> AppResult<()> {
    let uncertain:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_events e WHERE e.org_id=$1 AND e.connection_id=$2 AND e.producer=$3 AND e.direction='outbox' AND e.kind='teammate.question' AND e.payload->>'channelId'=$4 AND (e.state='unknown' OR (e.state='leased' AND EXISTS(SELECT 1 FROM intelligence_events d WHERE d.org_id=e.org_id AND d.producer=e.producer AND d.direction='observe' AND d.kind='teammate.dispatch-authorized' AND d.operation_id='teammate.dispatch-authorized:' || e.lease_id::text))))")
            .bind(connection.organization_id).bind(connection.connection_id).bind(PRODUCER).bind(channel).fetch_one(&mut *conn).await?;
    if uncertain {
        return Err(AppError::Conflict(
            "Reconcile the original teammate question's provider receipt before replying.".into(),
        ));
    }
    Ok(())
}
pub(super) async fn lookup(state: &AppState, args: Value, transport: &Value) -> AppResult<Value> {
    let connection = channels::configured(c::id(&args, "connectionId")?)?;
    if connection.provider != "slack" || args["workspaceId"] != connection.provider_workspace {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    let rows=sqlx::query("SELECT payload FROM intelligence_events WHERE org_id=$1 AND connection_id=$2 AND producer=$3 AND direction='outbox' AND kind='teammate.question' AND state='complete' AND receipt->>'channelId'=$4 AND receipt->>'providerMessageId'=$5 LIMIT 2")
        .bind(connection.organization_id).bind(connection.connection_id).bind(PRODUCER).bind(c::text(&args,"channelId",100)?).bind(c::text(&args,"threadTs",100)?).fetch_all(&mut *tx).await?;
    if rows.is_empty() {
        // A root may already exist remotely before its accepted receipt commits locally.
        // Do not let that uncertain reply fall through and create a replacement conversation.
        require_no_uncertain_root(&mut tx, &connection, c::text(&args, "channelId", 100)?).await?;
        return Ok(json!({"matched":false}));
    }
    if rows.len() != 1 {
        return Err(AppError::Forbidden);
    }
    let id = c::id(&rows[0].get("payload"), "routeId")?;
    let route = load(&mut tx, id).await?;
    if !super::super::runtime_affinity::matches_conversation_in_tx(
        &mut tx,
        transport,
        route.context.organization_id,
        route.context.conversation_id.ok_or(AppError::Forbidden)?,
    )
    .await?
    {
        return Err(AppError::Forbidden);
    }
    authorized(state, &mut tx, id, &route).await?;
    let link = attached(&mut tx, id, &route).await?;
    tx.commit().await?;
    Ok(
        json!({"matched":true,"externalMemberId":route.external_member_id,"inputRequestId":link.input_request_id}),
    )
}
pub(super) async fn reply(state: &AppState, args: Value, transport: &Value) -> AppResult<Value> {
    let connection = channels::configured(c::id(&args, "connectionId")?)?;
    let channel = c::text(&args, "channelId", 100)?;
    let thread = c::text(&args, "threadTs", 100)?;
    if connection.provider != "slack"
        || args["workspaceId"] != connection.provider_workspace
        || args["verifiedSlackSignature"] != true
    {
        return Err(AppError::Forbidden);
    }
    // Only a confirmed root provider receipt can correlate a reply. Unknown effects never guess.
    let mut tx = state.pool.begin().await?;
    let rows=sqlx::query("SELECT id,payload FROM intelligence_events WHERE org_id=$1 AND connection_id=$2 AND producer=$3 AND kind='teammate.question' AND direction='outbox' AND state='complete' AND receipt->>'channelId'=$4 AND receipt->>'providerMessageId'=$5 LIMIT 2")
        .bind(connection.organization_id).bind(connection.connection_id).bind(PRODUCER).bind(channel).bind(thread).fetch_all(&mut *tx).await?;
    if rows.is_empty() {
        require_no_uncertain_root(&mut tx, &connection, channel).await?;
        return Ok(json!({"matched":false}));
    }
    if rows.len() != 1 {
        return Err(AppError::Forbidden);
    }
    let payload: Value = rows[0].get("payload");
    let id = c::id(&payload, "routeId")?;
    let route = load(&mut tx, id).await?;
    if !super::super::runtime_affinity::matches_conversation_in_tx(
        &mut tx,
        transport,
        route.context.organization_id,
        route.context.conversation_id.ok_or(AppError::Forbidden)?,
    )
    .await?
    {
        return Err(AppError::Forbidden);
    }
    authorized(state, &mut tx, id, &route).await?;
    let binding = verified(&mut tx, id, &route).await?;
    proof_matches(&route, &args["audienceProof"], Some(&binding.channel_id))?;
    source_valid(state, &mut tx, &route, &binding).await?;
    if args["externalMemberId"] != route.external_member_id || channel != binding.channel_id {
        return Err(AppError::Forbidden);
    }
    let link = attached(&mut tx, id, &route).await?;
    if args["inputRequestId"] != link.input_request_id {
        return Err(AppError::Forbidden);
    }
    validate_answer(&args, &link.input_request_id)?;
    // Validate current sources even for a duplicate completed reply; no stale replay disclosure.
    resume_identity_in_tx(state, &mut tx, link.input_id, route.respondent_id)
        .await?
        .ok_or(AppError::Forbidden)?;
    let message = c::text(&args, "providerMessageId", 500)?;
    let envelope = json!({"routeId":id,"inputId":link.input_id,"inputRequestId":link.input_request_id,"actorId":route.respondent_id,"conversationId":route.context.conversation_id,"sessionId":route.session_id,"text":args["text"],"textDigest":args["textDigest"],"providerWorkspace":route.workspace_id,"externalMemberId":route.external_member_id});
    let ingress = events::enqueue_in_tx(
        &mut tx,
        route.context.organization_id,
        &events::Envelope {
            resource_id: route.target_id,
            producer: PRODUCER.into(),
            operation_id: format!(
                "reply:{}",
                c::digest(&json!([connection.connection_id, message]))?
            ),
            direction: "inbox".into(),
            kind: "teammate.answer".into(),
            payload: envelope,
            connection_id: Some(connection.connection_id),
            provider_message_id: Some(message.to_owned()),
            thread_key: Some(format!("{}:{channel}:{thread}", route.workspace_id)),
            body_digest: Some(c::text(&args, "textDigest", 128)?.to_owned()),
        },
    )
    .await?;
    let ingress_id = c::id(&ingress, "id")?;
    if ingress["state"] == "complete" {
        let receipt = ingress["receipt"].clone();
        tx.commit().await?;
        return Ok(json!({"matched":true,"eventId":ingress_id,"routeId":id,"receipt":receipt}));
    }
    // A stable operation per actual provider event permits safe retries through the native ledger.
    sqlx::query("UPDATE intelligence_events SET state='unknown',updated_at=now() WHERE id=$1 AND state IN('queued','unknown')").bind(ingress_id).execute(&mut *tx).await?;
    tx.commit().await?;
    let result = presentation::channel_reply(
        state,
        route.respondent_id,
        route.context.conversation_id.ok_or(AppError::Forbidden)?,
        &link.input_request_id,
        &format!("slack-outreach-input:{ingress_id}"),
        c::text(&args, "answer", 16000)?,
    )
    .await;
    match result {
        Ok(receipt) => {
            if receipt["sessionId"] != route.session_id {
                return Err(AppError::Forbidden);
            }
            sqlx::query("UPDATE intelligence_events SET state='complete',receipt=$2,updated_at=now() WHERE id=$1 AND state='unknown'").bind(ingress_id).bind(&receipt).execute(&state.pool).await?;
            Ok(json!({"matched":true,"eventId":ingress_id,"routeId":id,"receipt":receipt}))
        }
        Err(error) => Err(error),
    }
}
