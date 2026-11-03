//! Schedule durable Signals investigations through existing revocable Adam grants.
use crate::{
    AppState,
    error::{AppError, AppResult},
    integrations::clients::Clients,
    intelligence::{self, coordination},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    organization_id: Uuid,
    actor_id: Uuid,
    target_id: Uuid,
    grant_id: Uuid,
}

pub fn start(state: AppState) -> Option<tokio::task::JoinHandle<()>> {
    let raw = studio_core::env::var("STUDIO_SIGNALS_DIAGNOSIS_BINDINGS_JSON").ok()?;
    let bindings: Vec<Binding> = match serde_json::from_str::<Vec<Binding>>(&raw) {
        Ok(v) if !v.is_empty() && v.len() <= 32 => v,
        _ => {
            tracing::warn!("Signals diagnosis bindings are invalid; scheduler disabled");
            return None;
        }
    };
    Some(tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            for binding in &bindings {
                if !matches!(
                    tokio::time::timeout(
                        std::time::Duration::from_secs(20),
                        schedule(&state, binding)
                    )
                    .await,
                    Ok(Ok(()))
                ) {
                    tracing::warn!(target_id=%binding.target_id,"Signals diagnosis scheduling deferred; original investigation retained");
                }
            }
        }
    }))
}
async fn schedule(state: &AppState, binding: &Binding) -> AppResult<()> {
    let context = intelligence::browser_context(
        state,
        binding.actor_id,
        binding.organization_id,
        Some(binding.target_id),
    )
    .await?;
    let project = context.project_id.ok_or(AppError::Forbidden)?;
    let row = sqlx::query(
        "SELECT backend_tenant_id,backend_project_id FROM projects WHERE id=$1 AND org_id=$2",
    )
    .bind(project)
    .bind(binding.organization_id)
    .fetch_one(&state.pool)
    .await?;
    let (tenant, backend) = crate::integrations::required_project_binding(
        row.get("backend_tenant_id"),
        row.get("backend_project_id"),
    )?;
    let mut tx = state.pool.begin().await?;
    let grant = coordination::grant_authorized(
        state,
        &mut tx,
        &context,
        binding.grant_id,
        binding.target_id,
        "agent.invoke",
    )
    .await?;
    // A strict-token grant retains its original semantics; this worker requires
    // the provider-boundary call and byte accounting used by native Adam.
    if grant.get::<String, _>("budget_kind") != "bounded_calls" {
        return Err(AppError::Forbidden);
    }
    tx.commit().await?;
    let records = Clients::configured(binding.organization_id)?
        .signals_read(&backend, &tenant, &["v1", "investigations"])
        .await?;
    let items = records["items"].as_array().ok_or(AppError::Forbidden)?;
    for job in items
        .iter()
        .filter(|job| job["status"] == "queued" || job["status"] == "running")
        .take(20)
    {
        if job["tenant_id"] != tenant || job["project_id"] != backend {
            return Err(AppError::Forbidden);
        }
        let id = job["id"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .ok_or(AppError::Forbidden)?;
        let mut operation = None;
        for attempt in 0..3 {
            let key = if attempt == 0 {
                format!("signals-diagnosis:{id}")
            } else {
                format!("signals-diagnosis:{id}:retry:{attempt}")
            };
            let prior:Option<String>=sqlx::query_scalar("SELECT state FROM intelligence_invocations WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3")
                .bind(binding.organization_id).bind(binding.actor_id).bind(&key).fetch_optional(&state.pool).await?;
            match prior.as_deref() {
                None => {
                    operation = Some(key);
                    break;
                }
                Some(state) if retryable(state) => continue,
                _ => break,
            }
        }
        let Some(operation) = operation else {
            continue;
        };
        let evidence_end: DateTime<Utc> =
            serde_json::from_value(job["end_time"].clone()).map_err(|_| AppError::Forbidden)?;
        let deadline = (evidence_end + chrono::Duration::days(1))
            .min(grant.get("expires_at"))
            .min(Utc::now() + chrono::Duration::minutes(30));
        if deadline <= Utc::now() {
            continue;
        }
        let version: i64 =
            sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2")
                .bind(binding.target_id)
                .bind(binding.organization_id)
                .fetch_one(&state.pool)
                .await?;
        let prompt = format!(
            "Investigate Signals investigation {id} with the signals-investigator specialist. Claim exactly this investigation using payload investigation_id={id} and use operationId={id} for the claim and preserve it across retries. Use scoped telemetry tools and record evidence, hypotheses and limitations. Do not dispatch repairs, shell commands or releases. Finish this invocation after the investigation result has been recorded."
        );
        coordination::execute(state,&context,"invocation.create",json!({
   "grantId":binding.grant_id,"targetId":binding.target_id,"targetVersion":version,"action":"agent.invoke",
   "operationId":operation,"arguments":{"prompt":prompt,"readOnly":true,"signalsDiagnosis":id},
   "workRef":{"signalsInvestigationId":id},"maxTokens":16000,"maxAttempts":1,"deadline":deadline,
   "budgetKind":"bounded_calls","maxModelCalls":8,"maxInputBytes":524288,"maxOutputBytes":65536
  })).await?;
    }
    Ok(())
}

fn retryable(state: &str) -> bool {
    matches!(state, "failed" | "cancelled")
}
#[cfg(test)]
mod tests {
    #[test]
    fn uncertain_or_active_work_never_buys_another_attempt() {
        for state in ["queued", "running", "waiting", "unknown", "complete"] {
            assert!(!super::retryable(state));
        }
        for state in ["failed", "cancelled"] {
            assert!(super::retryable(state));
        }
    }
}
