//! Installation telemetry aggregated durably across every Studio replica.
use anyhow::Result;
#[cfg(test)]
use chrono::SecondsFormat;
use chrono::{DateTime, Utc};
use reqwest::{Client, StatusCode};
use sqlx::{PgConnection, PgPool};
use std::{
    collections::BTreeMap,
    sync::Mutex,
    time::{Duration, Instant},
};

mod capture;
mod errors;
mod persistence;
mod settings;
use capture::{Dimension, Window};
pub use errors::ErrorLayer;
use settings::{Preference, Settings};
const RETRY_DELAY: Duration = Duration::from_secs(15);

/// Reads Studio's source revision now, so error telemetry names the executable that is
/// running even if its installation root is replaced later. Call once at startup.
pub fn resolve_source_revision() {
    capture::source_revision();
}

/// The source revision this Studio was built from, as resolved at startup.
pub(crate) fn source_revision() -> Option<String> {
    capture::source_revision()
}

#[derive(Default)]
struct Capture {
    release: Option<(String, String)>,
    managed_key: bool,
    windows: BTreeMap<DateTime<Utc>, Window>,
    sealed_before: Option<DateTime<Utc>>,
}

impl Capture {
    fn window(&mut self, start: DateTime<Utc>) -> Option<&mut Window> {
        if self.sealed_before.is_some_and(|cutoff| start < cutoff)
            || (!self.windows.contains_key(&start) && self.windows.len() >= 3)
        {
            return None;
        }
        let (release, track) = self.release.as_ref()?;
        Some(self.windows.entry(start).or_insert_with(|| Window {
            release: release.clone(),
            track: track.clone(),
            rows: BTreeMap::new(),
            errors: BTreeMap::new(),
        }))
    }
}

static CAPTURE: Mutex<Capture> = Mutex::new(Capture {
    release: None,
    managed_key: false,
    windows: BTreeMap::new(),
    sealed_before: None,
});

pub(crate) fn record_operation(
    component: &str,
    operation: &str,
    outcome: &str,
    error_code: &str,
    duration: Duration,
) {
    record(
        Dimension {
            component: capture::identifier(component, 64),
            operation: capture::identifier(operation, 128),
            outcome: capture::identifier(outcome, 128),
            error_code: capture::identifier(error_code, 128),
        },
        Some(duration),
    );
}

fn record(dimension: Dimension, duration: Option<Duration>) {
    if let Some(window) = CAPTURE
        .lock()
        .expect("platform telemetry capture lock")
        .window(minute())
    {
        window.operation(dimension, duration);
    }
}

pub(crate) fn record_error(
    component: &str,
    operation: &str,
    error_code: &str,
    error_type: &str,
    message: &str,
    trace_id: Option<&str>,
) {
    record_error_details(
        component, operation, error_code, error_type, message, trace_id, None, None,
    );
}

pub(crate) fn sanitize_error(message: &str, limit: usize) -> String {
    capture::sanitized(message, limit)
}

/// An error message fit to leave Studio in its own telemetry: credentials removed by the
/// build-log redactor, then by the platform error sanitizer.
pub(crate) fn sanitize_own_error(message: &str) -> String {
    capture::sanitized(&crate::log_redact::redact(message), 768)
}

fn is_valid_signals_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=128).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

