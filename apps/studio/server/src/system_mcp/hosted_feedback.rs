use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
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
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::Jwk};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) const BODY_LIMIT: usize = 8 * 1024;
pub(crate) const TEXT_CHARS: usize = 2500;
pub(crate) const TEXT_JSON_BYTES: usize = 5000;
const SENDERS: &str = "STUDIO_HOSTED_FEEDBACK_SENDERS_JSON";
const ROUTE: &str = "/api/v1/hosted-tool-feedback";
const GOOGLE_ISSUERS: [&str; 2] = ["https://accounts.google.com", "accounts.google.com"];

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReportKind {
    Broken,
    Confusing,
    Missing,
    Idea,
}

/// What a report is about: a tool, or the product itself. A missing field means a tool report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum About {
    Tool,
    Product,
}

impl About {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::Product => "product",
        }
    }

    /// The title of a report, and of the thread started from it.
    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Tool => "Tool feedback",
            Self::Product => "Product feedback",
        }
    }

    pub(crate) fn summary(self) -> &'static str {
        match self {
            Self::Tool => "A report about a tool.",
            Self::Product => "A report about the product.",
        }
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<About>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Delivery {
    #[serde(default)]
    installation_id: Option<String>,
    #[serde(default)]
    origin: Option<String>,
    #[serde(default)]
    user_id: Option<String>,
    /// Optional, but `tool` or `product` when present: an explicit `null` is refused, as for `kind`.
    #[serde(default, deserialize_with = "present")]
    about: Option<About>,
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

/// A field that may be left out but, when sent, must hold a value: `null` is not omission.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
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

/// The relay senders setting, when this installation receives hosted feedback at all.
fn senders_setting() -> Option<String> {
    #[cfg(test)]
    if let Ok(setting) = tests::SENDERS_SETTING.try_with(Clone::clone) {
        return setting;
    }
    studio_core::env::var(SENDERS).ok()
}

/// A JSON array of 1 to 16 Google service-account emails, the only identities trusted to relay
/// reports here. Anything else, including a person's Google account, is refused.
fn parse_senders(raw: &str) -> Option<BTreeSet<String>> {
    let senders: BTreeSet<String> = serde_json::from_str(raw).ok()?;
    let valid = |email: &str| {
        email.len() <= 254
            && email.split_once('@').is_some_and(|(account, domain)| {
                !account.is_empty()
                    && domain.ends_with(".gserviceaccount.com")
                    && email.bytes().all(|byte| {
                        byte.is_ascii_lowercase()
                            || byte.is_ascii_digit()
                            || matches!(byte, b'@' | b'.' | b'-' | b'_')
                    })
            })
    };
    let accepted = (1..=16).contains(&senders.len()) && senders.iter().all(|email| valid(email));
    accepted.then_some(senders)
}

pub(crate) fn router() -> Router<AppState> {
    let Some(setting) = senders_setting() else {
        return Router::new();
    };
    let senders = parse_senders(&setting).map(Arc::new);
    Router::new().route(
        ROUTE,
        post(move |state, headers, input| handle(senders.clone(), state, headers, input))
            .layer(DefaultBodyLimit::max(BODY_LIMIT)),
    )
}

async fn handle(
    senders: Option<Arc<BTreeSet<String>>>,
    State(state): State<AppState>,
    headers: HeaderMap,
    input: Result<Json<Delivery>, JsonRejection>,
) -> Result<Json<Receipt>, Refusal> {
    let Some(senders) = senders else {
        tracing::warn!(
            reason = "senders_invalid",
            "Hosted feedback relay unavailable"
        );
        return Err(Refusal::Unavailable);
    };
    receive(
        &state,
        maintenance_project_id(),
        &senders,
        state.config.origin().trim_end_matches('/'),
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

/// This route's own copy of Google's signing keys, as sandbox access keeps one for the
/// provisioner. Sign-in has a separate copy, so tokens with unknown key IDs sent here cannot
/// hold sign-in's refresh back, and sign-in cannot hold this route's.
#[derive(Default)]
struct SigningKeys {
    fetched_at: Option<Instant>,
    refreshed_at: Option<Instant>,
    keys: HashMap<String, Jwk>,
}

const KEYS_FRESH: Duration = Duration::from_secs(300);
/// An unknown key ID refreshes the keys at most this often.
const UNKNOWN_KEY_REFRESH: Duration = Duration::from_secs(5);

impl SigningKeys {
    async fn key<Fetch>(&mut self, kid: &str, now: Instant, fetch: Fetch) -> Result<Jwk, Refusal>
    where
        Fetch: Future<Output = Result<HashMap<String, Jwk>, Refusal>>,
    {
        let fresh = self
            .fetched_at
            .is_some_and(|at| now.duration_since(at) < KEYS_FRESH);
        if fresh && let Some(key) = self.keys.get(kid) {
            return Ok(key.clone());
        }
        if self
            .refreshed_at
            .is_some_and(|at| now.duration_since(at) < UNKNOWN_KEY_REFRESH)
        {
            return self.keys.get(kid).cloned().ok_or(Refusal::Unauthorized);
        }
        self.refreshed_at = Some(now);
        self.keys = fetch.await?;
        self.fetched_at = Some(now);
        self.keys.get(kid).cloned().ok_or(Refusal::Unauthorized)
    }
}

static SIGNING_KEYS: LazyLock<tokio::sync::Mutex<SigningKeys>> = LazyLock::new(Default::default);

async fn google_keys() -> Result<HashMap<String, Jwk>, Refusal> {
    #[cfg(test)]
    {
        Ok(tests::google_keys())
    }
    #[cfg(not(test))]
    {
        fn unavailable<Error>(_: Error) -> Refusal {
            tracing::warn!(
                reason = "google_keys_unavailable",
                "Hosted feedback relay unavailable"
            );
            Refusal::Unavailable
        }
        let response = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(unavailable)?
            .get("https://www.googleapis.com/oauth2/v3/certs")
            .send()
            .await
            .map_err(unavailable)?
            .error_for_status()
            .map_err(unavailable)?;
        let bytes = response.bytes().await.map_err(unavailable)?;
        if bytes.len() > 256 * 1024 {
            return Err(unavailable(()));
        }
        let keys: jsonwebtoken::jwk::JwkSet =
            serde_json::from_slice(&bytes).map_err(unavailable)?;
        Ok(keys
            .keys
            .into_iter()
            .filter_map(|key| Some((key.common.key_id.clone()?, key)))
            .collect())
    }
}

async fn signing_key(kid: &str) -> Result<Jwk, Refusal> {
    SIGNING_KEYS
        .lock()
        .await
        .key(kid, Instant::now(), google_keys())
        .await
}

/// Accept only a Google-signed ID token for one of `senders`, issued for this installation's
/// origin and not expired: the way the tenant manager already proves itself to sandbox access.
async fn verify_sender(
    token: &str,
    audience: &str,
    senders: &BTreeSet<String>,
) -> Result<(), Refusal> {
    #[derive(Deserialize)]
    struct Claims {
        email: String,
        email_verified: bool,
        sub: String,
    }
    if token.len() > 32768 {
        return Err(Refusal::Unauthorized);
    }
    let header = decode_header(token).map_err(|_| Refusal::Unauthorized)?;
    if header.alg != Algorithm::RS256 {
        return Err(Refusal::Unauthorized);
    }
    let kid = header
        .kid
        .filter(|kid| kid.len() <= 256)
        .ok_or(Refusal::Unauthorized)?;
    let key =
        DecodingKey::from_jwk(&signing_key(&kid).await?).map_err(|_| Refusal::Unauthorized)?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&GOOGLE_ISSUERS);
    validation.set_audience(&[audience]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.validate_nbf = true;
    validation.leeway = 0;
    let claims = decode::<Claims>(token, &key, &validation)
        .map_err(|_| Refusal::Unauthorized)?
        .claims;
    if !claims.email_verified || claims.sub.is_empty() || !senders.contains(&claims.email) {
        return Err(Refusal::Unauthorized);
    }
    Ok(())
}

async fn receive(
    state: &AppState,
    project: Option<Uuid>,
    senders: &BTreeSet<String>,
    audience: &str,
    headers: &HeaderMap,
    input: Result<Json<Delivery>, Refusal>,
) -> Result<Receipt, Refusal> {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(Refusal::Unauthorized)?;
    verify_sender(bearer, audience, senders).await?;
    let Json(body) = input?;
    let sender = sender_of(&body)?;
    let report = WireReport {
        version: body.version,
        report_id: body.report_id,
        recorded_at: body.recorded_at,
        source_revision: body.source_revision,
        operation: body.operation,
        kind: body.kind,
        reported_text: body.reported_text,
        about: body.about,
    };
    if !report.valid() {
        return Err(Refusal::Invalid);
    }
    let report_id = report.report_id;
    let result = accept(state, project, &sender, report).await;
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

enum Sender {
    Installation(String),
    /// A person at the account site, by their user id.
    User(String),
}

impl Sender {
    fn thread_key(&self) -> String {
        match self {
            Self::Installation(id) => id.clone(),
            Self::User(id) => format!("user:{id}"),
        }
    }

    fn operation_id(&self, report_id: Uuid) -> String {
        match self {
            Self::Installation(id) => format!("hosted-tool-feedback:{id}:{report_id}"),
            Self::User(id) => format!("hosted-tool-feedback:user:{id}:{report_id}"),
        }
    }
}

/// Exactly one sender: an installation, or a person at the account site with no installation
/// behind it.
fn sender_of(body: &Delivery) -> Result<Sender, Refusal> {
    match (
        body.installation_id.as_deref(),
        body.origin.as_deref(),
        body.user_id.as_deref(),
    ) {
        (Some(id), None, None) if valid_installation(id) => Ok(Sender::Installation(id.to_owned())),
        (None, Some("account"), Some(id)) if valid_user(id) => Ok(Sender::User(id.to_owned())),
        _ => Err(Refusal::Invalid),
    }
}

// Same rule as `user_id_ok` in oss-dashboard `crates/tenant-tool-feedback/src/lib.rs`.
fn valid_user(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn stored_evidence(report: &WireReport, sender: &Sender) -> Value {
    let mut evidence = serde_json::Map::new();
    evidence.insert("feedbackId".into(), json!(report.report_id));
    evidence.insert("body".into(), json!(report.reported_text));
    evidence.insert("kind".into(), json!(report.kind));
    evidence.insert("recordedAt".into(), json!(report.recorded_at));
    match sender {
        Sender::Installation(id) => {
            evidence.insert("installationId".into(), json!(id));
        }
        Sender::User(id) => {
            evidence.insert("origin".into(), json!("account"));
            evidence.insert("userId".into(), json!(id));
        }
    }
    evidence.insert("sourceRevision".into(), json!(report.source_revision));
    evidence.insert("operation".into(), json!(report.operation));
    if let Some(about) = report.about {
        evidence.insert("about".into(), json!(about));
    }
    json!({"evidence": Value::Object(evidence)})
}

/// The same report: a missing `about` means `tool`, so a retry that names it, or leaves it out,
/// matches the original as stored. Every other difference is a different report.
fn same_report(original: &Value, payload: &Value) -> bool {
    let canonical = |value: &Value| {
        let mut value = value.clone();
        if let Some(evidence) = value["evidence"].as_object_mut()
            && evidence.get("about") == Some(&json!("tool"))
        {
            evidence.remove("about");
        }
        value
    };
    canonical(original) == canonical(payload)
}

async fn accept(
    state: &AppState,
    project: Option<Uuid>,
    sender: &Sender,
    report: WireReport,
) -> Result<Receipt, Refusal> {
    let operation = sender.operation_id(report.report_id);
    let payload = stored_evidence(&report, sender);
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
        if !same_report(&original, &payload) {
            return Err(Refusal::Conflict);
        }
        received_at
    } else {
        let project = project.ok_or(Refusal::Unavailable)?;
        let org = active_maintenance_org(&mut tx, project)
            .await
            .map_err(store_failure("destination_lookup"))?
            .ok_or(Refusal::Unavailable)?;
        quota(&mut tx, sender, report.about.unwrap_or(About::Tool)).await?;
        let intake = super::feedback::discovery_intake(
            project,
            operation.clone(),
            report.about.unwrap_or(About::Tool),
            payload["evidence"].clone(),
        );
        let envelope = Envelope {
            resource_id: project,
            producer: maintenance::PRODUCER.into(),
            operation_id: operation,
            direction: "observe".into(),
            kind: maintenance::KIND.into(),
            payload,
            connection_id: None,
            provider_message_id: None,
            thread_key: Some(sender.thread_key()),
            body_digest: None,
        };
        enqueue_in_tx(&mut tx, org, &envelope)
            .await
            .map_err(store_failure("enqueue"))?;
        enqueue_in_tx(&mut tx, org, &intake)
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

/// One sender may send 20 reports an hour for each `about`. Installations together, and
/// account-site users together, may each send 100 an hour, so neither kind can use up the other's.
async fn quota(tx: &mut sqlx::PgConnection, sender: &Sender, about: About) -> Result<(), Refusal> {
    // Literal producer and kind, not parameters, so the planner uses the 0159 partial index.
    // Only user thread keys contain ':' (`valid_installation` allows no ':').
    let (fleet, local, fleet_first, local_first): (i64, i64, Option<DateTime<Utc>>, Option<DateTime<Utc>>) = sqlx::query_as(
        "SELECT count(*), count(*) FILTER (WHERE thread_key=$1 AND $3=coalesce(payload->'evidence'->>'about','tool')),
                min(created_at),
                min(created_at) FILTER (WHERE thread_key=$1 AND $3=coalesce(payload->'evidence'->>'about','tool'))
         FROM intelligence_events WHERE producer='studio:feedback.tools' AND kind='feedback.tool.reported'
           AND thread_key IS NOT NULL AND created_at > now() - interval '1 hour'
           AND (thread_key LIKE 'user:%')=$2",
    )
    .bind(sender.thread_key())
    .bind(matches!(sender, Sender::User(_)))
    .bind(about.as_str())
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
