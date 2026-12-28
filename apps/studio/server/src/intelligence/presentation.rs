//! Actor-safe human continuations backed by the existing records and native harness requests.
use super::{ExecutionContext, browser_context, knowledge, sources};
mod inputs;
pub(super) mod runtime_limits;
mod snapshots;
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    integrations::conversations,
};
use axum::{
    Json, Router,
    extract::{Query, State},
    routing::get,
};
pub use inputs::capture_native_inputs;
pub(crate) use inputs::reduce_inputs;
#[cfg(test)]
pub(crate) use inputs::runtime_limit_smoke;
pub(crate) use inputs::{
    ANSWERED_BY, ASK_AN_EDITOR, AUTHORITY_CHANGED, CHOOSE_OR_ASK, RoutedAnswer, SAVED, SENDER_GONE,
    YOUR_ANSWER, channel_reply, channel_requests, channel_requests_from_history, check_typed,
    end_stale_questions, eve_delivery, routed_outcomes, routed_replies, routed_requests,
    stored_channel_requests, stored_routed_requests,
};
pub(crate) use runtime_limits::canonical as canonical_session_limit;
use serde::Deserialize;
use serde_json::{Value, json};
pub(crate) use snapshots::{capture_source_snapshot, snapshot_readable, snapshot_valid};
use sqlx::Row;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/intelligence/presentation", get(presentation))
        .route(
            "/api/v1/conversations/{id}/inputs",
            get(inputs::inputs).post(inputs::reply),
        )
        .route(
            "/api/v1/conversations/{id}/ended-questions",
            get(inputs::ended_questions),
        )
        .route(
            "/api/v1/conversations/{id}/inputs/{request}/dismissal",
            axum::routing::post(inputs::dismiss),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PresentationQuery {
    org_id: Uuid,
    resource_id: Option<Uuid>,
    conversation_id: Option<Uuid>,
}

async fn presentation(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(query): Query<PresentationQuery>,
) -> AppResult<Json<Value>> {
    let mut context =
        browser_context(&state, user.user_id, query.org_id, query.resource_id).await?;
    let mut agent = None;
    let input_refs = if let Some(id) = query.conversation_id {
        // An open page repeats this read every few seconds, so on a thread it wakes nothing.
        let (conversation, followed) =
            conversations::load_for_page(&state, user.user_id, id).await?;
        if conversation.org != query.org_id
            || query
                .resource_id
                .is_some_and(|target| Some(target) != conversation.thread && target != id)
        {
            return Err(AppError::Forbidden);
        }
        context.project_id = context.project_id.or(conversation.project);
        if conversation.reader && !conversation.steers {
            // A reader sees the conversation but cannot answer its questions, and
            // its sources stay checked under the person who started it.
            vec![]
        } else {
            context.conversation_id = Some(id);
            // With no agent to ask, the questions Studio already copied still wait for an answer.
            let asleep = followed.as_ref().is_some_and(|agent| !agent.live);
            agent = followed;
            if asleep {
                inputs::copied_inputs(&state, user.user_id, &conversation).await?
            } else {
                inputs::native_inputs(&state, user.user_id, &conversation).await?
            }
        }
    } else {
        vec![]
    };
    sources::revalidate(&state, &context).await?;
    let records = list_records(&state, &context).await?;
    let mut view = json!({"records":records,"inputs":input_refs});
    if let Some(agent) = agent {
        view["agent"] = json!(agent);
    }
    Ok(Json(view))
}

async fn visible(
    state: &AppState,
    context: &ExecutionContext,
    resource: Uuid,
    action: &str,
) -> AppResult<bool> {
    match state
        .authz
        .check(context.actor_id, context.organization_id, resource, action)
        .await
    {
        Ok(()) => Ok(true),
        Err(AppError::Forbidden | AppError::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn list_records(state: &AppState, context: &ExecutionContext) -> AppResult<Vec<Value>> {
    let ids:Vec<Uuid>=sqlx::query_scalar("SELECT r.id FROM resources r JOIN intelligence_records k ON k.resource_id=r.id WHERE r.org_id=$1 AND r.kind IN('goal','initiative','measure') AND k.tombstoned_at IS NULL AND ($3::uuid IS NULL OR r.id=$3 OR r.parent_id=$3 OR r.data->>'goalId'=$3::text) AND authz_permission_valid(r.org_id,$2,r.id,'read',false,ARRAY[]::uuid[]) ORDER BY k.title,r.id LIMIT 100").bind(context.organization_id).bind(context.actor_id).bind(context.resource_id).fetch_all(&state.pool).await?;
    let mut records = vec![];
    let mut tx = state.pool.begin().await?;
    let shown = knowledge::source_visible_among(state, &mut tx, context, &ids).await?;
    for id in ids.into_iter().filter(|id| shown.contains(id)) {
        records.push(knowledge::project(&mut tx, id).await?);
    }
    tx.commit().await?;
    Ok(records)
}
