use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use super::feedback::{active_maintenance_org, maintenance, maintenance_project_id};
use crate::{
    AppState,
    intelligence::events::{Envelope, enqueue_in_tx},
};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

pub(crate) const BODY_LIMIT: usize = 8 * 1024;
pub(crate) const TEXT_CHARS: usize = 2500;
pub(crate) const TEXT_JSON_BYTES: usize = 5000;
const RELAY_TOKEN_FILE: &str = "STUDIO_HOSTED_FEEDBACK_RELAY_TOKEN_FILE";

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReportKind {
    Broken,
    Confusing,
    Missing,
    Idea,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct WireReport {
    pub version: u8,
    pub report_id: Uuid,
    #[serde(deserialize_with = "utc_timestamp")]
    pub recorded_at: DateTime<Utc>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub source_revision: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub operation: Option<String>,
    pub kind: ReportKind,
    pub reported_text: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Delivery {
    installation_id: String,
    version: u8,
    report_id: Uuid,
    #[serde(deserialize_with = "utc_timestamp")]
    recorded_at: DateTime<Utc>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    source_revision: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    operation: Option<String>,
    kind: ReportKind,
    reported_text: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Receipt {
    pub report_id: Uuid,
    #[serde(deserialize_with = "utc_timestamp")]
    pub received_at: DateTime<Utc>,
}

fn utc_timestamp<'de, D: Deserializer<'de>>(input: D) -> Result<DateTime<Utc>, D::Error> {
    let text = std::borrow::Cow::<str>::deserialize(input)?;
    let time = DateTime::parse_from_rfc3339(&text).map_err(serde::de::Error::custom)?;
    if time.offset().local_minus_utc() != 0 || text.ends_with("-00:00") {
        return Err(serde::de::Error::custom("expected UTC"));
    }
    Ok(time.to_utc())
}

impl WireReport {
    pub(crate) fn valid(&self) -> bool {
        let ascii = |value: &Option<String>, limit| {
            value.as_ref().is_none_or(|text| {
                text.len() <= limit && text.is_ascii() && !text.as_bytes().contains(&0)
            })
        };
        self.version == 1
            && ascii(&self.source_revision, 128)
            && ascii(&self.operation, 120)
            && !self.reported_text.as_bytes().contains(&0)
            && self.reported_text.chars().take(TEXT_CHARS + 1).count() <= TEXT_CHARS
            && serde_json::to_vec(&self.reported_text)
                .is_ok_and(|text| text.len() <= TEXT_JSON_BYTES)
    }
}

#[derive(Debug)]
enum Refusal {
    Invalid,
    Unauthorized,
    TooLarge,
    Conflict,
    RateLimited(i64),
    Unavailable,
    StoreUnavailable(&'static str),
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let (status, code) = match self {
            Self::Invalid => (StatusCode::BAD_REQUEST, "invalid_request"),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Self::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large"),
            Self::Conflict => (StatusCode::CONFLICT, "conflict"),
            Self::RateLimited(_) => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            Self::Unavailable | Self::StoreUnavailable(_) => {
                (StatusCode::SERVICE_UNAVAILABLE, "unavailable")
            }
        };
        let retryable = matches!(
            self,
            Self::RateLimited(_) | Self::Unavailable | Self::StoreUnavailable(_)
        );
        let mut response = (
            status,
            Json(json!({"success":false,"data":null,"error":{"code":code,"retryable":retryable}})),
        )
            .into_response();
        if let Self::RateLimited(seconds) = self {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, seconds.into());
        }
        response
    }
}

fn store_failure<Error>(reason: &'static str) -> impl FnOnce(Error) -> Refusal {
    move |_| Refusal::StoreUnavailable(reason)
}

fn relay_token_file() -> Option<PathBuf> {
    #[cfg(test)]
    if let Ok(file) = tests::TOKEN_FILE.try_with(Clone::clone) {
        return file;
    }
    studio_core::env::var_os(RELAY_TOKEN_FILE).map(Into::into)
}

pub(crate) fn router() -> Router<AppState> {
    let Some(file) = relay_token_file() else {
        return Router::new();
    };
    let file: Arc<Path> = file.into();
    Router::new().route(
        "/api/v1/hosted-tool-feedback",
        post(move |state, headers, input| handle(file.clone(), state, headers, input))
            .layer(DefaultBodyLimit::max(BODY_LIMIT)),
    )
}

async fn handle(
    file: Arc<Path>,
    State(state): State<AppState>,
    headers: HeaderMap,
    input: Result<Json<Delivery>, JsonRejection>,
) -> Result<Json<Receipt>, Refusal> {
    let secret = tokio::fs::read_to_string(&file).await.map_err(|error| {
        tracing::warn!(
            reason = "token_file_read_failed",
            error_kind = ?error.kind(),
            "Hosted feedback relay unavailable"
        );
        Refusal::Unavailable
    })?;
    receive(
        &state,
        maintenance_project_id(),
        secret.trim(),
        &headers,
        input.map_err(|error| {
            if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                Refusal::TooLarge
            } else {
                Refusal::Invalid
            }
        }),
    )
    .await
    .map(Json)
}

async fn receive(
    state: &AppState,
    project: Option<Uuid>,
    secret: &str,
    headers: &HeaderMap,
    input: Result<Json<Delivery>, Refusal>,
) -> Result<Receipt, Refusal> {
    if secret.is_empty() || !secret.bytes().all(|byte| byte.is_ascii_graphic()) {
        tracing::warn!(
            reason = "token_file_invalid",
            "Hosted feedback relay unavailable"
        );
        return Err(Refusal::Unavailable);
    }
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(Refusal::Unauthorized)?;
    if !bool::from(Sha256::digest(bearer).ct_eq(&Sha256::digest(secret))) {
        return Err(Refusal::Unauthorized);
    }
    let Json(body) = input?;
    let report = WireReport {
        version: body.version,
        report_id: body.report_id,
        recorded_at: body.recorded_at,
        source_revision: body.source_revision,
        operation: body.operation,
        kind: body.kind,
        reported_text: body.reported_text,
    };
    if !valid_installation(&body.installation_id) || !report.valid() {
        return Err(Refusal::Invalid);
    }
    let report_id = report.report_id;
    let result = accept(state, project, &body.installation_id, report).await;
    let reason = match &result {
        Err(Refusal::Unavailable) => "maintenance_destination_unavailable",
        Err(Refusal::StoreUnavailable(reason)) => *reason,
        _ => return result,
    };
    tracing::warn!(%report_id, reason, "Hosted feedback store unavailable");
    result
}

// Same rule as `validate_id` in oss-dashboard `cmd/tenant-manager/src/infra/catalog.rs`.
fn valid_installation(id: &str) -> bool {
    id.len() <= 63
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !matches!(
            id,
            "master" | "network" | "dashboard" | "auth" | "telemetry"
        )
}

async fn accept(
    state: &AppState,
    project: Option<Uuid>,
    installation: &str,
    report: WireReport,
) -> Result<Receipt, Refusal> {
    let operation = format!("hosted-tool-feedback:{installation}:{}", report.report_id);
    let payload = json!({"evidence":{"feedbackId":report.report_id,"body":report.reported_text,
        "kind":report.kind,"recordedAt":report.recorded_at,"installationId":installation,
        "sourceRevision":report.source_revision,"operation":report.operation}});
    let mut tx = state.pool.begin().await.map_err(store_failure("begin"))?;
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended('studio:hosted-feedback-admission',0))",
    )
    .execute(&mut *tx)
    .await
    .map_err(store_failure("admission_lock"))?;
    // Literal producer and kind, not parameters, so the planner uses the 0158 partial index.
    let existing: Option<(DateTime<Utc>, Value)> = sqlx::query_as(
        "SELECT created_at,payload FROM intelligence_events WHERE operation_id=$1
         AND producer='studio:feedback.tools' AND kind='feedback.tool.reported' AND thread_key IS NOT NULL",
    )
    .bind(&operation)
    .fetch_optional(&mut *tx)
    .await
    .map_err(store_failure("receipt_lookup"))?;
    let received_at = if let Some((received_at, original)) = existing {
        if original != payload {
            return Err(Refusal::Conflict);
        }
        received_at
    } else {
        let project = project.ok_or(Refusal::Unavailable)?;
        let org = active_maintenance_org(&mut tx, project)
            .await
            .map_err(store_failure("destination_lookup"))?
            .ok_or(Refusal::Unavailable)?;
        quota(&mut tx, installation).await?;
        let envelope = Envelope {
            resource_id: project,
            producer: maintenance::PRODUCER.into(),
            operation_id: operation,
            direction: "observe".into(),
            kind: maintenance::KIND.into(),
            payload,
            connection_id: None,
            provider_message_id: None,
            thread_key: Some(installation.into()),
            body_digest: None,
        };
        enqueue_in_tx(&mut tx, org, &envelope)
            .await
            .map_err(store_failure("enqueue"))?;
        sqlx::query_scalar("SELECT transaction_timestamp()")
            .fetch_one(&mut *tx)
            .await
            .map_err(store_failure("receipt_timestamp"))?
    };
    tx.commit().await.map_err(store_failure("commit"))?;
    Ok(Receipt {
        report_id: report.report_id,
        received_at,
    })
}

async fn quota(tx: &mut sqlx::PgConnection, installation: &str) -> Result<(), Refusal> {
    // Literal producer and kind, not parameters, so the planner uses the 0159 partial index.
    let (fleet, local, fleet_first, local_first): (i64, i64, Option<DateTime<Utc>>, Option<DateTime<Utc>>) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE thread_key=$1), min(created_at),
                min(created_at) FILTER (WHERE thread_key=$1)
         FROM intelligence_events WHERE producer='studio:feedback.tools' AND kind='feedback.tool.reported'
           AND thread_key IS NOT NULL AND created_at > now() - interval '1 hour'",
    )
    .bind(installation)
    .fetch_one(tx)
    .await
    .map_err(store_failure("quota_lookup"))?;
    let waits = [(fleet >= 100, fleet_first), (local >= 20, local_first)];
    let oldest = waits
        .into_iter()
        .filter_map(|(limited, time)| time.filter(|_| limited))
        .max();
    if let Some(time) = oldest {
        return Err(Refusal::RateLimited(
            (time + chrono::TimeDelta::hours(1) - Utc::now())
                .num_seconds()
                .max(0)
                + 1,
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
