use super::*;
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Prepare {
    operation_id: String,
    respondent_id: Uuid,
}
pub(super) async fn prepare(
    state: &AppState,
    ctx: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    let input: Prepare = serde_json::from_value(args.clone())
        .map_err(|_| AppError::Invalid("Provide the existing teammate and operation ID.".into()))?;
    crate::integrations::operations::validate_operation(&input.operation_id)?;
    // A private Chief conversation asks through the teammate's own agent connection: the
    // teammate gets only the question, never the conversation.
    let Some(private) = mcp::private_chief(&mut *state.pool.acquire().await?, ctx).await? else {
        return Err(AppError::Unavailable(
            "Ask a teammate from a private Chief conversation; the question reaches them through their own agent connection.".into(),
        ));
    };
    // The recipient need not read this private conversation. The route checks
    // their project access, connection and disclosed sources separately.
    mcp::prepare(
        state,
        ctx,
        &input.operation_id,
        input.respondent_id,
        c::digest(&args)?,
        private,
    )
    .await
}
pub(super) async fn cancel(
    state: &AppState,
    ctx: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    c::operation(&args)?;
    let id = c::id(&args, "routeId")?;
    let mut tx = state.pool.begin().await?;
    let route = mcp::load(&mut tx, id).await?.ok_or(AppError::NotFound)?;
    let asker = route.context.actor_id;
    let target = route.conversation_id;
    // Only the asker cancels a question from their private conversation.
    if route.context.organization_id != ctx.organization_id || ctx.actor_id != asker {
        return Err(AppError::Forbidden);
    }
    state
        .authz
        .check_in_tx(&mut tx, asker, ctx.organization_id, target, "comment")
        .await?;
    if observation(&mut tx, ctx.organization_id, id, "teammate.cancelled")
        .await?
        .is_none()
    {
        record(
            &mut tx,
            ctx.organization_id,
            target,
            id,
            "teammate.cancelled",
            json!({"routeId":id,"actorId":ctx.actor_id}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(json!({"routeId":id,"cancelled":true}))
}
/// A routed question's respondent. The question comes from a private Chief conversation the
/// respondent may not otherwise read.
pub struct RoutedRespondent {
    pub actor_id: Uuid,
}
/// Called with the authoritative committed native event, before projecting a routed question.
pub async fn respondent_for_request(
    state: &AppState,
    conversation: &Conversation,
    request: &Value,
    event: &Value,
) -> AppResult<Option<RoutedRespondent>> {
    let Some(id) = route_id(request)? else {
        return Ok(None);
    };
    if request["kind"] != "question" || request["action"]["toolName"] != "ask_question" {
        return Err(AppError::Forbidden);
    }
    let event_id = c::text(&event["meta"], "id", 256)?;
    let request_id = c::text(request, "requestId", 512)?;
    let mut tx = state.pool.begin().await?;
    let route = routed(state, &mut tx, id).await?;
    let ctx = &route.context;
    if ctx.organization_id != conversation.org
        || ctx.conversation_id != Some(conversation.id)
        || conversation.session.as_deref() != Some(route.session_id.as_str())
    {
        return Err(AppError::Forbidden);
    }
    let proof:Option<Value>=sqlx::query_scalar("SELECT context FROM intelligence_events WHERE org_id=$1 AND resource_id=$2 AND producer='system-agent:committed-runtime' AND direction='observe' AND kind='input.requested' AND operation_id=$3 AND state='complete'")
        .bind(conversation.org).bind(conversation.id).bind(event_id).fetch_optional(&mut *tx).await?;
    if let Some(proof) = proof
        && (proof["authority"] != "emitting-step"
            || proof["scope"]["actorId"] != ctx.actor_id.to_string()
            || proof["scope"]["sessionId"] != route.session_id
            || !proof["inputRequestIds"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|v| v == request_id)))
    {
        return Err(AppError::Forbidden);
    }
    // Without that proof: Chief runs as a workspace minion and cannot deliver its
    // committed-runtime proof (broker authority stays outside sandboxes). For a private Chief
    // conversation's route, nothing else stands in for it: the only authority is the live route
    // (`routed` above: the asker owns this private conversation and session, and the teammate
    // may read the project and the question's sources) and the committed `input.requested`
    // that `capture_native_inputs` read from this session as its owner. What this gives up is
    // the agent's attestation of which turn and author emitted the question, so any turn in the
    // asker's session that names a live route reaches the teammate, including one steered by
    // injected tool output. Security review: see PR #625.
    if let Some(old) = observation(&mut tx, conversation.org, id, "teammate.attached").await?
        && (old["inputRequestId"] != request_id
            || old["inputEventId"] != event_id
            || old["questionDigest"] != c::digest(request)?)
    {
        return Err(AppError::Conflict(
            "This teammate route already owns a different native question.".into(),
        ));
    }
    tx.commit().await?;
    Ok(Some(RoutedRespondent {
        actor_id: route.respondent_id,
    }))
}
/// Insert the immutable native-input correlation in the caller's transaction.
pub async fn attach_input_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    input: Uuid,
) -> AppResult<()> {
    let row = sqlx::query("SELECT * FROM intelligence_native_inputs WHERE id=$1")
        .bind(input)
        .fetch_one(&mut *conn)
        .await?;
    let request: Value = row.get("native_request");
    let Some(id) = route_id(&request)? else {
        return Ok(());
    };
    let routed = routed(state, conn, id).await?;
    let ctx = &routed.context;
    if row.get::<Uuid, _>("respondent_id") != routed.respondent_id
        || Some(row.get::<Uuid, _>("conversation_id")) != ctx.conversation_id
        || row.get::<String, _>("session_id") != routed.session_id
        || row.get::<String, _>("state") != "pending"
        || request["kind"] != "question"
        || request["action"]["toolName"] != "ask_question"
    {
        return Err(AppError::Forbidden);
    }
    let attached = Attached {
        route_id: id,
        input_id: input,
        input_request_id: row.get("input_request_id"),
        input_event_id: row.get("input_event_id"),
        question_digest: c::digest(&request)?,
    };
    record(
        conn,
        ctx.organization_id,
        routed.conversation_id,
        id,
        "teammate.attached",
        serde_json::to_value(&attached).map_err(anyhow::Error::from)?,
    )
    .await?;
    // The teammate reads the question from their own agent connection.
    Ok(())
}

/// Whether a native request names a private Chief conversation's teammate route.
pub async fn names_private_route(conn: &mut PgConnection, request: &Value) -> AppResult<bool> {
    Ok(private_asker_grant(conn, request).await?.is_some())
}
/// Whether a native request names any teammate route, without a query.
pub fn names_route(request: &Value) -> bool {
    request["action"]["input"].get("teammateRouteId").is_some()
}
/// For a request naming a private Chief route: the asker's own agent connection (or none),
/// which every answer in its batch resumes the asker's session with.
pub async fn private_asker_grant(
    conn: &mut PgConnection,
    request: &Value,
) -> AppResult<Option<Option<Uuid>>> {
    let Some(id) = route_id(request)? else {
        return Ok(None);
    };
    Ok(mcp::load(conn, id)
        .await?
        .map(|route| route.context.external_grant_id))
}
/// Whether native input `input` is a question from a private Chief conversation, attached to
/// its live teammate route. Such a route stands in for the respondent's access to the
/// conversation: the asker shared this one question, and the respondent reads nothing else.
pub async fn private_route_live_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    input: Uuid,
) -> AppResult<bool> {
    let row = sqlx::query("SELECT native_request,respondent_id,conversation_id,session_id FROM intelligence_native_inputs WHERE id=$1")
        .bind(input)
        .fetch_one(&mut *conn)
        .await?;
    let request: Value = row.get("native_request");
    let Some(id) = route_id(&request)? else {
        return Ok(false);
    };
    let Some(route) = mcp::load(conn, id).await? else {
        return Ok(false);
    };
    match mcp::authorized(state, conn, id, &route).await {
        Ok(()) => {}
        Err(AppError::Forbidden | AppError::NotFound | AppError::Unavailable(_)) => {
            return Ok(false);
        }
        Err(error) => return Err(error),
    }
    let Some(link) = observation(conn, route.context.organization_id, id, "teammate.attached")
        .await?
        .and_then(|value| serde_json::from_value::<Attached>(value).ok())
    else {
        return Ok(false);
    };
    Ok(link.input_id == input
        && link.question_digest == c::digest(&request)?
        && row.get::<Uuid, _>("respondent_id") == route.respondent_id
        && row.get::<Uuid, _>("conversation_id") == route.conversation_id
        && row.get::<String, _>("session_id") == route.session_id)
}
