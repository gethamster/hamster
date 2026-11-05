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
use chrono::{DateTime, Utc};
pub use inputs::capture_native_inputs;
#[cfg(test)]
pub(crate) use inputs::runtime_limit_smoke;
pub(crate) use inputs::{
    RoutedAnswer, channel_pending, channel_reply, channel_requests, eve_delivery, routed_replies,
    routed_requests,
};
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
    let input_refs = if let Some(id) = query.conversation_id {
        let conversation = conversations::load(&state, user.user_id, id, "read").await?;
        if conversation.org != query.org_id
            || query
                .resource_id
                .is_some_and(|target| Some(target) != conversation.thread && target != id)
        {
            return Err(AppError::Forbidden);
        }
        context.conversation_id = Some(id);
        inputs::native_inputs(&state, user.user_id, id).await?
    } else {
        vec![]
    };
    sources::revalidate(&state, &context).await?;
    let decisions = list_decisions(&state, &context).await?;
    let automation = list_automation(&state, &context).await?;
    let (records, routines) = list_records(&state, &context).await?;
    Ok(Json(
        json!({"decisions":decisions,"records":records,"routines":routines,"inputs":input_refs,"automation":automation}),
    ))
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

async fn audience_valid(
    state: &AppState,
    context: &ExecutionContext,
    target: Uuid,
    audience: &[Uuid],
) -> AppResult<bool> {
    if audience.is_empty() || audience.len() > 500 {
        return Ok(false);
    }
    for actor in audience {
        match state
            .authz
            .check(*actor, context.organization_id, target, "read")
            .await
        {
            Ok(()) => {}
            Err(AppError::Forbidden | AppError::NotFound) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    Ok(true)
}

async fn list_decisions(state: &AppState, context: &ExecutionContext) -> AppResult<Vec<Value>> {
    let rows=sqlx::query("SELECT d.*,i.target_id AS work_target,i.target_version AS work_version,i.action AS work_action,i.operation_id AS work_operation,i.request_hash AS work_hash,i.audience AS work_audience,i.policy_revision AS work_policy,r.version AS current_version,coalesce(r.data->>'title',k.title,r.kind) AS target_title FROM intelligence_decisions d JOIN intelligence_invocations i ON i.id=d.invocation_id JOIN resources r ON r.org_id=d.org_id AND r.id=d.target_id LEFT JOIN intelligence_records k ON k.resource_id=r.id WHERE d.org_id=$1 AND (d.respondent_id=$2 OR d.requester_id=$2 OR $2=ANY(d.audience)) AND ($3::uuid IS NULL OR d.target_id=$3) AND authz_permission_valid(d.org_id,$2,d.target_id,'read',false,ARRAY[]::uuid[]) ORDER BY d.created_at DESC LIMIT 100").bind(context.organization_id).bind(context.actor_id).bind(context.resource_id).fetch_all(&state.pool).await?;
    let mut values = vec![];
    for row in rows {
        let target: Uuid = row.get("target_id");
        if !visible(state, context, target, "read").await? {
            continue;
        }
        let audience: Vec<Uuid> = row.get("audience");
        if !audience.contains(&context.actor_id) {
            continue;
        }
        // Do not disclose a source-derived question to anyone outside its recorded ceiling.
        if !audience_valid(state, context, target, &audience).await? {
            continue;
        }
        let mut tx = state.pool.begin().await?;
        let scoped = ExecutionContext {
            audience: audience.clone(),
            ..context.clone()
        };
        if !knowledge::valid_source(state, &mut tx, &scoped, target).await? {
            continue;
        }
        let source_current =
            snapshot_valid(state, &mut tx, &scoped, &row.get("source_snapshot")).await?;
        if !snapshot_readable(state, &mut tx, &scoped, &row.get("source_snapshot")).await? {
            continue;
        }
        tx.commit().await?;
        let exact = row.get::<Uuid, _>("work_target") == target
            && row.get::<i64, _>("work_version") == row.get::<i64, _>("target_version")
            && row.get::<String, _>("work_action") == row.get::<String, _>("action")
            && row.get::<String, _>("work_operation")
                == row.get::<String, _>("action_operation_id")
            && row.get::<String, _>("work_hash") == row.get::<String, _>("request_hash")
            && row.get::<Vec<Uuid>, _>("work_audience") == audience
            && row.get::<i64, _>("work_policy") == row.get::<i64, _>("policy_revision");
        let kind: String = row.get("kind");
        let permitted = visible(
            state,
            context,
            target,
            if kind == "approval" {
                "approve"
            } else {
                "comment"
            },
        )
        .await?;
        let current = source_current
            && exact
            && row.get::<i64, _>("current_version") == row.get::<i64, _>("target_version")
            && row.get::<i64, _>("policy_revision") == context.policy_revision;
        let pending = row.get::<String, _>("state") == "pending";
        let expiry: DateTime<Utc> = row.get("expires_at");
        let assigned = row.get::<Uuid, _>("respondent_id") == context.actor_id;
        let reason = if !current {
            Some("The target or authority changed.")
        } else if expiry <= Utc::now() {
            Some("This decision expired.")
        } else if !pending {
            Some("This decision has already been answered.")
        } else if !assigned {
            Some("This decision is assigned to another person.")
        } else if !permitted {
            Some("You cannot reply to this decision.")
        } else {
            None
        };
        values.push(json!({"id":row.get::<Uuid,_>("id"),"invocationId":row.get::<Uuid,_>("invocation_id"),"kind":kind,"question":row.get::<String,_>("question"),"targetId":target,"targetTitle":row.get::<String,_>("target_title"),"targetVersion":row.get::<i64,_>("target_version"),"action":row.get::<String,_>("action"),"operationId":row.get::<String,_>("action_operation_id"),"audience":audience,"respondentId":row.get::<Uuid,_>("respondent_id"),"policyRevision":row.get::<i64,_>("policy_revision"),"expiresAt":expiry,"state":row.get::<String,_>("state"),"answer":row.get::<Option<String>,_>("answer"),"canReply":reason.is_none(),"unavailableReason":reason}));
    }
    Ok(values)
}

async fn list_records(
    state: &AppState,
    context: &ExecutionContext,
) -> AppResult<(Vec<Value>, Vec<Value>)> {
    let ids:Vec<Uuid>=sqlx::query_scalar("SELECT r.id FROM resources r JOIN intelligence_records k ON k.resource_id=r.id WHERE r.org_id=$1 AND r.kind IN('goal','initiative','measure') AND k.tombstoned_at IS NULL AND ($3::uuid IS NULL OR r.id=$3 OR r.parent_id=$3 OR r.data->>'goalId'=$3::text) AND authz_permission_valid(r.org_id,$2,r.id,'read',false,ARRAY[]::uuid[]) ORDER BY k.title,r.id LIMIT 100").bind(context.organization_id).bind(context.actor_id).bind(context.resource_id).fetch_all(&state.pool).await?;
    let mut records = vec![];
    let mut tx = state.pool.begin().await?;
    for id in ids {
        if knowledge::source_visible(state, &mut tx, context, id).await? {
            records.push(knowledge::project(&mut tx, id).await?);
        }
    }
    tx.commit().await?;
    let rows=sqlx::query("SELECT t.*,coalesce(r.data->>'title',k.title,r.kind) AS target_title FROM intelligence_routines t JOIN resources r ON r.id=t.target_id AND r.org_id=t.org_id LEFT JOIN intelligence_records k ON k.resource_id=r.id WHERE t.org_id=$1 AND t.actor_id=$2 AND ($3::uuid IS NULL OR t.target_id=$3) ORDER BY t.created_at DESC LIMIT 100").bind(context.organization_id).bind(context.actor_id).bind(context.resource_id).fetch_all(&state.pool).await?;
    let mut routines = vec![];
    for row in rows {
        let target: Uuid = row.get("target_id");
        if !visible(state, context, target, "read").await?
            || !audience_valid(state, context, target, &row.get::<Vec<Uuid>, _>("audience")).await?
        {
            continue;
        }
        let mut routine = super::routines::project(&row);
        routine["targetTitle"] = json!(row.get::<String, _>("target_title"));
        routines.push(routine);
    }
    Ok((records, routines))
}

async fn list_automation(state: &AppState, context: &ExecutionContext) -> AppResult<Vec<Value>> {
    let rows=sqlx::query("SELECT id,target_id FROM intelligence_automation_requests WHERE org_id=$1 AND assigned_to=$2 AND state='pending' AND ($3::uuid IS NULL OR target_id=$3) AND ($4::uuid IS NULL OR conversation_id=$4 OR target_id=$3) ORDER BY created_at DESC LIMIT 50")
        .bind(context.organization_id).bind(context.actor_id).bind(context.resource_id).bind(context.conversation_id).fetch_all(&state.pool).await?;
    let mut proposals = Vec::new();
    for row in rows {
        let target = row.get("target_id");
        let browser = match browser_context(
            state,
            context.actor_id,
            context.organization_id,
            Some(target),
        )
        .await
        {
            Ok(ctx) => ctx,
            Err(AppError::Forbidden | AppError::NotFound) => continue,
            Err(e) => return Err(e),
        };
        match super::guidance::execute(
            state,
            &browser,
            "automation.get",
            json!({"id":row.get::<Uuid,_>("id")}),
        )
        .await
        {
            Ok(value) => proposals.push(value),
            Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(proposals)
}
