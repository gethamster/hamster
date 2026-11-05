//! Proactive teammate questions reuse the original native input and session.
//! Provider destinations are server-selected; actual DM evidence gates every body projection.
use super::{ExecutionContext, channels, coordination as c, events, presentation};
use crate::{
    AppState,
    error::{AppError, AppResult},
    integrations::conversations::Conversation,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;
mod delivery;
mod mcp;
#[cfg(test)]
mod mcp_smoke;
mod reply;
mod routes;
#[cfg(test)]
mod smoke;
pub use mcp::asker as private_asker;
pub use reply::resume_identity_in_tx;
pub use routes::{
    RoutedRespondent, attach_input_in_tx, names_private_route, names_route, private_asker_grant,
    private_route_live_in_tx, respondent_for_request,
};

/// A live route of either kind: a Slack DM to the teammate, or the teammate's own agent
/// connection for a question from a private Chief conversation.
enum Routed {
    Slack(Route, Verified),
    Mcp(mcp::McpRoute),
}
impl Routed {
    fn context(&self) -> &ExecutionContext {
        match self {
            Self::Slack(route, _) => &route.context,
            Self::Mcp(route) => &route.context,
        }
    }
    fn session_id(&self) -> &str {
        match self {
            Self::Slack(route, _) => &route.session_id,
            Self::Mcp(route) => &route.session_id,
        }
    }
    fn respondent_id(&self) -> Uuid {
        match self {
            Self::Slack(route, _) => route.respondent_id,
            Self::Mcp(route) => route.respondent_id,
        }
    }
    /// The resource the route's observations are recorded on.
    fn target_id(&self) -> Uuid {
        match self {
            Self::Slack(route, _) => route.target_id,
            Self::Mcp(route) => route.conversation_id,
        }
    }
}
/// Load a route and check its live authority and source ceiling.
async fn routed(state: &AppState, conn: &mut PgConnection, id: Uuid) -> AppResult<Routed> {
    if let Some(route) = mcp::load(conn, id).await? {
        mcp::authorized(state, conn, id, &route).await?;
        return Ok(Routed::Mcp(route));
    }
    let route = load(conn, id).await?;
    authorized(state, conn, id, &route).await?;
    let binding = verified(conn, id, &route).await?;
    source_valid(state, conn, &route, &binding).await?;
    Ok(Routed::Slack(route, binding))
}
/// The native question's teammate route ID, when it has one.
fn route_id(request: &Value) -> AppResult<Option<Uuid>> {
    request["action"]["input"]
        .get("teammateRouteId")
        .map(|id| {
            id.as_str()
                .and_then(|s| s.parse().ok())
                .ok_or(AppError::Forbidden)
        })
        .transpose()
}
const PRODUCER: &str = "studio:teammate-outreach";

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Route {
    context: ExecutionContext,
    request_hash: String,
    session_id: String,
    target_id: Uuid,
    target_version: i64,
    respondent_id: Uuid,
    binding_id: Uuid,
    connection_id: Uuid,
    workspace_id: String,
    external_member_id: String,
    expires_at: DateTime<Utc>,
    invocation_id: Option<Uuid>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Verified {
    route_id: Uuid,
    channel_id: String,
    workspace_id: String,
    external_member_id: String,
    source_snapshot: Value,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Attached {
    route_id: Uuid,
    input_id: Uuid,
    input_request_id: String,
    input_event_id: String,
    question_digest: String,
}
async fn observation(
    conn: &mut PgConnection,
    org: Uuid,
    route: Uuid,
    kind: &str,
) -> AppResult<Option<Value>> {
    Ok(sqlx::query_scalar("SELECT payload FROM intelligence_events WHERE org_id=$1 AND producer=$2 AND operation_id=$3 AND direction='observe' AND kind=$4")
        .bind(org).bind(PRODUCER).bind(format!("{kind}:{route}")).bind(kind).fetch_optional(&mut *conn).await?)
}
async fn record(
    conn: &mut PgConnection,
    org: Uuid,
    target: Uuid,
    route: Uuid,
    kind: &str,
    payload: Value,
) -> AppResult<Value> {
    events::enqueue_in_tx(
        conn,
        org,
        &events::Envelope {
            resource_id: target,
            producer: PRODUCER.into(),
            operation_id: format!("{kind}:{route}"),
            direction: "observe".into(),
            kind: kind.into(),
            payload,
            connection_id: None,
            provider_message_id: None,
            thread_key: None,
            body_digest: None,
        },
    )
    .await
}
async fn load(conn: &mut PgConnection, route: Uuid) -> AppResult<Route> {
    let payload:Value=sqlx::query_scalar("SELECT payload FROM intelligence_events WHERE id=$1 AND producer=$2 AND direction='observe' AND kind='teammate.route'")
        .bind(route).bind(PRODUCER).fetch_optional(&mut *conn).await?.ok_or(AppError::NotFound)?;
    serde_json::from_value(payload).map_err(|_| AppError::Forbidden)
}
fn scope_matches(route: &Route, scope: &Value) -> AppResult<()> {
    if scope["organizationId"] != route.context.organization_id.to_string()
        || scope["actorId"] != route.context.actor_id.to_string()
        || scope["conversationId"] != json!(route.context.conversation_id)
        || scope["sessionId"] != route.session_id
        || scope.get("externalGrantId").filter(|v| !v.is_null())
            != route.context.external_grant_id.map(|id| json!(id)).as_ref()
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
fn proof_matches(route: &Route, proof: &Value, channel: Option<&str>) -> AppResult<String> {
    let id = c::text(proof, "channelId", 100)?;
    let observed = proof["observedAt"].as_i64().ok_or(AppError::Forbidden)?;
    if proof["workspaceId"] != route.workspace_id
        || proof["private"] != true
        || proof["isDirectMessage"] != true
        || proof["members"] != json!([route.external_member_id])
        || channel.is_some_and(|channel| channel != id)
        || observed < Utc::now().timestamp() - 30
        || observed > Utc::now().timestamp() + 5
    {
        return Err(AppError::Forbidden);
    }
    Ok(id.to_owned())
}
async fn authorized(
    state: &AppState,
    conn: &mut PgConnection,
    id: Uuid,
    route: &Route,
) -> AppResult<()> {
    let ctx = &route.context;
    c::authorize(state, conn, ctx, route.target_id, "execute").await?;
    if route.expires_at <= Utc::now()
        || !ctx.audience.contains(&route.respondent_id)
        || observation(conn, ctx.organization_id, id, "teammate.cancelled")
            .await?
            .is_some()
    {
        return Err(AppError::Forbidden);
    }
    let current:Option<(Option<String>,Option<Uuid>)>=sqlx::query_as("SELECT harness_session_id,automation_grant_id FROM agent_conversations WHERE id=$1 AND org_id=$2 AND application_id='system-agent'")
        .bind(ctx.conversation_id).bind(ctx.organization_id).fetch_optional(&mut *conn).await?;
    if current.as_ref().is_none_or(|(session, grant)| {
        session.as_deref() != Some(route.session_id.as_str()) || *grant != ctx.automation_grant_id
    }) {
        return Err(AppError::Forbidden);
    }
    let version: Option<i64> =
        sqlx::query_scalar("SELECT version FROM resources WHERE org_id=$1 AND id=$2 FOR SHARE")
            .bind(ctx.organization_id)
            .bind(route.target_id)
            .fetch_optional(&mut *conn)
            .await?;
    if version != Some(route.target_version) {
        return Err(AppError::Conflict("The question's work changed.".into()));
    }
    let config = channels::configured(route.connection_id)?;
    if config.provider != "slack"
        || config.organization_id != ctx.organization_id
        || config.provider_workspace != route.workspace_id
    {
        return Err(AppError::Forbidden);
    }
    let binding:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_channel_bindings WHERE id=$1 AND org_id=$2 AND connection_id=$3 AND actor_id=$4 AND provider='slack' AND provider_workspace=$5 AND external_member_id=$6 AND resource_id=$7 AND revoked_at IS NULL)")
        .bind(route.binding_id).bind(ctx.organization_id).bind(route.connection_id).bind(route.respondent_id).bind(&route.workspace_id).bind(&route.external_member_id).bind(config.resource_id).fetch_one(&mut *conn).await?;
    if !binding {
        return Err(AppError::Forbidden);
    }
    for resource in [
        route.target_id,
        ctx.conversation_id.ok_or(AppError::Forbidden)?,
    ] {
        state
            .authz
            .check_in_tx(
                conn,
                route.respondent_id,
                ctx.organization_id,
                resource,
                "read",
            )
            .await?;
        state
            .authz
            .check_in_tx(
                conn,
                route.respondent_id,
                ctx.organization_id,
                resource,
                "comment",
            )
            .await?;
    }
    if let Some(grant) = ctx.external_grant_id {
        let valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_connections c JOIN users u ON u.id=c.actor_id WHERE c.id=$1 AND c.actor_id=$2 AND c.org_id=$3 AND c.project_id=$4 AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL AND u.active)")
            .bind(grant).bind(ctx.actor_id).bind(ctx.organization_id).bind(ctx.project_id).fetch_one(&mut *conn).await?;
        if !valid {
            return Err(AppError::Forbidden);
        }
    }
    if let Some(grant) = ctx.automation_grant_id {
        let work=sqlx::query("SELECT grant_id,target_id,action,deadline FROM intelligence_invocations WHERE id=$1 AND org_id=$2 AND state='running' AND work_ref->>'conversationId'=$3")
            .bind(route.invocation_id).bind(ctx.organization_id).bind(ctx.conversation_id.map(|id|id.to_string())).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
        if work.get::<Uuid, _>("grant_id") != grant
            || work.get::<DateTime<Utc>, _>("deadline") <= Utc::now()
        {
            return Err(AppError::Forbidden);
        }
        c::grant_authorized(
            state,
            conn,
            ctx,
            grant,
            work.get("target_id"),
            &work.get::<String, _>("action"),
        )
        .await?;
    }
    Ok(())
}
async fn verified(conn: &mut PgConnection, id: Uuid, route: &Route) -> AppResult<Verified> {
    let value = observation(conn, route.context.organization_id, id, "teammate.verified")
        .await?
        .ok_or(AppError::Forbidden)?;
    serde_json::from_value(value).map_err(|_| AppError::Forbidden)
}
async fn attached(conn: &mut PgConnection, id: Uuid, route: &Route) -> AppResult<Attached> {
    attached_in(conn, id, route.context.organization_id).await
}
async fn attached_in(conn: &mut PgConnection, id: Uuid, org: Uuid) -> AppResult<Attached> {
    let value = observation(conn, org, id, "teammate.attached")
        .await?
        .ok_or(AppError::Forbidden)?;
    serde_json::from_value(value).map_err(|_| AppError::Forbidden)
}
async fn source_valid(
    state: &AppState,
    conn: &mut PgConnection,
    route: &Route,
    binding: &Verified,
) -> AppResult<()> {
    let destination = ExecutionContext {
        audience: vec![route.respondent_id],
        ..route.context.clone()
    };
    if !presentation::snapshot_valid(state, conn, &destination, &binding.source_snapshot).await? {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
pub async fn execute(
    state: &AppState,
    context: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    match operation {
        "outreach.prepare" => routes::prepare(state, context, args).await,
        "outreach.cancel" => routes::cancel(state, context, args).await,
        _ => Err(AppError::Invalid(
            "Unknown teammate outreach operation.".into(),
        )),
    }
}
/// Mounted only behind the native broker's capability signature; never a model operation.
pub async fn broker(state: &AppState, operation: &str, mut args: Value) -> AppResult<Value> {
    let transport = args.clone();
    args.as_object_mut()
        .ok_or(AppError::Forbidden)?
        .remove("_runtimeOwner");
    if let Some(id) = args["routeId"].as_str() {
        let mut tx = state.pool.begin().await?;
        let route = load(&mut tx, id.parse().map_err(|_| AppError::Forbidden)?).await?;
        if !super::runtime_affinity::matches_conversation_in_tx(
            &mut tx,
            &transport,
            route.context.organization_id,
            route.context.conversation_id.ok_or(AppError::Forbidden)?,
        )
        .await?
        {
            return Err(AppError::Forbidden);
        }
        tx.commit().await?;
    }
    match operation {
        "notification.bind" => routes::bind(state, args).await,
        "notification.claim" => delivery::claim(state, args, &transport).await,
        "notification.authorize" => delivery::authorize(state, args).await,
        "notification.complete" => delivery::complete(state, args).await,
        "notification.lookup" => reply::lookup(state, args, &transport).await,
        "notification.reply" => reply::reply(state, args, &transport).await,
        _ => Err(AppError::Forbidden),
    }
}
