//! One Slack DM to each instance admin for a team-model outage. A recorded send is
//! not repeated until a call on the team key succeeds. "Admins have been told" is
//! shown only after a recorded send.

use super::fallback::long_lasting_reason;
use crate::{AppState, error::AppResult};
use sqlx::Row;
use uuid::Uuid;

pub(crate) const TOLD: &str = "Admins have been told.";

fn people_url(origin: &str) -> String {
    crate::system_mcp::links::SettingsPage::OrganizationPeople.url(origin)
}

fn inference_url(origin: &str) -> String {
    crate::system_mcp::links::SettingsPage::InstanceInference.url(origin)
}

pub(crate) fn tell_admin_markdown(origin: &str) -> String {
    format!("[Tell an admin]({})", people_url(origin))
}

pub(crate) fn tell_admin_slack(origin: &str) -> String {
    format!("<{}|Tell an admin>", people_url(origin))
}

pub(crate) fn notice(told: bool, slack: bool, origin: &str) -> String {
    if told {
        TOLD.to_owned()
    } else if slack {
        tell_admin_slack(origin)
    } else {
        tell_admin_markdown(origin)
    }
}

pub(crate) fn admin_dm(provider: &str, error: &str, since: &str, origin: &str) -> String {
    let url = inference_url(origin);
    let label = crate::system_mcp::links::SettingsPage::InstanceInference.label();
    format!(
        "The team's model failed. Provider: {provider}. Error: {error}. Since: {since}. Fix it in <{url}|{label}>."
    )
}

fn error_plain(reason: &str) -> &'static str {
    match reason {
        "team_model_out_of_credit" => "the team's model account is out of credit",
        "team_model_key_invalid" => "the team's model key no longer works",
        "team_model_not_offered" => "the team's chosen model is no longer offered",
        _ => "I can't reach the team's model",
    }
}

fn provider_label(library: &str) -> &'static str {
    match library {
        "anthropic" => "Anthropic",
        "openai" => "OpenAI",
        "openrouter" => "OpenRouter",
        "tuara" => "Tuara",
        "openai-compatible" => "OpenAI-compatible",
        "bedrock" => "Amazon Bedrock",
        _ => "the team's provider",
    }
}

/// Try to DM linked instance admins once, and return whether a send is recorded.
pub(crate) async fn ensure_notified(state: &AppState, org: Uuid, reason: &str) -> AppResult<bool> {
    if !long_lasting_reason(reason) {
        return Ok(false);
    }
    if recorded(&state.pool, org).await? {
        return Ok(true);
    }
    let provider = team_provider(&state.pool).await?;
    let error = error_plain(reason);
    notify_admins(state, org, &provider, error).await?;
    recorded(&state.pool, org).await
}

pub(crate) async fn notice_for(
    state: &AppState,
    org: Uuid,
    reason: &str,
    slack: bool,
) -> AppResult<Option<String>> {
    if !long_lasting_reason(reason) {
        return Ok(None);
    }
    let told = ensure_notified(state, org, reason).await.unwrap_or(false);
    Ok(Some(notice(told, slack, state.config.origin())))
}

/// A successful turn on the team key ends the open outage.
pub(crate) async fn end_if_team_success(pool: &sqlx::PgPool, conversation: Uuid) -> AppResult<()> {
    let granted: bool = sqlx::query_scalar(
        "SELECT EXISTS(\
            SELECT 1 FROM chat_prompts \
            WHERE kind='model_fallback' AND state='answered' AND target_id=$1\
         ) OR EXISTS(\
            SELECT 1 FROM intelligence_native_inputs i \
            WHERE conversation_id=$1 AND native_request->>'kind'='model_fallback' \
              AND state='resolved' AND reply_value->>'accept'='true' \
              AND NOT EXISTS (SELECT 1 FROM conversation_question_endings e \
                              WHERE e.conversation_id=i.conversation_id \
                                AND e.input_request_id=i.input_request_id)\
         )",
    )
    .bind(conversation)
    .fetch_one(pool)
    .await?;
    if granted {
        return Ok(());
    }
    let org: Option<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_optional(pool)
            .await?;
    let Some(org) = org else {
        return Ok(());
    };
    sqlx::query("UPDATE organizations SET model_outage_notified_at=NULL WHERE id=$1")
        .bind(org)
        .execute(pool)
        .await?;
    Ok(())
}

