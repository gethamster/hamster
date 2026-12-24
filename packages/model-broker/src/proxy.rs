use crate::{
    authority::BillingDenied,
    config::{self, Tenant},
    contract::{ClaimRequest, Lease, Outcome, Route},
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
    sync::{Arc, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Broker uses operator enrollment from its configuration file (see `reload.rs`) and
/// Studio's durable single-use admission.
#[derive(Clone)]
pub struct Broker {
    /// The loaded table and the last file refused as a whole, set together by the
    /// watcher. Admission can await a connection not yet published by tenant-sync.
    pub(crate) state: Arc<RwLock<Arc<crate::reload::State>>>,
    /// What the broker keeps for its whole life: limits by tenant id, outboxes by directory.
    pub(crate) runtime: Arc<crate::reload::Runtime>,
    pub(crate) client: reqwest::Client,
    pub(crate) telemetry: crate::telemetry::Telemetry,
}
impl Broker {
    /// Fixed inference routes; unsupported provider capabilities have no handler.
    pub fn router(self) -> Router {
        Router::new()
            .route("/healthz", get(|| async { StatusCode::OK }))
            .route("/readyz", get(ready))
            .route("/capabilities", get(capabilities).post(capabilities))
            .route("/endpoints/models", post(crate::endpoints::models))
            .route("/sessions/vertex", post(crate::sessions::issue))
            .route("/sessions/usage", post(crate::sessions::usage))
            .route("/sessions/decision", post(crate::decisions::decide))
            .route("/openai/v1/responses", post(openai))
            .route("/openai/v1/chat/completions", post(openai_chat))
            .route("/openrouter/v1/chat/completions", post(openrouter))
            .route("/tuara/v1/chat/completions", post(tuara))
            .route("/anthropic/v1/messages", post(anthropic))
            .route("/google/v1/models/{operation}", post(google))
            .layer(DefaultBodyLimit::max(policy::MAX_INPUT_BYTES))
            .with_state(self)
    }
}
/// A broker that answers has loaded a configuration, with zero tenants too, so it is
/// ready. The body comes from one state: the loaded file, its skipped entries and the
/// last refused file.
async fn ready(State(broker): State<Broker>) -> axum::Json<Value> {
    axum::Json(broker.state().readiness())
}
async fn capabilities(
    State(broker): State<Broker>,
    headers: HeaderMap,
) -> Result<axum::Json<Value>, StatusCode> {
    let tenant = crate::sessions::tenant(&broker, &headers)?;
    Ok(axum::Json(
        serde_json::json!({"openaiCompatible": {"transports": ["chat", "responses"], "publicAddressesOnly": !tenant.binding.allow_loopback_endpoints}}),
    ))
}
async fn openai_chat(State(broker): State<Broker>, headers: HeaderMap, bytes: Bytes) -> Response {
    execute(broker, Route::OpenAiChat, headers, bytes, None).await
}
async fn openai(State(broker): State<Broker>, headers: HeaderMap, bytes: Bytes) -> Response {
    execute(broker, Route::OpenAiResponses, headers, bytes, None).await
}
async fn openrouter(State(broker): State<Broker>, headers: HeaderMap, bytes: Bytes) -> Response {
    execute(broker, Route::OpenRouter, headers, bytes, None).await
}
async fn tuara(State(broker): State<Broker>, headers: HeaderMap, bytes: Bytes) -> Response {
    execute(broker, Route::Tuara, headers, bytes, None).await
}
async fn anthropic(State(broker): State<Broker>, headers: HeaderMap, bytes: Bytes) -> Response {
    execute(broker, Route::Anthropic, headers, bytes, None).await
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
    execute(broker, Route::Google, headers, bytes, Some(model)).await
}
async fn execute(
    broker: Broker,
    route: Route,
    headers: HeaderMap,
    bytes: Bytes,
    model: Option<&str>,
) -> Response {
    match admit(broker, route, headers, bytes, model).await {
        Ok(response) => response,
        Err(Denied::Status(status)) => {
            let error = serde_json::json!({"message":"Model request denied or unavailable.","type":"model_broker_error"});
            (status, axum::Json(serde_json::json!({"error": error}))).into_response()
        }
        Err(Denied::Billing(denied)) => {
            let mut error = serde_json::json!({"message":"Model request denied or unavailable.","type":"model_broker_error"});
            match denied {
                BillingDenied::NoCredit => error["class"] = crate::contract::CLASS_BILLING.into(),
                BillingDenied::Ended => {
                    error["class"] = crate::contract::CLASS_BILLING_ENDED.into();
                }
                BillingDenied::CreditHeld => {
                    error["class"] = crate::contract::CLASS_CREDIT_HELD.into();
                }
                BillingDenied::Refused | BillingDenied::Unavailable => {}
            }
            (
                denied.status(),
                axum::Json(serde_json::json!({"error": error})),
            )
                .into_response()
        }
        Err(Denied::Provider(class)) => (
            StatusCode::BAD_GATEWAY,
            axum::Json(serde_json::json!({"error":{
                "message":"Model request denied or unavailable.",
                "type":"model_broker_error",
                "class": class,
            }})),
        )
            .into_response(),
        Err(Denied::OverContext) => (
            StatusCode::BAD_GATEWAY,
            axum::Json(serde_json::json!({"error":{
                "message":"Model request denied or unavailable.",
                "type":"model_broker_error",
                "class": crate::contract::CLASS_OTHER,
                "code": crate::contract::CODE_OVER_CONTEXT,
            }})),
        )
            .into_response(),
        Err(Denied::OutcomeUnknown) => (
            StatusCode::BAD_GATEWAY,
            axum::Json(serde_json::json!({"error":{"message":"Model request outcome unknown.","type":crate::contract::OUTCOME_UNKNOWN}})),
        )
            .into_response(),
        Err(Denied::RateLimited(wait)) => rate_limited(wait),
    }
}
/// The provider rate limited the call: a 429 typed [`crate::contract::PROVIDER_RATE_LIMITED`].
/// The provider's wait, when it gave one, is in `error.retryAfterMs` (the owner's relay
/// forwards the body but not headers) and in `Retry-After`, rounded up to whole seconds.
/// A client that reads neither treats it as before: a provider error it may retry.
fn rate_limited(wait: Option<std::time::Duration>) -> Response {
    let millis = wait.map(|wait| u64::try_from(wait.as_millis()).unwrap_or(u64::MAX));
    let mut error = serde_json::json!({
        "message": "The model provider is rate limiting calls.",
        "type": crate::contract::PROVIDER_RATE_LIMITED,
        "class": crate::contract::CLASS_BUSY,
    });
    if let Some(millis) = millis {
        error["retryAfterMs"] = millis.into();
    }
    let mut response = (
        StatusCode::TOO_MANY_REQUESTS,
        axum::Json(serde_json::json!({ "error": error })),
    )
        .into_response();
    if let Some(millis) = millis {
        response
            .headers_mut()
            .insert("retry-after", millis.div_ceil(1000).into());
    }
    response
}
/// Why the broker streamed no provider response.
enum Denied {
    /// Refused, unavailable, or answered by the provider with an error: the status says
    /// which, and the caller may retry what its status allows.
    Status(StatusCode),
    /// Billing does not allow the call; `class` names a reason with its own next step.
    Billing(BillingDenied),
    /// The request may have reached the provider without a response this broker can relay:
    /// a send that failed or was cancelled after the connection was made, or a success
    /// without an event stream. A 502 marked [`crate::contract::OUTCOME_UNKNOWN`] so no
    /// client replays a possibly paid call.
    OutcomeUnknown,
    /// The provider rate limited the call (a 429, or a 503 with `Retry-After`), with the
    /// wait it asked for. It did not run the call, which settles failed.
    RateLimited(Option<std::time::Duration>),
    /// A provider error that is not a rate limit. The status stays 502 so an old client
    /// retries as today; `class` is the new field a new client reads.
    Provider(&'static str),
    /// The provider refused the request because it is longer than the model's context: a
    /// [`Denied::Provider`] of class `other` that also names this in `code`.
    OverContext,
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
/// Takes one call from a tenant's [`config::Share`] of the broker. One tenant's full share
/// holds up no other.
pub(crate) fn throttle(tenant: &Tenant) -> Result<config::Place, StatusCode> {
    // Each refusal is logged, so a 429 from this share is told apart from the provider's
    // (`provider_error status=429`) in an incident.
    tenant.limits.enter(tenant.binding.share).map_err(|limit| {
        tracing::info!(
            tenant = %tenant.binding.id,
            limit,
            "team model share is full; call refused"
        );
        StatusCode::TOO_MANY_REQUESTS
    })
}
async fn admit(
    broker: Broker,
    wire: Route,
    headers: HeaderMap,
    bytes: Bytes,
    model: Option<&str>,
) -> Result<Response, Denied> {
    let route = wire.as_str();
    let mut timing = broker.telemetry.request();
    timing.inherit(headers.get("traceparent").and_then(|v| v.to_str().ok()));
    let traceparent = timing.context_header();
    let admission_started = std::time::Instant::now();
    let service = bearer(&headers, "x-model-service-authorization")?;
    if service.len() != 64 || !service.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(StatusCode::UNAUTHORIZED.into());
    }
    let hash = hex::encode(Sha256::digest(service.as_bytes()));
    let mut tenant = broker
        .table()
        .tenants
        .iter()
        .find(|t| bool::from(t.binding.ingress_hash.as_bytes().ct_eq(hash.as_bytes())))
        .cloned()
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let mut capacity = throttle(&tenant)?;
    let permit = bearer(&headers, "authorization")?;
    let endpoint_capable = route == "openai.chat"
        || headers
            .get("x-model-endpoint-capable")
            .is_some_and(|value| value == "1");
    // A body this cannot read is refused by the check below, which logs why.
    let bytes =
        policy::place_safety_identifier(route, endpoint_capable, bytes.clone()).unwrap_or(bytes);
    let bytes = if endpoint_capable && route == "openai.responses" {
        crate::earlier_items::complete(bytes.clone()).unwrap_or(bytes)
    } else {
        bytes
    };
    let (request, web_search) = match model {
        Some(model) => crate::google::inspect(model, &bytes).map(|request| (request, false)),
        None => policy::inspect_web(route, &bytes),
    }
    .map_err(|error| {
        // Policy errors name checks, never input values. Do not log the body or
        // serde's parser diagnostic; malformed JSON has no trusted model label.
        let input = serde_json::from_slice::<Value>(&bytes).ok();
        let model = model
            .or_else(|| input.as_ref()?.get("model")?.as_str())
            .unwrap_or("unknown");
        let check = if error.is::<serde_json::Error>() {
            "request JSON".to_owned()
        } else {
            error.to_string()
        };
        tracing::warn!(
            route,
            model = %config::label(model),
            check = %check.escape_debug(),
            "model_request_refused"
        );
        StatusCode::BAD_REQUEST
    })?;
    let claim = ClaimRequest {
        tenant_id: &tenant.binding.id,
        permit,
        route,
        model_id: &request.model,
        wire_sha256: hex::encode(Sha256::digest(&bytes)),
        input_bytes: bytes.len() as u64,
        max_output_tokens: request.max_output,
        web_search_capable: web_search,
        endpoint_capable,
    };
    // Nothing has reached the provider yet, so Studio being down (it restarts its single
    // replica on every rollout) is a retryable 503. A refusal denies, and so does a late
    // reply: Studio may have committed the lease, and a retry would strand its reservation.
    let mut lease: Lease = tenant
        .authority
        .post("/internal/models/claim", &claim)
        .await
        .map_err(
            |error| match error.downcast_ref::<crate::authority::Unavailable>() {
                // The person sees only a 503, so this line says which server and why.
                Some(unavailable) => {
                    tracing::warn!(
                        tenant = %crate::config::label(&tenant.binding.id),
                        server = %crate::config::label(&tenant.authority.base),
                        failure = unavailable.0,
                        "studio_unreachable"
                    );
                    StatusCode::SERVICE_UNAVAILABLE
                }
                // Studio's request log is silent for a refusal, and the caller sees only
                // this broker's 403, so this line is the one record of why.
                None => {
                    tracing::warn!(
                        tenant = %crate::config::label(&tenant.binding.id),
                        server = %crate::config::label(&tenant.authority.base),
                        reason = %crate::authority::claim_failure(&error),
                        "claim_refused"
                    );
                    StatusCode::FORBIDDEN
                }
            },
        )?;
    lease.selected_provider = lease.provider_credential.is_some();
    timing.bind(tenant.clone(), &lease);
    timing.stage("model.admission", admission_started);
    let admitted = async {
        if lease.provider_endpoint.is_some()
            && (!endpoint_capable || lease.provider_credential.is_none())
        {
            return Err(StatusCode::FORBIDDEN.into());
        }
        if web_search && !lease.web_search {
            return Err(StatusCode::FORBIDDEN.into());
        }
        validate_lease(&lease, &tenant, route, &request, bytes.len())
            .map_err(|_| StatusCode::FORBIDDEN)?;
        let connection = if let Some(credential) = &lease.provider_credential {
            if let Some(endpoint) = &lease.provider_endpoint {
                if credential.0.is_empty()
                    || credential.0.len() > 8192
                    || !credential.0.bytes().all(|b| b.is_ascii_graphic())
                {
                    return Err(StatusCode::FORBIDDEN.into());
                }
                let allow_loopback = tenant.binding.allow_loopback_endpoints;
                config::Connection {
                    platform_funded: false,
                    endpoint: crate::endpoints::target(endpoint, route, allow_loopback)
                        .map_err(|_| StatusCode::FORBIDDEN)?,
                    source: Arc::new(config::CredentialSource::Endpoint {
                        key: credential.clone(),
                        allow_loopback,
                    }),
                }
            } else {
                selected_connection(route, credential)?
            }
        } else {
            let mut connection = tenant.connection(
                lease.connection_id,
                lease.connection_revision,
                wire,
                &lease.model_id,
            );
            // Studio may create the connection while reserving the first call. The
            // operator's next sync then publishes it, and the watcher loads it. Do not
            // relax an existing revision's route/model restriction to cover that lag.
            if connection.is_none() && connection_pending(&tenant, &lease) {
                let started = std::time::Instant::now();
                let refreshed = connection_tenant(&broker, &tenant, &lease).await;
                timing.stage("model.configuration", started);
                tenant = refreshed?;
                // Revocation can happen during the wait. The lease is claimed only
                // once, but its authority must still authorize it before any spend.
                if !authorized(&tenant, &lease).await {
                    return Err(StatusCode::FORBIDDEN.into());
                }
                validate_lease(&lease, &tenant, route, &request, bytes.len())
                    .map_err(|_| StatusCode::FORBIDDEN)?;
                timing.bind(tenant.clone(), &lease);
                connection = tenant.connection(
                    lease.connection_id,
                    lease.connection_revision,
                    wire,
                    &lease.model_id,
                );
            }
            connection.ok_or(StatusCode::FORBIDDEN)?
        };
        // A failure of the billing authority is a 503, like an unreachable claim: the lease
        // settles as failed below and the caller may reserve a fresh call. No refusal and no
        // failure reaches a provider.
        let mut hold = None;
        if connection.platform_funded
            && tenant.billing_enabled(wire)
            && let Some(billing) = &tenant.billing
        {
            let reserved = billing.reserve(&lease).await.map_err(|error| {
                Denied::Billing(BillingDenied::of(&error, tenant.limits.holding()))
            })?;
            hold = Some(reserved);
            capacity.hold();
        }
        Ok::<_, Denied>((connection, hold))
    }
    .await;
    // Nothing reached upstream, so every rejection after the claim settles as failed.
    // Every return below drops the hold, which gives the credit back.
    let (connection, hold) = match admitted {
        Ok(admitted) => admitted,
        Err(denied) => {
            let (outcome, code) = match denied {
                Denied::Billing(BillingDenied::Unavailable)
                | Denied::Status(StatusCode::SERVICE_UNAVAILABLE) => {
                    ("failed", "billing_unavailable")
                }
                Denied::Billing(
                    BillingDenied::NoCredit | BillingDenied::CreditHeld | BillingDenied::Ended,
                ) => ("rejected", "billing_rejected"),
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
            return Err(denied);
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
        let client = match &*source {
            config::CredentialSource::Endpoint { allow_loopback, .. } => {
                crate::endpoints::client(&endpoint, *allow_loopback).await?
            }
            _ => broker.client.clone(),
        };
        let mut rejected: Option<Zeroizing<String>> = None;
        for _ in 0..2 {
            let credential_started = std::time::Instant::now();
            let credential = if matches!(&*source, config::CredentialSource::Bedrock(_)) {
                None
            } else {
                Some(
                    source
                        .resolve(rejected.as_deref().map(|s| s.as_str()), &cancel)
                        .await?,
                )
            };
            timing.stage("model.credentials", credential_started);
            let upstream_started = std::time::Instant::now();
            let mut request = client.post(&endpoint);
            if matches!(&*source, config::CredentialSource::OpenRouter(_)) {
                request = request.headers(crate::decisions::platform_headers(&lease.tenant_id));
            }
            let request = if route == "anthropic.messages"
                && matches!(&*source, config::CredentialSource::Selected(_))
            {
                request.header(
                    "x-api-key",
                    credential.as_ref().expect("selected credential").as_str(),
                )
            } else if let Some(credential) = &credential {
                request.bearer_auth(credential.as_str())
            } else {
                request
            };
            let request = request
                .header("content-type", "application/json")
                .header("accept", "text/event-stream")
                .header("traceparent", &traceparent)
                .header("anthropic-version", "2023-06-01")
                .body(bytes.clone());
            let request = match &*source {
                config::CredentialSource::Bedrock(source) => {
                    source.request(request, &cancel).await?
                }
                _ => request.build()?,
            };
            in_flight.store(true, std::sync::atomic::Ordering::SeqCst);
            let response = client.execute(request).await;
            if response
                .as_ref()
                .map_or_else(|error| error.is_builder() || error.is_connect(), |_| true)
            {
                in_flight.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            let response = response?;
            timing.stage("model.upstream_headers", upstream_started);
            timing.status(response.status().as_u16());
            timing.response_id(crate::upstream::generation_id(response.headers()));
            // A key someone entered has no newer version to try: the refusal is the answer.
            // Hamster's own OpenRouter key is not theirs to fix, so it stays a provider problem.
            let entered_key = matches!(
                &*source,
                config::CredentialSource::Selected(_) | config::CredentialSource::Endpoint { .. }
            );
            if response.status() != StatusCode::UNAUTHORIZED || rejected.is_some() || entered_key {
                return Ok::<_, anyhow::Error>(response);
            }
            let Some(credential) = credential else {
                return Ok(response);
            };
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
        return Err(Denied::Provider(crate::contract::CLASS_PROVIDER));
    };
    let response = if matches!(&*source, config::CredentialSource::Bedrock(_)) {
        crate::bedrock::response(response)
    } else {
        response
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
        let status = response.status().as_u16();
        let now = SystemTime::now();
        let sent_retry_after = crate::upstream::retry_after(response.headers(), now).is_some();
        let wait = crate::upstream::provider_wait(response.headers(), now);
        let limit_headers = crate::upstream::RateLimitHeaders::read(response.headers());
        let upstream = if answered_success {
            drop(response);
            crate::upstream::ErrorBody::default()
        } else {
            let mut body = crate::upstream::error_body(response).await;
            timing.response_id(body.id.take());
            body
        };
        let provider_code = upstream.code.as_deref();
        let rate_limited = !crate::upstream::out_of_credit(&lease.provider, status, &upstream)
            && crate::upstream::rate_limited(status, sent_retry_after, provider_code);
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
        // Only a rate limit's wait reaches the client, so only it is recorded.
        if rate_limited && let Some(wait) = wait {
            timing.retry_after(wait);
        }
        timing.failure(
            "failed",
            if rate_limited {
                "provider_rate_limited"
            } else {
                "provider_error"
            },
        );
        // The provider's own words stay out of the log, except a rate limit's short,
        // sanitized message, which says whose limit was hit (OpenRouter's new-account limit
        // among them). Its error code and the generation id (in the `model_call` line) let
        // its support find the call.
        // The message is logged only for a rate limit from a named provider
        // (`error.metadata.provider_name`), whose message says whose limit it was. An
        // unnamed answer, OpenRouter's own limits among them, logs `-`; whether it was
        // OpenRouter's new-account limit is still read from its message and logged as
        // `new_account_limit`.
        let upstream_message = if rate_limited && upstream.provider_name.is_some() {
            upstream.message.as_deref().unwrap_or("-")
        } else {
            "-"
        };
        tracing::warn!(
            call_id = %lease.call_id,
            provider = %lease.provider,
            status,
            provider_code = provider_code.unwrap_or(""),
            provider_name = upstream.provider_name.as_deref().unwrap_or(""),
            // Not `message`: that name is the event's own text in `tracing`.
            upstream_message,
            new_account_limit = rate_limited && upstream.new_account_limit(),
            retry_after = %limit_headers.retry_after,
            ratelimit_limit = %limit_headers.limit,
            ratelimit_remaining = %limit_headers.remaining,
            ratelimit_reset = %limit_headers.reset,
            trace_id = %timing.trace_id(),
            "provider_error"
        );
        stream::complete(
            &tenant,
            &lease,
            Outcome::Failed,
            0,
            None,
            timing.error_code(),
        )
        .await;
        if rate_limited {
            return Err(Denied::RateLimited(wait));
        }
        if crate::upstream::over_context(status, &upstream) {
            return Err(Denied::OverContext);
        }
        return Err(Denied::Provider(crate::upstream::provider_error_class(
            &lease.provider,
            status,
            &upstream,
        )));
    }
    cancel_guard.disarm();
    let body = stream::relay(
        response, tenant, lease, wire, cancel, watchdog, capacity, timing, hold,
    );
    Ok((
        [
            ("content-type", "text/event-stream"),
            ("cache-control", "no-store"),
        ],
        Body::from_stream(body),
    )
        .into_response())
}

/// Whether publication could supply the lease's connection: an absent id or a
/// revision newer than the loaded one. Equal/older revisions fail without waiting.
fn connection_pending(tenant: &Tenant, lease: &Lease) -> bool {
    tenant
        .binding
        .connections
        .iter()
        .find(|connection| connection.id == lease.connection_id)
        .is_none_or(|connection| connection.revision < lease.connection_revision)
}

/// Waits only on configuration already validated and published by the existing
/// watcher; no request opens files or starts another watcher. Tenant-sync runs every
/// 30 seconds and the broker loads every 5 seconds, so one round is bounded by 35.
async fn connection_tenant(
    broker: &Broker,
    original: &Tenant,
    lease: &Lease,
) -> Result<Arc<Tenant>, StatusCode> {
    const PUBLICATION_ROUND: std::time::Duration = std::time::Duration::from_secs(35);
    // Checking the in-memory table adds at most 100 ms after the watcher publishes it.
    const CHECK_EVERY: std::time::Duration = std::time::Duration::from_millis(100);
    let wait = PUBLICATION_ROUND.min(std::time::Duration::from_millis(
        lease.deadline_unix_ms.saturating_sub(now_ms()),
    ));
    let until = tokio::time::Instant::now() + wait;
    loop {
        let current = broker
            .table()
            .tenants
            .iter()
            .find(|tenant| tenant.binding.id == original.binding.id)
            .cloned()
            .ok_or(StatusCode::FORBIDDEN)?;
        // A removed tenant or changed trust boundary cannot inherit an earlier claim.
        if current.binding.ingress_hash != original.binding.ingress_hash
            || current.binding.studio != original.binding.studio
        {
            return Err(StatusCode::FORBIDDEN);
        }
        if !connection_pending(&current, lease) {
            return Ok(current);
        }
        if tokio::time::Instant::now() >= until {
            // Keep the existing diagnostic, once, after publication had its chance.
            let listed = &current.binding.connections;
            if !listed
                .iter()
                .any(|connection| connection.id == lease.connection_id)
            {
                tracing::warn!(
                    tenant = %crate::config::label(&current.binding.id),
                    connection_id = %lease.connection_id,
                    connections_listed = listed.len(),
                    "lease_connection_not_listed"
                );
            }
            return Err(StatusCode::FORBIDDEN);
        }
        tokio::time::sleep_until(until.min(tokio::time::Instant::now() + CHECK_EVERY)).await;
    }
}
fn validate_lease(
    lease: &Lease,
    tenant: &Tenant,
    route: &str,
    request: &policy::Request,
    bytes: usize,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        lease.tenant_id == tenant.binding.id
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

pub(crate) const OPENROUTER: &str = "https://openrouter.ai/api/v1/chat/completions";
pub(crate) fn selected_connection(
    route: &'static str,
    credential: &crate::contract::ProviderCredential,
) -> Result<config::Connection, StatusCode> {
    let endpoint = match route {
        "openrouter.chat" => OPENROUTER,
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
        source: Arc::new(config::CredentialSource::Selected(credential.clone())),
        endpoint: endpoint.into(),
    })
}
