//! Fresh provider evidence; public channels have readers outside their member list.
use adam_channel_slack::api::SlackRequestFn;
use anyhow::{Context, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub async fn verify(
    requester: &SlackRequestFn,
    workspace: &str,
    channel: &str,
) -> anyhow::Result<Value> {
    let installation = requester("auth.test", json!({}))
        .await
        .map_err(|_| anyhow::anyhow!("Slack installation verification unavailable"))?;
    ensure!(
        installation.is_ok() && installation.string("team_id") == Some(workspace),
        "Slack workspace mismatch"
    );
    let bot = installation
        .string("user_id")
        .context("Slack bot identity unavailable")?;
    let info = requester("conversations.info", json!({"channel":channel}))
        .await
        .map_err(|_| anyhow::anyhow!("Slack destination verification unavailable"))?;
    ensure!(info.is_ok(), "Slack destination verification unavailable");
    let destination = info
        .get("channel")
        .context("Slack destination unavailable")?;
    ensure!(
        destination["id"] == channel
            && (destination["is_im"] == true
                || destination["is_mpim"] == true
                || destination["is_private"] == true),
        "Slack destination must have a verifiable private audience"
    );
    let mut cursor = String::new();
    let mut members = BTreeSet::new();
    let mut complete = false;
    for _ in 0..5 {
        let response = requester(
            "conversations.members",
            json!({"channel":channel,"limit":100,"cursor":cursor}),
        )
        .await
        .map_err(|_| anyhow::anyhow!("Slack audience verification unavailable"))?;
        ensure!(response.is_ok(), "Slack audience verification unavailable");
        for member in response
            .get("members")
            .and_then(Value::as_array)
            .context("Slack member list unavailable")?
        {
            let id = member
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 100 && !s.chars().any(char::is_control))
                .context("Invalid Slack member identity")?;
            if id != bot {
                members.insert(id.to_owned());
            }
        }
        ensure!(
            members.len() <= 50,
            "Slack audience exceeds verification bound"
        );
        cursor = response
            .get("response_metadata")
            .and_then(|v| v.get("next_cursor"))
            .and_then(Value::as_str)
            .context("Slack pagination evidence unavailable")?
            .to_owned();
        ensure!(cursor.len() <= 512, "Slack pagination exceeds bound");
        if cursor.is_empty() {
            complete = true;
            break;
        }
    }
    ensure!(
        complete && !members.is_empty(),
        "Slack audience is incomplete"
    );
    for member in &members {
        let response = requester("users.info", json!({"user":member}))
            .await
            .map_err(|_| anyhow::anyhow!("Slack member verification unavailable"))?;
        let user = response.get("user").context("Slack member unavailable")?;
        ensure!(
            response.is_ok()
                && user["id"] == *member
                && user["is_bot"] == false
                && user["deleted"] == false,
            "Slack recipient is not an active human"
        );
    }
    Ok(json!({"workspaceId":workspace,"channelId":channel,"private":true,"members":members}))
}

pub fn parse_reply(text: &str) -> Option<(&str, &str)> {
    let text = text.trim();
    let tail = text.strip_prefix("answer ")?;
    let (request, answer) = tail.split_once(": ")?;
    if request.is_empty()
        || request.len() > 512
        || request.chars().any(char::is_whitespace)
        || answer.trim().is_empty()
        || answer.len() > 16000
    {
        return None;
    }
    Some((request, answer.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    #[tokio::test]
    async fn verifies_only_complete_private_human_audiences() {
        for private in [true, false] {
            let requester: SlackRequestFn = Arc::new(move |method, _| {
                let method = method.to_owned();
                Box::pin(async move {
                    let value = match method.as_str() {
                        "auth.test" => json!({"ok":true,"team_id":"T1","user_id":"B1"}),
                        "conversations.info" => {
                            json!({"ok":true,"channel":{"id":"C1","is_private":private}})
                        }
                        "conversations.members" => {
                            json!({"ok":true,"members":["B1","U1"],"response_metadata":{"next_cursor":""}})
                        }
                        "users.info" => {
                            json!({"ok":true,"user":{"id":"U1","is_bot":false,"deleted":false}})
                        }
                        _ => panic!("Unexpected provider call"),
                    };
                    Ok(adam_channel_slack::api::SlackApiResponseEnvelope(
                        value.as_object().unwrap().clone(),
                    ))
                })
            });
            assert_eq!(verify(&requester, "T1", "C1").await.is_ok(), private);
            assert!(verify(&requester, "T2", "C1").await.is_err());
        }
    }
    #[test]
    fn explicit_server_request_reference_is_required() {
        assert_eq!(
            parse_reply("answer call_1: useful context"),
            Some(("call_1", "useful context"))
        );
        assert!(parse_reply("yes").is_none());
        assert!(parse_reply("answer call_1: ").is_none());
    }
}
