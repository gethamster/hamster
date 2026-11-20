//! The Slack adapter: Slack's conventions for each stage the chat core runs (see `chat`).
//! Each organization uses its own internal Slack app, made from the manifest below.
pub mod api;
pub mod verify;

use super::{Connected, Credentials, Inbound, Message};
use crate::error::{AppError, AppResult};
use axum::http::HeaderMap;
use serde::Deserialize;
use serde_json::{Value, json};

/// Connect: what the admin pastes into Slack ("Create an app" → "From a manifest").
pub(crate) fn setup(request_url: &str) -> Value {
    json!({ "manifest": manifest(request_url) })
}

fn manifest(request_url: &str) -> Value {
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Pasted {
    bot_token: String,
    signing_secret: String,
}

/// Connect: the bot token and signing secret an admin pasted, checked for shape without
/// echoing either value.
pub(crate) fn credentials(input: &Value) -> AppResult<Credentials> {
    let pasted: Pasted = serde_json::from_value(input.clone()).map_err(|_| {
        AppError::Invalid("Paste the Bot User OAuth Token and the Signing Secret.".into())
    })?;
    let token = pasted.bot_token.trim();
    if !token.starts_with("xoxb-") || token.len() > 256 || token.contains(char::is_whitespace) {
        return Err(AppError::Invalid(
            "The bot token must be the Bot User OAuth Token, which starts with xoxb-. Find it under OAuth & Permissions in your Slack app.".into(),
        ));
    }
    let secret = pasted.signing_secret.trim();
    if secret.len() < 16 || secret.len() > 128 || !secret.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(AppError::Invalid(
            "The signing secret is not valid. Copy it from Basic Information → App Credentials in your Slack app.".into(),
        ));
    }
    Ok(Credentials {
        token: token.to_owned(),
        verification: Some(secret.to_owned()),
    })
}

/// Connect: Slack's `auth.test` proves the token works and names its workspace and bot user.
pub(crate) async fn check(credentials: &Credentials) -> AppResult<Connected> {
    let response = api::request(&credentials.token, "auth.test", json!({})).await?;
    if response["ok"] != json!(true) {
        let code = response["error"].as_str().unwrap_or("unknown");
        tracing::warn!(slack_error = code, "slack auth.test refused the bot token");
        return Err(AppError::Invalid(format!(
            "Slack did not accept the bot token ({code}). Install the app to your workspace, then copy its Bot User OAuth Token again."
        )));
    }
    Ok(Connected {
        workspace_id: response["team_id"].as_str().unwrap_or_default().to_owned(),
        workspace_name: response["team"].as_str().unwrap_or_default().chars().take(256).collect(),
        app_user_id: response["user_id"].as_str().unwrap_or_default().to_owned(),
    })
}

/// Ingress: Slack signs each request with the app's signing secret (`v0=` HMAC, 5-minute window).
pub(crate) fn verify(secret: Option<&str>, headers: &HeaderMap, body: &[u8]) -> bool {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let Some(secret) = secret else {
        return false;
    };
    verify::check(
        secret.as_bytes(),
        header("x-slack-request-timestamp"),
        header("x-slack-signature"),
        body,
        chrono::Utc::now().timestamp(),
    )
    .inspect_err(|refused| tracing::warn!(?refused, "slack request refused"))
    .is_ok()
}

/// Ingress: what a verified Slack request carries. `None` for a request Studio cannot read.
pub(crate) fn inbound(body: &[u8]) -> Option<Inbound> {
    let envelope: Value = serde_json::from_slice(body).ok()?;
    Some(match envelope["type"].as_str()? {
        // Slack checks the Request URL when an admin saves it.
        "url_verification" => Inbound::Handshake(json!({
            "challenge": envelope["challenge"].as_str()?
        })),
        "event_callback" => {
            let event_id = envelope["event_id"].as_str()?.to_owned();
            if event_id.is_empty() || event_id.len() > 128 {
                return None;
            }
            Inbound::Event { event_id, envelope }
        }
        // For example `app_rate_limited`: acknowledged, not queued.
        _ => Inbound::Other,
    })
}

