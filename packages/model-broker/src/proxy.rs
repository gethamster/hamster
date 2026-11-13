use crate::{
    config::{self, Config, Table, Tenant},
    contract::{ClaimRequest, Lease, Outcome},
    policy, stream,
};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    future::Future,
    path::{Path as FilePath, PathBuf},
    sync::{Arc, PoisonError, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// How often the broker reads its configuration file again.
const RELOAD: Duration = Duration::from_secs(5);

/// Broker uses operator enrollment from its configuration file and Studio's durable
/// single-use admission.
#[derive(Clone)]
pub struct Broker {
    /// The loaded table. A reload swaps it whole; a request reads it once, at admission.
    pub(crate) table: Arc<RwLock<Arc<Table>>>,
    /// The verdict on the last candidate configuration judged.
    pub(crate) candidate: Arc<RwLock<Candidate>>,
    pub(crate) client: reqwest::Client,
    pub(crate) telemetry: crate::telemetry::Telemetry,
}
/// What the broker last found in `candidate.json`, beside its configuration file.
#[derive(Clone, Default, PartialEq)]
pub(crate) enum Candidate {
    #[default]
    Absent,
    /// The file breaks the private, bounded read rules, so it has no digest.
    Unreadable(String),
    Judged {
        sha256: String,
        accepted: bool,
    },
}
impl Broker {
    /// Loads the private configuration file at `path`. A file that fails validation
    /// refuses start.
    pub fn load(path: &FilePath) -> anyhow::Result<Self> {
        let (sha256, raw) = config::read(path)?;
        let tenants = Config::parse(&raw)?.build(&[])?;
        let table = Arc::new(Table { sha256, tenants });
        deliver_pending(&table);
        Ok(Self {
            table: Arc::new(RwLock::new(table)),
            candidate: Default::default(),
            client: config::client()?,
            telemetry: crate::telemetry::Telemetry::from_env(),
        })
    }
    /// Every 5 seconds for the life of the process, loads the configuration file at
    /// `path` when it changed and judges `candidate.json` beside it.
    pub fn watch(&self, path: PathBuf) {
        let broker = self.clone();
        let mut seen = broker.table().sha256.clone();
        let candidate = path.with_file_name("candidate.json");
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(RELOAD).await;
                broker.reload(&path, &mut seen);
                broker.judge(&candidate);
            }
        });
    }
    /// Loads the configuration file at `path` when it is not `seen`, the last file read,
    /// and passes the validation used at start: the table is swapped whole. A file that
    /// fails keeps the running table and is logged once. A call in progress keeps the
    /// tenant it was admitted with; a tenant that stays keeps its limits.
    pub(crate) fn reload(&self, path: &FilePath, seen: &mut String) {
        let (sha256, raw) = match config::read(path) {
            Ok(read) => read,
            // An unreadable file has no digest: its reason stands in for one in `seen`.
            Err(error) => {
                let reason = format!("{error:#}");
                if *seen != reason {
                    tracing::warn!(%reason, "configuration_rejected");
                    *seen = reason;
                }
                return;
            }
        };
        if *seen == sha256 {
            return;
        }
        seen.clone_from(&sha256);
        let current = self.table();
        if current.sha256 == sha256 {
            return;
        }
        match validate(&raw, &current) {
            Ok(tenants) => {
                let table = Arc::new(Table { sha256, tenants });
                *self.table.write().unwrap_or_else(PoisonError::into_inner) = table.clone();
                deliver_pending(&table);
                tracing::info!(
                    configuration_sha256 = %table.sha256,
                    tenants = table.tenants.len(),
                    "configuration_loaded"
                );
            }
            Err(error) => tracing::warn!(
                configuration_sha256 = %sha256,
                reason = %format!("{error:#}"),
                "configuration_rejected"
            ),
        }
    }
    /// Judges the candidate configuration at `path` when its digest is new: the same read
    /// and validation as a reload, whose table is then dropped. A candidate is never
    /// served and starts no worker. A refusal is logged once per candidate.
    pub(crate) fn judge(&self, path: &FilePath) {
        let verdict = match config::read(path) {
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
            {
                Candidate::Absent
            }
            Err(error) => Candidate::Unreadable(format!("{error:#}")),
            Ok((sha256, raw)) => {
                if matches!(&*self.candidate(), Candidate::Judged { sha256: judged, .. } if *judged == sha256)
                {
                    return;
                }
                let accepted = match validate(&raw, &self.table()) {
                    Ok(_) => true,
                    Err(error) => {
                        tracing::warn!(
                            candidate_sha256 = %sha256,
                            reason = %format!("{error:#}"),
                            "candidate_rejected"
                        );
                        false
                    }
                };
                Candidate::Judged { sha256, accepted }
            }
        };
        let mut candidate = self
            .candidate
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if let Candidate::Unreadable(reason) = &verdict
            && *candidate != verdict
        {
            tracing::warn!(%reason, "candidate_rejected");
        }
        *candidate = verdict;
    }
    pub(crate) fn table(&self) -> Arc<Table> {
        self.table
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    fn candidate(&self) -> std::sync::RwLockReadGuard<'_, Candidate> {
        self.candidate
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }
    /// Fixed inference routes; unsupported provider capabilities have no handler.
    pub fn router(self) -> Router {
        Router::new()
            .route("/healthz", get(|| async { StatusCode::OK }))
            .route("/readyz", get(ready))
            .route("/openai/v1/responses", post(openai))
            .route("/openrouter/v1/chat/completions", post(openrouter))
            .route("/tuara/v1/chat/completions", post(tuara))
            .route("/anthropic/v1/messages", post(anthropic))
            .route("/google/v1/models/{operation}", post(google))
            .layer(DefaultBodyLimit::max(policy::MAX_INPUT_BYTES))
            .with_state(self)
    }
}
/// Starts the workers that deliver each tenant's pending receipts every 5 seconds. They
/// end once a reload replaced `table`; the next table's workers take its outboxes over.
fn deliver_pending(table: &Arc<Table>) {
    for (index, tenant) in table.tenants.iter().enumerate() {
        if tenant.completions.is_some() {
            every_five_seconds(table, index, crate::completions::deliver_pending);
        }
        if tenant.billing.is_some() {
            every_five_seconds(table, index, crate::billing::deliver_pending);
        }
    }
}
fn every_five_seconds<F, Fut>(table: &Arc<Table>, index: usize, work: F)
where
    F: Fn(Arc<Tenant>) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let table = Arc::downgrade(table);
    tokio::spawn(async move {
        while let Some(tenant) = table.upgrade().map(|table| table.tenants[index].clone()) {
            work(tenant).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
}
/// The one validation of a configuration, at reload and for a candidate: parse it and
/// build its tenants, carrying the runtime state of `current`'s tenants.
fn validate(raw: &str, current: &Table) -> anyhow::Result<Vec<Arc<Tenant>>> {
    Config::parse(raw).and_then(|config| config.build(&current.tenants))
}
/// A broker that answers has loaded a configuration, with zero tenants too, so it is
/// ready. The body names the loaded configuration and the last candidate judged.
async fn ready(State(broker): State<Broker>) -> axum::Json<Value> {
    let (candidate_sha256, candidate_accepted) = match &*broker.candidate() {
        Candidate::Absent => (None, None),
        Candidate::Unreadable(_) => (None, Some(false)),
        Candidate::Judged { sha256, accepted } => (Some(sha256.clone()), Some(*accepted)),
    };
    axum::Json(serde_json::json!({
        "configuration_sha256": broker.table().sha256,
        "candidate_sha256": candidate_sha256,
        "candidate_accepted": candidate_accepted,
    }))
}
async fn openai(State(broker): State<Broker>, headers: HeaderMap, bytes: Bytes) -> Response {
    execute(broker, "openai.responses", headers, bytes, None).await
}
async fn openrouter(State(broker): State<Broker>, headers: HeaderMap, bytes: Bytes) -> Response {
    execute(broker, "openrouter.chat", headers, bytes, None).await
}
async fn tuara(State(broker): State<Broker>, headers: HeaderMap, bytes: Bytes) -> Response {
    execute(broker, "tuara.chat", headers, bytes, None).await
}
async fn anthropic(State(broker): State<Broker>, headers: HeaderMap, bytes: Bytes) -> Response {
    execute(broker, "anthropic.messages", headers, bytes, None).await
}
async fn google(
    State(broker): State<Broker>,
    Path(operation): Path<String>,
    Query(query): Query<std::collections::BTreeMap<String, String>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let Some(model) = operation.strip_suffix(":streamGenerateContent") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if query.len() != 1 || query.get("alt").map(String::as_str) != Some("sse") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    execute(broker, crate::google::ROUTE, headers, bytes, Some(model)).await
}
async fn execute(
    broker: Broker,
    route: &'static str,
    headers: HeaderMap,
    bytes: Bytes,
    model: Option<&str>,
) -> Response {
    match admit(broker, route, headers, bytes, model).await {
        Ok(response) => response,
        Err(Denied::Status(status)) => (
            status,
            axum::Json(serde_json::json!({"error":{"message":"Model request denied or unavailable.","type":"model_broker_error"}})),
        )
            .into_response(),
        Err(Denied::OutcomeUnknown) => (
            StatusCode::BAD_GATEWAY,
            axum::Json(serde_json::json!({"error":{"message":"Model request outcome unknown.","type":crate::contract::OUTCOME_UNKNOWN}})),
        )
            .into_response(),
    }
}
/// Why the broker streamed no provider response.
enum Denied {
    /// Refused, unavailable, or answered by the provider with an error: the status says
    /// which, and the caller may retry what its status allows.
    Status(StatusCode),
    /// The request may have reached the provider without a response this broker can relay:
    /// a send that failed or was cancelled after the connection was made, or a success
    /// without an event stream. A 502 marked [`crate::contract::OUTCOME_UNKNOWN`] so no
    /// client replays a possibly paid call.
    OutcomeUnknown,
}
impl From<StatusCode> for Denied {
    fn from(status: StatusCode) -> Self {
        Self::Status(status)
    }
}
pub(crate) fn bearer<'a>(headers: &'a HeaderMap, key: &str) -> Result<&'a str, StatusCode> {
    if headers.get_all(key).iter().count() != 1 {
        return Err(StatusCode::UNAUTHORIZED);
    }
    headers
        .get(key)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|s| !s.is_empty() && s.len() <= 256 && s.bytes().all(|c| c.is_ascii_graphic()))
        .ok_or(StatusCode::UNAUTHORIZED)
}
async fn admit(
    broker: Broker,
    route: &'static str,
    headers: HeaderMap,
    bytes: Bytes,
    model: Option<&str>,
) -> Result<Response, Denied> {
    let mut timing = broker.telemetry.request();
    timing.inherit(headers.get("traceparent").and_then(|v| v.to_str().ok()));
    let traceparent = timing.context_header();
    let admission_started = std::time::Instant::now();
    let service = bearer(&headers, "x-model-service-authorization")?;
    if service.len() != 64 || !service.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(StatusCode::UNAUTHORIZED.into());
    }
    let hash = hex::encode(Sha256::digest(service.as_bytes()));
    let tenant = broker
        .table()
        .tenants
        .iter()
        .find(|t| bool::from(t.ingress_hash.as_bytes().ct_eq(hash.as_bytes())))
        .cloned()
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let capacity = tenant
        .capacity
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    {
        let now = tokio::time::Instant::now();
        let mut rate = tenant.rate.lock().await;
        let recent: Vec<_> = rate
            .iter()
            .copied()
            .filter(|at| now.duration_since(*at) < std::time::Duration::from_secs(60))
            .collect();
        if recent.len() >= 60 {
            return Err(StatusCode::TOO_MANY_REQUESTS.into());
        }
        *rate = recent.into_iter().chain(std::iter::once(now)).collect();
    }
    let permit = bearer(&headers, "authorization")?;
    let request = match model {
        Some(model) => crate::google::inspect(model, &bytes),
        None => policy::inspect(route, &bytes),
    }
    .map_err(|_| StatusCode::BAD_REQUEST)?;
    let claim = ClaimRequest {
        tenant_id: &tenant.id,
        permit,
        route,
        model_id: &request.model,
        wire_sha256: hex::encode(Sha256::digest(&bytes)),
        input_bytes: bytes.len() as u64,
        max_output_tokens: request.max_output,
    };
    // Nothing has reached the provider yet, so Studio being down (it restarts its single
    // replica on every rollout) is a retryable 503. A refusal denies, and so does a late
    // reply: Studio may have committed the lease, and a retry would strand its reservation.
    let mut lease: Lease = tenant
        .authority
        .post("/internal/models/claim", &claim)
        .await
        .map_err(|error| {
            if error.is::<crate::authority::Unavailable>() {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::FORBIDDEN
            }
        })?;
    lease.selected_provider = lease.provider_credential.is_some();
    timing.bind(tenant.clone(), &lease);
    timing.stage("model.admission", admission_started);
    let admitted = async {
        validate_lease(&lease, &tenant, route, &request, bytes.len())
            .map_err(|_| StatusCode::FORBIDDEN)?;
        let connection = if let Some(credential) = &lease.provider_credential {
            selected_connection(&lease, route, credential)?
        } else {
            tenant
                .connections
                .iter()
                .find(|c| {
                    c.id == lease.connection_id
                        && c.revision == lease.connection_revision
                        && c.route == route
                        && c.models.contains(&lease.model_id)
                })
                .ok_or(StatusCode::FORBIDDEN)?
                .clone()
        };
        // An unreachable billing authority is a 503, like an unreachable claim: the lease
        // settles as failed below and the caller may reserve a fresh call. A refusal or a
        // late reply denies payment.
        if connection.platform_funded
            && let Some(billing) = &tenant.billing
        {
            billing.reserve(&lease).await.map_err(|error| {
                if error.is::<crate::authority::Unavailable>() {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::PAYMENT_REQUIRED
                }
            })?;
        }
        Ok::<_, StatusCode>(connection)
    }
    .await;
    // Nothing reached upstream, so every rejection after the claim settles as failed.
    let connection = match admitted {
        Ok(connection) => connection,
        Err(status) => {
            let (outcome, code) = match status {
                StatusCode::SERVICE_UNAVAILABLE => ("failed", "billing_unavailable"),
                StatusCode::PAYMENT_REQUIRED => ("rejected", "billing_rejected"),
                _ => ("rejected", "authorization"),
            };
            timing.failure(outcome, code);
            stream::complete(
                &tenant,
                &lease,
                Outcome::Failed,
                0,
                None,
                timing.error_code(),
            )
            .await;
            return Err(status.into());
        }
    };
    lease.provider_credential = None;
    let cancel = CancellationToken::new();
    let cancel_guard = cancel.clone().drop_guard();
    let watchdog = stream::watch(tenant.clone(), lease.clone(), cancel.clone());
    let source = connection.source.clone();
    let endpoint = if route == crate::google::ROUTE {
        format!(
            "{}/models/{}:streamGenerateContent?alt=sse",
            connection.endpoint, request.model
        )
    } else {
        connection.endpoint.clone()
    };
    // True from the start of a send until a response arrives or the send fails without
    // leaving (a builder or connect error). If it is still true when the upstream fails or
    // is cancelled, the provider may have the request.
    let in_flight = std::sync::atomic::AtomicBool::new(false);
    let upstream = async {
        let mut rejected: Option<Zeroizing<String>> = None;
        for _ in 0..2 {
            let credential_started = std::time::Instant::now();
            let credential = source
                .resolve(rejected.as_deref().map(|s| s.as_str()), &cancel)
                .await?;
            timing.stage("model.credentials", credential_started);
            let upstream_started = std::time::Instant::now();
            in_flight.store(true, std::sync::atomic::Ordering::SeqCst);
            let request = broker.client.post(&endpoint);
            let request = if route == "anthropic.messages"
                && matches!(&*source, config::CredentialSource::Selected(_))
            {
                request.header("x-api-key", credential.as_str())
            } else {
                request.bearer_auth(credential.as_str())
            };
            let response = request
                .header("content-type", "application/json")
                .header("accept", "text/event-stream")
                .header("traceparent", &traceparent)
                .header("anthropic-version", "2023-06-01")
                .body(bytes.clone())
                .send()
                .await;
            if response
                .as_ref()
                .map_or_else(|error| error.is_builder() || error.is_connect(), |_| true)
            {
                in_flight.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            let response = response?;
            timing.stage("model.upstream_headers", upstream_started);
            timing.number(
                "http.response.status_code",
                response.status().as_u16() as f64,
            );
            if response.status() != StatusCode::UNAUTHORIZED || rejected.is_some() {
                return Ok::<_, anyhow::Error>(response);
            }
            rejected = Some(Zeroizing::new(credential.as_str().to_owned()));
        }
        anyhow::bail!("provider authorization unavailable")
    };
    let response =
        tokio::select! { biased; _=cancel.cancelled()=>None,response=upstream=>response.ok(), };
    let Some(response) = response else {
        cancel.cancel();
        watchdog.abort();
        // Only a send the provider may have received is unknown. A request that never left
        // (no credential, never built, no connection) or one the provider answered (a 401
        // with no refreshed credential) failed, so it settles as failed and needs no
        // reconciliation.
        if in_flight.load(std::sync::atomic::Ordering::SeqCst) {
            timing.failure("unknown", "upstream_outcome_unknown");
            stream::complete(
                &tenant,
                &lease,
                Outcome::Unknown,
                0,
                None,
                timing.error_code(),
            )
            .await;
            return Err(Denied::OutcomeUnknown);
        }
        timing.failure("failed", "upstream_unavailable");
        stream::complete(
            &tenant,
            &lease,
            Outcome::Failed,
            0,
            None,
            timing.error_code(),
        )
        .await;
        return Err(StatusCode::BAD_GATEWAY.into());
    };
    let event_stream = response
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .is_some_and(|s| s.starts_with("text/event-stream"));
    if !response.status().is_success() || !event_stream {
        cancel.cancel();
        watchdog.abort();
        // An error status proves the provider did not complete the call, so a retry is
        // safe. A success without an event stream may be a completed, billed call this
        // broker cannot relay or measure: its outcome is unknown and it is never replayed.
        let answered_success = response.status().is_success();
        drop(response);
        if answered_success {
            timing.failure("unknown", "invalid_stream");
            stream::complete(
                &tenant,
                &lease,
                Outcome::Unknown,
                0,
                None,
                timing.error_code(),
            )
            .await;
            return Err(Denied::OutcomeUnknown);
        }
        timing.failure("failed", "provider_error");
        stream::complete(
            &tenant,
            &lease,
            Outcome::Failed,
            0,
            None,
            timing.error_code(),
        )
        .await;
        return Err(StatusCode::BAD_GATEWAY.into());
    }
    cancel_guard.disarm();
    let body = stream::relay(response, tenant, lease, cancel, watchdog, capacity, timing);
    Ok((
        [
            ("content-type", "text/event-stream"),
            ("cache-control", "no-store"),
        ],
        Body::from_stream(body),
    )
        .into_response())
}
fn validate_lease(
    lease: &Lease,
    tenant: &Tenant,
    route: &str,
    request: &policy::Request,
    bytes: usize,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        lease.tenant_id == tenant.id
            && !lease.call_id.is_nil()
            && !lease.lease_id.is_nil()
            && !lease.organization_id.is_nil()
            && !lease.actor_id.is_nil()
            && !lease.conversation_id.is_nil()
            && !lease.session_id.is_empty()
            && lease.session_id.len() <= 256
            && lease.invocation_id.is_none_or(|id| !id.is_nil())
    );
    anyhow::ensure!(
        lease.provider == route
            && lease.model_id == request.model
            && lease.budget_kind == "bounded_calls"
    );
    anyhow::ensure!(
        lease.deadline_unix_ms > now_ms()
            && lease.deadline_unix_ms <= now_ms().saturating_add(policy::MAX_LEASE_MS)
    );
    anyhow::ensure!(
        bytes as u64 <= lease.max_input_bytes
            && lease.max_input_bytes <= policy::MAX_INPUT_BYTES as u64
            && lease.max_output_bytes > 0
            && lease.max_output_bytes <= policy::MAX_OUTPUT_BYTES
            && request.max_output <= lease.max_output_tokens
            && lease.max_output_tokens <= policy::MAX_OUTPUT_TOKENS
    );
    Ok(())
}
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}
pub(crate) async fn authorized(tenant: &Tenant, lease: &Lease) -> bool {
    tenant
        .authority
        .post::<_, Value>("/internal/models/authorize", &lease.binding())
        .await
        .is_ok_and(|v| v == serde_json::json!({"authorized":true}))
}

pub(crate) fn selected_connection(
    lease: &Lease,
    route: &'static str,
    credential: &crate::contract::ProviderCredential,
) -> Result<config::Connection, StatusCode> {
    let endpoint = match route {
        "openrouter.chat" => "https://openrouter.ai/api/v1/chat/completions",
        "tuara.chat" => "https://tuara.com/router/v1/chat/completions",
        "openai.responses" => "https://api.openai.com/v1/responses",
        "anthropic.messages" => "https://api.anthropic.com/v1/messages",
        _ => return Err(StatusCode::FORBIDDEN),
    };
    if credential.0.is_empty() || credential.0.len() > 8192 {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(config::Connection {
        platform_funded: false,
        id: lease.connection_id,
        revision: lease.connection_revision,
        route,
        models: vec![lease.model_id.clone()],
        source: Arc::new(config::CredentialSource::Selected(credential.clone())),
        endpoint: endpoint.into(),
    })
}
