//! The few Slack Web API calls Studio makes with an install's bot token.
use crate::error::{AppError, AppResult};
use serde_json::{Value, json};
use std::sync::LazyLock;

// Shared Slack Web API transport: carries no credentials; retains DNS and keep-alive pools.
static HTTP: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_default()
});

/// Slack's Web API; a live eval points it at a stub.
pub(crate) fn base() -> String {
    studio_core::env::var("STUDIO_SLACK_API_URL").unwrap_or_else(|_| "https://slack.com/api".into())
}

/// Slack's `markdown_text` holds at most this many characters; a longer answer goes as `text`.
pub(crate) const MARKDOWN_TEXT_MAX: usize =
    adam_channel_slack::limits::SLACK_MARKDOWN_TEXT_MAX_LENGTH;
/// Slack refuses a longer message text; long answers are cut, leaving room for the note.
const MAX_TEXT: usize = adam_channel_slack::limits::SLACK_MESSAGE_TEXT_MAX_LENGTH - 1_000;

fn redact_text(text: &str) -> std::borrow::Cow<'_, str> {
    system_secret_redact::redact_secrets(text)
}

fn redact_json_strings(value: &mut Value) {
    match value {
        Value::String(text) => {
            if let std::borrow::Cow::Owned(redacted) = system_secret_redact::redact_secrets(text) {
                *text = redacted;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_json_strings),
        Value::Object(fields) => fields.values_mut().for_each(redact_json_strings),
        _ => {}
    }
}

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
            AppError::Unavailable("Hamster could not reach Slack. Try again in a moment.".into())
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
    HTTP.post(format!("{}/oauth.v2.access", base()))
        .basic_auth(client_id, Some(client_secret))
        .form(&[("code", code), ("redirect_uri", redirect_url)])
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| {
            AppError::Unavailable("Hamster could not reach Slack. Try again in a moment.".into())
        })?
        .json()
        .await
        .map_err(|_| {
            AppError::Unavailable("Slack sent an answer Hamster could not read. Try again.".into())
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

/// One `conversations.info` request with no in-process retry: a busy or unreachable Slack is an
/// error the event queue retries, no sooner than a 429's `Retry-After`. `Err(code)` inside is
/// Slack's refusal, which fails closed.
pub(crate) async fn conversation_info_once(
    token: &str,
    channel: &str,
) -> AppResult<Result<Value, String>> {
    const METHOD: &str = "conversations.info";
    let sent = HTTP
        .post(format!("{}/{METHOD}", base()))
        .bearer_auth(token)
        .form(&[("channel", channel)])
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(%error, channel, "conversations.info network error");
            AppError::Unavailable("Hamster could not reach Slack. Try again in a moment.".into())
        })?;
    let status = sent.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
        tracing::warn!(%status, channel, "conversations.info deferred");
        return Err(
            slack_rate_limited(METHOD, &sent).unwrap_or_else(|| slack_refused(METHOD, status))
        );
    }
    if !status.is_success() {
        return Ok(Err(status.to_string()));
    }
    let answer: Value = sent.json().await.map_err(|error| {
        tracing::warn!(%error, channel, "conversations.info unreadable JSON response");
        AppError::Unavailable("Slack sent an answer Hamster could not read. Try again.".into())
    })?;
    if answer["ok"] != json!(true) {
        let code = answer["error"].as_str().unwrap_or("unknown");
        if matches!(
            code,
            "ratelimited"
                | "request_timeout"
                | "service_unavailable"
                | "internal_error"
                | "fatal_error"
        ) {
            tracing::warn!(slack_error = code, channel, "conversations.info deferred");
            return Err(slack_refused(METHOD, code));
        }
        return Ok(Err(code.to_owned()));
    }
    Ok(answer
        .get("channel")
        .filter(|value| value.is_object())
        .cloned()
        .ok_or_else(|| "no channel".to_owned()))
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
        client: HTTP.clone(),
        // A 429 sleeps for Slack's Retry-After (at most 30s) and tries again. One attempt
        // dropped a list post the sweep would not send a second time.
        retry: SlackRetryPolicy {
            max_attempts: 4,
            ..SlackRetryPolicy::default()
        },
        sleeper: tokio_sleeper(),
    }
}

/// Bounded retry budget for Slack slash-command `response_url` delivery.
const RESPOND_MAX_ATTEMPTS: usize = 3;
/// Short backoff between transient `response_url` failures (5xx, transport errors, or 429
/// without a numeric `Retry-After` header).
const RESPOND_BACKOFF: [std::time::Duration; 2] = [
    std::time::Duration::from_millis(200),
    std::time::Duration::from_millis(500),
];
/// Upper bound on `Retry-After` sleep for a single `response_url` retry attempt.
const RESPOND_MAX_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

fn retry_after_delay(response: &reqwest::Response) -> Option<std::time::Duration> {
    let seconds = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(std::time::Duration::from_secs(seconds).min(RESPOND_MAX_RETRY_AFTER))
}

/// Answers a slash command at its `response_url`, in place of the first reply.
///
/// Retries up to [`RESPOND_MAX_ATTEMPTS`] times on transient HTTP 429 (honoring `Retry-After`),
/// 5xx, and transport errors. Fails fast without retrying on 4xx client errors (such as 400, 404,
/// or 410 for an expired `response_url`). Never logs `response_url` or transport error strings
/// that may contain the secret URL token.
pub(crate) async fn respond(response_url: &str, reply: &Value) -> AppResult<()> {
    let mut body = reply.clone();
    redact_json_strings(&mut body);
    body["replace_original"] = Value::Bool(true);
    for attempt in 0..RESPOND_MAX_ATTEMPTS {
        let default_backoff = RESPOND_BACKOFF
            .get(attempt)
            .copied()
            .unwrap_or(RESPOND_BACKOFF[RESPOND_BACKOFF.len() - 1]);
        match HTTP
            .post(response_url)
            .json(&body)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
        {
            Ok(sent) => {
                let status = sent.status();
                if status.is_success() {
                    return Ok(());
                }
                let retry_delay = if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
                    Some(retry_after_delay(&sent).unwrap_or(default_backoff))
                } else if status.is_server_error() {
                    Some(default_backoff)
                } else {
                    None
                };
                if let Some(delay) = retry_delay
                    && attempt + 1 < RESPOND_MAX_ATTEMPTS
                {
                    tracing::warn!(
                        attempt = attempt + 1,
                        max_attempts = RESPOND_MAX_ATTEMPTS,
                        %status,
                        delay_ms = delay.as_millis() as u64,
                        "slack response_url delivery failed; retrying"
                    );
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    continue;
                }
                return Err(slack_rate_limited("a command answer", &sent)
                    .unwrap_or_else(|| slack_refused("a command answer", status)));
            }
            Err(error) => {
                if attempt + 1 < RESPOND_MAX_ATTEMPTS {
                    tracing::warn!(
                        attempt = attempt + 1,
                        max_attempts = RESPOND_MAX_ATTEMPTS,
                        timeout = error.is_timeout(),
                        connect = error.is_connect(),
                        delay_ms = default_backoff.as_millis() as u64,
                        "slack response_url transport error; retrying"
                    );
                    tokio::time::sleep(default_backoff).await;
                    continue;
                }
                return Err(AppError::Unavailable(
                    "Could not reach Slack. Try again in a moment.".into(),
                ));
            }
        }
    }
    Err(AppError::Unavailable(
        "Could not reach Slack. Try again in a moment.".into(),
    ))
}

/// Attaches Block Kit unfurl cards (and optional Work Object `metadata.entities`) to links in
/// a Slack message via `chat.unfurl`. Uses JSON POST directly so nested payloads serialize
/// cleanly. Returns `Ok(false)` on permanent non-retryable Slack refusals.
pub(crate) async fn unfurl(
    token: &str,
    channel: &str,
    ts: &str,
    mut unfurls: Value,
    mut metadata: Option<Value>,
) -> AppResult<bool> {
    redact_json_strings(&mut unfurls);
    if let Some(meta) = metadata.as_mut() {
        redact_json_strings(meta);
    }
    let has_metadata = metadata.is_some();
    let mut body = json!({
        "channel": channel,
        "ts": ts,
        "unfurls": unfurls,
    });
    if let Some(meta) = metadata {
        body["metadata"] = meta;
    }
    let answer = post_unfurl(token, channel, ts, &body).await?;
    if answer["ok"] == json!(true) {
        return Ok(true);
    }
    let code = answer["error"].as_str().unwrap_or("unknown");
    // If Work Object metadata was rejected by Slack (e.g., workspace without Work Objects or
    // schema mismatch), retry once with classic Block Kit unfurls only so previews still render.
    if has_metadata
        && matches!(
            code,
            "error_processing_metadata"
                | "invalid_arguments"
                | "cannot_parse_attachment"
                | "invalid_metadata"
                | "invalid_blocks"
                | "invalid_entity_payload"
        )
    {
        tracing::warn!(
            slack_error = code,
            response_metadata = ?answer.get("response_metadata"),
            channel,
            ts,
            "chat.unfurl rejected Work Object metadata; retrying with classic unfurls only"
        );
        body.as_object_mut().and_then(|obj| obj.remove("metadata"));
        let retry = post_unfurl(token, channel, ts, &body).await?;
        if retry["ok"] == json!(true) {
            return Ok(true);
        }
        let retry_code = retry["error"].as_str().unwrap_or("unknown");
        return classify_unfurl_error(retry_code, channel, ts);
    }
    classify_unfurl_error(code, channel, ts)
}

async fn post_unfurl(token: &str, channel: &str, ts: &str, body: &Value) -> AppResult<Value> {
    let sent = HTTP
        .post(format!("{}/chat.unfurl", base()))
        .bearer_auth(token)
        .json(body)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(%error, channel, ts, "chat.unfurl network error");
            AppError::Unavailable("Hamster could not reach Slack. Try again in a moment.".into())
        })?;
    let status = sent.status();
    if !status.is_success() {
        tracing::warn!(%status, channel, ts, "chat.unfurl non-2xx HTTP response");
        return Err(slack_rate_limited("chat.unfurl", &sent)
            .unwrap_or_else(|| slack_refused("chat.unfurl", status)));
    }
    sent.json().await.map_err(|error| {
        tracing::warn!(%error, channel, ts, "chat.unfurl unreadable JSON response");
        AppError::Unavailable("Slack sent an answer Hamster could not read. Try again.".into())
    })
}

fn classify_unfurl_error(code: &str, channel: &str, ts: &str) -> AppResult<bool> {
    if matches!(
        code,
        "message_not_found"
            | "cannot_find_message"
            | "cannot_find_channel"
            | "cannot_unfurl_url"
            | "cannot_unfurl_message"
            | "not_in_channel"
            | "missing_scope"
    ) {
        tracing::info!(slack_error = code, channel, ts, "chat.unfurl skipped");
        return Ok(false);
    }
    tracing::warn!(slack_error = code, channel, ts, "chat.unfurl refused");
    Err(slack_refused("chat.unfurl", code))
}

/// Populates Slack's Work Object side panel (Flexpane) in response to `entity_details_requested`
/// or a Flexpane interactive action via `entity.presentDetails`.
pub(crate) async fn present_entity_details(
    token: &str,
    trigger_id: &str,
    metadata: Value,
) -> AppResult<bool> {
    post_present_entity_details(
        token,
        json!({
            "trigger_id": trigger_id,
            "metadata": metadata,
        }),
    )
    .await
}

/// Shows an inline error view in Slack's Work Object side panel (Flexpane) via
/// `entity.presentDetails` with `error.status = "custom_partial_view"` (no `metadata`).
pub(crate) async fn present_entity_error(
    token: &str,
    trigger_id: &str,
    title: &str,
    message: &str,
) -> AppResult<bool> {
    post_present_entity_details(
        token,
        json!({
            "trigger_id": trigger_id,
            "error": {
                "status": "custom_partial_view",
                "custom_title": title,
                "custom_message": message,
                "message_format": "markdown",
            },
        }),
    )
    .await
}

async fn post_present_entity_details(token: &str, mut body: Value) -> AppResult<bool> {
    redact_json_strings(&mut body);
    let sent = HTTP
        .post(format!("{}/entity.presentDetails", base()))
        .bearer_auth(token)
        .json(&body)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(%error, "entity.presentDetails network error");
            AppError::Unavailable("Hamster could not reach Slack. Try again in a moment.".into())
        })?;
    let status = sent.status();
    if !status.is_success() {
        tracing::warn!(%status, "entity.presentDetails non-2xx HTTP response");
        return Err(slack_rate_limited("entity.presentDetails", &sent)
            .unwrap_or_else(|| slack_refused("entity.presentDetails", status)));
    }
    let answer: Value = sent.json().await.map_err(|error| {
        tracing::warn!(%error, "entity.presentDetails unreadable JSON response");
        AppError::Unavailable("Slack sent an answer Hamster could not read. Try again.".into())
    })?;
    if answer["ok"] == json!(true) {
        return Ok(true);
    }
    let code = answer["error"].as_str().unwrap_or("unknown");
    if matches!(
        code,
        "expired_trigger_id" | "trigger_exchanged" | "missing_scope" | "invalid_arguments"
    ) {
        tracing::info!(
            slack_error = code,
            response_metadata = ?answer.get("response_metadata"),
            "entity.presentDetails skipped"
        );
        return Ok(false);
    }
    tracing::warn!(
        slack_error = code,
        response_metadata = ?answer.get("response_metadata"),
        "entity.presentDetails refused"
    );
    Err(slack_refused("entity.presentDetails", code))
}

async fn open_dm(token: &str, user_id: &str) -> AppResult<String> {
    let opened = call(token, "conversations.open", json!({ "users": user_id })).await?;
    opened["channel"]["id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            AppError::Unavailable("Slack did not return a direct message channel.".into())
        })
}

