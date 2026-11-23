//! The few Slack Web API calls Studio makes with an install's bot token.
use crate::error::{AppError, AppResult};
use serde_json::{Value, json};

/// Slack's Web API; a live eval points it at a stub.
pub(crate) fn base() -> String {
    studio_core::env::var("STUDIO_SLACK_API_URL").unwrap_or_else(|_| "https://slack.com/api".into())
}

/// Slack's `markdown_text` holds at most this many characters; a longer answer goes as `text`.
const MARKDOWN_TEXT_MAX: usize = adam_channel_slack::limits::SLACK_MARKDOWN_TEXT_MAX_LENGTH;
/// Slack refuses a longer message text; long answers are cut, leaving room for the note.
const MAX_TEXT: usize = adam_channel_slack::limits::SLACK_MESSAGE_TEXT_MAX_LENGTH - 1_000;

fn bounded(text: &str) -> String {
    if text.chars().count() <= MAX_TEXT {
        return text.to_owned();
    }
    let cut: String = text.chars().take(MAX_TEXT).collect();
    format!(
        "{cut}\n\n_The answer is longer than Slack allows. Open it in Studio to read the rest._"
    )
}

/// One Web API call through adam, as Slack answered it. Slack answers 200 with `ok:false`
/// for refusals; adam form-encodes the body, which every Slack method accepts.
pub(crate) async fn request(token: &str, method: &str, body: Value) -> AppResult<Value> {
    use adam_channel_slack::chat_adapter_slack::api::call_slack_api;
    let response = call_slack_api(method, &body, &adam_api(token))
        .await
        .map_err(|error| {
            tracing::warn!(%error, method, "slack call failed");
            AppError::Unavailable("Studio could not reach Slack. Try again in a moment.".into())
        })?;
    Ok(Value::Object(response.0))
}

/// `oauth.v2.access`: the app's client credentials (HTTP Basic, as Slack recommends) and the
/// code from the consent page, form-encoded.
pub(crate) async fn oauth_access(
    client_id: &str,
    client_secret: &str,
    code: &str,
    redirect_url: &str,
) -> AppResult<Value> {
    reqwest::Client::new()
        .post(format!("{}/oauth.v2.access", base()))
        .basic_auth(client_id, Some(client_secret))
        .form(&[("code", code), ("redirect_uri", redirect_url)])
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
        })
}

/// One Web API call that must succeed. A refusal returns Slack's error code, never the token.
pub(crate) async fn call(token: &str, method: &str, body: Value) -> AppResult<Value> {
    let response = request(token, method, body).await?;
    if response["ok"] != json!(true) {
        let code = response["error"].as_str().unwrap_or("unknown");
        return Err(AppError::Unavailable(format!(
            "Slack refused {method} ({code})."
        )));
    }
    Ok(response)
}

fn adam_api(token: &str) -> adam_channel_slack::chat_adapter_slack::api::SlackApiOptions {
    use adam_channel_slack::chat_adapter_slack::api::{SlackApiOptions, SlackRetryPolicy};
    use adam_channel_slack::clock::tokio_sleeper;
    use std::sync::Arc;
    let token = token.to_owned();
    SlackApiOptions {
        token: Arc::new(move || {
            let token = token.clone();
            Box::pin(async move { Ok(token) })
        }),
        base_url: base(),
        client: reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_default(),
        retry: SlackRetryPolicy {
            max_attempts: 1,
            ..SlackRetryPolicy::default()
        },
        sleeper: tokio_sleeper(),
    }
}

fn slack_refused(method: &str, error: impl std::fmt::Display) -> AppError {
    AppError::Unavailable(format!("Slack refused {method} ({error})."))
}

/// Studio's messages are Markdown. As adam does, Slack's `markdown_text` renders them as
/// written. A longer message goes as `text`, converted to Slack's own markup by adam and cut to
/// fit (the bot has no `files:write` scope for adam's long-answer upload).
fn set_markdown(
    options: &mut adam_channel_slack::chat_adapter_slack::api::SlackMessageOptions,
    text: &str,
) {
    if adam_channel_slack::limits::js_length(text) <= MARKDOWN_TEXT_MAX {
        options.markdown_text = Some(text.to_owned());
    } else {
        options.text = Some(bounded(&adam_channel_slack::mrkdwn::gfm_to_slack_mrkdwn(
            text,
        )));
    }
}

/// A message in `channel`, in the thread `thread_ts` when given.
pub(crate) async fn post(
    token: &str,
    channel: &str,
    thread_ts: Option<&str>,
    text: &str,
) -> AppResult<()> {
    use adam_channel_slack::chat_adapter_slack::api::{SlackMessageOptions, post_slack_message};
    let mut options = SlackMessageOptions::new(adam_api(token), channel);
    options.thread_ts = thread_ts.map(str::to_owned);
    // Nothing Studio posts unfurls: a media or thread link opens only after sign-in in Studio,
    // so Slack's unfurler is given nothing to fetch (decision 622a0587, 6.6).
    options.unfurl_links = false;
    options.unfurl_media = false;
    set_markdown(&mut options, text);
    post_slack_message(&options)
        .await
        .map(drop)
        .map_err(|error| slack_refused("chat.postMessage", error))
}

