//! One Slack DM to each instance admin for a team-model outage. The send is claimed
//! before the first DM, so two failures at once produce one round of DMs. A page
//! read never sends. A successful team-model turn clears the claim.

use super::fallback::long_lasting_reason;
use crate::{AppState, error::AppResult};
use sqlx::Row;
use uuid::Uuid;

pub(crate) const TOLD_PREFIX: &str =
    "Only an admin can switch the team to another provider. I've told them: ";
pub(crate) const ASK_PREFIX: &str = "Ask ";

fn models_url(origin: &str) -> String {
    crate::system_mcp::links::SettingsPage::instance_models_url(origin)
}

fn models_label() -> &'static str {
    "Settings → Instance → Inference → Models"
}

/// Admin recovery: the Models page, and nothing else.
pub(crate) fn admin_line(slack: bool, origin: &str) -> String {
    let url = models_url(origin);
    if slack {
        format!("<{}|{}>", url, super::fallback::CHOOSE_ANOTHER)
    } else {
        format!("[{}]({})", super::fallback::CHOOSE_ANOTHER, url)
    }
}

/// Non-admin recovery. Names the instance admins. Never links to Settings.
pub(crate) fn member_line(told: bool, names: &str) -> String {
    if told {
        format!("{TOLD_PREFIX}{names}.")
    } else {
        format!("{ASK_PREFIX}{names}.")
    }
}

