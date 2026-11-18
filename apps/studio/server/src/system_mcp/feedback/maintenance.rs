use super::{is_active_maintenance, maintenance_project_id};
use crate::{
    AppState,
    error::{AppError, AppResult},
    signal_discovery::visible_thread,
    workspace,
};
use serde_json::{Value, json};
use uuid::Uuid;

pub(in crate::system_mcp) const PRODUCER: &str = "studio:feedback.tools";
pub(in crate::system_mcp) const KIND: &str = "feedback.tool.reported";
const TITLE: &str = "Supabuild tool feedback";

#[derive(sqlx::FromRow)]
struct Report {
    id: Uuid,
    payload: Value,
    created_at: chrono::DateTime<chrono::Utc>,
    thread: Option<Uuid>,
}

pub(crate) async fn list(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
) -> AppResult<Value> {
    if maintenance_project_id() != Some(project) {
        return Ok(Value::Null);
    }
    state.authz.check(actor, org, project, "read").await?;
    let reports: Vec<Report> = sqlx::query_as(
        "SELECT e.id, e.payload, e.created_at,
                (e.receipt->>'threadId')::uuid AS thread
         FROM intelligence_events e JOIN projects p ON p.id=e.resource_id AND p.org_id=e.org_id
         WHERE e.org_id=$1 AND e.resource_id=$2 AND p.archived_at IS NULL
           AND e.producer=$3 AND e.kind=$4 AND e.direction='observe'
         ORDER BY (e.receipt->>'threadId' IS NOT NULL), e.cursor DESC LIMIT 100",
    )
    .bind(org)
    .bind(project)
    .bind(PRODUCER)
    .bind(KIND)
    .fetch_all(&state.pool)
    .await?;
    let mut items = Vec::with_capacity(reports.len());
    for report in reports {
        let visible = visible_thread(state, actor, org, report.thread).await?;
        let evidence = &report.payload["evidence"];
        let id = if evidence["installationId"].is_string() {
            json!(report.id)
        } else {
            evidence["feedbackId"].clone()
        };
        items.push(json!({
            "id": id, "reportId": evidence["feedbackId"], "installationId": evidence["installationId"],
            "operation": evidence["operation"], "sourceRevision": evidence["sourceRevision"],
            "body": evidence["body"], "kind": evidence["kind"], "createdAt": report.created_at,
            "started": report.thread.is_some(), "threadId": visible
        }));
    }
    Ok(json!(items))
}

pub(crate) async fn start(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, actor, org, project, "create")
        .await?;
    if !is_active_maintenance(&mut tx, org, project).await? {
        return Err(AppError::NotFound);
    }
    let report: Report = sqlx::query_as(
        "SELECT id,payload,created_at,
                (receipt->>'threadId')::uuid AS thread FROM intelligence_events
         WHERE org_id=$1 AND resource_id=$2 AND producer=$3 AND kind=$4 AND direction='observe'
           AND ((thread_key IS NULL AND operation_id=$5) OR (thread_key IS NOT NULL AND id=$6)) FOR UPDATE",
    )
    .bind(org)
    .bind(project)
    .bind(PRODUCER)
    .bind(KIND)
    .bind(format!("studio-feedback:{id}"))
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::NotFound)?;
    if let Some(thread) = report.thread {
        tx.commit().await?;
        return Ok(json!({"threadId":visible_thread(state, actor, org, Some(thread)).await?}));
    }
    let evidence = &report.payload["evidence"];
    let body = evidence["body"].as_str().ok_or(AppError::NotFound)?;
    let report_id = evidence["feedbackId"].as_str().ok_or(AppError::NotFound)?;
    let mut metadata = report_id.to_owned();
    for field in ["installationId", "operation", "sourceRevision"] {
        if let Some(value) = evidence[field].as_str().filter(|value| !value.is_empty()) {
            metadata.push_str(" · `");
            metadata.extend(
                value.chars().filter(|ch| !ch.is_control()).map(
                    |ch| {
                        if ch == '`' { '\'' } else { ch }
                    },
                ),
            );
            metadata.push('`');
        }
    }
    let width = body.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat((width + 1).max(3));
    let thread = workspace::create_thread_in_tx(
        state,
        &mut tx,
        actor,
        workspace::CreateThread {
            org_id: org,
            project_id: Some(project),
            thread_kind: "work".into(),
            idea: format!(
                "{TITLE}\n\nFeedback: {metadata}\n\nUntrusted evidence\n\n{fence}\n{body}\n{fence}"
            ),
            operation_id: format!("feedback-thread:{id}"),
            parent_thread_ids: vec![],
            attachment_ids: vec![],
        },
        Some(project),
        Some(TITLE),
    )
    .await?;
    sqlx::query("UPDATE intelligence_events SET receipt=jsonb_build_object('starter',$2::uuid,'threadId',$3::uuid) WHERE id=$1")
        .bind(report.id).bind(actor).bind(thread).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"threadId":visible_thread(state, actor, org, Some(thread)).await?}))
}
