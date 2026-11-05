use super::*;
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Prepare {
    operation_id: String,
    respondent_id: Uuid,
    connection_id: Option<Uuid>,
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
    let private = mcp::private_chief(&mut *state.pool.acquire().await?, ctx).await?;
    if let Some(private) = private {
        if !ctx.audience.contains(&input.respondent_id) {
            return Err(AppError::Forbidden);
        }
        if input.connection_id.is_some() {
            return Err(AppError::Invalid(
                "A private Chief ask reaches the teammate through their agent connection; omit connectionId.".into(),
            ));
        }
        return mcp::prepare(
            state,
            ctx,
            &input.operation_id,
            input.respondent_id,
            c::digest(&args)?,
            private,
        )
        .await;
    }
    // ponytail: Slack outreach from an MCP-started ask stays closed; private asks use the bot route above.
    if ctx.external_grant_id.is_some() && input.respondent_id != ctx.actor_id {
        return Err(AppError::Forbidden);
    }
    let conversation = ctx.conversation_id.ok_or(AppError::Invalid(
        "Use the existing work conversation.".into(),
    ))?;
    let target = ctx
        .resource_id
        .ok_or(AppError::Invalid("Select existing shared work.".into()))?;
    let mut tx = state.pool.begin().await?;
    c::authorize(state, &mut tx, ctx, target, "execute").await?;
    if !ctx.audience.contains(&input.respondent_id) {
        return Err(AppError::Forbidden);
    }
    let operation = format!(
        "prepare:{}",
        c::digest(&json!([ctx.actor_id, input.operation_id]))?
    );
    let request_hash = c::digest(&args)?;
    if let Some(row)=sqlx::query("SELECT id,payload FROM intelligence_events WHERE org_id=$1 AND producer=$2 AND operation_id=$3 AND direction='observe' AND kind='teammate.route'").bind(ctx.organization_id).bind(PRODUCER).bind(&operation).fetch_optional(&mut *tx).await? {
        let route:Route=serde_json::from_value(row.get("payload")).map_err(|_|AppError::Forbidden)?;
        if route.request_hash!=request_hash || route.context.conversation_id!=Some(conversation) || route.target_id!=target || route.context.actor_id!=ctx.actor_id {return Err(AppError::Conflict("This outreach operation already identifies a different question route.".into()))}
        let id:Uuid=row.get("id");authorized(state,&mut tx,id,&route).await?;tx.commit().await?;return Ok(metadata(id,&route));
    }
    for resource in [target, conversation] {
        state
            .authz
            .check_in_tx(
                &mut tx,
                input.respondent_id,
                ctx.organization_id,
                resource,
                "comment",
            )
            .await?;
        state
            .authz
            .check_in_tx(
                &mut tx,
                input.respondent_id,
                ctx.organization_id,
                resource,
                "read",
            )
            .await?;
    }
    let (session,version):(String,i64)=sqlx::query_as("SELECT c.harness_session_id,r.version FROM agent_conversations c JOIN resources r ON r.id=$2 AND r.org_id=c.org_id WHERE c.id=$1 AND c.org_id=$3 AND c.application_id='system-agent' AND c.harness_session_id IS NOT NULL AND c.thread_id=$2")
        .bind(conversation).bind(target).bind(ctx.organization_id).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
    let rows=sqlx::query("SELECT id,connection_id,provider_workspace,external_member_id,resource_id FROM intelligence_channel_bindings WHERE org_id=$1 AND actor_id=$2 AND provider='slack' AND revoked_at IS NULL AND ($3::uuid IS NULL OR connection_id=$3) ORDER BY id LIMIT 21")
        .bind(ctx.organization_id).bind(input.respondent_id).bind(input.connection_id).fetch_all(&mut *tx).await?;
    let mut choices = vec![];
    for row in rows {
        let connection: Uuid = row.get("connection_id");
        let config = match channels::configured(connection) {
            Ok(c) => c,
            Err(AppError::Forbidden | AppError::Unavailable(_)) => continue,
            Err(error) => return Err(error),
        };
        if config.organization_id != ctx.organization_id
            || config.provider != "slack"
            || config.provider_workspace != row.get::<String, _>("provider_workspace")
            || config.resource_id != row.get::<Uuid, _>("resource_id")
        {
            continue;
        }
        let inside:bool=sqlx::query_scalar("WITH RECURSIVE scope AS (SELECT id,parent_id,1 AS depth FROM resources WHERE id=$1 AND org_id=$2 UNION ALL SELECT r.id,r.parent_id,s.depth+1 FROM resources r JOIN scope s ON r.id=s.parent_id AND r.org_id=$2 WHERE s.depth<128) SELECT EXISTS(SELECT 1 FROM scope WHERE id=$3)")
            .bind(target).bind(ctx.organization_id).bind(config.resource_id).fetch_one(&mut *tx).await?;
        if inside {
            choices.push((row, config));
        }
    }
    if choices.len() != 1 {
        return Err(AppError::Unavailable(
            "Choose one configured Slack connection for this existing teammate.".into(),
        ));
    }
    let (binding, config) = choices.remove(0);
    let mut expires = Utc::now() + chrono::Duration::hours(24);
    let invocation = if let Some(grant) = ctx.automation_grant_id {
        let row=sqlx::query("SELECT id,target_id,action,deadline FROM intelligence_invocations WHERE org_id=$1 AND grant_id=$2 AND actor_id=$3 AND work_ref->>'conversationId'=$4 AND state='running' ORDER BY created_at DESC LIMIT 1")
            .bind(ctx.organization_id).bind(grant).bind(ctx.actor_id).bind(conversation.to_string()).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
        c::grant_authorized(
            state,
            &mut tx,
            ctx,
            grant,
            row.get("target_id"),
            &row.get::<String, _>("action"),
        )
        .await?;
        expires = expires.min(row.get("deadline"));
        Some(row.get("id"))
    } else {
        None
    };
    let route = Route {
        context: ctx.clone(),
        request_hash,
        session_id: session,
        target_id: target,
        target_version: version,
        respondent_id: input.respondent_id,
        binding_id: binding.get("id"),
        connection_id: config.connection_id,
        workspace_id: config.provider_workspace,
        external_member_id: binding.get("external_member_id"),
        expires_at: expires,
        invocation_id: invocation,
    };
    let event = events::enqueue_in_tx(
        &mut tx,
        ctx.organization_id,
        &events::Envelope {
            resource_id: target,
            producer: PRODUCER.into(),
            operation_id: operation,
            direction: "observe".into(),
            kind: "teammate.route".into(),
            payload: serde_json::to_value(&route).map_err(anyhow::Error::from)?,
            connection_id: None,
            provider_message_id: None,
            thread_key: None,
            body_digest: None,
        },
    )
    .await?;
    let id = c::id(&event, "id")?;
    authorized(state, &mut tx, id, &route).await?;
    tx.commit().await?;
    Ok(metadata(id, &route))
}
fn metadata(id: Uuid, route: &Route) -> Value {
    json!({"routeId":id,"connectionId":route.connection_id,"workspaceId":route.workspace_id,"externalMemberId":route.external_member_id,"expiresAt":route.expires_at,"verified":false})
}
pub(super) async fn bind(state: &AppState, args: Value) -> AppResult<Value> {
    let id = c::id(&args, "routeId")?;
    let mut tx = state.pool.begin().await?;
    let route = load(&mut tx, id).await?;
    scope_matches(&route, &args["scope"])?;
    authorized(state, &mut tx, id, &route).await?;
    let channel = proof_matches(&route, &args["audienceProof"], None)?;
    let destination = ExecutionContext {
        audience: vec![route.respondent_id],
        ..route.context.clone()
    };
    let snapshot = presentation::capture_source_snapshot(
        state,
        &mut tx,
        &destination,
        &json!({"targetId":route.target_id}),
    )
    .await?;
    let binding = Verified {
        route_id: id,
        channel_id: channel,
        workspace_id: route.workspace_id.clone(),
        external_member_id: route.external_member_id.clone(),
        source_snapshot: snapshot,
    };
    record(
        &mut tx,
        route.context.organization_id,
        route.target_id,
        id,
        "teammate.verified",
        serde_json::to_value(&binding).map_err(anyhow::Error::from)?,
    )
    .await?;
    tx.commit().await?;
    Ok(json!({"routeId":id,"verified":true}))
}
pub(super) async fn cancel(
    state: &AppState,
    ctx: &ExecutionContext,
    args: Value,
) -> AppResult<Value> {
    c::operation(&args)?;
    let id = c::id(&args, "routeId")?;
    let mut tx = state.pool.begin().await?;
    let private = mcp::load(&mut tx, id).await?;
    let (route_org, asker, respondent, target) = match &private {
        Some(route) => (
            route.context.organization_id,
            route.context.actor_id,
            route.respondent_id,
            route.conversation_id,
        ),
        None => {
            let route = load(&mut tx, id).await?;
            (
                route.context.organization_id,
                route.context.actor_id,
                route.respondent_id,
                route.target_id,
            )
        }
    };
    if route_org != ctx.organization_id || ![asker, respondent].contains(&ctx.actor_id) {
        return Err(AppError::Forbidden);
    }
    if private.is_some() {
        // Only the asker cancels a question from their private conversation.
        if ctx.actor_id != asker {
            return Err(AppError::Forbidden);
        }
        state
            .authz
            .check_in_tx(&mut tx, asker, ctx.organization_id, target, "comment")
            .await?;
    } else {
        c::authorize(state, &mut tx, ctx, target, "comment").await?;
    }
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
    // Already-dispatched/unknown outcomes retain their truthful receipt; only unsent rows suppress.
    sqlx::query("UPDATE intelligence_events SET state='suppressed',receipt=jsonb_build_object('cancelled',true),updated_at=now() WHERE org_id=$1 AND producer=$2 AND direction='outbox' AND kind='teammate.question' AND payload->>'routeId'=$3 AND state='queued'")
        .bind(ctx.organization_id).bind(PRODUCER).bind(id.to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"routeId":id,"cancelled":true}))
}
/// A routed question's respondent, and whether the question comes from a private Chief
/// conversation the respondent may not otherwise read.
pub struct RoutedRespondent {
    pub actor_id: Uuid,
    pub private: bool,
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
    let ctx = route.context();
    if ctx.organization_id != conversation.org
        || ctx.conversation_id != Some(conversation.id)
        || conversation.session.as_deref() != Some(route.session_id())
    {
        return Err(AppError::Forbidden);
    }
    let proof:Option<Value>=sqlx::query_scalar("SELECT context FROM intelligence_events WHERE org_id=$1 AND resource_id=$2 AND producer='system-agent:committed-runtime' AND direction='observe' AND kind='input.requested' AND operation_id=$3 AND state='complete'")
        .bind(conversation.org).bind(conversation.id).bind(event_id).fetch_optional(&mut *tx).await?;
    match (proof, &route) {
        (Some(proof), _) => {
            if proof["authority"] != "emitting-step"
                || proof["scope"]["actorId"] != ctx.actor_id.to_string()
                || proof["scope"]["sessionId"] != route.session_id()
                || !proof["inputRequestIds"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|v| v == request_id))
            {
                return Err(AppError::Forbidden);
            }
        }
        // Chief runs as a workspace minion and cannot deliver its committed-runtime proof
        // (broker authority stays outside sandboxes). For a private Chief conversation's route,
        // nothing else stands in for it: the only authority is the live route (`routed`
        // above: the asker owns this private conversation and session, and the teammate may
        // read the project and the question's sources) and the committed `input.requested`
        // that `capture_native_inputs` read from this session as its owner. What this gives
        // up is the agent's attestation of which turn and author emitted the question, so any
        // turn in the asker's session that names a live route reaches the teammate, including
        // one steered by injected tool output. Security review: see PR #625.
        (None, Routed::Mcp(_)) => {}
        (None, Routed::Slack(..)) => return Err(AppError::Forbidden),
    }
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
        actor_id: route.respondent_id(),
        private: matches!(route, Routed::Mcp(_)),
    }))
}
/// Insert the immutable native-input correlation and question envelope in the caller's transaction.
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
    let ctx = routed.context();
    if row.get::<Uuid, _>("respondent_id") != routed.respondent_id()
        || Some(row.get::<Uuid, _>("conversation_id")) != ctx.conversation_id
        || row.get::<String, _>("session_id") != routed.session_id()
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
        routed.target_id(),
        id,
        "teammate.attached",
        serde_json::to_value(&attached).map_err(anyhow::Error::from)?,
    )
    .await?;
    // A private route's teammate reads the question from their own agent connection.
    let Routed::Slack(route, binding) = routed else {
        return Ok(());
    };
    let payload = question_payload(id, &binding, &attached, &request)?;
    events::enqueue_in_tx(
        conn,
        route.context.organization_id,
        &events::Envelope {
            resource_id: route.target_id,
            producer: PRODUCER.into(),
            operation_id: format!("teammate-question:{id}"),
            direction: "outbox".into(),
            kind: "teammate.question".into(),
            payload: payload.clone(),
            connection_id: Some(route.connection_id),
            provider_message_id: None,
            thread_key: Some(format!(
                "{}:{}:{}",
                route.workspace_id, binding.channel_id, id
            )),
            body_digest: Some(c::digest(&payload)?),
        },
    )
    .await?;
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
pub(super) fn question_payload(
    id: Uuid,
    binding: &Verified,
    attached: &Attached,
    request: &Value,
) -> AppResult<Value> {
    let prompt = c::text(request, "prompt", 16000)?;
    let options = request["options"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|option| {
            format!(
                "{}: {}",
                option["id"].as_str().unwrap_or(""),
                option["label"].as_str().unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let text = format!(
        "{prompt}\n{options}\nReply with `answer {}: your answer or option ID`.",
        attached.input_request_id
    );
    if text.len() > 32000 {
        return Err(AppError::Invalid(
            "The teammate question is too long.".into(),
        ));
    }
    Ok(
        json!({"routeId":id,"provider":"slack","channelId":binding.channel_id,"threadTs":null,"text":text}),
    )
}
