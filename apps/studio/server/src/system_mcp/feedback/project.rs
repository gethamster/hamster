//! Feedback a person explicitly shares with the project on their MCP grant.

use super::{INTAKE_KIND, INTAKE_PRODUCER, PER_HOUR, TEXT_MAX, lock_reporter};
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    integrations::{clients::Clients, required_project_binding},
    intelligence::events::{Envelope, enqueue_in_tx},
};
use chrono::Utc;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::time::Duration;
use uuid::Uuid;

const TRACE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);

/// Persist one report and queue its evidence in the same project.
pub(in crate::system_mcp) async fn record(
    state: &AppState,
    grant: &Grant,
    arguments: &Value,
) -> AppResult<Value> {
    let body = arguments["body"]
        .as_str()
        .filter(|body| {
            !body.trim().is_empty() && !body.contains('\0') && body.chars().count() <= TEXT_MAX
        })
        .ok_or_else(|| AppError::Invalid(format!("Write a report up to {TEXT_MAX} characters.")))?;
    let key = arguments["operationId"]
        .as_str()
        .ok_or_else(|| AppError::Invalid("A feedback key is required.".into()))?;
    let trace_id = arguments["traceId"].as_str().map(str::to_ascii_lowercase);
    if trace_id.as_deref() == Some("00000000000000000000000000000000") {
        return Err(AppError::Invalid(
            "Choose a valid OpenTelemetry trace ID.".into(),
        ));
    }

    let operation = format!(
        "project-feedback:{}",
        fingerprint(&json!([grant.project_id, grant.actor_id, key]))
    );
    let digest = fingerprint(&json!([body, trace_id]));

    // A replay keeps its original receipt even when the trace has since expired.
    let trace = if let Some(id) = trace_id.as_deref()
        && prior_report(&state.pool, grant, &operation)
            .await?
            .is_none()
    {
        tokio::time::timeout(TRACE_LOOKUP_TIMEOUT, trace_link(state, grant, id))
            .await
            .ok()
            .flatten()
    } else {
        None
    };

    let mut tx = state.pool.begin().await?;
    lock_reporter(&mut tx, grant.actor_id).await?;
    state
        .authz
        .check_in_tx(
            &mut tx,
            grant.actor_id,
            grant.org_id,
            grant.project_id,
            "read",
        )
        .await?;
    // Recheck after acquiring the writer lock to reconcile concurrent requests.
    if let Some((id, recorded_digest)) = prior_report(&mut *tx, grant, &operation).await? {
        if recorded_digest != digest {
            return Err(AppError::Conflict(
                "This feedback key already names a different report.".into(),
            ));
        }
        tx.commit().await?;
        return Ok(receipt(&id, true));
    }

    let reporter = format!("project-feedback:{}", grant.actor_id);
    let recent: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM intelligence_events
         WHERE org_id=$1 AND resource_id=$2 AND producer=$3 AND thread_key=$4
           AND created_at > now() - interval '1 hour'",
    )
    .bind(grant.org_id)
    .bind(grant.project_id)
    .bind(INTAKE_PRODUCER)
    .bind(&reporter)
    .fetch_one(&mut *tx)
    .await?;
    if recent >= PER_HOUR {
        return Err(AppError::TooMany(format!(
            "You have sent {PER_HOUR} feedback reports to this project in the last hour."
        )));
    }

    let id = Uuid::new_v4().to_string();
    let mut evidence = json!({"feedbackId": id, "body": body});
    if let Some(trace) = trace {
        evidence["trace"] = trace;
    }
    enqueue_in_tx(
        &mut tx,
        grant.org_id,
        &Envelope {
            resource_id: grant.project_id,
            producer: INTAKE_PRODUCER.into(),
            operation_id: operation,
            direction: "inbox".into(),
            kind: INTAKE_KIND.into(),
            payload: json!({
                "title": "Project feedback",
                "summary": "A report shared with the project.",
                "evidence": evidence
            }),
            connection_id: None,
            provider_message_id: None,
            thread_key: Some(reporter),
            body_digest: Some(digest),
        },
    )
    .await?;
    tx.commit().await?;
    Ok(receipt(&id, false))
}

async fn prior_report<'e>(
    db: impl sqlx::PgExecutor<'e>,
    grant: &Grant,
    operation: &str,
) -> AppResult<Option<(String, String)>> {
    Ok(sqlx::query_as(
        "SELECT payload->'evidence'->>'feedbackId', body_digest FROM intelligence_events
         WHERE org_id=$1 AND resource_id=$2 AND producer=$3 AND operation_id=$4",
    )
    .bind(grant.org_id)
    .bind(grant.project_id)
    .bind(INTAKE_PRODUCER)
    .bind(operation)
    .fetch_optional(db)
    .await?)
}

async fn trace_link(state: &AppState, grant: &Grant, id: &str) -> Option<Value> {
    let (tenant, project): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT backend_tenant_id, backend_project_id FROM projects WHERE id=$1 AND org_id=$2",
    )
    .bind(grant.project_id)
    .bind(grant.org_id)
    .fetch_one(&state.pool)
    .await
    .ok()?;
    let (tenant, project) = required_project_binding(tenant, project).ok()?;
    let client = Clients::configured(grant.org_id)
        .ok()?
        .within_signals_project(grant.project_id);
    let end = Utc::now();
    let start = end - chrono::Duration::days(30);
    let start = start.to_rfc3339();
    let end = end.to_rfc3339();
    let result = client
        .signals_read(&project, &tenant, &["v1", "telemetry", "traces", id])
        .await
        .ok()?;
    let span = result["spans"]
        .as_array()?
        .iter()
        .find(|span| span["trace_id"] == id)?;
    if result["trace_id"] != id {
        return None;
    }
    Some(json!({
        "traceId": id,
        "scope": span["scope"].as_str()?,
        "environment": span["environment"].as_str()?,
        "start": start,
        "end": end,
    }))
}

fn fingerprint(value: &Value) -> String {
    hex::encode(Sha256::digest(value.to_string().as_bytes()))
}

fn receipt(id: &str, replayed: bool) -> Value {
    json!({"feedbackId": id, "replayed": replayed})
}