/// `conversations.replies`: the thread's last `limit` messages, oldest first, as
/// (user, text, from a bot). Needs `channels:history` or `groups:history`.
pub(crate) async fn replies(
    token: &str,
    channel: &str,
    thread_ts: &str,
    limit: u32,
) -> AppResult<Vec<(String, String, bool)>> {
    let response = call(
        token,
        "conversations.replies",
        json!({"channel": channel, "ts": thread_ts, "limit": 200}),
    )
    .await?;
    Ok(reply_lines(&response, limit))
}

fn reply_lines(response: &Value, limit: u32) -> Vec<(String, String, bool)> {
    let lines: Vec<(String, String, bool)> = response["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| {
            m.get("subtype")
                .is_none_or(|v| v.is_null() || v == "bot_message")
        })
        .map(|m| {
            let bot = m.get("bot_id").is_some_and(|v| !v.is_null());
            let user = m["user"]
                .as_str()
                .or(m["bot_id"].as_str())
                .unwrap_or_default();
            let text = super::unescape(super::strip_footer(m["text"].as_str().unwrap_or_default()));
            (user.to_owned(), text.trim().to_owned(), bot)
        })
        .collect();
    let skip = lines.len().saturating_sub(limit as usize);
    lines.into_iter().skip(skip).collect()
}

/// One reaction on the message `timestamp` in `channel`. `emoji` is a Slack name without
/// colons. A message that already has the reaction counts as done. An app installed before
/// `reactions:write` was added gets a plain message that names the step to take.
pub(crate) async fn react(
    token: &str,
    channel: &str,
    timestamp: &str,
    emoji: &str,
) -> AppResult<()> {
    let response = request(
        token,
        "reactions.add",
        json!({"channel": channel, "timestamp": timestamp, "name": emoji}),
    )
    .await?;
    reaction_outcome(&response)
}

fn reaction_outcome(response: &Value) -> AppResult<()> {
    if response["ok"] == json!(true) {
        return Ok(());
    }
    match response["error"].as_str().unwrap_or("unknown") {
        "already_reacted" => Ok(()),
        "missing_scope" => Err(AppError::Unavailable(
            "Slack refused reactions.add (missing_scope). An admin must update the app in Studio and allow the new permission.".into(),
        )),
        code => Err(slack_refused("reactions.add", code)),
    }
}

/// A message only `user` sees, in `channel` (for a link offer made in a shared channel).
pub(crate) async fn post_private(
    token: &str,
    channel: &str,
    user: &str,
    thread_ts: Option<&str>,
    text: &str,
) -> AppResult<()> {
    use adam_channel_slack::chat_adapter_slack::api::{SlackMessageOptions, post_slack_ephemeral};
    let mut options = SlackMessageOptions::new(adam_api(token), channel);
    options.user = Some(user.to_owned());
    options.thread_ts = thread_ts.map(str::to_owned);
    set_markdown(&mut options, text);
    post_slack_ephemeral(&options)
        .await
        .map(drop)
        .map_err(|error| slack_refused("chat.postEphemeral", error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reaction_refusal_is_a_failure_except_when_already_present() {
        assert!(reaction_outcome(&json!({"ok": true})).is_ok());
        assert!(reaction_outcome(&json!({"ok": false, "error": "already_reacted"})).is_ok());
        let missing = reaction_outcome(&json!({"ok": false, "error": "missing_scope"}))
            .unwrap_err()
            .to_string();
        assert!(
            missing.contains("missing_scope") && missing.contains("admin"),
            "{missing}"
        );
        let other = reaction_outcome(&json!({"ok": false, "error": "message_not_found"}))
            .unwrap_err()
            .to_string();
        assert!(other.contains("message_not_found"), "{other}");
    }

    #[test]
    fn long_answers_are_cut_below_slacks_limit() {
        let long = "a".repeat(50_000);
        let cut = super::bounded(&long);
        assert!(cut.chars().count() < 40_000);
        assert!(cut.ends_with("read the rest._"));
        assert_eq!(super::bounded("short"), "short");
    }

    #[test]
    fn markdown_goes_as_markdown_text_and_long_markdown_as_converted_text() {
        use adam_channel_slack::chat_adapter_slack::api::SlackMessageOptions;
        let mut short = SlackMessageOptions::new(super::adam_api("xoxb-test"), "C1");
        super::set_markdown(
            &mut short,
            "**Done.** See [the thread](https://example.test).",
        );
        assert_eq!(
            short.markdown_text.as_deref(),
            Some("**Done.** See [the thread](https://example.test).")
        );
        assert!(short.text.is_none() && short.blocks.is_none());

        let long_answer = format!("**Done.**\n{}", "a".repeat(super::MARKDOWN_TEXT_MAX));
        let mut long = SlackMessageOptions::new(super::adam_api("xoxb-test"), "C1");
        super::set_markdown(&mut long, &long_answer);
        assert!(long.markdown_text.is_none());
        let text = long.text.unwrap();
        assert!(text.starts_with("*Done.*\n"), "{}", &text[..20]);
    }
}
