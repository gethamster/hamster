use super::*;
async fn pending(
    state: &AppState,
    conn: &mut PgConnection,
    id: Uuid,
    route: &Route,
) -> AppResult<Attached> {
    let link = attached(conn, id, route).await?;
    let row=sqlx::query("SELECT native_request,source_snapshot,state,respondent_id,session_id FROM intelligence_native_inputs WHERE id=$1 AND org_id=$2 AND conversation_id=$3 AND input_request_id=$4")
        .bind(link.input_id).bind(route.context.organization_id).bind(route.context.conversation_id).bind(&link.input_request_id).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
    if row.get::<String, _>("state") != "pending"
        || row.get::<Uuid, _>("respondent_id") != route.respondent_id
        || row.get::<String, _>("session_id") != route.session_id
        || c::digest(&row.get("native_request"))? != link.question_digest
    {
        return Err(AppError::Forbidden);
    }
    let destination = ExecutionContext {
        audience: vec![route.respondent_id],
        ..route.context.clone()
    };
    if !presentation::snapshot_valid(state, conn, &destination, &row.get("source_snapshot")).await?
    {
        return Err(AppError::Forbidden);
    }
    Ok(link)
}
pub(super) async fn claim(state: &AppState, args: Value, transport: &Value) -> AppResult<Value> {
    let connection = channels::configured(c::id(&args, "connectionId")?)?;
    if connection.provider != "slack" {
        return Err(AppError::Forbidden);
    }
    let limit = args["limit"].as_i64().unwrap_or(10);
    if !(1..=20).contains(&limit) {
        return Err(AppError::Invalid("Choose at most 20 deliveries.".into()));
    }
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT auth_revision FROM organizations WHERE id=$1 FOR UPDATE")
        .bind(connection.organization_id)
        .fetch_one(&mut *tx)
        .await?;
    let (owner, legacy) = super::super::runtime_affinity::selection(transport)?;
    let filter = super::super::runtime_affinity::conversation_selector("ac", 5, 6);
    let rows=sqlx::query(&format!("SELECT e.* FROM intelligence_events e JOIN intelligence_events r ON r.id::text=e.payload->>'routeId' AND r.org_id=e.org_id AND r.producer=e.producer AND r.direction='observe' AND r.kind='teammate.route' JOIN agent_conversations ac ON ac.id::text=r.payload->'context'->>'conversationId' AND ac.org_id=e.org_id WHERE {filter} AND e.org_id=$1 AND e.connection_id=$2 AND e.producer=$3 AND e.kind='teammate.question' AND e.direction='outbox' AND e.operation_id='teammate-question:' || (e.payload->>'routeId') AND e.state IN('queued','leased','unknown') AND e.attempts<5 AND (e.lease_until IS NULL OR e.lease_until<=now()) ORDER BY e.cursor LIMIT $4 FOR UPDATE OF e SKIP LOCKED"))
        .bind(connection.organization_id).bind(connection.connection_id).bind(PRODUCER).bind(limit).bind(owner).bind(legacy).fetch_all(&mut *tx).await?;
    let mut claims = vec![];
    for row in rows {
        let event: Uuid = row.get("id");
        let payload: Value = row.get("payload");
        let route_id = c::id(&payload, "routeId")?;
        let route = load(&mut tx, route_id).await?;
        if !super::super::runtime_affinity::matches_conversation_in_tx(
            &mut tx,
            transport,
            route.context.organization_id,
            route.context.conversation_id.ok_or(AppError::Forbidden)?,
        )
        .await?
        {
            continue;
        }
        let access = async {
            authorized(state, &mut tx, route_id, &route).await?;
            let binding = verified(&mut tx, route_id, &route).await?;
            source_valid(state, &mut tx, &route, &binding).await?;
            pending(state, &mut tx, route_id, &route).await?;
            Ok::<_, AppError>(binding)
        }
        .await;
        let binding = match access {
            Ok(binding) => binding,
            Err(AppError::Forbidden | AppError::NotFound | AppError::Conflict(_)) => {
                if row.get::<String, _>("state") == "queued" {
                    sqlx::query("UPDATE intelligence_events SET state='suppressed',receipt=jsonb_build_object('reason','route-unavailable'),updated_at=now() WHERE id=$1").bind(event).execute(&mut *tx).await?;
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        let previous_lease: Option<Uuid> = row.get("lease_id");
        let dispatched = if let Some(lease) = previous_lease {
            observation(
                &mut tx,
                connection.organization_id,
                lease,
                "teammate.dispatch-authorized",
            )
            .await?
            .is_some()
        } else {
            false
        };
        let reconcile = row.get::<String, _>("state") == "unknown" || dispatched;
        let lease = Uuid::new_v4();
        sqlx::query("UPDATE intelligence_events SET state=$2,attempts=attempts+1,lease_id=$3,lease_owner=$4,lease_until=now()+interval '120 seconds',updated_at=now() WHERE id=$1")
            .bind(event).bind(if reconcile{"unknown"}else{"leased"}).bind(lease).bind(route.context.actor_id).execute(&mut *tx).await?;
        // No prompt, text, source references or native history are returned before provider proof.
        claims.push(json!({"routeId":route_id,"eventId":event,"leaseId":lease,"connectionId":route.connection_id,"workspaceId":route.workspace_id,"channelId":binding.channel_id,"externalMemberId":route.external_member_id,"clientMessageId":event,"reconcileOnly":reconcile}));
    }
    tx.commit().await?;
    Ok(json!({"notifications":claims}))
}
pub(super) async fn authorize(state: &AppState, args: Value) -> AppResult<Value> {
    let id = c::id(&args, "routeId")?;
    let event = c::id(&args, "eventId")?;
    let lease = c::id(&args, "leaseId")?;
    let mut tx = state.pool.begin().await?;
    let route = load(&mut tx, id).await?;
    authorized(state, &mut tx, id, &route).await?;
    let binding = verified(&mut tx, id, &route).await?;
    proof_matches(&route, &args["audienceProof"], Some(&binding.channel_id))?;
    source_valid(state, &mut tx, &route, &binding).await?;
    pending(state, &mut tx, id, &route).await?;
    let row=sqlx::query("SELECT payload,state,operation_id,lease_id,lease_owner,lease_until FROM intelligence_events WHERE id=$1 AND org_id=$2 AND producer=$3 AND kind='teammate.question' AND direction='outbox' FOR UPDATE")
        .bind(event).bind(route.context.organization_id).bind(PRODUCER).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
    let payload: Value = row.get("payload");
    if row.get::<String, _>("operation_id") != format!("teammate-question:{id}")
        || c::id(&payload, "routeId")? != id
        || payload["channelId"] != binding.channel_id
        || payload["threadTs"] != Value::Null
        || row.get::<Option<Uuid>, _>("lease_id") != Some(lease)
        || row.get::<Option<Uuid>, _>("lease_owner") != Some(route.context.actor_id)
        || row
            .get::<Option<DateTime<Utc>>, _>("lease_until")
            .is_none_or(|expiry| expiry <= Utc::now())
        || !["leased", "unknown"].contains(&row.get::<String, _>("state").as_str())
    {
        return Err(AppError::Forbidden);
    }
    let link = attached(&mut tx, id, &route).await?;
    let native: Value =
        sqlx::query_scalar("SELECT native_request FROM intelligence_native_inputs WHERE id=$1")
            .bind(link.input_id)
            .fetch_one(&mut *tx)
            .await?;
    if payload != routes::question_payload(id, &binding, &link, &native)? {
        return Err(AppError::Forbidden);
    }
    record(
        &mut tx,
        route.context.organization_id,
        route.target_id,
        lease,
        "teammate.dispatch-authorized",
        json!({"routeId":id,"eventId":event,"leaseId":lease}),
    )
    .await?;
    let reconcile = row.get::<String, _>("state") == "unknown";
    tx.commit().await?;
    Ok(
        json!({"routeId":id,"eventId":event,"leaseId":lease,"workspaceId":route.workspace_id,"clientMessageId":event,"payload":payload,"reconcileOnly":reconcile}),
    )
}
fn provider_timestamp(value: &Value) -> AppResult<&str> {
    let ts = c::text(value, "providerMessageId", 100)?;
    let Some((seconds, fraction)) = ts.split_once('.') else {
        return Err(AppError::Forbidden);
    };
    if seconds.is_empty()
        || seconds.len() > 20
        || fraction.is_empty()
        || fraction.len() > 12
        || !seconds
            .bytes()
            .chain(fraction.bytes())
            .all(|c| c.is_ascii_digit())
    {
        return Err(AppError::Forbidden);
    }
    Ok(ts)
}
pub(super) async fn complete(state: &AppState, args: Value) -> AppResult<Value> {
    let id = c::id(&args, "routeId")?;
    let event = c::id(&args, "eventId")?;
    let lease = c::id(&args, "leaseId")?;
    let status = c::text(&args, "state", 20)?;
    if !["complete", "unknown", "suppressed"].contains(&status) {
        return Err(AppError::Forbidden);
    }
    let receipt = &args["receipt"];
    if receipt.as_object().is_some_and(|o| {
        o.keys().any(|key| {
            !matches!(
                key.as_str(),
                "providerMessageId" | "clientMessageId" | "channelId" | "reconciled" | "reason"
            )
        })
    }) || !receipt.is_object()
        || serde_json::to_vec(receipt).map_or(true, |v| v.len() > 4096)
    {
        return Err(AppError::Invalid(
            "Provide bounded provider receipt metadata.".into(),
        ));
    }
    let mut tx = state.pool.begin().await?;
    let route = load(&mut tx, id).await?;
    // Recording an actual accepted effect remains possible after revoke; it grants no new action.
    let row=sqlx::query("SELECT payload,state,receipt,lease_id FROM intelligence_events WHERE id=$1 AND org_id=$2 AND producer=$3 AND kind='teammate.question' AND direction='outbox' FOR UPDATE")
        .bind(event).bind(route.context.organization_id).bind(PRODUCER).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
    if c::id(&row.get("payload"), "routeId")? != id
        || row.get::<Option<Uuid>, _>("lease_id") != Some(lease)
    {
        return Err(AppError::Forbidden);
    }
    let existing: String = row.get("state");
    if ["complete", "suppressed"].contains(&existing.as_str()) {
        if existing != status || row.get::<Option<Value>, _>("receipt").as_ref() != Some(receipt) {
            return Err(AppError::Conflict(
                "The provider outcome already has a different receipt.".into(),
            ));
        }
        return Ok(json!({"routeId":id,"eventId":event,"state":status}));
    }
    if !["leased", "unknown"].contains(&existing.as_str()) {
        return Err(AppError::Forbidden);
    }
    if status == "suppressed"
        && (existing == "unknown"
            || observation(
                &mut tx,
                route.context.organization_id,
                lease,
                "teammate.dispatch-authorized",
            )
            .await?
            .is_some())
    {
        return Err(AppError::Conflict(
            "An uncertain provider effect must be reconciled, never suppressed.".into(),
        ));
    }
    if status == "complete" {
        provider_timestamp(receipt)?;
        let binding = verified(&mut tx, id, &route).await?;
        if receipt["channelId"] != binding.channel_id
            || receipt["clientMessageId"] != event.to_string()
            || observation(
                &mut tx,
                route.context.organization_id,
                lease,
                "teammate.dispatch-authorized",
            )
            .await?
            .is_none()
        {
            return Err(AppError::Forbidden);
        }
    }
    sqlx::query("UPDATE intelligence_events SET state=$2,receipt=$3,lease_until=NULL,updated_at=now() WHERE id=$1").bind(event).bind(status).bind(receipt).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"routeId":id,"eventId":event,"state":status}))
}
