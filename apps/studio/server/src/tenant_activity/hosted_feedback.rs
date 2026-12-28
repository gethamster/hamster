use super::Settings;
use crate::{
    AppState,
    error::AppResult,
    intelligence::events::{Envelope, enqueue_in_tx},
    system_mcp::hosted_feedback::{Receipt, WireReport},
};
use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use reqwest::{Client, Response, StatusCode, Url, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgConnection, PgPool, types::Json};
use std::time::{Duration, SystemTime};
use tokio::{task::JoinHandle, time::Instant};
use uuid::Uuid;

#[cfg(test)]
mod tests;

pub const OUTBOX_PRODUCER: &str = "studio:hosted-tool-feedback";
pub const KIND: &str = "hosted-tool-feedback.send";
const MAX_PENDING: i64 = 100;
const REPLY_LIMIT: usize = 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const RETRY_WINDOW: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[cfg(test)]
tokio::task_local! {
    static TEST_SETTINGS: &'static Settings;
}

#[cfg(test)]
pub(crate) async fn with_test_bindings<F: Future>(future: F) -> F::Output {
    static BINDINGS: std::sync::LazyLock<Settings> = std::sync::LazyLock::new(|| {
        Settings::from_values(
            Some("fixture-tenant".into()),
            Some("https://example.test".into()),
            Some("/nonexistent/fixture-credential".into()),
        )
        .expect("valid fixture bindings")
        .expect("complete fixture bindings")
    });
    TEST_SETTINGS.scope(&BINDINGS, future).await
}

fn settings() -> Option<&'static Settings> {
    #[cfg(test)]
    if let Ok(settings) = TEST_SETTINGS.try_with(|settings| *settings) {
        return Some(settings);
    }
    super::SETTINGS.get()
}

pub(crate) fn configured() -> bool {
    settings().is_some()
}

pub(crate) async fn enqueue(
    tx: &mut PgConnection,
    org: Uuid,
    project: Uuid,
    report: &WireReport,
) -> AppResult<bool> {
    enqueue_bound(tx, settings(), org, project, report).await
}

async fn enqueue_bound(
    tx: &mut PgConnection,
    settings: Option<&Settings>,
    org: Uuid,
    project: Uuid,
    report: &WireReport,
) -> AppResult<bool> {
    let Some(settings) = settings else {
        return Ok(false);
    };
    // One admission lock covers every source org in the installation.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), hashtext($2))")
        .bind(OUTBOX_PRODUCER)
        .bind(&settings.tenant)
        .execute(&mut *tx)
        .await?;
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM intelligence_events
         WHERE producer='studio:hosted-tool-feedback' AND kind='hosted-tool-feedback.send'
           AND direction='outbox' AND state IN ('queued','leased') AND thread_key=$1",
    )
    .bind(&settings.tenant)
    .fetch_one(&mut *tx)
    .await?;
    if pending >= MAX_PENDING {
        return Ok(false);
    }
    enqueue_in_tx(
        tx,
        org,
        &Envelope {
            resource_id: project,
            producer: OUTBOX_PRODUCER.into(),
            operation_id: report.report_id.to_string(),
            direction: "outbox".into(),
            kind: KIND.into(),
            payload: serde_json::to_value(report).map_err(anyhow::Error::from)?,
            connection_id: None,
            provider_message_id: None,
            thread_key: Some(settings.tenant.clone()),
            body_digest: None,
        },
    )
    .await?;
    Ok(true)
}

