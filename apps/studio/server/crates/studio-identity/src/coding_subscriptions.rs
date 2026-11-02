//! Each member's own coding subscriptions for their thread minions (ADR 0006),
//! adapted from ax-bridge's credential pages.
//!
//! A Claude `claude setup-token` token becomes the member's provider in the
//! tenant's OpenShell gateway, written through sandbox access with Studio's
//! tenant principal, so sandboxes only ever see a placeholder. Studio records
//! only that it was saved. A Codex ChatGPT `auth.json` refreshes its own tokens,
//! so it is the documented in-sandbox exception: Studio keeps it only until the
//! lifecycle owner collects it into its private store (`codex_handoff`), then
//! clears it. Stored values are never returned, logged or placed on a command
//! line. The routes are configured exactly when the installation has sandbox access.
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
    sandbox_access::SandboxAccess,
};
use axum::{
    Json, Router,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::OnceLock;
use uuid::Uuid;

const TOKEN_PREFIX: &str = "sk-ant-oat01-";
const MAX_AUTH_JSON: usize = 32 * 1024;

fn access() -> Option<&'static SandboxAccess> {
    static ACCESS: OnceLock<Option<SandboxAccess>> = OnceLock::new();
    ACCESS.get_or_init(SandboxAccess::from_env).as_ref()
}

fn configured() -> AppResult<&'static SandboxAccess> {
    access().ok_or_else(|| {
        AppError::Unavailable(
            "Coding subscriptions need sandbox access, which this installation doesn't have."
                .into(),
        )
    })
}

fn unavailable() -> AppError {
    AppError::Unavailable("Storing the subscription failed. Try again.".into())
}

/// The provider name the thread-minion owner attaches for this member.
pub fn claude_provider(member: Uuid) -> String {
    format!("claude-sub-{}", &member.simple().to_string()[..12])
}

/// The organization a member's subscription is authorized within.
async fn organization(state: &AppState, member: Uuid) -> AppResult<Uuid> {
    sqlx::query_scalar(
        "SELECT org_id FROM memberships WHERE user_id=$1 AND active ORDER BY org_id LIMIT 1",
    )
    .bind(member)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Forbidden)
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/coding-subscriptions", get(status))
        .route(
            "/api/v1/coding-subscriptions/claude",
            put(save_claude).delete(remove_claude),
        )
        .route(
            "/api/v1/coding-subscriptions/codex",
            put(save_codex).delete(remove_codex),
        )
}

