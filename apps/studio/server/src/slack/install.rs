//! An organization connects its own internal Slack app (Settings → Integrations). Studio gives
//! the manifest with this instance's Request URL, takes the bot token and signing secret once,
//! checks the token with Slack's `auth.test`, and keeps both in the secret store. Reads only say
//! that they are set; the values never come back.
use crate::{
    AppState,
    error::{AppError, AppResult},
    variables::secret_store,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use studio_identity::auth::CurrentUser;
use uuid::Uuid;

/// Slack's Web API; a live eval points it at a stub.
fn api_base() -> String {
    studio_core::env::var("STUDIO_SLACK_API_URL").unwrap_or_else(|_| "https://slack.com/api".into())
}

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/admin/organizations/{org}/slack",
        get(status).put(save).delete(remove),
    )
}

/// The URL Slack posts events to for this organization.
pub(crate) fn request_url(origin: &str, org: Uuid) -> String {
    format!("{}/api/v1/slack/events/{org}", origin.trim_end_matches('/'))
}

/// The app manifest an admin pastes into Slack ("Create an app" → "From a manifest").
pub(crate) fn manifest(request_url: &str) -> Value {
    json!({
        "display_information": {
            "name": "Hamster OSS",
            "description": "Ask your team's Supabuild agent from Slack; updates come back in the same thread."
        },
        "features": {
            "bot_user": {"display_name": "Hamster OSS", "always_online": true},
            "app_home": {"messages_tab_enabled": true, "messages_tab_read_only_enabled": false}
        },
        "oauth_config": {"scopes": {"bot": [
            "app_mentions:read", "chat:write", "im:history", "im:read", "im:write",
            "channels:history", "groups:history", "users:read"
        ]}},
        "settings": {
            "event_subscriptions": {
                "request_url": request_url,
                "bot_events": ["app_mention", "message.im", "message.channels", "message.groups"]
            },
            "org_deploy_enabled": false,
            "socket_mode_enabled": false,
            "token_rotation_enabled": false
        }
    })
}

async fn require_admin(state: &AppState, user: &CurrentUser, org: Uuid) -> AppResult<()> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await
}