/// Sets suggested starter prompts in a Slack agent split-pane thread
/// (`assistant.threads.setSuggestedPrompts`, requires `assistant:write`).
/// Uses JSON POST so the nested `prompts` array serializes cleanly.
/// Returns `Ok(false)` on non-retryable Slack refusals (e.g. missing scope or closed thread).
pub(crate) async fn set_suggested_prompts(
    token: &str,
    channel: &str,
    thread_ts: &str,
    title: &str,
    prompts: Vec<Value>,
) -> AppResult<bool> {
    let mut body = json!({
        "channel_id": channel,
        "thread_ts": thread_ts,
        "prompts": prompts,
    });
    if !title.trim().is_empty() {
        body["title"] = json!(title.trim());
    }
    post_assistant_json(token, "assistant.threads.setSuggestedPrompts", body).await
}

/// Sets the display title of a Slack agent split-pane thread (`assistant.threads.setTitle`,
/// requires `assistant:write`) so it shows cleanly in Slack's Agent History sidebar.
/// Returns `Ok(false)` on non-retryable Slack refusals.
pub(crate) async fn set_thread_title(
    token: &str,
    channel: &str,
    thread_ts: &str,
    title: &str,
) -> AppResult<bool> {
    let body = json!({
        "channel_id": channel,
        "thread_ts": thread_ts,
        "title": title,
    });
    post_assistant_json(token, "assistant.threads.setTitle", body).await
}

async fn post_assistant_json(token: &str, method: &str, mut body: Value) -> AppResult<bool> {
    redact_json_strings(&mut body);
    let sent = HTTP
        .post(format!("{}/{method}", base()))
        .bearer_auth(token)
        .json(&body)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(%error, method, "slack assistant call network error");
            AppError::Unavailable("Hamster could not reach Slack. Try again in a moment.".into())
        })?;
    let status = sent.status();
    if !status.is_success() {
        tracing::warn!(%status, method, "slack assistant call non-2xx HTTP response");
        return Err(
            slack_rate_limited(method, &sent).unwrap_or_else(|| slack_refused(method, status))
        );
    }
    let answer: Value = sent.json().await.map_err(|error| {
        tracing::warn!(%error, method, "slack assistant call unreadable JSON response");
        AppError::Unavailable("Slack sent an answer Hamster could not read. Try again.".into())
    })?;
    if answer["ok"] == json!(true) {
        return Ok(true);
    }
    let code = answer["error"].as_str().unwrap_or("unknown");
    if matches!(
        code,
        "missing_scope"
            | "channel_not_found"
            | "thread_not_found"
            | "invalid_thread_ts"
            | "not_in_channel"
            | "not_allowed"
            | "invalid_arguments"
            | "method_not_supported_for_channel_type"
    ) {
        tracing::info!(
            slack_error = code,
            method,
            response_metadata = ?answer.get("response_metadata"),
            "slack assistant call skipped"
        );
        return Ok(false);
    }
    tracing::warn!(
        slack_error = code,
        method,
        response_metadata = ?answer.get("response_metadata"),
        "slack assistant call refused"
    );
    Err(slack_refused(method, code))
}

/// Sends a single Slack streaming Web API call (`chat.appendStream`) with no in-process
/// 429 retry sleep. A transient rate limit or server error returns immediately so the caller
/// can pause the live draft without stalling the stream for 30–90 seconds.
pub(crate) async fn post_stream_once(
    token: &str,
    method: &str,
    mut body: Value,
) -> AppResult<Value> {
    redact_json_strings(&mut body);
    let sent = HTTP
        .post(format!("{}/{method}", base()))
        .bearer_auth(token)
        .json(&body)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(%error, method, "slack stream call network error");
            AppError::Unavailable("Hamster could not reach Slack. Try again in a moment.".into())
        })?;
    let status = sent.status();
    if !status.is_success() {
        tracing::warn!(%status, method, "slack stream call non-2xx HTTP response");
        return Err(
            slack_rate_limited(method, &sent).unwrap_or_else(|| slack_refused(method, status))
        );
    }
    let answer: Value = sent.json().await.map_err(|error| {
        tracing::warn!(%error, method, "slack stream call unreadable JSON response");
        AppError::Unavailable("Slack sent an answer Hamster could not read. Try again.".into())
    })?;
    if answer["ok"] != json!(true) {
        let code = answer["error"].as_str().unwrap_or("unknown");
        return Err(slack_refused(method, code));
    }
    Ok(answer)
}

/// Opens a Block Kit modal inside Slack (`views.open`) in response to a `block_actions` click.
/// Returns `Ok(false)` on non-retryable Slack refusals (such as an expired `trigger_id`).
pub(crate) async fn views_open(token: &str, trigger_id: &str, view: Value) -> AppResult<bool> {
    Ok(views_open_response(token, trigger_id, view)
        .await?
        .is_some())
}

/// Opens a Block Kit modal inside Slack (`views.open`) using fast-fail JSON POST (no 30s 429
/// retry sleep) and returns Slack's response JSON (including `view.id` and `view.hash`) so a
/// placeholder modal can be updated in place. Returns `Ok(None)` on non-retryable Slack refusals.
pub(crate) async fn views_open_response(
    token: &str,
    trigger_id: &str,
    view: Value,
) -> AppResult<Option<Value>> {
    post_view_json(
        token,
        "views.open",
        json!({
            "trigger_id": trigger_id,
            "view": view,
        }),
    )
    .await
}

/// Opens a Block Kit modal inside Slack (`views.open`) and returns its `view.id`, failing fast
/// without 30s retries so transient 429s do not outlast Slack's three-second `trigger_id` window.
/// Returns `Ok(None)` on non-retryable Slack refusals (such as an expired `trigger_id`).
pub(crate) async fn views_open_id(
    token: &str,
    trigger_id: &str,
    view: Value,
) -> AppResult<Option<String>> {
    let Some(answer) = post_view_json(
        token,
        "views.open",
        json!({
            "trigger_id": trigger_id,
            "view": view,
        }),
    )
    .await?
    else {
        return Ok(None);
    };
    Ok(answer["view"]["id"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned))
}

/// Updates an already-open Slack Block Kit modal in place (`views.update`).
/// Returns `Ok(false)` on non-retryable Slack refusals (such as a closed modal or `not_found`).
pub(crate) async fn views_update(token: &str, view_id: &str, view: Value) -> AppResult<bool> {
    views_update_with_hash(token, view_id, None, view).await
}

/// Updates an already-open Slack Block Kit modal in place (`views.update`) with an optional
/// optimistic-concurrency `hash` from `views.open`.
pub(crate) async fn views_update_with_hash(
    token: &str,
    view_id: &str,
    hash: Option<&str>,
    view: Value,
) -> AppResult<bool> {
    let mut body = json!({
        "view_id": view_id,
        "view": view,
    });
    if let Some(hash) = hash.filter(|s| !s.is_empty()) {
        body["hash"] = json!(hash);
    }
    Ok(post_view_json(token, "views.update", body).await?.is_some())
}

async fn post_view_json(token: &str, method: &str, mut body: Value) -> AppResult<Option<Value>> {
    redact_json_strings(&mut body);
    let sent = HTTP
        .post(format!("{}/{method}", base()))
        .bearer_auth(token)
        .json(&body)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(%error, method, "slack view call network error");
            AppError::Unavailable("Hamster could not reach Slack. Try again in a moment.".into())
        })?;
    let status = sent.status();
    if !status.is_success() {
        tracing::warn!(%status, method, "slack view call non-2xx HTTP response");
        return Err(
            slack_rate_limited(method, &sent).unwrap_or_else(|| slack_refused(method, status))
        );
    }
    let answer: Value = sent.json().await.map_err(|error| {
        tracing::warn!(%error, method, "slack view call unreadable JSON response");
        AppError::Unavailable("Slack sent an answer Hamster could not read. Try again.".into())
    })?;
    if answer["ok"] == json!(true) {
        return Ok(Some(answer));
    }
    let code = answer["error"].as_str().unwrap_or("unknown");
    if matches!(
        code,
        "expired_trigger_id"
            | "trigger_exchanged"
            | "not_found"
            | "view_not_found"
            | "hash_conflict"
            | "invalid_arguments"
            | "invalid_blocks"
            | "missing_scope"
    ) {
        tracing::info!(
            slack_error = code,
            method,
            response_metadata = ?answer.get("response_metadata"),
            "slack view call skipped"
        );
        return Ok(None);
    }
    tracing::warn!(
        slack_error = code,
        method,
        response_metadata = ?answer.get("response_metadata"),
        "slack view call refused"
    );
    Err(slack_refused(method, code))
}

/// Opens a 1:1 DM with `user_id` via `conversations.open` and posts a Block Kit message.
/// Returns the DM channel and `ts`, so the message can be edited later ([`edit_blocks`]).
pub(crate) async fn send_dm_blocks(
    token: &str,
    user_id: &str,
    text: &str,
    blocks: Vec<Value>,
) -> AppResult<(String, String)> {
    let channel = open_dm(token, user_id).await?;
    post_blocks(token, &channel, None, text, blocks).await
}

/// Opens a 1:1 DM with `user_id` via `conversations.open` and posts a Slack mrkdwn message.
pub(crate) async fn send_dm_mrkdwn(token: &str, user_id: &str, text: &str) -> AppResult<()> {
    let channel = open_dm(token, user_id).await?;
    post_mrkdwn(token, &channel, None, text).await.map(drop)
}

/// A 429 that names its wait in whole seconds; any other answer is an ordinary refusal.
fn slack_rate_limited(method: &str, response: &reqwest::Response) -> Option<AppError> {
    if response.status() != reqwest::StatusCode::TOO_MANY_REQUESTS {
        return None;
    }
    let seconds = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()?;
    Some(AppError::SlackRateLimited {
        message: refused_text(method, response.status()),
        seconds,
    })
}

/// Seconds before a failed Slack write is tried again: `fallback`, or longer when Slack asked
/// for a longer wait.
pub(crate) fn retry_secs(error: &AppError, fallback: i64) -> i64 {
    match error {
        AppError::SlackRateLimited { seconds, .. } => fallback.max(i64::from(*seconds)),
        _ => fallback,
    }
}

fn slack_refused(method: &str, error: impl std::fmt::Display) -> AppError {
    AppError::Unavailable(refused_text(method, error))
}

fn refused_text(method: &str, error: impl std::fmt::Display) -> String {
    format!("Slack refused {method} ({error}).")
}

/// Studio's messages are Markdown. As adam does, Slack's `markdown_text` renders them as
/// written. A longer message goes as `text`, converted to Slack's own markup by adam and cut to
/// fit (the bot has no `files:write` scope for adam's long-answer upload).
fn set_markdown(
    options: &mut adam_channel_slack::chat_adapter_slack::api::SlackMessageOptions,
    text: &str,
) {
    let text = super::markdown::strip_quote_indents(&redact_text(text));
    if adam_channel_slack::limits::js_length(&text) <= MARKDOWN_TEXT_MAX {
        options.markdown_text = Some(text);
    } else {
        options.text = Some(bounded(&super::markdown::gfm_to_slack_mrkdwn(&text)));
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

/// `text` with each Markdown link `[label](url)` and Slack mrkdwn link `<http(s)://url|label>`
/// replaced by its label.
pub(crate) fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let md_pos = rest.find('[');
        let slack_pos = rest.find('<');
        if let Some(open) = md_pos
            && slack_pos.is_none_or(|s| open < s)
        {
            let tail = &rest[open + 1..];
            let link = tail.find("](").and_then(|mid| {
                tail[mid + 2..]
                    .find(')')
                    .map(|close| (mid, mid + 2 + close))
            });
            match link {
                Some((mid, close)) if !tail[..mid].contains(['[', ']']) => {
                    out.push_str(&rest[..open]);
                    out.push_str(&tail[..mid]);
                    rest = &tail[close + 1..];
                }
                _ => {
                    out.push_str(&rest[..=open]);
                    rest = tail;
                }
            }
        } else if let Some(open) = slack_pos {
            let tail = &rest[open + 1..];
            if let Some(close) = tail.find('>')
                && let Some(pipe) = tail[..close].find('|')
                && (tail[..pipe].starts_with("https://") || tail[..pipe].starts_with("http://"))
                && !tail[..pipe].contains(char::is_whitespace)
            {
                out.push_str(&rest[..open]);
                out.push_str(&tail[pipe + 1..close]);
                rest = &tail[close + 1..];
            } else {
                out.push_str(&rest[..=open]);
                rest = tail;
            }
        } else {
            out.push_str(rest);
            break;
        }
    }
    out
}

/// Slack's section text holds at most 3000 characters.
pub(crate) fn bounded_section(text: &str) -> String {
    let text = super::markdown::gfm_to_slack_mrkdwn(text);
    super::markdown::truncate_mrkdwn(&text, 3000)
}

/// The thread a `chat.postMessage` response landed in. Slack puts it on `message`.
pub(crate) fn response_thread(
    raw: &adam_channel_slack::chat_adapter_slack::api::SlackApiResponse,
) -> Option<String> {
    raw.string("thread_ts")
        .or_else(|| {
            raw.get("message")
                .and_then(|message| message.get("thread_ts"))
                .and_then(|value| value.as_str())
        })
        .filter(|ts| !ts.is_empty())
        .map(str::to_owned)
}

/// Slack answered `ok` but did not keep the message in `wanted`. A missing parent does this:
/// the message becomes a new channel root, and `thread_ts` is absent.
pub(crate) fn posted_in_thread(landed: Option<&str>, wanted: Option<&str>) -> bool {
    match wanted.filter(|ts| !ts.is_empty()) {
        None => true,
        Some(wanted) => landed == Some(wanted),
    }
}

/// The ask or list reply was removed because Slack had placed it outside the thread.
pub(crate) fn lost_thread(error: &AppError) -> bool {
    error.to_string().contains("posted outside the thread")
}