fn no_store(value: Value) -> Response {
    let mut response = Json(value).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

async fn status(State(state): State<AppState>, user: CurrentUser) -> AppResult<Response> {
    if access().is_none() {
        return Ok(no_store(json!({"configured":false})));
    }
    let row = sqlx::query(
        "SELECT claude_saved_at,codex_saved_at FROM member_coding_subscriptions WHERE user_id=$1",
    )
    .bind(user.user_id)
    .fetch_optional(&state.pool)
    .await?;
    let saved = |column: &str| {
        row.as_ref()
            .and_then(|row| row.get::<Option<chrono::DateTime<chrono::Utc>>, _>(column))
            .map(|at| at.to_rfc3339())
    };
    let (claude, codex) = (saved("claude_saved_at"), saved("codex_saved_at"));
    Ok(no_store(json!({
        "configured": true,
        "claude": {"connected": claude.is_some(), "savedAt": claude},
        "codex": {"connected": codex.is_some(), "savedAt": codex},
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClaudeToken {
    token: String,
}

async fn save_claude(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(body): Json<ClaudeToken>,
) -> AppResult<StatusCode> {
    let access = configured()?;
    let token = valid_token(&body.token).map_err(|m| AppError::Invalid(m.into()))?;
    let organization = organization(&state, user.user_id).await?;
    access
        .save_claude(
            &claude_provider(user.user_id),
            token,
            user.user_id,
            organization,
        )
        .await
        .map_err(|error| {
            tracing::error!(%error, "storing a Claude subscription failed");
            unavailable()
        })?;
    sqlx::query("INSERT INTO member_coding_subscriptions(user_id,claude_saved_at) VALUES($1,now()) ON CONFLICT(user_id) DO UPDATE SET claude_saved_at=now()")
        .bind(user.user_id)
        .execute(&state.pool)
        .await?;
    tracing::info!(member = %user.user_id, "stored Claude subscription");
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_claude(State(state): State<AppState>, user: CurrentUser) -> AppResult<StatusCode> {
    let access = configured()?;
    let organization = organization(&state, user.user_id).await?;
    access
        .delete(&claude_provider(user.user_id), user.user_id, organization)
        .await
        .map_err(|error| {
            tracing::error!(%error, "removing a Claude subscription failed");
            unavailable()
        })?;
    sqlx::query("UPDATE member_coding_subscriptions SET claude_saved_at=NULL WHERE user_id=$1")
        .bind(user.user_id)
        .execute(&state.pool)
        .await?;
    tracing::info!(member = %user.user_id, "removed Claude subscription");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CodexSignIn {
    auth_json: String,
}

async fn save_codex(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(body): Json<CodexSignIn>,
) -> AppResult<StatusCode> {
    configured()?;
    let auth_json = valid_auth_json(&body.auth_json).map_err(|m| AppError::Invalid(m.into()))?;
    sqlx::query("INSERT INTO member_coding_subscriptions(user_id,codex_saved_at,codex_revision,codex_handoff) VALUES($1,now(),1,$2) ON CONFLICT(user_id) DO UPDATE SET codex_saved_at=now(),codex_revision=member_coding_subscriptions.codex_revision+1,codex_handoff=$2")
        .bind(user.user_id)
        .bind(auth_json)
        .execute(&state.pool)
        .await?;
    tracing::info!(member = %user.user_id, "stored Codex sign-in for the lifecycle owner");
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_codex(State(state): State<AppState>, user: CurrentUser) -> AppResult<StatusCode> {
    configured()?;
    sqlx::query("UPDATE member_coding_subscriptions SET codex_saved_at=NULL,codex_handoff=NULL,codex_revision=codex_revision+1 WHERE user_id=$1")
        .bind(user.user_id)
        .execute(&state.pool)
        .await?;
    tracing::info!(member = %user.user_id, "removed Codex sign-in");
    Ok(StatusCode::NO_CONTENT)
}

/// What the lifecycle owner learns about a thread starter's subscriptions when it
/// provisions or activates the thread's first generation. A pending Codex
/// sign-in is returned once and cleared in the same transaction.
pub async fn owner_handoff(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    member: Uuid,
) -> AppResult<Value> {
    let row = sqlx::query("UPDATE member_coding_subscriptions m SET codex_handoff=NULL FROM (SELECT user_id,codex_handoff FROM member_coding_subscriptions WHERE user_id=$1 FOR UPDATE) old WHERE m.user_id=old.user_id RETURNING old.codex_handoff,m.codex_saved_at IS NOT NULL AS codex,m.codex_revision")
        .bind(member)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(match row {
        Some(row) => json!({
            "codexRevision": if row.get::<bool, _>("codex") { row.get::<i64, _>("codex_revision") } else { 0 },
            "codexAuth": row.get::<Option<String>, _>("codex_handoff"),
        }),
        None => json!({"codexRevision": 0, "codexAuth": null}),
    })
}

fn valid_token(raw: &str) -> Result<&str, &'static str> {
    let token = raw.trim();
    if !token.starts_with(TOKEN_PREFIX) {
        return Err(
            "That isn't a Claude Code token: it should start with sk-ant-oat01-. Run claude setup-token to get one.",
        );
    }
    if !(40..=400).contains(&token.len())
        || !token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(
            "That token looks truncated or has extra characters. Copy it again from claude setup-token.",
        );
    }
    Ok(token)
}

/// A ChatGPT sign-in, compacted: an object whose `tokens` carry access and refresh tokens.
fn valid_auth_json(raw: &str) -> Result<String, &'static str> {
    if raw.len() > MAX_AUTH_JSON {
        return Err("That's too large to be a Codex auth.json.");
    }
    let Ok(value) = serde_json::from_str::<Value>(raw.trim()) else {
        return Err("That isn't valid JSON. Paste the whole contents of auth.json.");
    };
    let tokens = &value["tokens"];
    let has = |key: &str| tokens[key].as_str().is_some_and(|t| !t.is_empty());
    if !(has("access_token") && has("refresh_token")) {
        return Err(
            "That auth.json has no ChatGPT sign-in. Run codex login and choose Sign in with ChatGPT.",
        );
    }
    serde_json::to_string(&value).map_err(|_| "That auth.json couldn't be read.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_claude_code_tokens_are_accepted() {
        let good = format!("{TOKEN_PREFIX}{}", "a".repeat(80));
        assert_eq!(valid_token(&format!("  {good}\n")), Ok(good.as_str()));
        assert!(valid_token("sk-ant-api03-abcdef").is_err());
        assert!(valid_token(&format!("{TOKEN_PREFIX}short")).is_err());
        assert!(valid_token(&format!("{good} extra")).is_err());
    }

    #[test]
    fn only_chatgpt_sign_ins_are_accepted() {
        let good = r#" {"auth_mode":"chatgpt","tokens":{"access_token":"a","refresh_token":"r"}} "#;
        let stored = valid_auth_json(good).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&stored).unwrap()["tokens"]["refresh_token"],
            "r"
        );
        assert!(valid_auth_json(r#"{"OPENAI_API_KEY":"sk-x"}"#).is_err());
        assert!(valid_auth_json(r#"{"tokens":{"access_token":"a","refresh_token":""}}"#).is_err());
        assert!(valid_auth_json("not json").is_err());
        assert!(valid_auth_json(&"x".repeat(MAX_AUTH_JSON + 1)).is_err());
    }

    #[test]
    fn provider_name_matches_the_thread_minion_owner() {
        let member = Uuid::parse_str("0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0").unwrap();
        // The minion owner attaches 'claude-sub-' + the first 12 hex digits of the actor ID.
        assert_eq!(claude_provider(member), "claude-sub-0f1e2d3c4b5a");
    }
}