/// Runs after `tenant_activity::start`, which loads the managed-tenant settings.
pub(crate) fn start(state: AppState) -> anyhow::Result<Option<JoinHandle<()>>> {
    let Some(settings) = super::SETTINGS.get() else {
        return Ok(None);
    };
    let endpoint = settings
        .origin
        .join(&format!("/api/tenant-tool-feedback/{}", settings.tenant))?;
    let client = client()?;
    Ok(Some(studio_core::db_pool::spawn(
        "hosted feedback",
        async move {
            let mut outbox_unavailable = false;
            loop {
                match tick(&state.pool, settings, &endpoint, &client).await {
                    Ok(worked) => {
                        outbox_unavailable = false;
                        if worked {
                            continue;
                        }
                    }
                    Err(_) if !outbox_unavailable => {
                        tracing::warn!(
                            category = "database",
                            "Hosted tool feedback outbox could not be processed"
                        );
                        outbox_unavailable = true;
                    }
                    Err(_) => (),
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        },
    )))
}

fn client() -> reqwest::Result<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(REQUEST_TIMEOUT)
        .build()
}

#[derive(sqlx::FromRow)]
struct Lease {
    id: Uuid,
    operation_id: String,
    payload: Value,
    lease_id: Uuid,
    lease_until: DateTime<Utc>,
    attempts: i32,
    possibly_delivered: bool,
    last_failure: Option<Json<Failure>>,
}

#[derive(sqlx::FromRow)]
struct Retired {
    id: Uuid,
    operation_id: String,
    expired: bool,
    last_failure: Option<Json<Failure>>,
}

async fn retire_unconfirmed(pool: &PgPool, tenant: &str) -> sqlx::Result<()> {
    let mut retired = sqlx::query_as(
        "UPDATE intelligence_events
         SET state='unknown', payload='{}', lease_id=NULL, lease_until=NULL, updated_at=now()
         WHERE producer='studio:hosted-tool-feedback' AND kind='hosted-tool-feedback.send'
           AND direction='outbox' AND state IN ('queued','leased')
           AND (created_at + make_interval(secs=>$2) <= now()
                OR (thread_key IS DISTINCT FROM $1 AND (state='queued' OR lease_until<=now())))
         RETURNING id, operation_id, created_at + make_interval(secs=>$2) <= now() AS expired,
                   context->'last_failure' AS last_failure",
    )
    .bind(tenant)
    .bind(RETRY_WINDOW.as_secs_f64())
    .fetch(pool);
    while let Some(Retired {
        id,
        operation_id,
        expired,
        last_failure,
    }) = retired.try_next().await?
    {
        let category = if expired {
            "retry_window_elapsed"
        } else {
            "tenant_binding_changed"
        };
        tracing::warn!(
            event_id = %id,
            report_id = ?Uuid::parse_str(&operation_id).ok(),
            category,
            last_failure = ?last_failure.map(|Json(failure)| failure),
            "Hosted tool feedback retired without confirmation"
        );
    }
    Ok(())
}

async fn claim(pool: &PgPool, tenant: &str) -> sqlx::Result<Option<Lease>> {
    retire_unconfirmed(pool, tenant).await?;

    // For queued rows lease_until is the next eligible attempt, not a held lease.
    // Reclaiming a lease cannot rule out a completed send. Neither can older attempts
    // that predate the flag.
    sqlx::query_as(
        "WITH candidate AS (
             SELECT id FROM intelligence_events
             WHERE producer='studio:hosted-tool-feedback' AND kind='hosted-tool-feedback.send'
               AND direction='outbox' AND state IN ('queued','leased') AND thread_key=$1
               AND (lease_until IS NULL OR lease_until<=now())
               AND created_at + make_interval(secs=>$3) > now()
             ORDER BY created_at,id LIMIT 1 FOR UPDATE SKIP LOCKED
         )
         UPDATE intelligence_events AS event SET state='leased', lease_id=$2,
             lease_until=LEAST(now()+interval '45 seconds',event.created_at+make_interval(secs=>$3)),
             attempts=LEAST(event.attempts+1,5), updated_at=now(),
             context=jsonb_set(event.context,'{possibly_delivered}',to_jsonb(
                 event.state='leased'
                 OR COALESCE((event.context->>'possibly_delivered')::boolean,event.attempts>0)))
         FROM candidate WHERE event.id=candidate.id
         RETURNING event.id,event.operation_id,event.payload,event.lease_id,
                   event.lease_until,event.attempts,
                   (event.context->>'possibly_delivered')::boolean AS possibly_delivered,
                   event.context->'last_failure' AS last_failure",
    )
    .bind(tenant)
    .bind(Uuid::new_v4())
    .bind(RETRY_WINDOW.as_secs_f64())
    .fetch_optional(pool)
    .await
}