struct Sent {
    channel: String,
    ts: String,
    thread_ts: Option<String>,
}

fn post_body(
    channel: &str,
    thread_ts: Option<&str>,
    text: &str,
    mut blocks: Vec<Value>,
    mrkdwn_text: bool,
) -> Value {
    let text = redact_text(text);
    for block in &mut blocks {
        redact_json_strings(block);
    }
    let mut body = serde_json::Map::new();
    body.insert("channel".to_owned(), json!(channel));
    if let Some(ts) = thread_ts.filter(|ts| !ts.is_empty()) {
        body.insert("thread_ts".to_owned(), json!(ts));
    }
    if blocks.is_empty() {
        if mrkdwn_text {
            body.insert(
                "text".to_owned(),
                json!(bounded(&super::markdown::gfm_to_slack_mrkdwn(&text))),
            );
        } else if adam_channel_slack::limits::js_length(&text) <= MARKDOWN_TEXT_MAX {
            body.insert(
                "markdown_text".to_owned(),
                json!(super::markdown::strip_quote_indents(&text)),
            );
        } else {
            body.insert(
                "text".to_owned(),
                json!(bounded(&super::markdown::gfm_to_slack_mrkdwn(&text))),
            );
        }
    } else {
        body.insert(
            "text".to_owned(),
            json!(bounded(&super::markdown::strip_quote_indents(&plain(
                &text
            )))),
        );
        body.insert("blocks".to_owned(), Value::Array(blocks));
    }
    body.insert("unfurl_links".to_owned(), json!(false));
    body.insert("unfurl_media".to_owned(), json!(false));
    Value::Object(body)
}

async fn send_message(
    token: &str,
    channel: &str,
    thread_ts: Option<&str>,
    text: &str,
    blocks: Vec<Value>,
    mrkdwn_text: bool,
) -> AppResult<Sent> {
    use adam_channel_slack::chat_adapter_slack::api::{assert_slack_ok, call_slack_api};
    let body = post_body(channel, thread_ts, text, blocks, mrkdwn_text);
    let raw = call_slack_api("chat.postMessage", &body, &adam_api(token))
        .await
        .map_err(|error| slack_refused("chat.postMessage", error))?;
    assert_slack_ok("chat.postMessage", &raw)
        .map_err(|error| slack_refused("chat.postMessage", error))?;
    let posted_channel = raw.string("channel").map(str::to_owned);
    let ts = raw.ts().unwrap_or_default().to_owned();
    match (posted_channel, ts) {
        (Some(channel), ts) if !ts.is_empty() => Ok(Sent {
            channel,
            ts,
            // A reply's thread is on `message`, not a top-level field. Reading only the top
            // level looks like a missing parent, and the message would be deleted.
            thread_ts: response_thread(&raw),
        }),
        _ => Err(AppError::Unavailable(
            "Slack did not say where the message was posted.".into(),
        )),
    }
}

/// Whether `ts` is a channel root. A reply is absent from channel history.
async fn channel_root(token: &str, channel: &str, ts: &str) -> AppResult<bool> {
    let history = call(
        token,
        "conversations.history",
        json!({
            "channel": channel,
            "latest": ts,
            "oldest": ts,
            "inclusive": true,
            "limit": 1
        }),
    )
    .await?;
    Ok(history["messages"].as_array().is_some_and(|messages| {
        messages
            .iter()
            .any(|message| message["ts"].as_str() == Some(ts))
    }))
}

/// Recent top-level channel messages strictly before `before_ts` and after `oldest_ts`
/// (`conversations.history`, newest first as Slack returns them). Needs `channels:history` or
/// `groups:history`.
pub(crate) async fn channel_history_before(
    token: &str,
    channel: &str,
    before_ts: &str,
    oldest_ts: &str,
    limit: u32,
) -> AppResult<Vec<Value>> {
    let history = call(
        token,
        "conversations.history",
        json!({
            "channel": channel,
            "latest": before_ts,
            "oldest": oldest_ts,
            "inclusive": false,
            "limit": limit,
        }),
    )
    .await?;
    Ok(history["messages"].as_array().cloned().unwrap_or_default())
}

/// Posts into `thread_ts` and removes the message when Slack drops it into the channel
/// instead (the parent is gone). The caller can post a new parent and try once more.
pub(crate) async fn post_in_thread(
    token: &str,
    channel: &str,
    thread_ts: &str,
    text: &str,
    blocks: Vec<Value>,
) -> AppResult<()> {
    let sent = send_message(token, channel, Some(thread_ts), text, blocks, false).await?;
    if posted_in_thread(sent.thread_ts.as_deref(), Some(thread_ts)) {
        return Ok(());
    }
    // No thread on the response. Confirm it is a channel root before removing it: a reply
    // that simply omitted the field must stay.
    if sent.thread_ts.is_none() && !channel_root(token, &sent.channel, &sent.ts).await? {
        return Ok(());
    }
    if let Err(error) = call(
        token,
        "chat.delete",
        json!({"channel": sent.channel, "ts": sent.ts}),
    )
    .await
    {
        tracing::warn!(%error, "a Slack message landed outside its thread and could not be removed");
    }
    Err(AppError::Unavailable(
        "Slack posted outside the thread, so that message was removed.".into(),
    ))
}

/// Like [`post_in_thread`], but `text` is Slack mrkdwn so `>` lines become block quotes.
/// Returns the posted message's `ts` so callers can update it in place later.
pub(crate) async fn post_in_thread_mrkdwn(
    token: &str,
    channel: &str,
    thread_ts: &str,
    text: &str,
    blocks: Vec<Value>,
) -> AppResult<String> {
    let sent = send_message(token, channel, Some(thread_ts), text, blocks, true).await?;
    if posted_in_thread(sent.thread_ts.as_deref(), Some(thread_ts)) {
        return Ok(sent.ts);
    }
    if sent.thread_ts.is_none() && !channel_root(token, &sent.channel, &sent.ts).await? {
        return Ok(sent.ts);
    }
    if let Err(error) = call(
        token,
        "chat.delete",
        json!({"channel": sent.channel, "ts": sent.ts}),
    )
    .await
    {
        tracing::warn!(%error, "a Slack message landed outside its thread and could not be removed");
    }
    Err(AppError::Unavailable(
        "Slack posted outside the thread, so that message was removed.".into(),
    ))
}

async fn send_raw_mrkdwn(
    token: &str,
    channel: &str,
    thread_ts: Option<&str>,
    text: &str,
) -> AppResult<Sent> {
    use adam_channel_slack::chat_adapter_slack::api::{SlackMessageOptions, post_slack_message};
    let mut options = SlackMessageOptions::new(adam_api(token), channel);
    options.thread_ts = thread_ts.map(str::to_owned);
    options.unfurl_links = false;
    options.unfurl_media = false;
    let text = super::markdown::strip_quote_indents(&redact_text(text));
    options.text = Some(bounded(&text));
    let posted = post_slack_message(&options)
        .await
        .map_err(|error| slack_refused("chat.postMessage", error))?;
    match (posted.channel, posted.id) {
        (Some(channel), ts) if !ts.is_empty() => Ok(Sent {
            channel,
            ts,
            thread_ts: response_thread(&posted.raw),
        }),
        _ => Err(AppError::Unavailable(
            "Slack did not say where the message was posted.".into(),
        )),
    }
}

/// Posts a raw Slack mrkdwn message (e.g. `*<url|Title>*` or `*Question for Name*\n> ...`)
/// without running GFM conversion or using `markdown_text`.
pub(crate) async fn post_mrkdwn(
    token: &str,
    channel: &str,
    thread_ts: Option<&str>,
    text: &str,
) -> AppResult<(String, String)> {
    let sent = send_raw_mrkdwn(token, channel, thread_ts, text).await?;
    Ok((sent.channel, sent.ts))
}

/// Like [`post_in_thread_mrkdwn`], but sends pre-formatted Slack mrkdwn verbatim in `text`
/// so `<url|label>`, `*bold*`, and `> blockquote` are preserved without GFM conversion.
pub(crate) async fn post_in_thread_raw_mrkdwn(
    token: &str,
    channel: &str,
    thread_ts: &str,
    text: &str,
) -> AppResult<()> {
    post_in_thread_raw_mrkdwn_ts(token, channel, thread_ts, text)
        .await
        .map(drop)
}

/// Like [`post_in_thread_raw_mrkdwn`], returning the posted message's `ts`.
pub(crate) async fn post_in_thread_raw_mrkdwn_ts(
    token: &str,
    channel: &str,
    thread_ts: &str,
    text: &str,
) -> AppResult<String> {
    let sent = send_raw_mrkdwn(token, channel, Some(thread_ts), text).await?;
    if posted_in_thread(sent.thread_ts.as_deref(), Some(thread_ts)) {
        return Ok(sent.ts);
    }
    if sent.thread_ts.is_none() && !channel_root(token, &sent.channel, &sent.ts).await? {
        return Ok(sent.ts);
    }
    if let Err(error) = call(
        token,
        "chat.delete",
        json!({"channel": sent.channel, "ts": sent.ts}),
    )
    .await
    {
        tracing::warn!(%error, "a Slack message landed outside its thread and could not be removed");
    }
    Err(AppError::Unavailable(
        "Slack posted outside the thread, so that message was removed.".into(),
    ))
}

/// Updates an existing Slack message in place with raw Slack mrkdwn `text` (no `markdown_text`
/// and no `blocks`), keeping `<url|label>` links clickable across every `chat.update`.
pub(crate) async fn update_mrkdwn(
    token: &str,
    channel: &str,
    ts: &str,
    text: &str,
) -> AppResult<bool> {
    let text = super::markdown::strip_quote_indents(&redact_text(text));
    let body = json!({
        "channel": channel,
        "ts": ts,
        "text": bounded(&text),
        "unfurl_links": false,
        "unfurl_media": false,
    });
    let response = request(token, "chat.update", body).await?;
    update_outcome(&response)
}

/// A message in `channel` (a user id opens the app's DM with them) with Block Kit `blocks`
/// below `text`, which is also what a person sees where blocks do not show, in the thread
/// `thread_ts` when given. Returns the conversation and `ts` it landed at, so a reply under it
/// can be matched to it and the message edited later ([`update_blocks`]).
pub(crate) async fn post_blocks(
    token: &str,
    channel: &str,
    thread_ts: Option<&str>,
    text: &str,
    blocks: Vec<Value>,
) -> AppResult<(String, String)> {
    let sent = send_message(token, channel, thread_ts, text, blocks, false).await?;
    Ok((sent.channel, sent.ts))
}

/// Like [`post_blocks`], attaching Slack `metadata` (`{ "event_type": ..., "event_payload": ... }`)
/// so a worker retry after a post-crash DB update can locate the already-posted message via
/// `conversations.history` instead of posting a duplicate.
pub(crate) async fn post_blocks_with_metadata(
    token: &str,
    channel: &str,
    thread_ts: Option<&str>,
    text: &str,
    blocks: Vec<Value>,
    metadata: Value,
) -> AppResult<(String, String)> {
    let mut body = post_body(channel, thread_ts, text, blocks, false);
    if let Some(map) = body.as_object_mut() {
        map.insert("metadata".to_owned(), metadata);
    }
    let response = call(token, "chat.postMessage", body).await?;
    let posted_channel = response["channel"].as_str().map(str::to_owned);
    let ts = response["ts"].as_str().unwrap_or_default().to_owned();
    match (posted_channel, ts) {
        (Some(channel), ts) if !ts.is_empty() => Ok((channel, ts)),
        _ => Err(AppError::Unavailable(
            "Slack did not say where the message was posted.".into(),
        )),
    }
}

/// Searches recent channel history (`conversations.history` with `include_all_metadata: true`)
/// for a message whose `metadata.event_payload.card_id` matches `card_id`, returning its `ts`.
pub(crate) async fn find_alignment_card_in_history(
    token: &str,
    channel: &str,
    card_id: &str,
) -> AppResult<Option<String>> {
    let history = call(
        token,
        "conversations.history",
        json!({
            "channel": channel,
            "limit": 20,
            "include_all_metadata": true,
        }),
    )
    .await?;
    let found = history["messages"].as_array().and_then(|messages| {
        messages.iter().find_map(|msg| {
            let payload_id = msg["metadata"]["event_payload"]["card_id"].as_str()?;
            if payload_id == card_id {
                msg["ts"].as_str().map(str::to_owned)
            } else {
                None
            }
        })
    });
    Ok(found)
}

/// Fetches up to `limit` messages from a Slack thread (`conversations.replies`, single page).
/// Returns raw message objects including the parent message (so `len() <= 1` means 0 replies).
pub(crate) async fn thread_replies(
    token: &str,
    channel: &str,
    ts: &str,
    limit: u32,
) -> AppResult<Vec<Value>> {
    let response = call(
        token,
        "conversations.replies",
        json!({
            "channel": channel,
            "ts": ts,
            "limit": limit,
        }),
    )
    .await?;
    Ok(response["messages"].as_array().cloned().unwrap_or_default())
}

/// Replaces the message `ts` in `channel` with `text` and `blocks` (`chat.update`; an edit does
/// not notify anyone). An empty `blocks` list updates the text as Markdown (or Slack mrkdwn when
/// over `MARKDOWN_TEXT_MAX`) without sending `blocks: []`, which Slack rejects. Non-empty `blocks`
/// keep `plain(text)` as the notification and no-blocks fallback.
/// `Ok(false)` when the message can no longer be edited (deleted, too old, or not the app's
/// own): the caller posts a new one. Any other refusal, a rate limit included, is an error, so
/// a failed edit never turns into a new post.
pub(crate) async fn update_blocks(
    token: &str,
    channel: &str,
    ts: &str,
    text: &str,
    blocks: Vec<Value>,
) -> AppResult<bool> {
    let body = update_body(channel, ts, text, blocks);
    let response = request(token, "chat.update", body).await?;
    update_outcome(&response)
}

