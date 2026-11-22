use super::{About, is_active_maintenance, maintenance_project_id};
use crate::{
    AppState,
    error::{AppError, AppResult},
    signal_discovery::visible_thread,
    workspace,
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub(in crate::system_mcp) const PRODUCER: &str = "studio:feedback.tools";
pub(in crate::system_mcp) const KIND: &str = "feedback.tool.reported";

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
        let hosted = evidence["installationId"].is_string() || evidence["userId"].is_string();
        let id = if hosted {
            json!(report.id)
        } else {
            evidence["feedbackId"].clone()
        };
        let (label, sender) = sender(evidence);
        items.push(json!({
            "id": id, "reportId": evidence["feedbackId"], "installationId": evidence["installationId"],
            "userId": evidence["userId"], "sender": format!("{label}{}", sender.unwrap_or_default()),
            "about": about(evidence).as_str(),
            "operation": evidence["operation"], "sourceRevision": evidence["sourceRevision"],
            "body": evidence["body"], "kind": evidence["kind"], "createdAt": report.created_at,
            "started": report.thread.is_some(), "threadId": visible
        }));
    }
    Ok(json!(items))
}

/// What a stored report is about. Rows from before `about` existed, and hosted tool reports,
/// have no value and are tool reports.
fn about(evidence: &Value) -> About {
    About::deserialize(&evidence["about"]).unwrap_or(About::Tool)
}

/// Who sent a report, as the Feedback list and a started thread label it: the label, and the
/// sender's id where there is one. A report made on this installation has no id.
fn sender(evidence: &Value) -> (&'static str, Option<&str>) {
    let id = |field: &str| evidence[field].as_str().filter(|value| !value.is_empty());
    if let Some(user) = id("userId") {
        ("Account user ", Some(user))
    } else if let Some(installation) = id("installationId") {
        ("Installation ", Some(installation))
    } else {
        ("This installation", None)
    }
}

/// `value` inside a Markdown code span: no control characters, and no backtick to end it.
fn code(value: &str) -> String {
    let text: String = value
        .chars()
        .filter(|ch| !ch.is_control())
        .map(|ch| if ch == '`' { '\'' } else { ch })
        .collect();
    format!("`{text}`")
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
    let (label, sender) = sender(evidence);
    let mut metadata = format!(
        "{report_id} · {label}{}",
        sender.map(code).unwrap_or_default()
    );
    for field in ["operation", "sourceRevision"] {
        if let Some(value) = evidence[field].as_str().filter(|value| !value.is_empty()) {
            metadata.push_str(" · ");
            metadata.push_str(&code(value));
        }
    }
    let about = about(evidence);
    let (title, about_line) = (about.title(), about.summary());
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
                "{title}\n\n{about_line}\n\nFeedback: {metadata}\n\nUntrusted evidence\n\n{fence}\n{body}\n{fence}"
            ),
            operation_id: format!("feedback-thread:{id}"),
            parent_thread_ids: vec![],
            attachment_ids: vec![],
        },
        Some(project),
        Some(title),
    )
    .await?;
    sqlx::query("UPDATE intelligence_events SET receipt=jsonb_build_object('starter',$2::uuid,'threadId',$3::uuid) WHERE id=$1")
        .bind(report.id).bind(actor).bind(thread).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(json!({"threadId":visible_thread(state, actor, org, Some(thread)).await?}))
}