async fn tick(
    pool: &PgPool,
    settings: &Settings,
    endpoint: &Url,
    client: &Client,
) -> sqlx::Result<bool> {
    let Some(lease) = claim(pool, &settings.tenant).await? else {
        return Ok(false);
    };
    let outcome = attempt(settings, endpoint, client, &lease).await;
    finish(pool, &lease, outcome).await?;
    Ok(true)
}

async fn attempt(settings: &Settings, endpoint: &Url, client: &Client, lease: &Lease) -> Outcome {
    let Ok(report_id) = Uuid::parse_str(&lease.operation_id) else {
        return Outcome::NotConfirmed(Failure::InvalidOutboxReport);
    };
    let Ok(report) = WireReport::deserialize(&lease.payload) else {
        return Outcome::NotConfirmed(Failure::InvalidOutboxReport);
    };
    if report.report_id != report_id {
        return Outcome::NotConfirmed(Failure::InvalidOutboxReport);
    }
    let Ok(time_left) = (lease.lease_until - Utc::now()).to_std() else {
        return Outcome::retry(Failure::LeaseElapsed, Duration::ZERO);
    };
    send(
        settings,
        endpoint,
        client,
        &report,
        REQUEST_TIMEOUT.min(time_left),
    )
    .await
}

async fn finish(pool: &PgPool, lease: &Lease, outcome: Outcome) -> sqlx::Result<()> {
    let (state, delay, receipt, failure) = match outcome {
        Outcome::Delivered(receipt) => ("complete", None, Some(Json(receipt)), None),
        Outcome::Refused => {
            let state = if lease.possibly_delivered {
                "unknown"
            } else {
                "suppressed"
            };
            (state, None, None, Some(Failure::RelayRefused))
        }
        Outcome::NotConfirmed(failure) => ("unknown", None, None, Some(failure)),
        Outcome::Retry { hint, failure } => (
            "queued",
            Some(retry_delay(lease, hint).as_secs_f64()),
            None,
            Some(failure),
        ),
    };
    let possibly_delivered = lease.possibly_delivered || failure.is_some_and(Failure::ambiguous);
    let updated = sqlx::query(
        "UPDATE intelligence_events SET state=$3, lease_id=NULL,
             lease_until=CASE WHEN $4::double precision IS NOT NULL
                 THEN LEAST(now()+make_interval(secs=>$4),created_at+make_interval(secs=>$6)) END,
             receipt=$5, payload=CASE WHEN $3='queued' THEN payload ELSE '{}'::jsonb END,
             context=jsonb_set(
                 CASE WHEN $8::jsonb IS NULL THEN context - 'last_failure'
                      ELSE jsonb_set(context,'{last_failure}',$8) END,
                 '{possibly_delivered}',to_jsonb($7::boolean)),
             updated_at=now()
         WHERE id=$1 AND lease_id=$2 AND state='leased' AND lease_until>now()",
    )
    .bind(lease.id)
    .bind(lease.lease_id)
    .bind(state)
    .bind(delay)
    .bind(receipt)
    .bind(RETRY_WINDOW.as_secs_f64())
    .bind(possibly_delivered)
    .bind(failure.map(Json))
    .execute(pool)
    .await?;
    if updated.rows_affected() != 0
        && let Some(failure) = failure
        && lease.last_failure.as_ref().map(|Json(previous)| *previous) != Some(failure)
    {
        tracing::warn!(
            event_id = %lease.id,
            report_id = ?Uuid::parse_str(&lease.operation_id).ok(),
            category = ?failure,
            state,
            possibly_delivered,
            "Hosted tool feedback attempt failed"
        );
    }
    Ok(())
}