/// How a [`edit_blocks`] call ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Edit {
    Done,
    /// Slack will never take this edit (message gone, too old, channel gone, token revoked).
    Never(String),
    /// A rate limit, a Slack outage or no answer: try again later.
    Later,
}

/// Like [`update_blocks`], telling an edit that can never succeed from one worth retrying.
pub(crate) async fn edit_blocks(
    token: &str,
    channel: &str,
    ts: &str,
    text: &str,
    blocks: Vec<Value>,
) -> Edit {
    match request(token, "chat.update", update_body(channel, ts, text, blocks)).await {
        Ok(response) => edit_outcome(&response),
        Err(_) => Edit::Later,
    }
}

fn edit_outcome(response: &Value) -> Edit {
    if response["ok"] == json!(true) {
        return Edit::Done;
    }
    match response["error"].as_str().unwrap_or("unknown") {
        "ratelimited"
        | "internal_error"
        | "fatal_error"
        | "service_unavailable"
        | "request_timeout"
        | "unknown" => Edit::Later,
        code => Edit::Never(code.to_owned()),
    }
}

fn update_body(channel: &str, ts: &str, text: &str, mut blocks: Vec<Value>) -> Value {
    let text = redact_text(text);
    for block in &mut blocks {
        redact_json_strings(block);
    }
    if blocks.is_empty() {
        let stripped = super::markdown::strip_quote_indents(&text);
        if adam_channel_slack::limits::js_length(&stripped) <= MARKDOWN_TEXT_MAX {
            json!({
                "channel": channel,
                "ts": ts,
                "markdown_text": stripped,
                "unfurl_links": false,
                "unfurl_media": false,
            })
        } else {
            let text = bounded(&super::markdown::gfm_to_slack_mrkdwn(&stripped));
            json!({
                "channel": channel,
                "ts": ts,
                "text": text,
                "unfurl_links": false,
                "unfurl_media": false,
            })
        }
    } else {
        let text = bounded(&super::markdown::strip_quote_indents(&plain(&text)));
        json!({
            "channel": channel,
            "ts": ts,
            "text": text,
            "blocks": blocks,
            "unfurl_links": false,
            "unfurl_media": false,
        })
    }
}

fn update_outcome(response: &Value) -> AppResult<bool> {
    if response["ok"] == json!(true) {
        return Ok(true);
    }
    match response["error"].as_str().unwrap_or("unknown") {
        "message_not_found" | "cant_update_message" | "edit_window_closed" => Ok(false),
        code => Err(slack_refused("chat.update", code)),
    }
}

/// One message returned from `conversations.replies`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReplyMessage {
    pub(crate) user: String,
    pub(crate) text: String,
    pub(crate) bot: bool,
    pub(crate) files: Vec<super::super::SharedFile>,
}

/// The thread's last `limit` messages, oldest first, through adam's `fetch_slack_thread_replies`
/// (which pages through the whole thread and keeps the newest). Needs `channels:history` or
/// `groups:history`.
pub(crate) async fn replies(
    token: &str,
    channel: &str,
    thread_ts: &str,
    limit: u32,
) -> AppResult<Vec<ReplyMessage>> {
    use adam_channel_slack::chat_adapter_slack::api::{
        SlackThreadRepliesOptions, fetch_slack_thread_replies,
    };
    let options = SlackThreadRepliesOptions {
        api: adam_api(token),
        channel: channel.to_owned(),
        ts: thread_ts.to_owned(),
        limit,
    };
    let messages = fetch_slack_thread_replies(&options)
        .await
        .map_err(|error| slack_refused("conversations.replies", error))?;
    Ok(reply_lines(&messages))
}

fn reply_lines(messages: &[serde_json::Map<String, Value>]) -> Vec<ReplyMessage> {
    messages
        .iter()
        .filter(|m| {
            m.get("subtype")
                .is_none_or(|v| v.is_null() || v == "bot_message" || v == "file_share")
        })
        .map(|m| {
            let text_of = |k: &str| m.get(k).and_then(Value::as_str);
            let bot = m.get("bot_id").is_some_and(|v| !v.is_null());
            let human_subtype = m
                .get("subtype")
                .is_none_or(|v| v.is_null() || v == "file_share");
            let user = text_of("user").or(text_of("bot_id")).unwrap_or_default();
            let text = super::unescape(super::strip_footer(text_of("text").unwrap_or_default()));
            let files = if !bot && human_subtype {
                super::shared_files_from_value(m.get("files"))
            } else {
                Vec::new()
            };
            ReplyMessage {
                user: user.to_owned(),
                text: text.trim().to_owned(),
                bot,
                files,
            }
        })
        .collect()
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

/// Like [`post_private`], with Block Kit `blocks` below `text`. The notification and the
/// no-blocks fallback show `text` without link targets, so a one-time link never shows as text.
pub(crate) async fn post_private_blocks(
    token: &str,
    channel: &str,
    user: &str,
    thread_ts: Option<&str>,
    text: &str,
    mut blocks: Vec<Value>,
) -> AppResult<()> {
    use adam_channel_slack::chat_adapter_slack::api::{SlackMessageOptions, post_slack_ephemeral};
    let text = redact_text(text);
    for block in &mut blocks {
        redact_json_strings(block);
    }
    let mut options = SlackMessageOptions::new(adam_api(token), channel);
    options.user = Some(user.to_owned());
    options.thread_ts = thread_ts.map(str::to_owned);
    options.text = Some(bounded(&plain(&text)));
    options.blocks = Some(blocks);
    post_slack_ephemeral(&options)
        .await
        .map(drop)
        .map_err(|error| slack_refused("chat.postEphemeral", error))
}

/// Parameters for staging a single file with Slack's external upload flow
/// (`files.getUploadURLExternal` → streamed binary `POST` to `upload_url`).
pub(crate) struct StagedUpload<'a> {
    pub(crate) filename: &'a str,
    pub(crate) content_type: &'a str,
    pub(crate) length: u64,
    pub(crate) alt_txt: Option<&'a str>,
}

/// One staged Slack file to share via `files.completeUploadExternal`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompletedExternalFile {
    pub(crate) id: String,
    pub(crate) title: String,
}

/// Parameters for Slack's 3-step external file upload flow (`files.getUploadURLExternal` →
/// streamed binary `POST` to `upload_url` → `files.completeUploadExternal`).
pub(crate) struct ExternalUpload<'a> {
    pub(crate) channel_id: &'a str,
    pub(crate) thread_ts: &'a str,
    pub(crate) filename: &'a str,
    pub(crate) title: &'a str,
    pub(crate) content_type: &'a str,
    pub(crate) length: u64,
    pub(crate) initial_comment: &'a str,
}

/// Slack's external upload host, or loopback for local stub tests.
fn allowed_upload_url(raw: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(raw) else {
        return false;
    };
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match (url.scheme(), url.host_str()) {
        ("https", Some(host)) => host == "files.slack.com" || host.ends_with(".slack.com"),
        ("http", Some("127.0.0.1" | "localhost")) => true,
        _ => false,
    }
}

/// Dedicated longer-timeout HTTP client for streaming large file uploads (up to 50 MiB) to
/// Slack's pre-authenticated `upload_url`.
fn external_upload_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if allowed_upload_url(attempt.url().as_str()) {
                    attempt.follow()
                } else {
                    attempt.stop()
                }
            }))
            .build()
            .unwrap_or_default()
    })
}

/// Stages a single file via `files.getUploadURLExternal` and a streamed binary `POST` to
/// `upload_url` without a Slack `Authorization` header. Returns Slack's `file_id`, which must be
/// finalized via [`complete_external_uploads`].
pub(crate) async fn stage_external_file<S, E>(
    token: &str,
    upload: &StagedUpload<'_>,
    stream: S,
) -> AppResult<String>
where
    S: futures::TryStream<Ok = axum::body::Bytes, Error = E> + Send + 'static,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let mut start_body = serde_json::Map::new();
    start_body.insert("filename".to_owned(), json!(upload.filename));
    start_body.insert("length".to_owned(), json!(upload.length));
    if let Some(alt_txt) = upload.alt_txt.map(str::trim).filter(|v| !v.is_empty()) {
        let bounded: String = alt_txt.chars().take(1000).collect();
        let redacted = redact_text(&bounded);
        start_body.insert("alt_txt".to_owned(), json!(redacted.as_ref()));
    }
    let start = call(
        token,
        "files.getUploadURLExternal",
        Value::Object(start_body),
    )
    .await?;
    let upload_url = start["upload_url"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AppError::Unavailable("Slack did not return an upload URL for the file.".into())
        })?;
    let file_id = start["file_id"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AppError::Unavailable("Slack did not return a file id for the file.".into())
        })?;
    if !allowed_upload_url(upload_url) {
        return Err(AppError::Unavailable(
            "Slack returned an unsupported upload URL for the file.".into(),
        ));
    }

    // `upload_url` is pre-authenticated; never attach the Slack bot Authorization header.
    let uploaded = external_upload_client()
        .post(upload_url)
        .header(reqwest::header::CONTENT_TYPE, upload.content_type)
        .header(reqwest::header::CONTENT_LENGTH, upload.length)
        .body(reqwest::Body::wrap_stream(stream))
        .send()
        .await
        .map_err(|error| {
            tracing::warn!(%error, file_id, "slack external upload POST failed");
            AppError::Unavailable("Hamster could not upload the file to Slack.".into())
        })?;
    if !uploaded.status().is_success() {
        return Err(slack_refused("external file upload", uploaded.status()));
    }

    Ok(file_id.to_owned())
}

/// Shares one or more staged Slack files into a channel/thread in a single message via
/// `files.completeUploadExternal`, preserving file ordering and per-file titles.
pub(crate) async fn complete_external_uploads(
    token: &str,
    channel_id: &str,
    thread_ts: &str,
    files: &[CompletedExternalFile],
    initial_comment: &str,
) -> AppResult<()> {
    if files.is_empty() {
        return Ok(());
    }
    let mut complete_body = serde_json::Map::new();
    let files_json: Vec<Value> = files
        .iter()
        .map(|file| {
            let title = redact_text(&file.title);
            json!({ "id": file.id, "title": title.as_ref() })
        })
        .collect();
    complete_body.insert("files".to_owned(), Value::Array(files_json));
    complete_body.insert("channel_id".to_owned(), json!(channel_id));
    if !thread_ts.is_empty() {
        complete_body.insert("thread_ts".to_owned(), json!(thread_ts));
    }
    if !initial_comment.is_empty() {
        let comment = super::markdown::strip_quote_indents(&redact_text(initial_comment));
        complete_body.insert("initial_comment".to_owned(), json!(comment));
    }
    call(
        token,
        "files.completeUploadExternal",
        Value::Object(complete_body),
    )
    .await?;
    Ok(())
}

/// Uploads a single file stream directly into a Slack thread via `files.getUploadURLExternal`, a
/// streamed binary `POST` to `upload_url` without a Slack `Authorization` header, and
/// `files.completeUploadExternal`. Returns Slack's `file_id`.
pub(crate) async fn upload_external_file<S, E>(
    token: &str,
    upload: &ExternalUpload<'_>,
    stream: S,
) -> AppResult<String>
where
    S: futures::TryStream<Ok = axum::body::Bytes, Error = E> + Send + 'static,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let file_id = stage_external_file(
        token,
        &StagedUpload {
            filename: upload.filename,
            content_type: upload.content_type,
            length: upload.length,
            alt_txt: None,
        },
        stream,
    )
    .await?;
    complete_external_uploads(
        token,
        upload.channel_id,
        upload.thread_ts,
        &[CompletedExternalFile {
            id: file_id.clone(),
            title: upload.title.to_owned(),
        }],
        upload.initial_comment,
    )
    .await?;
    Ok(file_id)
}

/// Outcome of a best-effort Slack deletion (`files.delete` or `chat.delete`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeleteOutcome {
    Deleted,
    AlreadyGone,
}

/// Deletes an uploaded Slack file (`files.delete`, requires `files:write`).
/// Treats `file_not_found` as [`DeleteOutcome::AlreadyGone`] so retries are idempotent.
pub(crate) async fn delete_file(token: &str, file_id: &str) -> AppResult<DeleteOutcome> {
    let response = request(token, "files.delete", json!({ "file": file_id })).await?;
    delete_file_outcome(&response)
}

fn delete_file_outcome(response: &Value) -> AppResult<DeleteOutcome> {
    if response["ok"] == json!(true) {
        return Ok(DeleteOutcome::Deleted);
    }
    match response["error"].as_str().unwrap_or("unknown") {
        "file_not_found" => Ok(DeleteOutcome::AlreadyGone),
        code => Err(slack_refused("files.delete", code)),
    }
}

/// Deletes a Slack message (`chat.delete`, requires `chat:write`).
/// Treats `message_not_found` and `channel_not_found` as [`DeleteOutcome::AlreadyGone`] so
/// retries are idempotent.
pub(crate) async fn delete_message(
    token: &str,
    channel: &str,
    ts: &str,
) -> AppResult<DeleteOutcome> {
    let response = request(
        token,
        "chat.delete",
        json!({ "channel": channel, "ts": ts }),
    )
    .await?;
    delete_message_outcome(&response)
}

fn delete_message_outcome(response: &Value) -> AppResult<DeleteOutcome> {
    if response["ok"] == json!(true) {
        return Ok(DeleteOutcome::Deleted);
    }
    match response["error"].as_str().unwrap_or("unknown") {
        "message_not_found" | "channel_not_found" => Ok(DeleteOutcome::AlreadyGone),
        code => Err(slack_refused("chat.delete", code)),
    }
}