async fn team_provider(pool: &sqlx::PgPool) -> AppResult<String> {
    let library: Option<String> = sqlx::query_scalar(
        "SELECT library_id FROM provider_connections \
         WHERE tenant_id=$1 AND scope='instance' AND state='active' AND selected \
         ORDER BY updated_at DESC NULLS LAST, id LIMIT 1",
    )
    .bind(super::tenant()?)
    .fetch_optional(pool)
    .await?;
    Ok(provider_label(library.as_deref().unwrap_or("")).to_owned())
}

async fn recorded(pool: &sqlx::PgPool, org: Uuid) -> AppResult<bool> {
    sqlx::query_scalar("SELECT model_outage_notified_at IS NOT NULL FROM organizations WHERE id=$1")
        .bind(org)
        .fetch_one(pool)
        .await
        .map_err(Into::into)
}

async fn notify_admins(state: &AppState, org: Uuid, provider: &str, error: &str) -> AppResult<()> {
    let Some(config) = crate::auth::identity::IdentityConfig::from_env()? else {
        return Ok(());
    };
    let started = chrono::Utc::now();
    let since = started.format("%-d %b %Y, %H:%M UTC").to_string();
    let origin = state.config.origin();
    let text = admin_dm(provider, error, &since, origin);
    let rows = sqlx::query(
        "SELECT DISTINCT u.id AS admin_id, l.external_user_id, i.id AS install_id, i.token_reference \
         FROM identity_administrators a \
         JOIN external_identities e ON e.id=a.identity_id \
         JOIN users u ON u.id=e.user_id AND u.active \
         JOIN chat_links l ON l.actor_id=u.id AND l.revoked_at IS NULL \
         JOIN chat_installs i ON i.id=l.install_id AND i.org_id=$1 \
           AND i.provider='slack' AND i.revoked_at IS NULL \
         WHERE e.issuer=$2 \
         ORDER BY u.id",
    )
    .bind(org)
    .bind(&config.issuer)
    .fetch_all(&state.pool)
    .await?;
    let mut sent = false;
    for row in rows {
        let slack_user: String = row.get("external_user_id");
        let install: Uuid = row.get("install_id");
        let token_reference: String = row.get("token_reference");
        let token = match crate::variables::secret_store::read(install, &token_reference).await {
            Ok(token) => token,
            Err(error) => {
                tracing::warn!(%error, %install, "could not read Slack token for outage DM");
                continue;
            }
        };
        if let Err(error) =
            crate::chat::slack::api::send_dm_mrkdwn(&token, &slack_user, &text).await
        {
            tracing::warn!(%error, "outage DM to an instance admin failed");
            continue;
        }
        sent = true;
    }
    if sent {
        sqlx::query(
            "UPDATE organizations SET model_outage_notified_at=now() \
             WHERE id=$1 AND model_outage_notified_at IS NULL",
        )
        .bind(org)
        .execute(&state.pool)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://studio.example";

    #[test]
    fn told_only_after_a_recorded_send() {
        assert_eq!(notice(true, false, ORIGIN), "Admins have been told.");
        assert_eq!(notice(true, true, ORIGIN), "Admins have been told.");
        let studio = notice(false, false, ORIGIN);
        assert!(studio.contains(&people_url(ORIGIN)), "{studio}");
        assert!(studio.contains("Tell an admin"), "{studio}");
        let slack = notice(false, true, ORIGIN);
        assert!(
            slack.contains(&format!("<{}|Tell an admin>", people_url(ORIGIN))),
            "{slack}"
        );
        assert!(!slack.contains("Admins have been told"));
        assert!(!studio.contains("foundry.tryhamster.com"));
    }

    #[test]
    fn the_admin_dm_names_provider_error_and_the_inference_page() {
        let text = admin_dm(
            "Anthropic",
            "the team's model account is out of credit",
            "21 Dec 2026, 00:05 UTC",
            ORIGIN,
        );
        assert!(text.contains("Provider: Anthropic"), "{text}");
        assert!(text.contains("out of credit"), "{text}");
        assert!(text.contains("Since: 21 Dec 2026"), "{text}");
        assert!(
            text.contains(&format!(
                "<{}|Settings → Instance → Inference>",
                inference_url(ORIGIN)
            )),
            "{text}"
        );
        assert!(!text.contains("Chief"), "{text}");
        assert!(!text.contains("foundry.tryhamster.com"), "{text}");
    }
}
