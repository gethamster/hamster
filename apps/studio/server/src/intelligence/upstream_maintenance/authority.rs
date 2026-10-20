use super::*;
use crate::{
    AppState,
    intelligence::{browser_context, coordination as c},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    routing::get,
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use subtle::ConstantTimeEq;

pub(crate) fn router() -> Router<AppState> {
    Router::new().route(
        "/internal/upstream-maintenance/{policy_id}/authorization",
        get(authorize),
    )
}

fn authenticate(headers: &HeaderMap, configured: Option<&str>) -> AppResult<()> {
    let secret = configured
        .filter(|s| s.len() >= 32)
        .ok_or(AppError::Unauthorized)?;
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|v| v.len() <= 4096)
        .ok_or(AppError::Unauthorized)?;
    if Sha256::digest(token)
        .ct_eq(&Sha256::digest(secret))
        .unwrap_u8()
        != 1
    {
        return Err(AppError::Unauthorized);
    }
    Ok(())
}

async fn authorize(
    State(state): State<AppState>,
    Path(policy_id): Path<String>,
    headers: HeaderMap,
) -> AppResult<(HeaderMap, Json<Value>)> {
    let secret = std::env::var("FOUNDRY_MAINTENANCE_AUTHORITY_TOKEN").ok();
    authenticate(&headers, secret.as_deref())?;
    let state = AppState {
        authz: std::sync::Arc::new(state.authz.for_callback_reads()),
        ..state
    };
    let invocation: Uuid = headers
        .get("x-upstream-maintenance-invocation")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .ok_or(AppError::Forbidden)?;
    let occurrence = headers
        .get("x-upstream-maintenance-occurrence")
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty() && v.len() <= 256)
        .ok_or(AppError::Forbidden)?;
    let rows = sqlx::query("SELECT r.*,g.executor_id,g.expires_at AS grant_expiry,g.revoked_at,a.proposal,a.external_grant_id,i.work_ref AS maintenance_snapshot FROM intelligence_routines r JOIN intelligence_automation_grants g ON g.id=r.grant_id AND g.org_id=r.org_id JOIN intelligence_automation_requests a ON a.grant_id=g.id AND a.org_id=g.org_id AND a.state='authorized' JOIN intelligence_routine_occurrences o ON o.routine_id=r.id AND o.occurrence_key=$3 JOIN intelligence_invocations i ON i.id=o.invocation_id AND i.grant_id=g.id AND i.org_id=r.org_id AND i.actor_id=g.executor_id AND i.state<>'cancelled' WHERE r.arguments->'upstreamMaintenance'->>'policyId'=$1 AND i.id=$2")
        .bind(&policy_id).bind(invocation).bind(occurrence).fetch_all(&state.pool).await?;
    if rows.len() != 1 {
        return Err(AppError::Forbidden);
    }
    let row = &rows[0];
    let arguments: Value = row.get("arguments");
    let approved: ApprovedMaintenance =
        serde_json::from_value(arguments["upstreamMaintenance"].clone())
            .map_err(|_| AppError::Forbidden)?;
    approved.validate()?;
    let proposal: Value = row.get("proposal");
    let snapshot = sources::stored(row.get("maintenance_snapshot"))?;
    let expiry: DateTime<Utc> = row.get("grant_expiry");
    if approved.policy_id != policy_id
        || row.get::<bool, _>("paused")
        || row.get::<Option<DateTime<Utc>>, _>("revoked_at").is_some()
        || expiry <= Utc::now()
        || snapshot.collected_until > expiry.timestamp()
        || row.get::<String, _>("action") != "agent.invoke"
        || proposal["arguments"]["upstreamMaintenance"] != arguments["upstreamMaintenance"]
    {
        return Err(AppError::Forbidden);
    }
    let org: Uuid = row.get("org_id");
    let grant: Uuid = row.get("grant_id");
    let mut ctx = browser_context(
        &state,
        row.get("executor_id"),
        org,
        Some(row.get("target_id")),
    )
    .await?;
    ctx.audience = row.get("audience");
    if row.get::<i64, _>("policy_revision") != ctx.policy_revision {
        return Err(AppError::Forbidden);
    }
    ctx.automation_grant_id = Some(grant);
    ctx.external_grant_id = row.get("external_grant_id");
    let scoped = if let Some(external) = ctx.external_grant_id {
        let access = crate::agent_access::active_grant(&state, external).await?;
        if access.org_id != org || access.actor_id != ctx.actor_id {
            return Err(AppError::Forbidden);
        }
        AppState {
            authz: std::sync::Arc::new(state.authz.within_project(
                org,
                access.project_id,
                external,
            )),
            ..state.clone()
        }
    } else {
        state.clone()
    };
    let mut tx = scoped.pool.begin().await?;
    c::grant_authorized(
        &scoped,
        &mut tx,
        &ctx,
        grant,
        row.get("target_id"),
        "agent.invoke",
    )
    .await?;
    let current: (bool, Value) =
        sqlx::query_as("SELECT paused,arguments FROM intelligence_routines WHERE id=$1 FOR SHARE")
            .bind(row.get::<Uuid, _>("id"))
            .fetch_one(&mut *tx)
            .await?;
    if current.0 || current.1["upstreamMaintenance"] != arguments["upstreamMaintenance"] {
        return Err(AppError::Forbidden);
    }
    tx.commit().await?;
    let mut response_headers = HeaderMap::new();
    response_headers.insert("cache-control", "no-store".parse().unwrap());
    Ok((
        response_headers,
        Json(
            json!({"policy_id":approved.policy_id,"policy_revision":approved.policy_revision,
        "automation_grant_id":grant,"routine_id":row.get::<Uuid,_>("id"),
        "active":true,"expires_at":expiry.timestamp(),"invocation_id":invocation,"occurrence_id":occurrence,
        "upstreams":snapshot.upstreams,"collected_until":snapshot.collected_until}),
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authority_requires_separate_service_credential() {
        let secret = "maintenance-service-token-at-least-32-bytes";
        let mut headers = HeaderMap::new();
        assert!(authenticate(&headers, Some(secret)).is_err());
        headers.insert(
            "authorization",
            "Bearer browser-cookie-is-not-authority".parse().unwrap(),
        );
        assert!(authenticate(&headers, Some(secret)).is_err());
        headers.insert("authorization", format!("Bearer {secret}").parse().unwrap());
        assert!(authenticate(&headers, None).is_err());
        authenticate(&headers, Some(secret)).unwrap();
    }
}