#[cfg(test)]
pub(crate) static SLACK_API_URL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_outcomes_retry_only_transient_refusals() {
        assert_eq!(edit_outcome(&json!({"ok": true})), Edit::Done);
        for code in ["ratelimited", "internal_error", "service_unavailable"] {
            assert_eq!(
                edit_outcome(&json!({"ok": false, "error": code})),
                Edit::Later
            );
        }
        assert_eq!(edit_outcome(&json!({"ok": false})), Edit::Later);
        for code in [
            "message_not_found",
            "cant_update_message",
            "channel_not_found",
            "token_revoked",
        ] {
            assert_eq!(
                edit_outcome(&json!({"ok": false, "error": code})),
                Edit::Never(code.to_owned())
            );
        }
    }

    #[test]
    fn delete_outcomes_treat_missing_resources_as_already_gone() {
        assert_eq!(
            delete_file_outcome(&json!({"ok": true})).unwrap(),
            DeleteOutcome::Deleted
        );
        assert_eq!(
            delete_file_outcome(&json!({"ok": false, "error": "file_not_found"})).unwrap(),
            DeleteOutcome::AlreadyGone
        );
        for err in ["cant_delete_file", "missing_scope", "ratelimited"] {
            let msg = delete_file_outcome(&json!({"ok": false, "error": err}))
                .unwrap_err()
                .to_string();
            assert!(msg.contains(err), "{msg}");
        }

        assert_eq!(
            delete_message_outcome(&json!({"ok": true})).unwrap(),
            DeleteOutcome::Deleted
        );
        for gone in ["message_not_found", "channel_not_found"] {
            assert_eq!(
                delete_message_outcome(&json!({"ok": false, "error": gone})).unwrap(),
                DeleteOutcome::AlreadyGone
            );
        }
        for err in ["cant_delete_message", "missing_scope", "ratelimited"] {
            let msg = delete_message_outcome(&json!({"ok": false, "error": err}))
                .unwrap_err()
                .to_string();
            assert!(msg.contains(err), "{msg}");
        }
    }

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
    fn an_edit_falls_back_only_when_the_message_cannot_be_edited() {
        assert!(update_outcome(&json!({"ok": true})).unwrap());
        for gone in [
            "message_not_found",
            "cant_update_message",
            "edit_window_closed",
        ] {
            assert!(!update_outcome(&json!({"ok": false, "error": gone})).unwrap());
        }
        for other in ["ratelimited", "channel_not_found", "invalid_auth"] {
            let error = update_outcome(&json!({"ok": false, "error": other}))
                .unwrap_err()
                .to_string();
            assert!(error.contains(other), "{error}");
        }
    }

    #[test]
    fn thread_messages_become_lines_without_edits_or_footers() {
        let messages: Vec<serde_json::Map<String, Value>> = [
            json!({"user":"U1","text":"a &amp; b"}),
            json!({"bot_id":"B1","subtype":"bot_message","text":"ok *Sent using* <@UAPP>"}),
            json!({"user":"U1","subtype":"message_changed","text":"edit"}),
        ]
        .into_iter()
        .filter_map(|v| v.as_object().cloned())
        .collect();
        assert_eq!(
            reply_lines(&messages),
            vec![
                ReplyMessage {
                    user: "U1".into(),
                    text: "a & b".into(),
                    bot: false,
                    files: Vec::new(),
                },
                ReplyMessage {
                    user: "B1".into(),
                    text: "ok".into(),
                    bot: true,
                    files: Vec::new(),
                },
            ]
        );
    }

    #[test]
    fn reply_lines_extracts_human_files_and_skips_bot_and_system_subtypes() {
        let messages: Vec<serde_json::Map<String, Value>> = [
            json!({
                "user": "U1",
                "text": "initial screenshot",
                "files": [{"id": "FIMG1", "name": "screen1.png"}]
            }),
            json!({
                "user": "U2",
                "subtype": "file_share",
                "text": "",
                "files": [{"id": "FIMG2", "name": "screen2.jpg"}]
            }),
            json!({
                "user": "UAPP",
                "bot_id": "BAPP",
                "text": "bot uploaded preview",
                "files": [{"id": "FBOT1", "name": "preview.png"}]
            }),
            json!({
                "user": "UAPP",
                "bot_id": "BAPP",
                "subtype": "file_share",
                "text": "bot file_share",
                "files": [{"id": "FBOT2", "name": "bot_share.png"}]
            }),
            json!({
                "bot_id": "BOTHER",
                "subtype": "bot_message",
                "text": "other bot",
                "files": [{"id": "FBOT3", "name": "other.png"}]
            }),
            json!({
                "user": "U3",
                "subtype": "channel_join",
                "text": "joined",
                "files": [{"id": "FSYS1", "name": "sys.png"}]
            }),
        ]
        .into_iter()
        .filter_map(|v| v.as_object().cloned())
        .collect();

        let parsed = reply_lines(&messages);
        assert_eq!(parsed.len(), 5);
        assert_eq!(
            parsed[0].files,
            vec![crate::chat::SharedFile {
                id: "FIMG1".into(),
                name: "screen1.png".into(),
            }]
        );
        assert_eq!(
            parsed[1].files,
            vec![crate::chat::SharedFile {
                id: "FIMG2".into(),
                name: "screen2.jpg".into(),
            }]
        );
        assert!(parsed[2].bot && parsed[2].files.is_empty());
        assert!(parsed[3].bot && parsed[3].files.is_empty());
        assert!(parsed[4].bot && parsed[4].files.is_empty());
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

    #[test]
    fn transcript_replies_use_mrkdwn_text_without_quote_indents() {
        let body = post_body(
            "C1",
            Some("1.1"),
            "_Local founder commented on the thread_\n> looks good",
            Vec::new(),
            true,
        );
        assert!(body.get("markdown_text").is_none());
        let text = body["text"].as_str().unwrap();
        assert!(text.contains("_Local founder"));
        assert!(text.contains("looks good"));
        assert_eq!(super::super::markdown::find_quote_indent(&body), None);
    }

    #[test]
    fn a_reply_reports_its_thread_on_the_message() {
        use adam_channel_slack::chat_adapter_slack::api::SlackApiResponse;
        let reply = SlackApiResponse(
            serde_json::json!({"ok": true, "ts": "2.2", "message": {"thread_ts": "1.1"}})
                .as_object()
                .unwrap()
                .clone(),
        );
        assert_eq!(super::response_thread(&reply).as_deref(), Some("1.1"));
        let root = SlackApiResponse(
            serde_json::json!({"ok": true, "ts": "3.3", "message": {"text": "left in the channel"}})
                .as_object()
                .unwrap()
                .clone(),
        );
        assert_eq!(super::response_thread(&root), None);
    }

    #[test]
    fn a_missing_parent_is_not_a_thread() {
        assert!(posted_in_thread(Some("1.1"), Some("1.1")));
        assert!(!posted_in_thread(None, Some("1.1")));
        assert!(!posted_in_thread(Some("2.2"), Some("1.1")));
        assert!(posted_in_thread(None, None));
        assert!(posted_in_thread(None, Some("")));
        let error = AppError::Unavailable(
            "Slack posted outside the thread, so that message was removed.".into(),
        );
        assert!(lost_thread(&error));
        assert!(!lost_thread(&AppError::Unavailable(
            "Slack refused chat.postMessage (ratelimited).".into(),
        )));
    }

    #[test]
    fn update_body_keeps_markdown_links_without_blocks_and_plain_fallback_with_blocks() {
        let url = "https://foundry.tryhamster.com/#thread=1";
        let short = format!("Title\nStatus\n[Open in Hamster]({url})");
        let md = update_body("C9", "1.1", &short, Vec::new());
        assert_eq!(md["channel"], "C9");
        assert_eq!(md["ts"], "1.1");
        assert_eq!(md["markdown_text"], short);
        assert_eq!(md["unfurl_links"], false);
        assert_eq!(md["unfurl_media"], false);
        assert!(md.get("text").is_none());
        assert!(md.get("blocks").is_none());

        let long = format!(
            "{}\n[Open in Hamster]({url})",
            "a".repeat(MARKDOWN_TEXT_MAX)
        );
        let mrkdwn = update_body("C9", "1.1", &long, Vec::new());
        assert!(mrkdwn.get("markdown_text").is_none());
        assert!(mrkdwn.get("blocks").is_none());
        assert_eq!(mrkdwn["unfurl_links"], false);
        assert_eq!(mrkdwn["unfurl_media"], false);
        let mrkdwn_text = mrkdwn["text"].as_str().expect("long update text");
        assert!(
            mrkdwn_text.contains(&format!("<{url}|Open in Hamster>")),
            "long update must preserve Slack mrkdwn link: {}",
            &mrkdwn_text[mrkdwn_text.len().saturating_sub(120)..]
        );

        let blocks = vec![json!({"type": "section", "text": {"type": "mrkdwn", "text": "hi"}})];
        let with_blocks = update_body("C9", "1.1", &short, blocks.clone());
        assert!(with_blocks.get("markdown_text").is_none());
        assert_eq!(with_blocks["text"], "Title\nStatus\nOpen in Hamster");
        assert_eq!(with_blocks["blocks"], json!(blocks));
        assert_eq!(with_blocks["unfurl_links"], false);
        assert_eq!(with_blocks["unfurl_media"], false);
    }

    // Uses module-level SLACK_API_URL_LOCK so env-var tests across chat modules never race.

    type ApiCall = (String, Option<String>, Value);
    type BinaryUpload = (Option<String>, Option<String>, Vec<u8>);
    type NamedUpload = (String, Option<String>, Option<String>, Vec<u8>);
    type RecordedCalls =
        std::sync::Arc<std::sync::Mutex<Vec<(String, std::collections::HashMap<String, String>)>>>;

    #[test]
    fn post_body_omits_reply_broadcast_and_sets_thread_ts_only_when_non_empty() {
        let blocks = vec![json!({"type": "section", "text": {"type": "mrkdwn", "text": "hi"}})];

        let top_level = post_body("D1", None, "first card", blocks.clone(), false);
        assert_eq!(top_level["channel"], "D1");
        assert!(top_level.get("thread_ts").is_none());
        assert!(top_level.get("reply_broadcast").is_none());
        assert_eq!(top_level["blocks"], json!(blocks));

        let empty_thread = post_body("D1", Some(""), "follow-up card", blocks.clone(), false);
        assert!(empty_thread.get("thread_ts").is_none());
        assert!(empty_thread.get("reply_broadcast").is_none());

        let normal_reply = post_body(
            "C9",
            Some("1700000000.000100"),
            "sync reply",
            Vec::new(),
            false,
        );
        assert_eq!(normal_reply["thread_ts"], "1700000000.000100");
        assert!(normal_reply.get("reply_broadcast").is_none());
    }

    #[tokio::test]
    async fn prompt_cards_post_as_top_level_and_never_send_reply_broadcast() {
        use axum::{Json, Router};
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};
        use uuid::Uuid;

        let _env_guard = SLACK_API_URL_LOCK.lock().await;

        let calls: RecordedCalls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let app = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let recorded = recorded.clone();
            async move {
                let method = uri.path().trim_start_matches('/').to_owned();
                let fields: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
                    .into_owned()
                    .collect();
                let thread_ts = fields.get("thread_ts").cloned();
                recorded.lock().unwrap().push((method, fields));
                let mut response = json!({"ok": true, "channel": "D1", "ts": "1700000000.000200"});
                if let Some(ts) = thread_ts {
                    response["message"] = json!({"thread_ts": ts});
                }
                Json(response)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind stub slack");
        let base_url = format!("http://{}", listener.local_addr().expect("stub addr"));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
        // SAFETY: serialized by SLACK_API_URL_LOCK across api::tests.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base_url) };

        let install = crate::chat::Install {
            id: Uuid::nil(),
            provider: crate::chat::Provider::Slack,
            app_user_id: "UBOT".into(),
            token: "xoxb-test".into(),
            project_id: None,
            app_version: super::super::MANIFEST_VERSION,
            managed: true,
        };
        let card = json!({
            "context": "Ana · now",
            "quote": "Please hold the merge until then",
            "hint": "Reply to answer"
        });
        let link = "https://foundry.tryhamster.com/#thread=1";

        let initial_card = install
            .provider
            .post_prompt(
                &install,
                "U1",
                None,
                "Initial FYI card",
                "Initial FYI card",
                Uuid::nil(),
                &[],
                Some((&card, link)),
            )
            .await;
        let follow_up_card = install
            .provider
            .post_prompt(
                &install,
                "U1",
                None,
                "Please hold the merge until then",
                "Please hold the merge until then",
                Uuid::nil(),
                &[],
                Some((&card, link)),
            )
            .await;
        let sync_reply = post_in_thread(
            "xoxb-test",
            "C9",
            "1700000000.000100",
            "Thread list update",
            Vec::new(),
        )
        .await;
        let mrkdwn_reply = post_in_thread_mrkdwn(
            "xoxb-test",
            "C9",
            "1700000000.000100",
            "> Quoted update",
            Vec::new(),
        )
        .await;
        let discovery_reply =
            post("xoxb-test", "D1", Some("1700000000.000100"), "Chief reply").await;

        // SAFETY: restore process environment after mock calls complete.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();

        assert!(
            initial_card.is_ok(),
            "initial_card failed: {initial_card:?}"
        );
        assert!(
            follow_up_card.is_ok(),
            "follow_up_card failed: {follow_up_card:?}"
        );
        assert!(sync_reply.is_ok(), "sync_reply failed: {sync_reply:?}");
        assert!(
            mrkdwn_reply.is_ok(),
            "mrkdwn_reply failed: {mrkdwn_reply:?}"
        );
        assert!(
            discovery_reply.is_ok(),
            "discovery_reply failed: {discovery_reply:?}"
        );

        let calls = calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            5,
            "expected 5 chat.postMessage calls: {calls:?}"
        );

        // 1-2. Initial and follow-up DM cards: both top-level, no thread_ts, no reply_broadcast.
        for (idx, label) in [(0, "initial_card"), (1, "follow_up_card")] {
            assert_eq!(calls[idx].0, "chat.postMessage");
            assert!(
                !calls[idx].1.contains_key("thread_ts"),
                "{label} must post as a top-level card: {:?}",
                calls[idx].1
            );
            assert!(
                !calls[idx].1.contains_key("reply_broadcast"),
                "{label} must not set reply_broadcast: {:?}",
                calls[idx].1
            );
        }

        // 3-5. Unrelated thread replies (sync, mrkdwn, Discovery): thread_ts set, no reply_broadcast.
        for (idx, label) in [
            (2, "post_in_thread"),
            (3, "post_in_thread_mrkdwn"),
            (4, "post"),
        ] {
            assert_eq!(calls[idx].0, "chat.postMessage");
            assert_eq!(
                calls[idx].1.get("thread_ts").map(String::as_str),
                Some("1700000000.000100"),
                "{label} must preserve thread_ts"
            );
            assert!(
                !calls[idx].1.contains_key("reply_broadcast"),
                "{label} must not set reply_broadcast: {:?}",
                calls[idx].1
            );
        }
    }

    #[tokio::test]
    async fn thread_list_parent_post_and_update_keep_clickable_open_link() {
        use axum::{Json, Router};
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        let _env_guard = SLACK_API_URL_LOCK.lock().await;

        let calls: RecordedCalls = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();
        let app = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let recorded = recorded.clone();
            async move {
                let method = uri.path().trim_start_matches('/').to_owned();
                let fields: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
                    .into_owned()
                    .collect();
                recorded.lock().unwrap().push((method, fields));
                Json(json!({"ok": true, "channel": "C9", "ts": "1.1"}))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind stub slack");
        let base_url = format!("http://{}", listener.local_addr().expect("stub addr"));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
        // SAFETY: serialized by SLACK_API_URL_LOCK across api::tests.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base_url) };

        let url = "https://foundry.tryhamster.com/#thread=abc";
        let working = crate::chat::thread_list::ParentMeta {
            starter: Some("Max Tuzzolino".into()),
            ..Default::default()
        };
        let paused = crate::chat::thread_list::ParentMeta {
            starter: Some("Max Tuzzolino".into()),
            waiting_on: Some("Max Tuzzolino".into()),
            change: Some("question".into()),
            ..Default::default()
        };
        let initial = crate::chat::thread_list::channel_parent(
            "Measure a delivery sandbox wake on Foundry (after fixes)",
            "building",
            url,
            &working,
        );
        let updated = crate::chat::thread_list::channel_parent(
            "Measure a delivery sandbox wake on Foundry (after fixes)",
            "building",
            url,
            &paused,
        );

        let posted = post_mrkdwn("xoxb-test", "C9", None, &initial).await;
        let edited = update_mrkdwn("xoxb-test", "C9", "1.1", &updated).await;

        // SAFETY: restore process environment after mock calls complete.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();

        assert!(posted.is_ok(), "post_mrkdwn failed: {posted:?}");
        assert!(edited.unwrap());

        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2, "expected post + update: {calls:?}");

        let (post_method, post_fields) = &calls[0];
        assert_eq!(post_method, "chat.postMessage");
        let expected_title =
            format!("*<{url}|Measure a delivery sandbox wake on Foundry (after fixes)>*");
        assert_eq!(
            post_fields.get("text").map(String::as_str),
            Some(format!("{expected_title}\nWorking · Started by Max Tuzzolino").as_str()),
            "chat.postMessage must send clickable Slack mrkdwn title + live status: {post_fields:?}"
        );
        assert!(
            !post_fields.contains_key("markdown_text"),
            "root card must use Slack mrkdwn text, not markdown_text: {post_fields:?}"
        );

        let (update_method, update_fields) = &calls[1];
        assert_eq!(update_method, "chat.update");
        assert_eq!(
            update_fields.get("text").map(String::as_str),
            Some(
                format!("{expected_title}\nPaused · Waiting on Max Tuzzolino · Started by Max")
                    .as_str()
            ),
            "chat.update must update live status in place while keeping clickable title link: {update_fields:?}"
        );
        assert!(
            !update_fields.contains_key("markdown_text"),
            "chat.update for root card must use Slack mrkdwn text, not markdown_text: {update_fields:?}"
        );
        assert_eq!(
            update_fields.get("unfurl_links").map(String::as_str),
            Some("false"),
            "chat.update must disable link unfurling: {update_fields:?}"
        );
        assert_eq!(
            update_fields.get("unfurl_media").map(String::as_str),
            Some("false"),
            "chat.update must disable media unfurling: {update_fields:?}"
        );
    }

    #[tokio::test]
    async fn parent_card_blocks_post_and_update_in_place_over_slack_api() {
        use axum::{Json, Router, http::Uri};
        use std::sync::{Arc, Mutex};

        let _env_guard = SLACK_API_URL_LOCK.lock().await;
        let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = calls.clone();

        let app = Router::new().fallback(move |uri: Uri, body: String| {
            let recorded = recorded.clone();
            async move {
                let method = uri.path().trim_start_matches('/').to_owned();
                let payload: Value = serde_json::from_str(&body).unwrap_or_else(|_| {
                    let map: serde_json::Map<String, Value> =
                        url::form_urlencoded::parse(body.as_bytes())
                            .into_owned()
                            .map(|(k, v)| (k, Value::String(v)))
                            .collect();
                    Value::Object(map)
                });
                recorded.lock().unwrap().push((method, payload));
                Json(json!({"ok": true, "channel": "C9", "ts": "2.1"}))
            }
        });

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
        // SAFETY: serialized by SLACK_API_URL_LOCK across api::tests.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base_url) };

        let url = "https://foundry.tryhamster.com/#thread=abc";
        let working = crate::chat::thread_list::ParentMeta {
            starter: Some("Max Tuzzolino".into()),
            ..Default::default()
        };
        let done = crate::chat::thread_list::ParentMeta {
            starter: Some("Max Tuzzolino".into()),
            change: Some("merged".into()),
            ..Default::default()
        };
        let initial_card = crate::chat::thread_list::channel_parent_card(
            "Qualify Docker",
            "building",
            url,
            &working,
        );
        let done_card =
            crate::chat::thread_list::channel_parent_card("Qualify Docker", "released", url, &done);

        let posted = post_blocks(
            "xoxb-test",
            "C9",
            None,
            &initial_card.notification_text(),
            initial_card.slack_blocks(),
        )
        .await;
        let edited = update_blocks(
            "xoxb-test",
            "C9",
            "2.1",
            &done_card.notification_text(),
            done_card.slack_blocks(),
        )
        .await;

        // SAFETY: restore process environment after mock calls complete.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();

        assert!(posted.is_ok(), "post_blocks failed: {posted:?}");
        assert!(edited.unwrap());

        let parse_blocks = |payload: &Value| -> Vec<Value> {
            match &payload["blocks"] {
                Value::Array(arr) => arr.clone(),
                Value::String(s) => serde_json::from_str(s).expect("blocks JSON string"),
                other => panic!("unexpected blocks field: {other:?}"),
            }
        };

        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2, "expected post + update: {calls:?}");

        let (post_method, post_payload) = &calls[0];
        assert_eq!(post_method, "chat.postMessage");
        assert_eq!(
            post_payload["text"].as_str(),
            Some("Qualify Docker — Working · Started by Max Tuzzolino")
        );
        let post_blocks = parse_blocks(post_payload);
        assert_eq!(post_blocks[0]["type"], "section");
        assert_eq!(
            post_blocks[0]["text"]["text"],
            format!("*<{url}|Qualify Docker>*")
        );
        assert_eq!(post_blocks[1]["type"], "context");
        let post_elems = post_blocks[1]["elements"].as_array().unwrap();
        assert_eq!(post_elems.len(), 1);
        assert_eq!(post_elems[0]["type"], "mrkdwn");
        assert_eq!(
            post_elems[0]["text"],
            "⚪ *Working* · Started by Max Tuzzolino"
        );

        let (update_method, update_payload) = &calls[1];
        assert_eq!(update_method, "chat.update");
        assert_eq!(
            update_payload["text"].as_str(),
            Some("Qualify Docker — Done · Started by Max Tuzzolino")
        );
        let update_blocks = parse_blocks(update_payload);
        let update_elems = update_blocks[1]["elements"].as_array().unwrap();
        assert_eq!(update_elems.len(), 1);
        assert_eq!(update_elems[0]["type"], "mrkdwn");
        assert_eq!(
            update_elems[0]["text"],
            "🟢 Done · Started by Max Tuzzolino"
        );
    }

    #[test]
    fn allowed_upload_url_restricts_to_slack_or_loopback() {
        assert!(allowed_upload_url("https://files.slack.com/upload/v1/abc"));
        assert!(allowed_upload_url("https://uploads.slack.com/v1/abc"));
        assert!(allowed_upload_url("http://127.0.0.1:9999/upload/v1/abc"));
        assert!(allowed_upload_url("http://localhost:9999/upload/v1/abc"));
        assert!(!allowed_upload_url("http://files.slack.com/upload/v1/abc"));
        assert!(!allowed_upload_url("https://evil.example/upload/v1/abc"));
        assert!(!allowed_upload_url(
            "https://user:pass@files.slack.com/upload/v1/abc"
        ));
    }

    #[tokio::test]
    async fn upload_external_file_runs_three_step_flow_without_auth_on_binary_post() {
        use axum::{
            Json, Router,
            body::Bytes,
            http::{HeaderMap, StatusCode, Uri},
            response::IntoResponse,
        };
        use std::sync::{Arc, Mutex};

        let _env_guard = SLACK_API_URL_LOCK.lock().await;
        let api_calls: Arc<Mutex<Vec<ApiCall>>> = Arc::new(Mutex::new(Vec::new()));
        let binary_upload: Arc<Mutex<Option<BinaryUpload>>> = Arc::new(Mutex::new(None));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let upload_url_for_handler = format!("{base_url}/upload/v1/FVIDEO1");

        let recorded_api = api_calls.clone();
        let recorded_bin = binary_upload.clone();
        let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
            let recorded_api = recorded_api.clone();
            let recorded_bin = recorded_bin.clone();
            let upload_url_for_handler = upload_url_for_handler.clone();
            async move {
                let path = uri.path().to_owned();
                let auth = headers
                    .get(reqwest::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                if path == "/upload/v1/FVIDEO1" {
                    let content_type = headers
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    *recorded_bin.lock().unwrap() = Some((auth, content_type, body.to_vec()));
                    return (StatusCode::OK, "OK - 24").into_response();
                }
                let method = path.trim_start_matches('/').to_owned();
                let text = String::from_utf8_lossy(&body);
                let payload: Value = serde_json::from_str(&text).unwrap_or_else(|_| {
                    let map: serde_json::Map<String, Value> =
                        url::form_urlencoded::parse(text.as_bytes())
                            .into_owned()
                            .map(|(k, v)| (k, Value::String(v)))
                            .collect();
                    Value::Object(map)
                });
                recorded_api
                    .lock()
                    .unwrap()
                    .push((method.clone(), auth, payload));
                match method.as_str() {
                    "files.getUploadURLExternal" => Json(json!({
                        "ok": true,
                        "upload_url": upload_url_for_handler,
                        "file_id": "FVIDEO1",
                    }))
                    .into_response(),
                    "files.completeUploadExternal" => Json(json!({
                        "ok": true,
                        "files": [{"id": "FVIDEO1", "title": "Demo clip"}],
                    }))
                    .into_response(),
                    _ => Json(json!({"ok": false, "error": "unknown_method"})).into_response(),
                }
            }
        });

        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
        // SAFETY: serialized by SLACK_API_URL_LOCK across api::tests.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base_url) };

        let chunk1 = Bytes::from_static(b"part-one-mp4-");
        let chunk2 = Bytes::from_static(b"part-two-mp4");
        let total_len = (chunk1.len() + chunk2.len()) as u64;
        let stream = futures::stream::iter(vec![
            Ok::<Bytes, std::io::Error>(chunk1),
            Ok::<Bytes, std::io::Error>(chunk2),
        ]);
        let upload = ExternalUpload {
            channel_id: "CPRIV1",
            thread_ts: "1700.1",
            filename: "demo-clip.mp4",
            title: "Demo clip",
            content_type: "video/mp4",
            length: total_len,
            initial_comment: "Edwin Chow shared a video: “Demo clip”\n<https://foundry.tryhamster.com/api/v1/media/1111|Open in Hamster>",
        };
        let uploaded = upload_external_file("xoxb-secret", &upload, stream).await;

        unsafe {
            match previous {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();

        assert_eq!(uploaded.unwrap(), "FVIDEO1");

        let api_calls = api_calls.lock().unwrap();
        assert_eq!(
            api_calls.len(),
            2,
            "expected getUploadURLExternal + completeUploadExternal"
        );

        assert_eq!(api_calls[0].0, "files.getUploadURLExternal");
        assert_eq!(api_calls[0].1.as_deref(), Some("Bearer xoxb-secret"));
        assert_eq!(api_calls[0].2["filename"].as_str(), Some("demo-clip.mp4"));
        assert_eq!(
            api_calls[0].2["length"]
                .as_str()
                .or_else(|| api_calls[0].2["length"].as_u64().map(|_| "25")),
            Some("25")
        );

        let (bin_auth, bin_ct, bin_bytes) =
            binary_upload.lock().unwrap().clone().expect("binary POST");
        assert!(
            bin_auth.is_none(),
            "binary upload POST must NOT send Slack Authorization header: {bin_auth:?}"
        );
        assert_eq!(bin_ct.as_deref(), Some("video/mp4"));
        assert_eq!(bin_bytes, b"part-one-mp4-part-two-mp4");

        assert_eq!(api_calls[1].0, "files.completeUploadExternal");
        assert_eq!(api_calls[1].1.as_deref(), Some("Bearer xoxb-secret"));
        assert_eq!(api_calls[1].2["channel_id"].as_str(), Some("CPRIV1"));
        assert_eq!(api_calls[1].2["thread_ts"].as_str(), Some("1700.1"));
        assert_eq!(
            api_calls[1].2["initial_comment"].as_str(),
            Some(
                "Edwin Chow shared a video: “Demo clip”\n<https://foundry.tryhamster.com/api/v1/media/1111|Open in Hamster>"
            )
        );
        let files_val = match &api_calls[1].2["files"] {
            Value::Array(arr) => Value::Array(arr.clone()),
            Value::String(s) => serde_json::from_str(s).expect("files JSON string"),
            other => panic!("unexpected files field: {other:?}"),
        };
        assert_eq!(files_val, json!([{"id": "FVIDEO1", "title": "Demo clip"}]));
    }

    #[tokio::test]
    async fn stage_and_complete_multiple_external_files_preserves_order_titles_and_alt_txt() {
        use axum::{
            Json, Router,
            body::Bytes,
            http::{HeaderMap, StatusCode, Uri},
            response::IntoResponse,
        };
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        let _env_guard = SLACK_API_URL_LOCK.lock().await;
        let api_calls: Arc<Mutex<Vec<ApiCall>>> = Arc::new(Mutex::new(Vec::new()));
        let bin_uploads: Arc<Mutex<Vec<NamedUpload>>> = Arc::new(Mutex::new(Vec::new()));
        let seq = Arc::new(AtomicUsize::new(0));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base_url = format!("http://{addr}");

        let recorded_api = api_calls.clone();
        let recorded_bin = bin_uploads.clone();
        let seq_handler = seq.clone();
        let base_for_handler = base_url.clone();
        let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
            let recorded_api = recorded_api.clone();
            let recorded_bin = recorded_bin.clone();
            let seq_handler = seq_handler.clone();
            let base_for_handler = base_for_handler.clone();
            async move {
                let path = uri.path().to_owned();
                let auth = headers
                    .get(reqwest::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                if path.starts_with("/upload/v1/") {
                    let ct = headers
                        .get(reqwest::header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    recorded_bin
                        .lock()
                        .unwrap()
                        .push((path, auth, ct, body.to_vec()));
                    return (StatusCode::OK, "OK").into_response();
                }
                let method = path.trim_start_matches('/').to_owned();
                let text = String::from_utf8_lossy(&body);
                let payload: Value = serde_json::from_str(&text).unwrap_or_else(|_| {
                    let map: serde_json::Map<String, Value> =
                        url::form_urlencoded::parse(text.as_bytes())
                            .into_owned()
                            .map(|(k, v)| (k, Value::String(v)))
                            .collect();
                    Value::Object(map)
                });
                recorded_api
                    .lock()
                    .unwrap()
                    .push((method.clone(), auth, payload));
                match method.as_str() {
                    "files.getUploadURLExternal" => {
                        let n = seq_handler.fetch_add(1, Ordering::SeqCst) + 1;
                        let fid = format!("FIMG{n}");
                        Json(json!({
                            "ok": true,
                            "upload_url": format!("{base_for_handler}/upload/v1/{fid}"),
                            "file_id": fid,
                        }))
                        .into_response()
                    }
                    "files.completeUploadExternal" => Json(json!({"ok": true})).into_response(),
                    _ => Json(json!({"ok": false, "error": "unknown_method"})).into_response(),
                }
            }
        });
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base_url) };

        let b1 = Bytes::from_static(b"png-bytes-one");
        let f1 = stage_external_file(
            "xoxb-img",
            &StagedUpload {
                filename: "before.png",
                content_type: "image/png",
                length: b1.len() as u64,
                alt_txt: Some("Before fix"),
            },
            futures::stream::iter(vec![Ok::<Bytes, std::io::Error>(b1)]),
        )
        .await
        .unwrap();

        let b2 = Bytes::from_static(b"jpg-bytes-two");
        let f2 = stage_external_file(
            "xoxb-img",
            &StagedUpload {
                filename: "after.jpg",
                content_type: "image/jpeg",
                length: b2.len() as u64,
                alt_txt: None,
            },
            futures::stream::iter(vec![Ok::<Bytes, std::io::Error>(b2)]),
        )
        .await
        .unwrap();

        complete_external_uploads(
            "xoxb-img",
            "CPRIV2",
            "1700.99",
            &[
                CompletedExternalFile {
                    id: f1.clone(),
                    title: "Before fix".into(),
                },
                CompletedExternalFile {
                    id: f2.clone(),
                    title: "After fix".into(),
                },
            ],
            "Edwin Chow commented:\n> Before and after screenshots",
        )
        .await
        .unwrap();

        unsafe {
            match previous {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();

        assert_eq!(f1, "FIMG1");
        assert_eq!(f2, "FIMG2");

        let api_calls = api_calls.lock().unwrap();
        assert_eq!(api_calls.len(), 3);
        assert_eq!(api_calls[0].0, "files.getUploadURLExternal");
        assert_eq!(api_calls[0].2["alt_txt"].as_str(), Some("Before fix"));
        assert_eq!(api_calls[1].0, "files.getUploadURLExternal");
        assert!(api_calls[1].2.get("alt_txt").is_none());

        let bin_uploads = bin_uploads.lock().unwrap();
        assert_eq!(bin_uploads.len(), 2);
        assert!(bin_uploads[0].1.is_none(), "no auth header on upload_url");
        assert_eq!(bin_uploads[0].2.as_deref(), Some("image/png"));
        assert_eq!(bin_uploads[0].3, b"png-bytes-one");
        assert!(bin_uploads[1].1.is_none(), "no auth header on upload_url");
        assert_eq!(bin_uploads[1].2.as_deref(), Some("image/jpeg"));
        assert_eq!(bin_uploads[1].3, b"jpg-bytes-two");

        assert_eq!(api_calls[2].0, "files.completeUploadExternal");
        assert_eq!(api_calls[2].2["channel_id"].as_str(), Some("CPRIV2"));
        assert_eq!(api_calls[2].2["thread_ts"].as_str(), Some("1700.99"));
        assert_eq!(
            api_calls[2].2["initial_comment"].as_str(),
            Some("Edwin Chow commented:\nBefore and after screenshots")
        );
        let files_val = match &api_calls[2].2["files"] {
            Value::Array(arr) => Value::Array(arr.clone()),
            Value::String(s) => serde_json::from_str(s).expect("files JSON string"),
            other => panic!("unexpected files field: {other:?}"),
        };
        assert_eq!(
            files_val,
            json!([
                {"id": "FIMG1", "title": "Before fix"},
                {"id": "FIMG2", "title": "After fix"}
            ])
        );
    }

    #[tokio::test]
    async fn upload_external_file_returns_missing_scope_without_posting_bytes() {
        use axum::{Json, Router, http::Uri};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let _env_guard = SLACK_API_URL_LOCK.lock().await;
        let hits = Arc::new(AtomicUsize::new(0));
        let recorded = hits.clone();
        let app = Router::new().fallback(move |uri: Uri| {
            let recorded = recorded.clone();
            async move {
                recorded.fetch_add(1, Ordering::SeqCst);
                assert_eq!(uri.path(), "/files.getUploadURLExternal");
                Json(json!({"ok": false, "error": "missing_scope"}))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base_url) };

        let stream = futures::stream::iter(vec![Ok::<axum::body::Bytes, std::io::Error>(
            axum::body::Bytes::from_static(b"bytes"),
        )]);
        let upload = ExternalUpload {
            channel_id: "CPRIV1",
            thread_ts: "1700.1",
            filename: "demo.mp4",
            title: "Demo",
            content_type: "video/mp4",
            length: 5,
            initial_comment: "Demo",
        };
        let err = upload_external_file("xoxb-secret", &upload, stream)
            .await
            .unwrap_err();

        unsafe {
            match previous {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();

        assert!(err.to_string().contains("missing_scope"), "{err}");
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn delete_file_and_delete_message_handle_success_idempotency_and_errors() {
        use axum::{Json, Router, body::Bytes, http::Uri};
        use std::sync::{Arc, Mutex};

        let _env_guard = SLACK_API_URL_LOCK.lock().await;
        let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let app = Router::new().fallback(move |uri: Uri, body: Bytes| {
            let recorded = recorded.clone();
            async move {
                let method = uri.path().trim_start_matches('/').to_owned();
                let raw = String::from_utf8_lossy(&body).to_string();
                recorded.lock().unwrap().push((method.clone(), raw.clone()));
                match method.as_str() {
                    "files.delete" if raw.contains("F_OK") => Json(json!({"ok": true})),
                    "files.delete" if raw.contains("F_GONE") => {
                        Json(json!({"ok": false, "error": "file_not_found"}))
                    }
                    "files.delete" => Json(json!({"ok": false, "error": "cant_delete_file"})),
                    "chat.delete" if raw.contains("1700.1") => Json(json!({"ok": true})),
                    "chat.delete" if raw.contains("1700.2") => {
                        Json(json!({"ok": false, "error": "message_not_found"}))
                    }
                    "chat.delete" => Json(json!({"ok": false, "error": "cant_delete_message"})),
                    other => panic!("unexpected Slack method: {other}"),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base_url) };

        let ok_file = delete_file("xoxb-secret", "F_OK").await;
        let gone_file = delete_file("xoxb-secret", "F_GONE").await;
        let err_file = delete_file("xoxb-secret", "F_ERR").await;
        let ok_msg = delete_message("xoxb-secret", "C1", "1700.1").await;
        let gone_msg = delete_message("xoxb-secret", "C1", "1700.2").await;
        let err_msg = delete_message("xoxb-secret", "C1", "1700.3").await;

        unsafe {
            match previous {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();

        assert_eq!(ok_file.unwrap(), DeleteOutcome::Deleted);
        assert_eq!(gone_file.unwrap(), DeleteOutcome::AlreadyGone);
        assert!(
            err_file
                .unwrap_err()
                .to_string()
                .contains("cant_delete_file")
        );
        assert_eq!(ok_msg.unwrap(), DeleteOutcome::Deleted);
        assert_eq!(gone_msg.unwrap(), DeleteOutcome::AlreadyGone);
        assert!(
            err_msg
                .unwrap_err()
                .to_string()
                .contains("cant_delete_message")
        );
        assert_eq!(seen.lock().unwrap().len(), 6);
    }

    #[tokio::test]
    async fn delete_file_and_delete_message_retry_transient_429() {
        use axum::{
            Router,
            body::Bytes,
            http::{HeaderValue, StatusCode, Uri},
            response::IntoResponse,
        };
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let _env_guard = SLACK_API_URL_LOCK.lock().await;
        let file_hits = Arc::new(AtomicUsize::new(0));
        let msg_hits = Arc::new(AtomicUsize::new(0));
        let fh = file_hits.clone();
        let mh = msg_hits.clone();
        let app = Router::new().fallback(move |uri: Uri, _body: Bytes| {
            let fh = fh.clone();
            let mh = mh.clone();
            async move {
                let method = uri.path().trim_start_matches('/');
                let counter = match method {
                    "files.delete" => &fh,
                    "chat.delete" => &mh,
                    other => panic!("unexpected Slack method: {other}"),
                };
                if counter.fetch_add(1, Ordering::SeqCst) == 0 {
                    let mut resp = (StatusCode::TOO_MANY_REQUESTS, "").into_response();
                    resp.headers_mut()
                        .insert("retry-after", HeaderValue::from_static("0"));
                    resp
                } else {
                    (StatusCode::OK, r#"{"ok":true}"#).into_response()
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base_url) };

        let file_res = delete_file("xoxb-secret", "F_RETRY").await;
        let msg_res = delete_message("xoxb-secret", "C1", "1700.9").await;

        unsafe {
            match previous {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();

        assert_eq!(file_res.unwrap(), DeleteOutcome::Deleted);
        assert_eq!(msg_res.unwrap(), DeleteOutcome::Deleted);
        assert_eq!(file_hits.load(Ordering::SeqCst), 2);
        assert_eq!(msg_hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn outbound_slack_payloads_redact_secrets_and_preserve_links_and_code() {
        let gh = format!("ghp_{}", "A".repeat(36));
        let slack = concat!("xoxb-", "1234567890-1234567890123-fixtureTokenABC");
        let aws = concat!("AKIA", "IOSFODNN7EXAMPLE");
        let anthropic = concat!("sk-", "ant-api03-fixtureAnthropicKey1234567890");
        let safe_link = "*<https://foundry.tryhamster.com/#thread=de486aa3-64a9-4015-a79f-2d18839b1993|Open in Hamster>*";
        let safe_code = "`fn post(token: &str, session_id: Uuid)` commit 2bd39dd71f738416b9bc8f1ae140841a14aca8ff";

        // Markdown post_body without blocks
        let body = post_body(
            "C1",
            Some("1700.1"),
            &format!("Found {gh} and {aws}\n{safe_link}\n{safe_code}"),
            vec![],
            false,
        );
        let md = body["markdown_text"].as_str().unwrap();
        assert!(!md.contains(&gh) && !md.contains(aws));
        assert!(md.contains("[redacted]"));
        assert!(md.contains(safe_link));
        assert!(md.contains(safe_code));

        // Block Kit post_body redacts both fallback text and nested block strings
        let blocks = vec![json!({
            "type": "section",
            "text": {
                "type": "mrkdwn",
                "text": format!("Slack {slack} and Anthropic {anthropic}\n{safe_link}")
            }
        })];
        let block_body = post_body(
            "C1",
            Some("1700.1"),
            &format!("Fallback {slack} {safe_code}"),
            blocks.clone(),
            false,
        );
        let fallback = block_body["text"].as_str().unwrap();
        let section = block_body["blocks"][0]["text"]["text"].as_str().unwrap();
        assert!(!fallback.contains(slack));
        assert!(fallback.contains(safe_code));
        assert!(!section.contains(slack) && !section.contains(anthropic));
        assert!(section.contains(safe_link));

        // update_body redacts markdown_text and Block Kit payloads
        let updated = update_body("C1", "1700.2", &format!("Updated {gh} {safe_code}"), blocks);
        let updated_text = updated["text"].as_str().unwrap();
        let updated_section = updated["blocks"][0]["text"]["text"].as_str().unwrap();
        assert!(!updated_text.contains(&gh));
        assert!(updated_text.contains(safe_code));
        assert!(!updated_section.contains(slack) && !updated_section.contains(anthropic));
        assert!(updated_section.contains(safe_link));

        // Work Object / unfurl metadata redacts string values while preserving URL keys
        let mut unfurls = json!({
            "https://foundry.tryhamster.com/#thread=de486aa3-64a9-4015-a79f-2d18839b1993": {
                "blocks": [{
                    "type": "section",
                    "text": { "type": "mrkdwn", "text": format!("Preview {gh} {safe_code}") }
                }]
            }
        });
        redact_json_strings(&mut unfurls);
        let preview =
            unfurls["https://foundry.tryhamster.com/#thread=de486aa3-64a9-4015-a79f-2d18839b1993"]
                ["blocks"][0]["text"]["text"]
                .as_str()
                .unwrap();
        assert!(!preview.contains(&gh));
        assert!(preview.contains("[redacted]"));
        assert!(preview.contains(safe_code));
    }

    #[tokio::test]
    async fn respond_retries_500_and_429_honoring_retry_after() {
        use axum::{
            Router,
            body::Bytes,
            http::{HeaderValue, StatusCode, Uri},
            response::IntoResponse,
        };
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        };

        let hits_500 = Arc::new(AtomicUsize::new(0));
        let hits_429 = Arc::new(AtomicUsize::new(0));
        let hits_exhaust = Arc::new(AtomicUsize::new(0));
        let last_body: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));

        let h500 = hits_500.clone();
        let h429 = hits_429.clone();
        let hexh = hits_exhaust.clone();
        let lb = last_body.clone();

        let app = Router::new().fallback(move |uri: Uri, body: Bytes| {
            let h500 = h500.clone();
            let h429 = h429.clone();
            let hexh = hexh.clone();
            let lb = lb.clone();
            async move {
                match uri.path() {
                    "/flaky-500" => {
                        let n = h500.fetch_add(1, Ordering::SeqCst);
                        if n < 2 {
                            (StatusCode::INTERNAL_SERVER_ERROR, "upstream error").into_response()
                        } else {
                            let parsed: Value = serde_json::from_slice(&body).unwrap();
                            *lb.lock().unwrap() = Some(parsed);
                            (StatusCode::OK, "ok").into_response()
                        }
                    }
                    "/rate-429" => {
                        let n = h429.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            let mut resp = (StatusCode::TOO_MANY_REQUESTS, "").into_response();
                            resp.headers_mut()
                                .insert("retry-after", HeaderValue::from_static("1"));
                            resp
                        } else {
                            (StatusCode::OK, "ok").into_response()
                        }
                    }
                    "/always-502" => {
                        hexh.fetch_add(1, Ordering::SeqCst);
                        (StatusCode::BAD_GATEWAY, "bad gateway").into_response()
                    }
                    other => panic!("unexpected path: {other}"),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // 500 -> 500 -> 200 succeeds on 3rd attempt and sets replace_original=true.
        respond(
            &format!("{base_url}/flaky-500"),
            &json!({"response_type": "ephemeral", "text": "done"}),
        )
        .await
        .expect("should succeed on 3rd attempt");
        assert_eq!(hits_500.load(Ordering::SeqCst), 3);
        let posted = last_body.lock().unwrap().clone().unwrap();
        assert_eq!(posted["replace_original"], json!(true));
        assert_eq!(posted["text"], json!("done"));

        // 429 with Retry-After: 1 waits ~1s and succeeds on 2nd attempt.
        let started = std::time::Instant::now();
        respond(
            &format!("{base_url}/rate-429"),
            &json!({"response_type": "ephemeral", "text": "after limit"}),
        )
        .await
        .expect("should succeed after Retry-After");
        let elapsed = started.elapsed();
        assert_eq!(hits_429.load(Ordering::SeqCst), 2);
        assert!(
            elapsed >= std::time::Duration::from_millis(900),
            "expected Retry-After >= 1s to be honored, elapsed={elapsed:?}"
        );

        // Persistent 5xx stops after RESPOND_MAX_ATTEMPTS (3).
        let err = respond(
            &format!("{base_url}/always-502"),
            &json!({"response_type": "ephemeral", "text": "fail"}),
        )
        .await
        .unwrap_err();
        assert_eq!(hits_exhaust.load(Ordering::SeqCst), RESPOND_MAX_ATTEMPTS);
        assert!(err.to_string().contains("502"), "{err}");

        server.abort();
    }

    #[tokio::test]
    async fn respond_fails_fast_on_400_404_and_410_expired_response_url() {
        use axum::{Router, http::StatusCode, http::Uri, response::IntoResponse};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let hits = Arc::new(AtomicUsize::new(0));
        let h = hits.clone();
        let app = Router::new().fallback(move |uri: Uri| {
            let h = h.clone();
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                match uri.path() {
                    "/400" => (StatusCode::BAD_REQUEST, "invalid").into_response(),
                    "/404" => (StatusCode::NOT_FOUND, "not found").into_response(),
                    "/410" => (StatusCode::GONE, "expired_url").into_response(),
                    other => panic!("unexpected path: {other}"),
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        for (code, path) in [("400", "/400"), ("404", "/404"), ("410", "/410")] {
            hits.store(0, Ordering::SeqCst);
            let err = respond(
                &format!("{base_url}{path}"),
                &json!({"response_type": "ephemeral", "text": "expired"}),
            )
            .await
            .unwrap_err();
            assert_eq!(
                hits.load(Ordering::SeqCst),
                1,
                "HTTP {code} must fail fast without retrying"
            );
            assert!(err.to_string().contains(code), "{err}");
        }

        server.abort();
    }

    #[tokio::test]
    async fn fast_fail_stream_views_and_slack_lookup_caches() {
        use axum::{Json, Router, http::StatusCode, http::Uri, response::IntoResponse};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let _guard = SLACK_API_URL_LOCK.lock().await;

        let stream_hits = Arc::new(AtomicUsize::new(0));
        let view_hits = Arc::new(AtomicUsize::new(0));
        let info_hits = Arc::new(AtomicUsize::new(0));
        let members_hits = Arc::new(AtomicUsize::new(0));
        let users_hits = Arc::new(AtomicUsize::new(0));

        let sh = stream_hits.clone();
        let vh = view_hits.clone();
        let ih = info_hits.clone();
        let mh = members_hits.clone();
        let uh = users_hits.clone();

        let app = Router::new().fallback(move |uri: Uri, body: String| {
            let sh = sh.clone();
            let vh = vh.clone();
            let ih = ih.clone();
            let mh = mh.clone();
            let uh = uh.clone();
            async move {
                match uri.path() {
                    "/chat.appendStream" => {
                        sh.fetch_add(1, Ordering::SeqCst);
                        (
                            StatusCode::TOO_MANY_REQUESTS,
                            [("retry-after", "30")],
                            "rate limited",
                        )
                            .into_response()
                    }
                    "/views.open" => {
                        vh.fetch_add(1, Ordering::SeqCst);
                        if body.contains("trig_expired") {
                            Json(json!({"ok": false, "error": "expired_trigger_id"}))
                                .into_response()
                        } else if body.contains("trig_429") {
                            (
                                StatusCode::TOO_MANY_REQUESTS,
                                [("retry-after", "30")],
                                "rate limited",
                            )
                                .into_response()
                        } else {
                            Json(json!({
                                "ok": true,
                                "view": {"id": "V123", "hash": "H456"}
                            }))
                            .into_response()
                        }
                    }
                    "/views.update" => {
                        vh.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"ok": true, "view": {"id": "V123"}})).into_response()
                    }
                    "/conversations.info" => {
                        ih.fetch_add(1, Ordering::SeqCst);
                        if body.contains("C_RATE_LIMITED") {
                            (
                                StatusCode::TOO_MANY_REQUESTS,
                                [("retry-after", "30")],
                                "rate limited",
                            )
                                .into_response()
                        } else {
                            Json(json!({
                                "ok": true,
                                "channel": {
                                    "id": "C_PRIV",
                                    "is_private": true,
                                    "is_shared": false
                                }
                            }))
                            .into_response()
                        }
                    }
                    "/conversations.members" => {
                        mh.fetch_add(1, Ordering::SeqCst);
                        Json(json!({
                            "ok": true,
                            "members": ["U1", "U2"],
                            "response_metadata": {"next_cursor": ""}
                        }))
                        .into_response()
                    }
                    "/users.info" => {
                        uh.fetch_add(1, Ordering::SeqCst);
                        Json(json!({
                            "ok": true,
                            "user": {
                                "id": "U1",
                                "team_id": "T_TEAM",
                                "is_bot": false,
                                "profile": {"display_name": "Ada"}
                            }
                        }))
                        .into_response()
                    }
                    other => panic!("unexpected path: {other}"),
                }
            }
        });

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
        // SAFETY: serialized by SLACK_API_URL_LOCK across api::tests.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base_url) };

        // 1. post_stream_once fails fast on 429 (no 30s retry sleep).
        let started = std::time::Instant::now();
        let err = post_stream_once(
            "xoxb-cache-test",
            "chat.appendStream",
            json!({"channel": "C1", "ts": "1.2", "chunks": []}),
        )
        .await
        .unwrap_err();
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(stream_hits.load(Ordering::SeqCst), 1);
        assert!(
            err.to_string().contains("429")
                || err.to_string().contains("busy")
                || err.to_string().contains("rate")
                || err.to_string().contains("Slack"),
            "{err}"
        );

        // 2. views_open_response returns view id/hash, Ok(None) on expired_trigger_id, and fast-fails on 429.
        let opened = views_open_response("xoxb-cache-test", "trig_ok", json!({"type": "modal"}))
            .await
            .unwrap()
            .expect("opened view");
        assert_eq!(opened["view"]["id"], "V123");
        assert_eq!(opened["view"]["hash"], "H456");
        assert!(
            views_update_with_hash(
                "xoxb-cache-test",
                "V123",
                Some("H456"),
                json!({"type": "modal"})
            )
            .await
            .unwrap()
        );
        assert!(
            views_open_response("xoxb-cache-test", "trig_expired", json!({"type": "modal"}))
                .await
                .unwrap()
                .is_none()
        );
        let started = std::time::Instant::now();
        assert!(
            views_open_response("xoxb-cache-test", "trig_429", json!({"type": "modal"}))
                .await
                .is_err()
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(2));

        // 3. channel_info, conversation_members_only, user_name, and proven_member hit cache on 2nd call.
        let info1 = super::super::channel_info("xoxb-cache-test", "C_PRIV")
            .await
            .unwrap();
        let info2 = super::super::channel_info("xoxb-cache-test", "C_PRIV")
            .await
            .unwrap();
        assert_eq!(info1, info2);
        assert!(info1.closed_audience && !info1.external);
        assert_eq!(info_hits.load(Ordering::SeqCst), 1);

        // shared_with_others_fast hits CHANNEL_INFO_CACHE (0 extra calls) and fast-fails on 429.
        assert_eq!(
            super::super::shared_with_others_fast("xoxb-cache-test", "C_PRIV").await,
            Some(false)
        );
        assert_eq!(info_hits.load(Ordering::SeqCst), 1);
        let started = std::time::Instant::now();
        assert_eq!(
            super::super::shared_with_others_fast("xoxb-cache-test", "C_RATE_LIMITED").await,
            None
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(info_hits.load(Ordering::SeqCst), 2);

        let m1 = super::super::conversation_members_only("xoxb-cache-test", "C_PRIV", 50)
            .await
            .unwrap();
        let m2 = super::super::conversation_members_only("xoxb-cache-test", "C_PRIV", 50)
            .await
            .unwrap();
        assert_eq!(m1, m2);
        assert_eq!(members_hits.load(Ordering::SeqCst), 1);

        // Channel invalidation forces fresh fetch.
        super::super::invalidate_channel_caches("C_PRIV");
        let _ = super::super::channel_info("xoxb-cache-test", "C_PRIV")
            .await
            .unwrap();
        let _ = super::super::conversation_members_only("xoxb-cache-test", "C_PRIV", 50)
            .await
            .unwrap();
        assert_eq!(info_hits.load(Ordering::SeqCst), 3);
        assert_eq!(members_hits.load(Ordering::SeqCst), 2);

        // user_name & proven_member cache hits + invalidation.
        let n1 = super::super::user_name("xoxb-cache-test", "U1")
            .await
            .unwrap();
        let n2 = super::super::user_name("xoxb-cache-test", "U1")
            .await
            .unwrap();
        assert_eq!(n1.as_deref(), Some("Ada"));
        assert_eq!(n1, n2);
        assert!(super::super::proven_member("xoxb-cache-test", "U1", "T_TEAM").await);
        assert!(super::super::proven_member("xoxb-cache-test", "U1", "T_TEAM").await);
        assert_eq!(users_hits.load(Ordering::SeqCst), 2);

        super::super::invalidate_user_caches("U1");
        let _ = super::super::user_name("xoxb-cache-test", "U1")
            .await
            .unwrap();
        assert!(super::super::proven_member("xoxb-cache-test", "U1", "T_TEAM").await);
        assert_eq!(users_hits.load(Ordering::SeqCst), 4);

        // SAFETY: serialized by SLACK_API_URL_LOCK across api::tests.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();
    }
}
