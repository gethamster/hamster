//! Teammate questions from a private Chief conversation, answered from the teammate's own
//! agent connection (System MCP). The conversation stays private: the teammate reads and
//! answers only the routed question. Authority comes from this route and the native input it
//! is attached to, never from a grant on the conversation, so no organization-wide
//! authorization revision changes when Chief asks a teammate.
use super::*;

pub(super) const ROUTE: &str = "teammate.mcp-route";
const LIFETIME_HOURS: i64 = 24;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct McpRoute {
    pub(super) context: ExecutionContext,
    request_hash: String,
    pub(super) session_id: String,
    pub(super) conversation_id: Uuid,
    pub(super) project_id: Uuid,
    pub(super) respondent_id: Uuid,
    source_snapshot: Value,
    expires_at: DateTime<Utc>,
}

/// The private Chief conversation `ctx` runs in, created by `ctx`'s actor: its session and
/// project. `None` for thread conversations, which have no teammate route.
pub(super) async fn private_chief(
    conn: &mut PgConnection,
    ctx: &ExecutionContext,
) -> AppResult<Option<(String, Uuid)>> {
    let Some(conversation) = ctx.conversation_id else {
        return Ok(None);
    };
    Ok(sqlx::query_as("SELECT harness_session_id,project_id FROM agent_conversations WHERE id=$1 AND org_id=$2 AND creator_id=$3 AND thread_id IS NULL AND application_id='system-agent' AND harness_session_id IS NOT NULL AND project_id IS NOT NULL")
        .bind(conversation).bind(ctx.organization_id).bind(ctx.actor_id).fetch_optional(&mut *conn).await?)
}

pub(super) async fn prepare(
    state: &AppState,
    ctx: &ExecutionContext,
    operation_id: &str,
    respondent: Uuid,
    request_hash: String,
    (session, project): (String, Uuid),
) -> AppResult<Value> {
    if respondent == ctx.actor_id {
        return Err(AppError::Invalid(
            "Ask the person directly; teammate outreach is for someone else.".into(),
        ));
    }
    let conversation = ctx.conversation_id.ok_or(AppError::Forbidden)?;
    let operation = format!(
        "mcp-prepare:{}",
        c::digest(&json!([ctx.actor_id, operation_id]))?
    );
    let mut tx = state.pool.begin().await?;
    if let Some(row)=sqlx::query("SELECT id,payload FROM intelligence_events WHERE org_id=$1 AND producer=$2 AND operation_id=$3 AND direction='observe' AND kind=$4").bind(ctx.organization_id).bind(PRODUCER).bind(&operation).bind(ROUTE).fetch_optional(&mut *tx).await? {
        let route: McpRoute = serde_json::from_value(row.get("payload")).map_err(|_| AppError::Forbidden)?;
        if route.request_hash != request_hash || route.conversation_id != conversation || route.context.actor_id != ctx.actor_id {
            return Err(AppError::Conflict("This outreach operation already identifies a different question route.".into()));
        }
        let id: Uuid = row.get("id");
        authorized(state, &mut tx, id, &route).await?;
        let notified = notified(&mut tx, &route).await?;
        tx.commit().await?;
        return Ok(metadata(id, &route, notified));
    }
    // Only sources the teammate may read can stand behind the question.
    let destination = ExecutionContext {
        audience: vec![respondent],
        ..ctx.clone()
    };
    let snapshot =
        presentation::capture_source_snapshot(state, &mut tx, &destination, &json!({})).await?;
    let route = McpRoute {
        context: ctx.clone(),
        request_hash,
        session_id: session,
        conversation_id: conversation,
        project_id: project,
        respondent_id: respondent,
        source_snapshot: snapshot,
        expires_at: Utc::now() + chrono::Duration::hours(LIFETIME_HOURS),
    };
    let event = events::enqueue_in_tx(
        &mut tx,
        ctx.organization_id,
        &events::Envelope {
            resource_id: conversation,
            producer: PRODUCER.into(),
            operation_id: operation,
            direction: "observe".into(),
            kind: ROUTE.into(),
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
    let notified = notified(&mut tx, &route).await?;
    tx.commit().await?;
    Ok(metadata(id, &route, notified))
}

/// Whether the teammate's bot is alerted to the question: one of their live connections that
/// covers the project has a `discovery.updated` webhook or subscription that observes this ask
/// (every covered project, this project by name, or this ask in the connection's home project).
/// A chat app's direct-message subscription is left out: it prompts only for items its member
/// can answer from their own events, so the asker is still told to reach the teammate.
pub(super) async fn notified(conn: &mut PgConnection, route: &McpRoute) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM mcp_event_subscriptions s JOIN agent_connections c ON c.id=s.grant_id WHERE c.actor_id=$1 AND c.org_id=$2 AND agent_connection_covers(c.id,$3) AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL AND EXISTS(SELECT 1 FROM projects home WHERE home.id=c.project_id AND home.archived_at IS NULL) AND s.event='discovery.updated' AND s.origin<>'chat' AND (s.arguments->>'invocationId' IS NULL OR s.arguments->>'invocationId'=$4) AND CASE WHEN s.arguments->>'project' IS NOT NULL THEN s.arguments->>'project'=$3::text ELSE s.arguments->>'invocationId' IS NULL OR c.project_id=$3 END AND (s.expires_at IS NULL OR s.expires_at>now()))")
        .bind(route.respondent_id).bind(route.context.organization_id).bind(route.project_id).bind(route.conversation_id.to_string()).fetch_one(&mut *conn).await?)
}

