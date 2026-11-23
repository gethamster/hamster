//! The few Slack Web API calls Studio makes with an install's bot token.
use crate::error::{AppError, AppResult};
use serde_json::{Value, json};

/// Slack's Web API; a live eval points it at a stub.
pub(crate) fn base() -> String {
    studio_core::env::var("STUDIO_SLACK_API_URL").unwrap_or_else(|_| "https://slack.com/api".into())
}

/// Slack's `markdown` block holds at most this many characters; a longer answer is sent as plain text.
const MARKDOWN_BLOCK_MAX: usize = adam_channel_slack::limits::SLACK_MARKDOWN_TEXT_MAX_LENGTH;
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

/// One Web API call, as Slack answered it. Slack answers 200 with `ok:false` for refusals.
pub(crate) async fn request(token: &str, method: &str, body: Value) -> AppResult<Value> {
    reqwest::Client::new()
        .post(format!("{}/{method}", base()))
        .bearer_auth(token)
        .json(&body)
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

/// A read method that takes form arguments (Slack reads JSON bodies only for some methods).
pub(crate) async fn read(token: &str, method: &str, args: &[(&str, &str)]) -> AppResult<Value> {
    reqwest::Client::new()
        .post(format!("{}/{method}", base()))
        .bearer_auth(token)
        .form(args)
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
        client: reqwest::Client::new(),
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
    options.text = Some(bounded(text));
    // Answers are Markdown. Slack's `text` field uses its own markup (`*bold*`, `<url|label>`),
    // so a `markdown` block renders them as written; `text` stays as the notification fallback.
    if text.chars().count() <= MARKDOWN_BLOCK_MAX {
        options.blocks = Some(vec![json!({"type": "markdown", "text": text})]);
    }
    post_slack_message(&options)
        .await
        .map(drop)
        .map_err(|error| slack_refused("chat.postMessage", error))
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
    options.text = Some(text.to_owned());
    post_slack_ephemeral(&options)
        .await
        .map(drop)
        .map_err(|error| slack_refused("chat.postEphemeral", error))
}

#[cfg(test)]
mod tests {
    #[test]
    fn long_answers_are_cut_below_slacks_limit() {
        let long = "a".repeat(50_000);
        let cut = super::bounded(&long);
        assert!(cut.chars().count() < 40_000);
        assert!(cut.ends_with("read the rest._"));
        assert_eq!(super::bounded("short"), "short");
    }
}