pub(crate) fn record_failure(error_id: &str, component: &str, error_code: &str, reason: &str) {
    if !is_valid_signals_id(error_id) {
        tracing::debug!(
            error_id,
            "skipping platform telemetry failure record with invalid error_id"
        );
        return;
    }
    let component = capture::identifier(component, 64);
    if !component
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphabetic)
    {
        tracing::debug!(
            component = %component,
            "skipping platform telemetry failure record with invalid component"
        );
        return;
    }
    let mut capture = CAPTURE.lock().expect("platform telemetry capture lock");
    if !capture.managed_key {
        return;
    }
    let error = capture::failure_error_record(error_id, &component, error_code, reason);
    let start = minute_at(error.first_seen);
    if let Some(window) = capture.window(start) {
        window.error(error);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_error_details(
    component: &str,
    operation: &str,
    error_code: &str,
    error_type: &str,
    message: &str,
    trace_id: Option<&str>,
    stacktrace: Option<&str>,
    source_revision: Option<&str>,
) {
    let mut error = capture::error_record(
        component, operation, error_code, error_type, message, trace_id,
    );
    error.stacktrace = stacktrace
        .map(|value| sanitize_error(value, 8192))
        .filter(|value| !value.is_empty());
    if let Some(revision) = source_revision {
        error.source_revision = Some(capture::identifier(revision, 128));
    }
    let start = minute_at(error.first_seen);
    if let Some(window) = CAPTURE
        .lock()
        .expect("platform telemetry capture lock")
        .window(start)
    {
        window.error(error);
    }
}

pub(crate) fn result<T>(
    component: &str,
    operation: &str,
    duration: Duration,
    result: &crate::error::AppResult<T>,
) {
    use crate::error::AppError;
    let (outcome, code) = match result {
        Ok(_) => ("success", ""),
        Err(
            AppError::Unauthorized
            | AppError::Forbidden
            | AppError::ThreadMessagePermission { .. }
            | AppError::ReauthenticationRequired
            | AppError::InvitationOtherAccount,
        ) => ("rejected", "authorization"),
        Err(
            AppError::Invalid(_)
            | AppError::SourceGitHubReach(_)
            | AppError::ResetCodeDead
            | AppError::InvitationLinkDead,
        ) => ("rejected", "invalid_arguments"),
        Err(
            AppError::Conflict(_)
            | AppError::ConflictWithRecovery { .. }
            | AppError::ExistingAccount
            | AppError::BinderWaiting(_)
            | AppError::MustLinkGitHub
            | AppError::LoginExpired,
        ) => ("rejected", "conflict"),
        Err(AppError::TooMany(_)) => ("rejected", "rate_limited"),
        Err(
            AppError::NotFound
            | AppError::NotFoundWithRecovery { .. }
            | AppError::AgentSessionEnded
            | AppError::AnswerSessionEnded,
        ) => ("rejected", "not_found"),
        Err(AppError::Database(_)) => ("platform_error", "database"),
        Err(
            AppError::Unavailable(_) | AppError::AgentSessionStarting | AppError::AgentUnreachable,
        ) => ("platform_error", "unavailable"),
        Err(_) => ("platform_error", "internal"),
    };
    record_operation(component, operation, outcome, code, duration);
    let inherited = crate::system_mcp::telemetry::current_context();
    let trace = inherited
        .as_ref()
        .map(|context| context.0.clone())
        .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
    if let Err(error) = result {
        record_error(
            component,
            operation,
            code,
            "operation.failed",
            &error.to_string(),
            Some(&trace),
        );
    }
    let span = operation_span(
        trace,
        inherited.map(|context| context.1),
        operation,
        duration,
        outcome,
        code,
        result.is_ok(),
    );
    crate::telemetry_http::export_system(operation_request(
        component,
        source_revision().as_deref(),
        span,
    ));
}

/// The export of one operation span. Studio measures the operations of every component it
/// names here, so the release is always Studio's own.
fn operation_request(
    component: &str,
    revision: Option<&str>,
    span: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({"resourceSpans":[{
        "resource": crate::telemetry_http::own::resource_at(component, revision),
        "scopeSpans":[{"scope":{"name":"system.operations"},"spans":[span]}]
    }]})
}

fn operation_span(
    trace: String,
    parent: Option<String>,
    operation: &str,
    duration: Duration,
    outcome: &str,
    code: &str,
    succeeded: bool,
) -> serde_json::Value {
    let end = Utc::now().timestamp_nanos_opt().unwrap_or_default().max(0) as u128;
    let id = uuid::Uuid::new_v4().simple().to_string();
    let mut span = serde_json::json!({
        "traceId":trace,"spanId":&id[..16],"name":operation,
        "startTimeUnixNano":end.saturating_sub(duration.as_nanos()).to_string(),"endTimeUnixNano":end.to_string(),
        "attributes":[{"key":"operation.outcome","value":{"stringValue":outcome}},{"key":"error.type","value":{"stringValue":code}}],
        "status":{"code":if succeeded {1} else {2}}
    });
    // OTLP JSON IDs must be strings; a root span has no parent field, not null.
    if let Some(parent) = parent {
        span["parentSpanId"] = serde_json::json!(parent);
    }
    span
}

pub(crate) fn request(status: StatusCode, duration: Duration) {
    let (outcome, code) = match status {
        StatusCode::INTERNAL_SERVER_ERROR => ("platform_error", "internal"),
        _ if status.is_server_error() => ("platform_error", "unavailable"),
        _ if status.is_client_error() => ("rejected", ""),
        _ => ("success", ""),
    };
    record_operation("studio", "http_request", outcome, code, duration);
}

pub(crate) fn sandbox(started: bool) {
    let (outcome, code) = if started {
        ("success", "")
    } else {
        ("platform_error", "start_failed")
    };
    record(
        Dimension {
            component: "sandbox".into(),
            operation: "start".into(),
            outcome: outcome.into(),
            error_code: code.into(),
        },
        None,
    );
}

fn minute() -> DateTime<Utc> {
    minute_at(Utc::now())
}

fn minute_at(at: DateTime<Utc>) -> DateTime<Utc> {
    let seconds = at.timestamp();
    DateTime::from_timestamp(seconds - seconds.rem_euclid(60), 0).expect("current UTC minute")
}

pub fn start(pool: PgPool) -> Option<tokio::task::JoinHandle<()>> {
    let settings = match Settings::from_env() {
        Ok(settings) => settings?,
        Err(_) => {
            tracing::warn!("Platform telemetry configuration is invalid");
            return None;
        }
    };
    let preference = match settings.preference() {
        Ok(preference) => preference,
        Err(_) => {
            tracing::warn!("Platform telemetry preference is unavailable");
            return None;
        }
    };
    {
        let mut capture = CAPTURE.lock().expect("platform telemetry capture lock");
        capture.managed_key = settings.managed_key.is_some();
        if preference.enabled {
            capture.release = Some(configured_release());
            capture.window(minute());
        }
    }
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(4))
        .build()
        .ok()?;
    Some(studio_core::db_pool::spawn(
        "platform telemetry",
        async move {
            let mut last_preference = if preference.enabled {
                Some(preference)
            } else {
                None
            };
            loop {
                if run(&pool, &settings, &client, &mut last_preference)
                    .await
                    .is_err()
                {
                    tracing::warn!("Platform telemetry is waiting to resume");
                }
                tokio::time::sleep(RETRY_DELAY).await;
            }
        },
    ))
}

