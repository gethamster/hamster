//! Setup an agent can do itself: connect GitHub installations, start a Claude or Codex
//! sign-in and take the pasted code, and create a project. Browser steps that Studio
//! cannot finish post `setup.updated` to this member's agent webhook when one is connected.
use crate::{
    AppState,
    agent_access::Grant,
    authz::{ProjectInput, create_project_in_tx},
    error::{AppError, AppResult},
    webhooks::{Secret, Sender},
};
use serde_json::{Value, json};
use uuid::Uuid;

pub const GITHUB_CONNECT: &str = "github.connect";
pub const SUBSCRIPTION_START: &str = "providers.subscription.start";
pub const SUBSCRIPTION_CODE: &str = "providers.subscription.code";
pub const SUBSCRIPTION_STATUS: &str = "providers.subscription.status";
pub const PROJECT_CREATE: &str = "projects.create";

pub(super) async fn execute(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: &Value,
) -> AppResult<Value> {
    match operation {
        GITHUB_CONNECT => {
            require_admin(state, grant).await?;
            crate::github::begin_install(state, grant.actor_id, grant.org_id).await
        }
        SUBSCRIPTION_START => {
            crate::providers::start_for_member(
                state,
                grant.actor_id,
                args["body"].as_str().unwrap_or_default(),
            )
            .await
        }
        SUBSCRIPTION_STATUS => {
            let attempt = attempt_id(args)?;
            crate::providers::status_for_member(grant.actor_id, attempt).await
        }
        SUBSCRIPTION_CODE => {
            let attempt = attempt_id(args)?;
            let code = args["code"].as_str().unwrap_or_default();
            crate::providers::submit_for_member(grant.actor_id, attempt, code).await
        }
        PROJECT_CREATE => {
            create_project(state, grant, args["body"].as_str().unwrap_or_default()).await
        }
        _ => Err(AppError::Invalid("Unsupported setup operation.".into())),
    }
}

fn attempt_id(args: &Value) -> AppResult<Uuid> {
    args["attemptId"]
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| {
            AppError::Invalid("The attempt id must be the attemptId from the sign-in.".into())
        })
}

async fn require_admin(state: &AppState, grant: &Grant) -> AppResult<()> {
    state
        .authz
        .check(grant.actor_id, grant.org_id, grant.org_id, "manage_org")
        .await
}

async fn create_project(state: &AppState, grant: &Grant, name: &str) -> AppResult<Value> {
    let name = name.trim();
    if name.is_empty() || name.len() > 200 {
        return Err(AppError::Invalid(
            "Enter a project name of at most 200 characters.".into(),
        ));
    }
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM projects WHERE org_id=$1 AND name=$2 ORDER BY id LIMIT 1",
    )
    .bind(grant.org_id)
    .bind(name)
    .fetch_optional(&state.pool)
    .await?;
    let note = "This connection stays on its current project. A new agent connection is required to work in another project.";
    if let Some(id) = existing {
        return Ok(json!({"id": id, "name": name, "created": false, "note": note}));
    }
    let mut tx = state.pool.begin().await?;
    let created = create_project_in_tx(
        state,
        &mut tx,
        grant.actor_id,
        grant.org_id,
        ProjectInput {
            name: name.to_owned(),
            unit_id: None,
            repository_id: None,
            slug: None,
            backend_tenant_id: None,
            backend_project_id: None,
        },
    )
    .await?;
    tx.commit().await?;
    Ok(json!({
        "id": created["id"],
        "name": name,
        "created": true,
        "note": note,
    }))
}

/// Posts `setup.updated` to every Studio webhook this member's agent connections hold.
/// Delivery is best-effort and does not change the webhook's recorded error: a receiver
/// that only subscribed to other events still hears this one.
pub async fn notify(state: &AppState, member: Uuid, step: &str, ok: bool, detail: &str) {
    // A Studio webhook hears every setup step; a client's MCP Events subscription only
    // when it subscribed to setup.updated, and then carries its subscription ID.
    let rows: Vec<(Option<String>, String, String, Option<String>)> = match sqlx::query_as(
        "SELECT DISTINCT ON (s.url) CASE WHEN s.origin='studio' THEN NULL ELSE s.id END, s.url, s.secret, s.auth_header \
         FROM mcp_event_subscriptions s JOIN agent_connections c ON c.id=s.grant_id \
         WHERE c.actor_id=$1 AND c.revoked_at IS NULL \
         AND (s.origin='studio' OR s.event='setup.updated') \
         AND (s.expires_at IS NULL OR s.expires_at>now()) ORDER BY s.url, s.origin='studio' DESC",
    )
    .bind(member)
    .fetch_all(&state.pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "setup webhook lookup failed");
            return;
        }
    };
    if rows.is_empty() {
        return;
    }
    let summary = if ok {
        format!("{step} succeeded.")
    } else {
        format!("{step} did not succeed: {detail}")
    };
    let sender = Sender::default();
    for (subscription, url, secret, authorization) in rows {
        let Ok(secret) = Secret::parse(&secret) else {
            continue;
        };
        let id = format!("evt_setup_{}", Uuid::new_v4().simple());
        let body = json!({
            "eventId": id,
            "name": super::events::SETUP_UPDATED,
            "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "data": {
                "step": step,
                "ok": ok,
                "detail": detail,
                "summary": summary,
                "readWith": {"tool": "read", "arguments": {"path": "source"}},
            }
        })
        .to_string();
        let mut headers = Vec::new();
        if let Some(id) = subscription.as_deref() {
            headers.push((super::events::SUBSCRIPTION_HEADER, id));
        }
        if let Some(value) = authorization.as_deref() {
            headers.push(("authorization", value));
        }
        if let Err(error) = sender
            .post(&url, &id, &secret, &headers, body.as_bytes())
            .await
        {
            tracing::warn!(%error, "setup webhook was not delivered");
        }
    }
}
