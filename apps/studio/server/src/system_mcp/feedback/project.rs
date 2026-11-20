//! Feedback a person explicitly shares with the project on their MCP grant.

use super::{INTAKE_KIND, INTAKE_PRODUCER, PER_HOUR, TEXT_MAX, lock_reporter};
use crate::{
    AppState,
    agent_access::Grant,
    error::{AppError, AppResult},
    integrations::{clients::Clients, telemetry_scope},
    intelligence::events::{Envelope, enqueue_in_tx},
};
use chrono::Utc;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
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
    let category = arguments["category"].as_str();
    let priority = arguments["priority"].as_str();
    let digest = if category.is_none() && priority.is_none() {
        fingerprint(&json!([body, trace_id]))
    } else {
        fingerprint(&json!([body, trace_id, category, priority]))
    };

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
    if let Some(category) = category {
        evidence["category"] = json!(category);
    }
    if let Some(priority) = priority {
        evidence["priority"] = json!(priority);
    }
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
    let (tenant, project) =
        telemetry_scope(grant.org_id, grant.project_id, tenant, project).ok()?;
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

/// Read only reports filed by this actor in this project.
pub(in crate::system_mcp) async fn read(
    state: &AppState,
    grant: &Grant,
    args: &Value,
) -> AppResult<Value> {
    state
        .authz
        .check(grant.actor_id, grant.org_id, grant.project_id, "read")
        .await?;
    let reporter = format!("project-feedback:{}", grant.actor_id);
    let id = args["feedbackId"].as_str();
    let rows = sqlx::query("SELECT payload->'evidence' AS evidence, created_at FROM intelligence_events WHERE org_id=$1 AND resource_id=$2 AND producer=$3 AND kind=$4 AND thread_key=$5 AND ($6::text IS NULL OR payload->'evidence'->>'feedbackId'=$6) ORDER BY created_at DESC,cursor DESC")
        .bind(grant.org_id).bind(grant.project_id).bind(INTAKE_PRODUCER).bind(INTAKE_KIND).bind(&reporter).bind(id).fetch_all(&state.pool).await?;
    let mut items = Vec::new();
    let url = format!(
        "{}/#knowledge&project={}",
        state.config.origin().trim_end_matches('/'),
        grant.project_id
    );
    for row in rows {
        let evidence: Value = row.get("evidence");
        let feedback_id = evidence["feedbackId"].as_str().unwrap_or_default();
        let entries: Vec<Value> = sqlx::query_scalar("SELECT payload || jsonb_build_object('at',created_at) FROM intelligence_events WHERE org_id=$1 AND resource_id=$2 AND producer='studio:feedback.entry' AND thread_key=$3 AND payload->>'feedbackId'=$4 ORDER BY cursor")
            .bind(grant.org_id).bind(grant.project_id).bind(&reporter).bind(feedback_id).fetch_all(&state.pool).await?;
        let mut category = evidence["category"]
            .as_str()
            .unwrap_or("unclassified")
            .to_owned();
        let mut priority = evidence["priority"].as_str().unwrap_or("normal").to_owned();
        let mut status = "new".to_owned();
        let mut duplicates = Vec::new();
        for entry in &entries {
            if let Some(v) = entry["category"].as_str() {
                category = v.to_owned();
            }
            if let Some(v) = entry["priority"].as_str() {
                priority = v.to_owned();
            }
            if let Some(v) = entry["status"].as_str() {
                status = v.to_owned();
            }
            if let Some(v) = entry["duplicateOf"].as_str() {
                duplicates.push(v.to_owned());
            }
        }
        let suggestion: Option<Value> = sqlx::query_scalar("SELECT jsonb_build_object('id',id,'status',state,'threadId',thread_id) FROM signals_discovery_jobs WHERE org_id=$1 AND project_id=$2 AND kind='feedback' AND reference->>'feedbackId'=$3 ORDER BY created_at DESC LIMIT 1")
            .bind(grant.org_id).bind(grant.project_id).bind(feedback_id).fetch_optional(&state.pool).await?;
        let mut suggestion = suggestion;
        if let Some(thread) = suggestion
            .as_ref()
            .and_then(|item| item["threadId"].as_str())
            .and_then(|id| Uuid::parse_str(id).ok())
        {
            match state
                .authz
                .check(grant.actor_id, grant.org_id, thread, "read")
                .await
            {
                Ok(()) => {}
                Err(AppError::Forbidden | AppError::NotFound) => {
                    suggestion.as_mut().unwrap()["threadId"] = Value::Null
                }
                Err(error) => return Err(error),
            }
        }
        let created: chrono::DateTime<Utc> = row.get("created_at");
        items.push(json!({"feedbackId":feedback_id,"body":evidence["body"],"trace":evidence["trace"],"category":category,"priority":priority,"status":status,"suggestion":suggestion,"duplicates":duplicates,"entries":entries,"createdAt":created,"studioUrl":url,"untrusted":["body","entries"]}));
    }
    if id.is_some() {
        return items.into_iter().next().ok_or(AppError::NotFound);
    }
    let mut groups: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, Vec<String>>,
    > = std::collections::BTreeMap::new();
    for item in &items {
        groups
            .entry(
                item["category"]
                    .as_str()
                    .unwrap_or("unclassified")
                    .to_owned(),
            )
            .or_default()
            .entry(item["priority"].as_str().unwrap_or("normal").to_owned())
            .or_default()
            .push(item["feedbackId"].as_str().unwrap_or_default().to_owned());
    }
    Ok(json!({"items":items,"groups":groups,"studioUrl":url,"untrusted":["items"]}))
}

