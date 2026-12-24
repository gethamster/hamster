//! Proactive teammate questions reuse the original native input and session.
//! A question from a private Chief conversation reaches the teammate through their own agent
//! connection; the teammate reads and answers only the routed question.
use super::{ExecutionContext, coordination as c, events, presentation};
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
#[cfg(test)]
mod ended_session_smoke;
mod mcp;
#[cfg(test)]
mod mcp_smoke;
mod reply;
mod routes;
pub use mcp::asker as private_asker;
pub(crate) use reply::recorded_reply_actor;
pub use reply::resume_identity_in_tx;
pub use routes::{
    RoutedRespondent, attach_input_in_tx, names_private_route, names_route, private_asker_grant,
    private_route_live_in_tx, respondent_for_request,
};

/// Load a private route and check its live authority and source ceiling.
async fn routed(state: &AppState, conn: &mut PgConnection, id: Uuid) -> AppResult<mcp::McpRoute> {
    let route = mcp::load(conn, id).await?.ok_or(AppError::NotFound)?;
    mcp::authorized(state, conn, id, &route).await?;
    Ok(route)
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

/// Explain a saved question's current route to its asker without claiming delivery or an answer.
pub(crate) async fn question_delivery(
    state: &AppState,
    actor: Uuid,
    conversation: Uuid,
    requests: &mut [Value],
) -> AppResult<()> {
    let state = &state.sharing_revision();
    let mut conn = state.pool.acquire().await?;
    for request in requests {
        let Some(id) = route_id(request)? else {
            continue;
        };
        let Some(route) = mcp::load(&mut conn, id).await? else {
            continue;
        };
        if route.context.actor_id != actor || route.conversation_id != conversation {
            return Err(AppError::Forbidden);
        }
        let available = if !mcp::connected(&mut conn, &route).await? {
            false
        } else {
            match mcp::authorized(state, &mut conn, id, &route).await {
                Ok(()) => true,
                Err(AppError::Forbidden | AppError::NotFound) => false,
                Err(error) => return Err(error),
            }
        };
        let configured = available && mcp::notified(&mut conn, &route).await?;
        let guidance = if !available {
            "The question is saved, but its teammate route is no longer available. Ask the teammate directly or restore their project access and client connection before arranging outreach again. This does not confirm that the teammate saw or answered it."
        } else if !configured {
            "The question is saved and available in the teammate's client, but no matching notification subscription will alert them. Ask them to check their questions in their client, or contact them directly. This does not confirm that the teammate saw or answered it."
        } else {
            "The question is saved and a matching notification subscription is configured. This does not confirm callback delivery, that the teammate saw it, or an answer."
        };
        request["outreach"] = json!({
            "routeId":id,"respondentId":route.respondent_id,
            "routeAvailable":available,"notificationConfigured":configured,"guidance":guidance,
        });
    }
    Ok(())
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
async fn attached_in(conn: &mut PgConnection, id: Uuid, org: Uuid) -> AppResult<Attached> {
    let value = observation(conn, org, id, "teammate.attached")
        .await?
        .ok_or(AppError::Forbidden)?;
    serde_json::from_value(value).map_err(|_| AppError::Forbidden)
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
