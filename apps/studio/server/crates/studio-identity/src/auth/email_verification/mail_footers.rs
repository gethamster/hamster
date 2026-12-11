use super::{AppError, STARTUP_ATTEMPTS, STARTUP_RETRY_INITIAL, STARTUP_RETRY_MAX, ZitadelClient};
use futures::StreamExt;
use reqwest::Method;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const TYPES: [&str; 6] = [
    "passwordreset",
    "invite_user",
    "verifyemail",
    "init",
    "verifyemailotp",
    "passwordless_registration",
];
const TEXT_FIELDS: [&str; 6] = [
    "title",
    "preHeader",
    "subject",
    "greeting",
    "text",
    "buttonText",
];
const BUDGET: Duration = Duration::from_secs(30);
const MAX_CONCURRENCY: usize = 8;

#[derive(Default)]
struct Counts {
    pairs: usize,
    written: usize,
    skipped: usize,
    failed: usize,
}

enum Pass {
    Smtp,
    Complete,
    Incomplete,
}

// Missing footers make old builds log mail arguments; fill them only when the HTTP relay writes the mail.
// The provider replaces the whole text without a version check, so this merge is best effort.
// Remove this when no supported sign-in service build logs message arguments.
pub(super) async fn fill_missing(client: &ZitadelClient) {
    fill_missing_with(
        client,
        async |delay| tokio::time::sleep(delay).await,
        async || tokio::time::sleep(BUDGET).await,
    )
    .await;
}

async fn fill_missing_with(
    client: &ZitadelClient,
    backoff: impl AsyncFn(Duration),
    deadline: impl AsyncFn(),
) {
    let mut delay = STARTUP_RETRY_INITIAL;
    for attempt in 1..=STARTUP_ATTEMPTS {
        let mut counts = Counts::default();
        let started = Instant::now();
        let result = tokio::select! {
            result = reconcile(client, &mut counts) => Some(result),
            () = deadline() => None,
        };
        match result {
            Some(Pass::Smtp) => return,
            Some(Pass::Complete) => {
                log_complete(counts, attempt, started);
                return;
            }
            _ if attempt == STARTUP_ATTEMPTS => {
                log_incomplete(counts, attempt, result.is_none(), started);
                return;
            }
            _ => {
                backoff(delay).await;
                delay = (delay * 2).min(STARTUP_RETRY_MAX);
            }
        }
    }
}

fn log_complete(counts: Counts, attempt: usize, started: Instant) {
    tracing::info!(
        pairs = counts.pairs,
        written = counts.written,
        skipped = counts.skipped,
        failed = counts.failed,
        timed_out = false,
        elapsed_ms = started.elapsed().as_millis() as u64,
        attempt,
        "Mail footer reconciliation finished"
    );
}

fn log_incomplete(counts: Counts, attempt: usize, timed_out: bool, started: Instant) {
    tracing::warn!(
        pairs = counts.pairs,
        written = counts.written,
        skipped = counts.skipped,
        failed = counts.failed,
        remaining = counts.pairs - counts.written - counts.skipped,
        timed_out,
        elapsed_ms = started.elapsed().as_millis() as u64,
        attempt,
        "Mail footer reconciliation incomplete"
    );
}

async fn reconcile(client: &ZitadelClient, counts: &mut Counts) -> Pass {
    let provider = match client.request(Method::GET, "/admin/v1/email", None).await {
        Ok(provider) => provider,
        Err(AppError::NotFound) => return Pass::Incomplete,
        Err(error) => {
            tracing::warn!(
                error_class = error_class(&error),
                "Mail provider read failed"
            );
            return Pass::Incomplete;
        }
    };
    let config = &provider["config"];
    if config["state"] != "EMAIL_PROVIDER_ACTIVE" {
        return Pass::Incomplete;
    }
    if config["smtp"].is_object() {
        return Pass::Smtp;
    }
    if !config["http"].is_object() {
        return Pass::Incomplete;
    }

    let languages = match client
        .request(Method::GET, "/admin/v1/languages", None)
        .await
    {
        Ok(languages) => languages,
        Err(error) => {
            tracing::warn!(
                error_class = error_class(&error),
                "Mail footer language read failed"
            );
            return Pass::Incomplete;
        }
    };
    let Some(languages) = languages["languages"].as_array() else {
        tracing::warn!(
            error_class = "invalid_response",
            "Mail footer language read failed"
        );
        return Pass::Incomplete;
    };
    counts.pairs = TYPES.len() * languages.len();
    let pairs: Vec<(usize, Option<String>)> = languages
        .iter()
        .flat_map(|language| {
            let language = language.as_str().map(str::to_owned);
            (0..TYPES.len()).map(move |index| (index, language.clone()))
        })
        .collect();
    let mut results = futures::stream::iter(pairs)
        .map(|(index, language)| async move {
            reconcile_pair(client, TYPES[index], language.as_deref()).await
        })
        .buffer_unordered(MAX_CONCURRENCY);
    while let Some(result) = results.next().await {
        match result {
            Ok(true) => counts.written += 1,
            Ok(false) => counts.skipped += 1,
            Err(()) => counts.failed += 1,
        }
    }
    if counts.failed == 0 {
        Pass::Complete
    } else {
        Pass::Incomplete
    }
}

async fn reconcile_pair(
    client: &ZitadelClient,
    kind: &str,
    language: Option<&str>,
) -> Result<bool, ()> {
    let Some(language) = language.filter(|value| {
        !value.is_empty()
            && value.len() <= 256
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    }) else {
        tracing::warn!(
            kind,
            error_class = "invalid_language",
            "Mail footer pair failed"
        );
        return Err(());
    };
    fill_pair(client, kind, language)
        .await
        .map_err(|error_class| {
            tracing::warn!(kind, language, error_class, "Mail footer pair failed");
        })
}

async fn fill_pair(
    client: &ZitadelClient,
    kind: &str,
    language: &str,
) -> Result<bool, &'static str> {
    let suffix = format!("{kind}/{language}");
    let path = format!("/admin/v1/text/message/{suffix}");
    let mut current = client
        .request(Method::GET, &path, None)
        .await
        .map_err(|error| error_class(&error))?;
    let fields = current["customText"]
        .as_object_mut()
        .ok_or("invalid_response")?;
    if fields
        .get("footerText")
        .and_then(Value::as_str)
        .is_some_and(|text| !text.is_empty())
    {
        return Ok(false);
    }
    let stock_path = format!("/admin/v1/text/default/message/{suffix}");
    let stock = client
        .request(Method::GET, &stock_path, None)
        .await
        .map_err(|error| error_class(&error))?;
    let stock = stock["customText"].as_object().ok_or("invalid_response")?;
    fields.retain(|name, value| {
        TEXT_FIELDS.contains(&name.as_str())
            && value.as_str().is_some_and(|text| !text.is_empty())
            && stock.get(name) != Some(value)
    });
    fields.insert("footerText".into(), json!(" "));
    let body = std::mem::take(fields);
    client
        .request(Method::PUT, &path, Some(Value::Object(body)))
        .await
        .map_err(|error| error_class(&error))?;
    Ok(true)
}

fn error_class(error: &AppError) -> &'static str {
    match error {
        AppError::Unauthorized | AppError::Forbidden => "refused",
        AppError::NotFound => "not_found",
        AppError::Invalid(_) => "invalid",
        AppError::Unavailable(_) => "unavailable",
        _ => "request_failed",
    }
}

#[cfg(test)]
mod tests;
