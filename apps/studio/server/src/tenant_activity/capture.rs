use super::*;
use crate::agent_access::Grant;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::cell::{Cell, RefCell};
use uuid::Uuid;

#[derive(Clone)]
struct Sample {
    actor: Uuid,
    project: Uuid,
    operation: String,
    key: Option<String>,
}

tokio::task_local! { static MCP_SAMPLE: RefCell<Option<Sample>>; }

pub(crate) async fn scope_mcp<F: std::future::Future>(future: F) -> F::Output {
    MCP_SAMPLE.scope(RefCell::new(None), future).await
}

tokio::task_local! { static CHAT_ACTED: Cell<bool>; }

/// Handles one event of a chat app (Slack), and says whether a linked member's own
/// operation ran for it ([`note_chat`]).
pub(crate) async fn scope_chat<F: std::future::Future>(future: F) -> (F::Output, bool) {
    CHAT_ACTED
        .scope(Cell::new(false), async {
            let output = future.await;
            (output, CHAT_ACTED.with(Cell::get))
        })
        .await
}

/// Notes an operation run as a member inside [`scope_chat`]. What counts, and which refusals do
/// not, is the same as for an agent's call and a message in Studio.
pub(crate) fn note_chat<T>(operation: &str, result: &Result<T, AppError>) {
    if meaningful(operation) && admitted(result) {
        let _ = CHAT_ACTED.try_with(|acted| acted.set(true));
    }
}

pub(super) fn meaningful(operation: &str) -> bool {
    operation.contains('.')
        && !matches!(
            operation,
            "chief.get"
                | "chief.waiting"
                | "chief.list"
                | "team.get"
                | "threads.list"
                | "collaboration.decisions"
                | "collaboration.feature"
                | "source.get"
                | "webhook.get"
                | "notifications.get"
                | "updates.get"
                | "help.get"
                | "agent_kit.get"
                | "knowledge.list"
                | "messages.list"
                | "messages.get"
                | "providers.get"
                | "providers.status"
                | "setup.get"
                | "mcp.open_decisions"
                | "mcp.show_decision"
                | "mcp.show_thread"
                | "mcp.show_message"
                | "mcp.show_source"
        )
}

pub(crate) fn note_mcp(grant: &Grant, operation: &str, arguments: &Value) {
    if !meaningful(operation) {
        return;
    }
    let key = ["operationId", "idempotencyKey"]
        .into_iter()
        .find_map(|name| arguments[name].as_str())
        .map(str::to_owned);
    let sample = Sample {
        actor: grant.actor_id,
        project: grant.project_id,
        operation: operation.into(),
        key,
    };
    let _ = MCP_SAMPLE.try_with(|current| *current.borrow_mut() = Some(sample));
}

pub(crate) async fn mcp_result(state: &AppState, result: &Value) {
    let Some(settings) = SETTINGS.get() else {
        return;
    };
    if store_mcp_result(&state.pool, settings, result)
        .await
        .is_err()
    {
        tracing::warn!("Managed tenant MCP activity could not be recorded");
    }
}

pub(super) async fn store_mcp_result(
    pool: &sqlx::PgPool,
    settings: &Settings,
    result: &Value,
) -> anyhow::Result<()> {
    if result["isError"] == true {
        let code = result
            .pointer("/structuredContent/error/code")
            .or_else(|| result.pointer("/structuredContent/code"))
            .and_then(Value::as_str);
        if matches!(
            code,
            Some(
                "unauthorized"
                    | "forbidden"
                    | "not_found"
                    | "invalid_input"
                    | "invalid_arguments"
                    | "method_not_allowed"
            )
        ) {
            return Ok(());
        }
    }
    let Some(sample) = MCP_SAMPLE
        .try_with(|sample| sample.borrow_mut().take())
        .ok()
        .flatten()
    else {
        return Ok(());
    };
    record(pool, settings, "mcp", event_key(&sample), 1).await
}

fn event_key(sample: &Sample) -> String {
    let key = sample
        .key
        .clone()
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    format!(
        "{:x}",
        Sha256::digest(format!(
            "{}:{}:{}:{key}",
            sample.actor, sample.project, sample.operation
        ))
    )
}

