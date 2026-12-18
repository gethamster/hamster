//! A running build took a member's Slack reply: the app marks that reply with an :eyes:
//! reaction and posts nothing (decision "A running delivery takes authorized comments and
//! confirms receipt after the sandbox accepts them"). Studio shows the same receipt as
//! "Picked up by" under the comment (`team_work::comments`).
//!
//! The reaction is a courtesy after the receipt committed: a Slack failure is logged and the
//! Studio mark stands. A comment that did not land is told in words, not here.
use serde_json::Value;
use uuid::Uuid;

use crate::AppState;
use crate::error::AppResult;

/// The reaction that says the build took the reply.
pub(crate) const EMOJI: &str = "eyes";

/// Reacts to the Slack message behind `entry`, if the build accepted one that came from Slack.
pub(crate) async fn acknowledge(state: &AppState, entry: Option<Uuid>) {
    let Some(entry) = entry else {
        return;
    };
    if let Err(error) = react(state, entry).await {
        tracing::warn!(%error, %entry, "build receipt reaction not added in Slack");
    }
}

async fn react(state: &AppState, entry: Uuid) -> AppResult<()> {
    let data: Option<Value> = sqlx::query_scalar("SELECT data FROM thread_activity WHERE id=$1")
        .bind(entry)
        .fetch_optional(&state.pool)
        .await?;
    let Some((install, channel, ts)) = data.as_ref().and_then(slack_message) else {
        return Ok(());
    };
    let Some(install) = super::install(state, install).await? else {
        return Ok(());
    };
    if install.provider != super::Provider::Slack {
        return Ok(());
    }
    super::slack::api::react(&install.token, &channel, &ts, EMOJI).await
}

/// Where a Slack reply sits, from its comment's data: only a reply that came from Slack.
pub(crate) fn slack_message(data: &Value) -> Option<(Uuid, String, String)> {
    if data["via"] != "slack" {
        return None;
    }
    let at = &data["slackMessage"];
    Some((
        at["install"].as_str()?.parse().ok()?,
        at["channel"].as_str()?.to_owned(),
        at["ts"].as_str()?.to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_slack_reply_with_its_location_is_reacted_to() {
        let install = Uuid::new_v4();
        let at = json!({"install": install, "channel": "C1", "ts": "1700.0002"});
        assert_eq!(
            slack_message(&json!({"via": "slack", "slackMessage": at})),
            Some((install, "C1".into(), "1700.0002".into()))
        );
        assert_eq!(
            slack_message(&json!({"via": "studio", "slackMessage": at})),
            None
        );
        assert_eq!(slack_message(&json!({"via": "slack"})), None);
        assert_eq!(
            slack_message(
                &json!({"via": "slack", "slackMessage": {"install": install, "channel": "C1"}})
            ),
            None
        );
    }
}