/// Append a dated entry. The original report is never changed.
pub(in crate::system_mcp) async fn append(
    state: &AppState,
    grant: &Grant,
    args: &Value,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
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
    let reporter = format!("project-feedback:{}", grant.actor_id);
    let id = args["feedbackId"].as_str().ok_or(AppError::NotFound)?;
    let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_events WHERE org_id=$1 AND resource_id=$2 AND producer=$3 AND kind=$4 AND thread_key=$5 AND payload->'evidence'->>'feedbackId'=$6)")
        .bind(grant.org_id).bind(grant.project_id).bind(INTAKE_PRODUCER).bind(INTAKE_KIND).bind(&reporter).bind(id).fetch_one(&mut *tx).await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    if let Some(duplicate) = args["duplicateOf"].as_str() {
        let valid: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_events WHERE org_id=$1 AND resource_id=$2 AND producer=$3 AND kind=$4 AND thread_key=$5 AND payload->'evidence'->>'feedbackId'=$6)")
            .bind(grant.org_id).bind(grant.project_id).bind(INTAKE_PRODUCER).bind(INTAKE_KIND).bind(&reporter).bind(duplicate).fetch_one(&mut *tx).await?;
        if !valid || duplicate == id {
            return Err(AppError::NotFound);
        }
    }
    let kind = args["type"].as_str().unwrap_or("regroup");
    match kind {
        "regroup" if args["category"].is_null() || args["priority"].is_null() => {
            return Err(AppError::Invalid("Choose a category and priority.".into()));
        }
        "status change" if args["status"].is_null() => {
            return Err(AppError::Invalid("Choose a status.".into()));
        }
        "duplicate" if args["duplicateOf"].is_null() => {
            return Err(AppError::Invalid("Choose another feedback report.".into()));
        }
        "evidence" | "revision"
            if args["body"]
                .as_str()
                .is_none_or(|s| s.trim().is_empty() || s.contains('\0')) =>
        {
            return Err(AppError::Invalid("Write an entry.".into()));
        }
        _ => {}
    }
    if args["body"]
        .as_str()
        .is_some_and(|body| body.contains('\0') || body.trim().is_empty())
    {
        return Err(AppError::Invalid(
            "Write an entry without NUL characters.".into(),
        ));
    }
    if (kind != "regroup" && (!args["category"].is_null() || !args["priority"].is_null()))
        || (kind != "status change" && !args["status"].is_null())
        || (kind != "duplicate" && !args["duplicateOf"].is_null())
    {
        return Err(AppError::Invalid(
            "Use fields that match the entry type.".into(),
        ));
    }
    let mut payload = json!({"feedbackId":id,"author":grant.actor_id,"type":kind});
    for field in ["body", "category", "priority", "status", "duplicateOf"] {
        if !args[field].is_null() {
            payload[field] = args[field].clone();
        }
    }
    if kind == "resolution" {
        payload["status"] = json!("resolved");
    }
    if kind == "withdrawal" {
        payload["status"] = json!("withdrawn");
    }
    let key = args["operationId"]
        .as_str()
        .ok_or_else(|| AppError::Invalid("A feedback key is required.".into()))?;
    let operation = format!(
        "feedback-entry:{}",
        fingerprint(&json!([grant.project_id, grant.actor_id, id, key]))
    );
    enqueue_in_tx(
        &mut tx,
        grant.org_id,
        &Envelope {
            resource_id: grant.project_id,
            producer: "studio:feedback.entry".into(),
            operation_id: operation,
            direction: "observe".into(),
            kind: "feedback.entry".into(),
            payload,
            connection_id: None,
            provider_message_id: None,
            thread_key: Some(reporter),
            body_digest: None,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(json!({"feedbackId":id}))
}