pub(crate) fn admin_dm(error: &str, since: &str, origin: &str) -> String {
    let url = models_url(origin);
    format!(
        "The team's model failed. {error}. Since: {since}. Choose another provider in <{url}|{}>.",
        models_label()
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

/// The copy for this viewer. Reads the recorded send and does not send a DM.
pub(crate) async fn notice_for(
    state: &AppState,
    org: Uuid,
    viewer: Uuid,
    reason: &str,
    slack: bool,
) -> AppResult<Option<String>> {
    if !long_lasting_reason(reason) {
        return Ok(None);
    }
    let told = recorded(&state.pool, org).await.unwrap_or(false);
    let admin = crate::auth::identity::installation_administrator(&state.pool, viewer)
        .await
        .unwrap_or(false);
    let origin = state.config.origin();
    if admin {
        return Ok(Some(admin_line(slack, origin)));
    }
    let names = admin_names(state)
        .await
        .unwrap_or_else(|_| "an instance admin".into());
    Ok(Some(member_line(told, &names)))
}

/// Claim the outage and DM linked instance admins once. A later failure sees the claim.
pub(crate) async fn ensure_notified(state: &AppState, org: Uuid, reason: &str) -> AppResult<bool> {
    if !long_lasting_reason(reason) {
        return Ok(false);
    }
    if !claim(&state.pool, org).await? {
        return recorded(&state.pool, org).await;
    }
    let error = error_plain(reason);
    if notify_admins(state, org, error).await? {
        return Ok(true);
    }
    release(&state.pool, org).await?;
    Ok(false)
}

/// A successful turn on the team model ends the open outage.
pub(crate) async fn end_if_team_success(pool: &sqlx::PgPool, conversation: Uuid) -> AppResult<()> {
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

/// After a stored transcript batch, DM admins once for a long-lasting team-model failure.
pub(crate) async fn note_stored_failures(
    state: &AppState,
    conversation: Uuid,
    events: &[serde_json::Value],
) {
    let Some(reason) = events.iter().rev().find_map(|event| {
        studio_core::turn_failure::TurnFailure::from_event(event)
            .map(|failure| failure.code)
            .filter(|code| long_lasting_reason(code))
    }) else {
        return;
    };
    let Ok(Some(org)) =
        sqlx::query_scalar::<_, Uuid>("SELECT org_id FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_optional(&state.pool)
            .await
    else {
        return;
    };
    let _ = ensure_notified(state, org, &reason).await;
}

async fn recorded(pool: &sqlx::PgPool, org: Uuid) -> AppResult<bool> {
    sqlx::query_scalar("SELECT model_outage_notified_at IS NOT NULL FROM organizations WHERE id=$1")
        .bind(org)
        .fetch_one(pool)
        .await
        .map_err(Into::into)
}

async fn claim(pool: &sqlx::PgPool, org: Uuid) -> AppResult<bool> {
    let claimed = sqlx::query(
        "UPDATE organizations SET model_outage_notified_at=now() \
         WHERE id=$1 AND model_outage_notified_at IS NULL",
    )
    .bind(org)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(claimed == 1)
}

async fn release(pool: &sqlx::PgPool, org: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE organizations SET model_outage_notified_at=NULL WHERE id=$1")
        .bind(org)
        .execute(pool)
        .await?;
    Ok(())
}

async fn admin_names(state: &AppState) -> AppResult<String> {
    let Some(config) = crate::auth::identity::IdentityConfig::from_env()? else {
        return Ok("an instance admin".into());
    };
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT COALESCE(NULLIF(btrim(u.name), ''), 'an admin') \
         FROM identity_administrators a \
         JOIN external_identities e ON e.id=a.identity_id \
         JOIN users u ON u.id=e.user_id AND u.active \
         WHERE e.issuer=$1 \
         ORDER BY 1",
    )
    .bind(&config.issuer)
    .fetch_all(&state.pool)
    .await?;
    Ok(join_names(&rows))
}

fn join_names(names: &[String]) -> String {
    match names {
        [] => "an instance admin".into(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        many => {
            let last = many
                .last()
                .map(String::as_str)
                .unwrap_or("an instance admin");
            let head = many[..many.len() - 1].join(", ");
            format!("{head}, and {last}")
        }
    }
}

async fn notify_admins(state: &AppState, org: Uuid, error: &str) -> AppResult<bool> {
    let Some(config) = crate::auth::identity::IdentityConfig::from_env()? else {
        return Ok(false);
    };
    let since = chrono::Utc::now()
        .format("%-d %b %Y, %H:%M UTC")
        .to_string();
    let text = admin_dm(error, &since, state.config.origin());
    let rows = sqlx::query(
        "SELECT DISTINCT l.external_user_id, i.id AS install_id, i.token_reference \
         FROM identity_administrators a \
         JOIN external_identities e ON e.id=a.identity_id \
         JOIN users u ON u.id=e.user_id AND u.active \
         JOIN chat_links l ON l.actor_id=u.id AND l.revoked_at IS NULL \
         JOIN chat_installs i ON i.id=l.install_id AND i.org_id=$1 \
           AND i.provider='slack' AND i.revoked_at IS NULL \
         WHERE e.issuer=$2 \
         ORDER BY l.external_user_id",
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
    Ok(sent)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORIGIN: &str = "https://studio.example";

    #[test]
    fn the_three_copy_variants_and_the_models_link() {
        let models = models_url(ORIGIN);
        assert!(
            models.contains("#settings/instance-inference?tab=models"),
            "{models}"
        );
        assert!(!models.contains("personal-inference"), "{models}");
        let admin = admin_line(false, ORIGIN);
        assert!(
            admin.contains(&format!("[Choose another provider]({models})")),
            "{admin}"
        );
        assert!(!admin.contains("I've told them"), "{admin}");
        assert!(!admin.contains("personal-inference"), "{admin}");
        let slack = admin_line(true, ORIGIN);
        assert!(
            slack.contains(&format!("<{models}|Choose another provider>")),
            "{slack}"
        );
        let told = member_line(true, "Ada and Lin");
        assert_eq!(
            told,
            "Only an admin can switch the team to another provider. I've told them: Ada and Lin."
        );
        assert!(!told.contains("#settings"), "{told}");
        let ask = member_line(false, "Ada");
        assert_eq!(ask, "Ask Ada.");
        assert!(!ask.contains("Choose another provider"), "{ask}");
        let dm = admin_dm(
            "the team's model account is out of credit",
            "21 Dec 2026, 00:05 UTC",
            ORIGIN,
        );
        assert!(dm.contains("out of credit"), "{dm}");
        assert!(
            dm.contains(&format!("<{models}|{}>", models_label())),
            "{dm}"
        );
        assert!(!dm.contains("Provider:"), "{dm}");
        assert!(!dm.contains("@"), "{dm}");
        assert!(!dm.contains("personal-inference"), "{dm}");
        assert!(!dm.contains("foundry.tryhamster.com"), "{dm}");
    }

    #[test]
    fn names_join_without_an_at_mention() {
        assert_eq!(join_names(&[]), "an instance admin");
        assert_eq!(join_names(&["Ada".into()]), "Ada");
        assert_eq!(join_names(&["Ada".into(), "Lin".into()]), "Ada and Lin");
        assert_eq!(
            join_names(&["Ada".into(), "Lin".into(), "Mo".into()]),
            "Ada, Lin, and Mo"
        );
    }
}