pub(super) async fn connected(conn: &mut PgConnection, route: &McpRoute) -> AppResult<bool> {
    // Incident hand-off, Studio Web, and standalone webhook connections are Studio's, not an
    // interactive bot of the teammate's.
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_connections c JOIN users u ON u.id=c.actor_id WHERE c.actor_id=$1 AND c.org_id=$2 AND agent_connection_covers(c.id,$3) AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL AND u.active AND c.client_id NOT IN ($4,$5,$6))")
        .bind(route.respondent_id).bind(route.context.organization_id).bind(route.project_id).bind(crate::signal_discovery::HANDOFF_CLIENT).bind(crate::agent_access::WEB_CLIENT).bind(crate::agent_access::WEBHOOK_CLIENT).fetch_one(&mut *conn).await?)
}

fn metadata(id: Uuid, route: &McpRoute, notified: bool) -> Value {
    let mut metadata = json!({"routeId":id,"respondentId":route.respondent_id,"destination":"agent-connection","expiresAt":route.expires_at,"verified":true,"notified":notified});
    if !notified {
        // The route works, but nothing alerts the teammate: the asker must know to tell them.
        metadata["tellPerson"] = json!(concat!(
            "Your teammate's bot is connected but does not get ",
            studio_core::product_name!(),
            " updates, so it will not alert them. Ask them to check their bot for your question, or ask them directly."
        ));
    }
    metadata
}

pub(super) async fn load(conn: &mut PgConnection, id: Uuid) -> AppResult<Option<McpRoute>> {
    let payload: Option<Value> = sqlx::query_scalar("SELECT payload FROM intelligence_events WHERE id=$1 AND producer=$2 AND direction='observe' AND kind=$3")
        .bind(id).bind(PRODUCER).bind(ROUTE).fetch_optional(&mut *conn).await?;
    payload
        .map(|payload| serde_json::from_value(payload).map_err(|_| AppError::Forbidden))
        .transpose()
}

/// The route is live: unexpired and not cancelled; the asker still owns the private
/// conversation and its session; the teammate still reads the project and holds a live agent
/// connection there; and the question's sources stay readable by the teammate alone.
pub(super) async fn authorized(
    state: &AppState,
    conn: &mut PgConnection,
    id: Uuid,
    route: &McpRoute,
) -> AppResult<()> {
    let ctx = &route.context;
    let org = ctx.organization_id;
    if route.expires_at <= Utc::now()
        || observation(conn, org, id, "teammate.cancelled")
            .await?
            .is_some()
    {
        return Err(AppError::Forbidden);
    }
    let session: Option<Option<String>> = sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1 AND org_id=$2 AND creator_id=$3 AND project_id=$4 AND thread_id IS NULL AND application_id='system-agent'")
        .bind(route.conversation_id).bind(org).bind(ctx.actor_id).bind(route.project_id).fetch_optional(&mut *conn).await?;
    if session.flatten().as_deref() != Some(route.session_id.as_str()) {
        return Err(AppError::Forbidden);
    }
    state
        .authz
        .check_in_tx(conn, ctx.actor_id, org, route.conversation_id, "comment")
        .await?;
    state
        .authz
        .check_in_tx(conn, route.respondent_id, org, route.project_id, "read")
        .await?;
    let connected = connected(conn, route).await?;
    if !connected {
        return Err(AppError::Unavailable(
            "Your teammate has no bot connected to this project, so they cannot receive this question. Ask them to connect one (such as Grok) to the project, or ask them directly.".into(),
        ));
    }
    if let Some(grant) = ctx.external_grant_id {
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_connections c JOIN users u ON u.id=c.actor_id WHERE c.id=$1 AND c.actor_id=$2 AND c.org_id=$3 AND agent_connection_covers(c.id,$4) AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL AND u.active)")
            .bind(grant).bind(ctx.actor_id).bind(org).bind(route.project_id).fetch_one(&mut *conn).await?;
        if !valid {
            return Err(AppError::Forbidden);
        }
    }
    let destination = ExecutionContext {
        audience: vec![route.respondent_id],
        ..ctx.clone()
    };
    if !presentation::snapshot_valid(state, conn, &destination, &route.source_snapshot).await? {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

/// The asker of the private conversation `conversation` when `respondent` holds a live route
/// on it in `project`; `None` otherwise, so the teammate learns nothing about other asks.
pub async fn asker(
    state: &AppState,
    conversation: Uuid,
    respondent: Uuid,
    project: Uuid,
) -> AppResult<Option<Uuid>> {
    let mut tx = state.pool.begin().await?;
    // Unexpired, uncancelled routes only, so lapsed ones never hide a live one.
    let rows = sqlx::query("SELECT r.id,r.payload FROM intelligence_events r WHERE r.resource_id=$1 AND r.producer=$2 AND r.direction='observe' AND r.kind=$3 AND r.payload->>'respondentId'=$4 AND (r.payload->>'expiresAt')::timestamptz>now() AND NOT EXISTS(SELECT 1 FROM intelligence_events x WHERE x.org_id=r.org_id AND x.producer=r.producer AND x.direction='observe' AND x.kind='teammate.cancelled' AND x.operation_id='teammate.cancelled:'||r.id::text) ORDER BY r.created_at DESC LIMIT 20")
        .bind(conversation).bind(PRODUCER).bind(ROUTE).bind(respondent.to_string()).fetch_all(&mut *tx).await?;
    for row in rows {
        let Ok(route) = serde_json::from_value::<McpRoute>(row.get("payload")) else {
            continue;
        };
        if route.project_id != project {
            continue;
        }
        match authorized(state, &mut tx, row.get("id"), &route).await {
            Ok(()) => {
                tx.commit().await?;
                return Ok(Some(route.context.actor_id));
            }
            Err(AppError::Forbidden | AppError::NotFound | AppError::Unavailable(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}