fn retry_delay(lease: &Lease, hint: Duration) -> Duration {
    // The event store caps attempts at five; later attempts keep the maximum backoff.
    let seconds = match lease.attempts {
        1 => 15,
        2 => 60,
        3 => 240,
        4 => 960,
        _ => 3600,
    };
    let jitter = seconds * u64::from(lease.lease_id.as_bytes()[0]) / 1024;
    Duration::from_secs(seconds + jitter)
        .max(hint)
        .min(RETRY_WINDOW)
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Failure {
    InvalidOutboxReport,
    LeaseElapsed,
    Credential,
    Transport,
    RateLimited,
    RelayUnavailable,
    InvalidReceipt,
    UnexpectedReply,
    RelayConflict,
    RelayRefused,
    #[serde(other)]
    Unrecognized,
}

impl Failure {
    fn ambiguous(self) -> bool {
        matches!(
            self,
            Self::Transport | Self::RelayUnavailable | Self::InvalidReceipt | Self::UnexpectedReply
        )
    }
}

enum Outcome {
    Delivered(Receipt),
    Refused,
    NotConfirmed(Failure),
    Retry { hint: Duration, failure: Failure },
}

impl Outcome {
    fn retry(failure: Failure, hint: Duration) -> Self {
        Self::Retry { hint, failure }
    }
}

async fn send(
    settings: &Settings,
    endpoint: &Url,
    client: &Client,
    report: &WireReport,
    timeout: Duration,
) -> Outcome {
    let deadline = Instant::now() + timeout;
    let Ok(Ok(request)) = tokio::time::timeout_at(
        deadline,
        settings.authenticated_post(client, endpoint.clone()),
    )
    .await
    else {
        return Outcome::retry(Failure::Credential, Duration::ZERO);
    };
    let exchange = async {
        let Ok(response) = request.json(report).send().await else {
            return Outcome::retry(Failure::Transport, Duration::ZERO);
        };
        read_reply(response, report.report_id).await
    };
    tokio::time::timeout_at(deadline, exchange)
        .await
        .unwrap_or(Outcome::retry(Failure::Transport, Duration::ZERO))
}

async fn read_reply(mut response: Response, report_id: Uuid) -> Outcome {
    let status = response.status();
    let hint = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .map_or(Duration::ZERO, |text| retry_after(text, SystemTime::now()));
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Outcome::retry(Failure::RateLimited, hint);
    }
    if status.is_server_error() {
        return Outcome::retry(Failure::RelayUnavailable, hint);
    }
    let failure = if status == StatusCode::OK {
        Failure::InvalidReceipt
    } else {
        Failure::UnexpectedReply
    };

    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if chunk.len() <= REPLY_LIMIT - bytes.len() => {
                bytes.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            _ => return Outcome::retry(failure, hint),
        }
    }
    if status == StatusCode::OK {
        return match serde_json::from_slice::<Receipt>(&bytes) {
            Ok(receipt) if receipt.report_id == report_id => Outcome::Delivered(receipt),
            _ => Outcome::retry(failure, hint),
        };
    }
    classify_refusal(status, &bytes).unwrap_or(Outcome::retry(failure, hint))
}

#[derive(Deserialize)]
struct Refusal<'a> {
    success: bool,
    #[serde(rename = "data")]
    _data: (),
    #[serde(borrow)]
    error: RefusalError<'a>,
}

#[derive(Deserialize)]
struct RefusalError<'a> {
    code: &'a str,
    retryable: bool,
}

fn classify_refusal(status: StatusCode, body: &[u8]) -> Option<Outcome> {
    let refusal: Refusal = serde_json::from_slice(body).ok()?;
    if refusal.success || refusal.error.retryable {
        return None;
    }
    match (status, refusal.error.code) {
        (StatusCode::CONFLICT, "conflict") => Some(Outcome::NotConfirmed(Failure::RelayConflict)),
        (StatusCode::BAD_REQUEST, "invalid_request")
        | (StatusCode::UNAUTHORIZED, "unauthorized" | "tenant_unauthorized")
        | (StatusCode::FORBIDDEN, "tenant_forbidden")
        | (StatusCode::NOT_FOUND, "not_found" | "tenant_not_found")
        | (StatusCode::CONFLICT, "relay_closed")
        | (StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large") => Some(Outcome::Refused),
        _ => None,
    }
}

fn retry_after(text: &str, now: SystemTime) -> Duration {
    if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Duration::from_secs(text.parse().unwrap_or(u64::MAX));
    }
    httpdate::parse_http_date(text)
        .ok()
        .and_then(|date| date.duration_since(now).ok())
        .unwrap_or_default()
}