async fn status(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Json<Value>> {
    require_admin(&state, &user, org).await?;
    let url = request_url(state.config.origin(), org);
    let row = sqlx::query(
        "SELECT slack_team_id,bot_user_id,verified_at,created_at FROM slack_installs WHERE org_id=$1 AND revoked_at IS NULL",
    )
    .bind(org)
    .fetch_optional(&state.pool)
    .await?;
    let install = row.map(|r| {
        json!({
            "slackTeamId": r.get::<Option<String>, _>("slack_team_id"),
            "botUserId": r.get::<Option<String>, _>("bot_user_id"),
            "verifiedAt": r.get::<Option<chrono::DateTime<chrono::Utc>>, _>("verified_at"),
            "connectedAt": r.get::<chrono::DateTime<chrono::Utc>, _>("created_at"),
        })
    });
    Ok(Json(json!({
        "available": secret_store::available(),
        "requestUrl": url,
        "manifest": manifest(&url),
        "install": install,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Credentials {
    bot_token: String,
    signing_secret: String,
}

/// Checks the shape of what an admin pasted, without echoing either value.
fn validate(input: &Credentials) -> AppResult<()> {
    let token = input.bot_token.trim();
    if !token.starts_with("xoxb-") || token.len() > 256 || token.contains(char::is_whitespace) {
        return Err(AppError::Invalid(
            "The bot token must be the Bot User OAuth Token, which starts with xoxb-. Find it under OAuth & Permissions in your Slack app.".into(),
        ));
    }
    let secret = input.signing_secret.trim();
    if secret.len() < 16 || secret.len() > 128 || !secret.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(AppError::Invalid(
            "The signing secret is not valid. Copy it from Basic Information → App Credentials in your Slack app.".into(),
        ));
    }
    Ok(())
}

/// Slack's `auth.test` for the token: the workspace and bot user it belongs to.
async fn auth_test(token: &str) -> AppResult<(String, String)> {
    let response: Value = reqwest::Client::new()
        .post(format!("{}/auth.test", api_base()))
        .bearer_auth(token)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| {
            AppError::Unavailable("Studio could not reach Slack. Try again in a moment.".into())
        })?
        .json()
        .await
        .map_err(|_| {
            AppError::Unavailable("Slack sent an answer Studio could not read. Try again.".into())
        })?;
    if response["ok"] != json!(true) {
        let code = response["error"].as_str().unwrap_or("unknown");
        tracing::warn!(slack_error = code, "slack auth.test refused the bot token");
        return Err(AppError::Invalid(format!(
            "Slack did not accept the bot token ({code}). Install the app to your workspace, then copy its Bot User OAuth Token again."
        )));
    }
    let team = response["team_id"].as_str().unwrap_or_default().to_owned();
    let bot = response["user_id"].as_str().unwrap_or_default().to_owned();
    Ok((team, bot))
}

async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
    Json(input): Json<Credentials>,
) -> AppResult<Json<Value>> {
    require_admin(&state, &user, org).await?;
    validate(&input)?;
    if !secret_store::available() {
        return Err(AppError::Unavailable(
            "Credential storage is not set up on this instance, so the Slack app cannot be saved."
                .into(),
        ));
    }
    let (team, bot) = auth_test(input.bot_token.trim()).await?;
    let install = Uuid::new_v4();
    let token_ref = secret_store::store(install, Uuid::new_v4(), input.bot_token.trim()).await?;
    let secret_ref =
        secret_store::store(install, Uuid::new_v4(), input.signing_secret.trim()).await?;
    let mut tx = state.pool.begin().await?;
    let replaced: Vec<(Uuid, String, String)> = sqlx::query_as(
        "UPDATE slack_installs SET revoked_at=now(), updated_at=now() WHERE org_id=$1 AND revoked_at IS NULL RETURNING id,bot_token_reference,signing_secret_reference",
    )
    .bind(org)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO slack_installs(id,org_id,slack_team_id,bot_user_id,signing_secret_reference,bot_token_reference,created_by) VALUES($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(install)
    .bind(org)
    .bind(&team)
    .bind(&bot)
    .bind(&secret_ref)
    .bind(&token_ref)
    .bind(user.user_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    revoke_secrets(replaced).await;
    tracing::info!(%org, %install, slack_team = %team, "slack app connected");
    status(State(state), user, Path(org)).await
}

async fn remove(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<StatusCode> {
    require_admin(&state, &user, org).await?;
    let removed: Vec<(Uuid, String, String)> = sqlx::query_as(
        "UPDATE slack_installs SET revoked_at=now(), updated_at=now() WHERE org_id=$1 AND revoked_at IS NULL RETURNING id,bot_token_reference,signing_secret_reference",
    )
    .bind(org)
    .fetch_all(&state.pool)
    .await?;
    revoke_secrets(removed).await;
    Ok(StatusCode::NO_CONTENT)
}

/// A replaced or removed install's secrets are deleted; a failure leaves an unused secret, logged.
async fn revoke_secrets(installs: Vec<(Uuid, String, String)>) {
    for (install, token, secret) in installs {
        for reference in [token, secret] {
            if let Err(error) = secret_store::revoke(install, &reference).await {
                tracing::warn!(%install, %error, "could not delete a replaced slack secret");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_points_slack_at_this_instance() {
        let url = request_url("https://team.example.dev/", Uuid::nil());
        assert_eq!(
            url,
            "https://team.example.dev/api/v1/slack/events/00000000-0000-0000-0000-000000000000"
        );
        let m = manifest(&url);
        assert_eq!(m["settings"]["event_subscriptions"]["request_url"], url);
        assert_eq!(m["settings"]["socket_mode_enabled"], false);
        assert!(
            m["oauth_config"]["scopes"]["bot"]
                .as_array()
                .unwrap()
                .contains(&json!("chat:write"))
        );
    }

    #[test]
    fn refuses_pasted_values_of_the_wrong_kind() {
        let ok = Credentials {
            bot_token: "xoxb-1-2-abc".into(),
            signing_secret: "8f742231b10e8888abcd99yyyzzz85a5".into(),
        };
        assert!(validate(&ok).is_ok());
        let user_token = Credentials {
            bot_token: "xoxp-1-2".into(),
            ..ok
        };
        assert!(validate(&user_token).is_err());
        let short = Credentials {
            bot_token: "xoxb-1".into(),
            signing_secret: "abc".into(),
        };
        assert!(validate(&short).is_err());
    }
}