/// Asks: the message in a Slack event, or `None` for events the app ignores: its own and other
/// bots' messages, edits and other subtypes, and channel messages that are not a mention or a
/// thread reply (a thread reply that mentions the app also comes as `app_mention`, the one
/// acted on).
pub(crate) fn message(envelope: &Value, bot_user: &str) -> Option<Message> {
    let e = &envelope["event"];
    let kind = e["type"].as_str()?;
    if e.get("bot_id").is_some_and(|v| !v.is_null())
        || e.get("subtype").is_some_and(|v| !v.is_null())
    {
        return None;
    }
    let user = e["user"]
        .as_str()
        .filter(|u| !u.is_empty() && *u != bot_user)?;
    let mention_tag = format!("<@{bot_user}>");
    let raw = e["text"].as_str().unwrap_or_default();
    let direct = kind == "message" && e["channel_type"] == "im";
    let mention = kind == "app_mention";
    let thread_ts = e["thread_ts"].as_str();
    let threaded_reply =
        kind == "message" && !direct && thread_ts.is_some() && !raw.contains(&mention_tag);
    if !(direct || mention || threaded_reply) {
        return None;
    }
    let ts = e["ts"].as_str()?;
    Some(Message {
        user: user.to_owned(),
        conversation: e["channel"].as_str()?.to_owned(),
        thread: thread_ts.unwrap_or(ts).to_owned(),
        in_thread: thread_ts.is_some(),
        text: unescape(&raw.replace(&mention_tag, "")).trim().to_owned(),
        direct,
        mention,
    })
}

/// Slack escapes `&`, `<` and `>` in message text; the ask gets what the person typed.
fn unescape(text: &str) -> String {
    text.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(event: Value) -> Option<Message> {
        message(&json!({ "event": event }), "UBOT")
    }

    #[test]
    fn acts_on_dms_mentions_and_thread_replies_only() {
        let dm = read(json!({"type":"message","channel_type":"im","user":"U1","channel":"D1","ts":"1.1","text":"hi"})).unwrap();
        assert!(dm.direct && dm.thread == "1.1" && !dm.in_thread && dm.text == "hi");
        let mention = read(json!({"type":"app_mention","user":"U1","channel":"C1","ts":"2.2","text":"<@UBOT> what is X?"})).unwrap();
        assert!(mention.mention && mention.text == "what is X?");
        let quoted = read(json!({"type":"message","channel_type":"im","user":"U1","channel":"D1","ts":"9.9","text":"&gt; a &amp; b &lt;3"})).unwrap();
        assert_eq!(quoted.text, "> a & b <3");
        let reply = read(json!({"type":"message","channel_type":"channel","user":"U1","channel":"C1","ts":"3.3","thread_ts":"2.2","text":"more"})).unwrap();
        assert!(reply.in_thread && reply.thread == "2.2");
        // Channel chatter, the reply copy of a mention, bots, the app itself and edits are ignored.
        assert!(read(json!({"type":"message","channel_type":"channel","user":"U1","channel":"C1","ts":"4.4","text":"chatter"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"channel","user":"U1","channel":"C1","ts":"5.5","thread_ts":"2.2","text":"<@UBOT> again"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"im","user":"U1","bot_id":"B1","channel":"D1","ts":"6.6","text":"x"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"im","user":"UBOT","channel":"D1","ts":"7.7","text":"x"})).is_none());
        assert!(read(json!({"type":"message","channel_type":"im","subtype":"message_changed","user":"U1","channel":"D1","ts":"8.8"})).is_none());
    }

    #[test]
    fn reads_slack_requests() {
        assert_eq!(
            inbound(br#"{"type":"url_verification","challenge":"abc","token":"x"}"#),
            Some(Inbound::Handshake(json!({"challenge":"abc"})))
        );
        match inbound(br#"{"type":"event_callback","event_id":"Ev123","event":{"type":"app_mention"}}"#) {
            Some(Inbound::Event { event_id, envelope }) => {
                assert_eq!(event_id, "Ev123");
                assert_eq!(envelope["event"]["type"], "app_mention");
            }
            other => panic!("expected an event, got {other:?}"),
        }
        assert_eq!(inbound(br#"{"type":"app_rate_limited"}"#), Some(Inbound::Other));
        assert_eq!(inbound(br#"{"type":"event_callback"}"#), None);
        assert_eq!(inbound(br#"{"type":"event_callback","event_id":""}"#), None);
        assert_eq!(inbound(b"not json"), None);
    }

    #[test]
    fn refuses_pasted_values_of_the_wrong_kind() {
        let ok = json!({"botToken":"xoxb-1-2-abc","signingSecret":"8f742231b10e8888abcd99yyyzzz85a5"});
        assert!(credentials(&ok).is_ok());
        assert!(credentials(&json!({"botToken":"xoxp-1-2","signingSecret":"8f742231b10e8888abcd99yyyzzz85a5"})).is_err());
        assert!(credentials(&json!({"botToken":"xoxb-1","signingSecret":"abc"})).is_err());
        assert!(credentials(&json!({"botToken":"xoxb-1"})).is_err());
    }

    #[test]
    fn manifest_points_slack_at_this_instance() {
        let m = setup("https://team.example.dev/api/v1/chat/slack/events/x")["manifest"].clone();
        assert_eq!(m["settings"]["event_subscriptions"]["request_url"], "https://team.example.dev/api/v1/chat/slack/events/x");
        assert_eq!(m["settings"]["socket_mode_enabled"], false);
    }
}