/// Persist this process's final contribution before graceful service shutdown.
pub async fn flush(pool: &PgPool) -> Result<()> {
    let mut connection = pool.acquire().await?;
    persistence::flush(&mut connection).await
}

/// As [`flush`], over a connection of its own, for a pool that has none to give.
pub async fn flush_beside(pool: &PgPool) -> Result<()> {
    let mut connection = crate::db_lock::dedicated(pool, "studio-telemetry").await?;
    persistence::flush(&mut connection).await
}

async fn run(
    pool: &PgPool,
    settings: &Settings,
    client: &Client,
    last_preference: &mut Option<Preference>,
) -> Result<()> {
    // The loop keeps its connection for as long as it runs, so it is not one of the pool's.
    let mut connection = crate::db_lock::dedicated(pool, "studio-telemetry").await?;
    if let Some(modified) = last_preference
        .as_ref()
        .and_then(|preference| preference.modified)
    {
        sqlx::query("DELETE FROM platform_telemetry_windows WHERE window_start < $1")
            .bind(DateTime::<Utc>::from(modified))
            .execute(&mut connection)
            .await?;
    }
    refresh_release().await;
    let mut enrolled = false;
    let mut retry = Instant::now();
    loop {
        let preference = settings.preference()?;
        if last_preference.as_ref() != Some(&preference) {
            *CAPTURE.lock().expect("platform telemetry capture lock") = Capture {
                managed_key: settings.managed_key.is_some(),
                ..Capture::default()
            };
            if !preference.enabled {
                sqlx::query("DELETE FROM platform_telemetry_windows")
                    .execute(&mut connection)
                    .await?;
            } else if let Some(modified) = preference.modified {
                let cutoff = DateTime::<Utc>::from(modified);
                sqlx::query("DELETE FROM platform_telemetry_windows WHERE window_start < $1")
                    .bind(cutoff)
                    .execute(&mut connection)
                    .await?;
            }
            *last_preference = Some(preference);
        }
        if let Some(preference) = last_preference
            .as_ref()
            .filter(|preference| preference.enabled)
        {
            close_windows(&mut connection).await?;
            if Instant::now() >= retry {
                retry = Instant::now()
                    + match send(&mut connection, settings, client, preference, &mut enrolled)
                        .await?
                    {
                        Sent::Delivered => Duration::ZERO,
                        Sent::NothingDue => until_next_minute(Utc::now().timestamp()),
                        Sent::Refused => RETRY_DELAY,
                    };
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn configured_release() -> (String, String) {
    (
        std::env::var("SYSTEM_PLATFORM_TELEMETRY_RELEASE").unwrap_or_else(|_| "unknown".into()),
        std::env::var("SYSTEM_PLATFORM_TELEMETRY_TRACK").unwrap_or_else(|_| "unknown".into()),
    )
}

async fn refresh_release() {
    let release = if let Ok(snapshot) = crate::system_updates::installed_features().await
        && let (Some(release), Some(track)) = (snapshot.manifest_digest, snapshot.track)
    {
        (release, track.as_str().to_owned())
    } else {
        configured_release()
    };
    let mut capture = CAPTURE.lock().expect("platform telemetry capture lock");
    // Before the first installed snapshot is available, startup observations use
    // the configured artifact identity and are retained when it is resolved.
    if capture
        .release
        .as_ref()
        .is_some_and(|(_, track)| track == "unknown")
    {
        for window in capture.windows.values_mut() {
            window.release = release.0.clone();
            window.track = release.1.clone();
        }
    }
    capture.release = Some(release);
}

async fn close_windows(connection: &mut PgConnection) -> Result<()> {
    let now = minute();
    let needs_release = {
        let capture = CAPTURE.lock().expect("platform telemetry capture lock");
        capture.release.is_none() || !capture.windows.contains_key(&now)
    };
    if needs_release {
        refresh_release().await;
        CAPTURE
            .lock()
            .expect("platform telemetry capture lock")
            .window(now);
    }
    persistence::flush(connection).await?;
    // A window passes the retention limit only when a minute starts.
    if needs_release {
        sqlx::query(
            "DELETE FROM platform_telemetry_windows WHERE window_start < $1 - interval '24 hours'",
        )
        .bind(now)
        .execute(connection)
        .await?;
    }
    Ok(())
}

/// What one attempt to deliver a completed window did.
enum Sent {
    /// A window was delivered, or another replica is delivering: look again at once.
    Delivered,
    /// No completed window waits. One completes only when a minute ends, so the
    /// search, which reads every retained window, need not run before then. Run each
    /// second, it was the largest load on an idle instance's database.
    NothingDue,
    /// The collector or the settings refused: wait `RETRY_DELAY`.
    Refused,
}

/// From `now` (Unix seconds) to the start of the next minute, when a window can complete.
fn until_next_minute(now: i64) -> Duration {
    Duration::from_secs(60 - now.rem_euclid(60) as u64)
}

async fn send(
    connection: &mut PgConnection,
    settings: &Settings,
    client: &Client,
    preference: &Preference,
    enrolled: &mut bool,
) -> Result<Sent> {
    use sqlx::Acquire;
    persistence::prepare(connection).await?;
    let mut transaction = connection.begin().await?;
    let owner: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_xact_lock(hashtextextended('studio.platform-telemetry',0))",
    )
    .fetch_one(&mut *transaction)
    .await?;
    if !owner {
        return Ok(Sent::Delivered);
    }
    let Some((start, stored)) = sqlx::query_as::<_, (DateTime<Utc>, serde_json::Value)>(
        "SELECT window_start,summary FROM platform_telemetry_windows WHERE window_start < date_trunc('minute',now()) AND NOT summary ? 'sources' AND NOT summary @> '{\"delivered\":true}'::jsonb ORDER BY window_start LIMIT 1 FOR UPDATE"
    ).fetch_optional(&mut *transaction).await? else { return Ok(Sent::NothingDue) };
    let Some(summary) = persistence::seal(&stored)? else {
        return Ok(Sent::Refused);
    };
    let envelope = stored.get("sources").is_some() || stored.get("sealed").is_some();
    if &settings.preference()? != preference {
        return Ok(Sent::Refused);
    }
    let Some(key) = settings.key()? else {
        return Ok(Sent::Refused);
    };
    if settings.managed_key.is_none() && !*enrolled {
        let response = client
            .post(format!("{}/v1/telemetry/enroll", settings.origin))
            .bearer_auth(&key)
            .send()
            .await;
        if !response.is_ok_and(|response| response.status().is_success()) {
            return Ok(Sent::Refused);
        }
        *enrolled = true;
    }
    if &settings.preference()? != preference {
        return Ok(Sent::Refused);
    }
    let Ok(response) = client
        .post(format!("{}/v1/metrics", settings.origin))
        .bearer_auth(&key)
        .json(&summary)
        .send()
        .await
    else {
        return Ok(Sent::Refused);
    };
    match response.status() {
        status if status.is_success() => {}
        StatusCode::BAD_REQUEST
        | StatusCode::UNPROCESSABLE_ENTITY
        | StatusCode::CONFLICT
        | StatusCode::GONE => {
            tracing::warn!(
                "Platform telemetry rejected a completed window; retained for reconciliation"
            );
            return Ok(Sent::Refused);
        }
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            *enrolled = false;
            return Ok(Sent::Refused);
        }
        _ => return Ok(Sent::Refused),
    }
    if envelope {
        sqlx::query("UPDATE platform_telemetry_windows SET summary=$2 WHERE window_start=$1")
            .bind(start)
            .bind(serde_json::json!({"sealed": summary, "delivered": true}))
            .execute(&mut *transaction)
            .await?;
    } else {
        sqlx::query("DELETE FROM platform_telemetry_windows WHERE window_start=$1")
            .bind(start)
            .execute(&mut *transaction)
            .await?;
    }
    transaction.commit().await?;
    Ok(Sent::Delivered)
}

#[cfg(test)]
mod tests;