pub(crate) async fn ui_message(
    state: &AppState,
    actor: Uuid,
    conversation: Uuid,
    key: &str,
    admitted: bool,
) {
    if !admitted {
        return;
    }
    let Some(settings) = SETTINGS.get() else {
        return;
    };
    let project = match sqlx::query_scalar::<_, Option<Uuid>>(
        "SELECT project_id FROM agent_conversations WHERE id=$1",
    )
    .bind(conversation)
    .fetch_optional(&state.pool)
    .await
    {
        Ok(Some(Some(project))) => project,
        Ok(_) => return,
        Err(_) => {
            tracing::warn!("Managed tenant UI activity target could not be read");
            return;
        }
    };
    let sample = Sample {
        actor,
        project,
        operation: "ui.message".into(),
        key: Some(key.into()),
    };
    if record(&state.pool, settings, "ui", event_key(&sample), 1)
        .await
        .is_err()
    {
        tracing::warn!("Managed tenant UI activity could not be recorded");
    }
}

/// A member's message, answer or button press in a chat app, like a message in Studio
/// ([`ui_message`]). `event` is the chat app's own, so handling it again counts nothing.
pub(crate) async fn chat_event(pool: &sqlx::PgPool, install: Uuid, event: &str) {
    let Some(settings) = SETTINGS.get() else {
        return;
    };
    if record(pool, settings, "ui", format!("chat:{install}:{event}"), 1)
        .await
        .is_err()
    {
        tracing::warn!("Managed tenant chat activity could not be recorded");
    }
}

pub(crate) async fn workspace_events(
    pool: &sqlx::PgPool,
    conversation: Uuid,
    generation: i64,
    index: i64,
    count: u64,
) -> anyhow::Result<()> {
    let Some(settings) = SETTINGS.get() else {
        return Ok(());
    };
    let key = format!("workspace:{conversation}:{generation}:{index}");
    record(pool, settings, "workspace", key, count).await
}

async fn record(
    pool: &sqlx::PgPool,
    settings: &Settings,
    kind: &str,
    key: String,
    count: u64,
) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    record_on(&mut tx, settings, kind, &key, count).await?;
    tx.commit().await?;
    Ok(())
}

pub(super) async fn record_on(
    db: &mut sqlx::PgConnection,
    settings: &Settings,
    kind: &str,
    key: &str,
    count: u64,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO managed_tenant_activity(tenant_id) VALUES($1) ON CONFLICT DO NOTHING")
        .bind(&settings.tenant)
        .execute(&mut *db)
        .await?;
    let inserted = sqlx::query("INSERT INTO managed_tenant_activity_events(tenant_id,event_key) VALUES($1,$2) ON CONFLICT DO NOTHING")
        .bind(&settings.tenant).bind(key).execute(&mut *db).await?.rows_affected();
    if inserted == 0 {
        return Ok(());
    }
    let count = i64::try_from(count)?;
    sqlx::query("UPDATE managed_tenant_activity SET urgent_report=urgent_report OR ($2<>'workspace' AND (last_meaningful_activity_at IS NULL OR last_meaningful_activity_at<now()-interval '24 hours')),next_report_at=CASE WHEN $2<>'workspace' AND (last_meaningful_activity_at IS NULL OR last_meaningful_activity_at<now()-interval '24 hours') THEN LEAST(next_report_at,now()) ELSE next_report_at END,last_meaningful_activity_at=CASE WHEN $2='workspace' THEN last_meaningful_activity_at ELSE GREATEST(last_meaningful_activity_at,clock_timestamp()) END,activity_sequence=activity_sequence+CASE WHEN $2='workspace' THEN 0 ELSE 1 END,mcp_calls=mcp_calls+CASE WHEN $2='mcp' THEN $3 ELSE 0 END,ui_actions=ui_actions+CASE WHEN $2='ui' THEN $3 ELSE 0 END,workspace_events=workspace_events+CASE WHEN $2='workspace' THEN $3 ELSE 0 END WHERE tenant_id=$1")
        .bind(&settings.tenant).bind(kind).bind(count).execute(db).await?;
    Ok(())
}
