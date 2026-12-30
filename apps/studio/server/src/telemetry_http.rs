//! Metadata-only HTTP traces, exported off the request path with a bounded queue.
use axum::{extract::Request, middleware::Next, response::Response};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    sync::OnceLock,
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use system_otlp_export::Exporter;
use uuid::Uuid;
mod agent;
pub(crate) mod own;
#[cfg(test)]
mod scope_tests;
pub(crate) use agent::native_agent;

static INFERENCE_EXPORT: OnceLock<Option<Exporter>> = OnceLock::new();

fn exporter() -> Option<&'static Exporter> {
    own::get().map(|own| &own.traces)
}

fn inference_exporter() -> Option<&'static Exporter> {
    INFERENCE_EXPORT
        .get_or_init(|| {
            let path = std::env::var_os("SYSTEM_INFERENCE_TELEMETRY_TOKEN_FILE")?;
            let sender = start_exporter(path);
            if sender.is_err() {
                tracing::warn!("Studio inference telemetry configuration unavailable");
            }
            sender.ok()
        })
        .as_ref()
}

pub(crate) fn export_system(body: Value) -> bool {
    exporter().is_some_and(|sender| sender.try_send(body).is_ok())
}

pub(crate) fn export_inference(body: Value) -> bool {
    inference_exporter().is_some_and(|sender| sender.try_send(body).is_ok())
}

fn start_exporter(path: OsString) -> anyhow::Result<Exporter> {
    let origin = std::env::var("OTEL_EXPORTER_OTLP_ENDPOINT")?;
    let url = url::Url::parse(&origin)?;
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "invalid telemetry origin"
    );
    let token = own::read_token_file(&path.to_string_lossy())?;
    let client = system_otlp_export::client_from_env()?;
    let endpoint = format!("{}/v1/traces", origin.trim_end_matches('/'));
    let send = system_otlp_export::spawn(client, endpoint, token, "studio");
    Ok(send)
}

pub async fn observe(request: Request, next: Next) -> Response {
    // Export requests cannot create further telemetry recursively.
    if request.uri().path().starts_with("/otlp/") {
        return next.run(request).await;
    }
    let exporter = exporter();
    let context = crate::system_mcp::telemetry::Trace::new("inbound", "http");
    context.inherit(request.headers());
    let (trace, span, parent) = context.context();
    let counted = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .is_some_and(|route| {
            let path = route.as_str();
            path.starts_with("/api/") && !path.split('/').any(|part| part == "telemetry")
        });
    let started = Instant::now();
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let method = request.method().as_str().to_string();
    let route = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "unmatched".into());
    let mut response = context.scope(next.run(request)).await;
    let elapsed = started.elapsed();
    own::count_request(response.status().is_server_error());
    if counted {
        crate::platform_telemetry::request(response.status(), elapsed);
    }
    // Standard browser timing separates Studio work from transport and rendering.
    if let Ok(value) = format!("studio;dur={:.2}", elapsed.as_secs_f64() * 1000.0).parse() {
        response.headers_mut().append("server-timing", value);
    }
    if let Ok(value) = format!("00-{trace}-{span}-01").parse() {
        response.headers_mut().insert("traceparent", value);
    }
    if let (Some(exporter), Some(own)) = (exporter, own::get()) {
        let body = json!({"resourceSpans":[{"resource":own::resource(&own.service),"scopeSpans":[{"scope":{"name":"system.studio"},"spans":[{"traceId":trace,"spanId":span,"parentSpanId":parent.unwrap_or_default(),"name":"studio.http.request","kind":2,"startTimeUnixNano":timestamp.to_string(),"endTimeUnixNano":(timestamp+elapsed.as_nanos()).to_string(),"attributes":[{"key":"http.request.method","value":{"stringValue":method}},{"key":"http.route","value":{"stringValue":route}},{"key":"http.response.status_code","value":{"intValue":response.status().as_u16().to_string()}}],"status":{"code":if response.status().is_server_error(){2}else{1}}}]}]}]});
        // A full queue drops the sample; the exporter counts and reports drops.
        let _ = exporter.try_send(body);
    }
    response
}

fn record_inference(
    name: &'static str,
    start: u128,
    attributes: Vec<(&str, String)>,
    failed: bool,
) {
    let Some(exporter) = inference_exporter() else {
        return;
    };
    let end = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let trace = Uuid::new_v4().simple().to_string();
    let span = Uuid::new_v4().simple().to_string();
    let attributes = attributes
        .into_iter()
        .map(|(key, value)| json!({"key":key,"value":{"stringValue":value}}))
        .collect::<Vec<_>>();
    let span = json!({"traceId":trace,"spanId":&span[..16],"name":name,"startTimeUnixNano":start.to_string(),"endTimeUnixNano":end.max(start).to_string(),"attributes":attributes,"status":{"code":if failed{2}else{1}}});
    let revision = crate::platform_telemetry::source_revision();
    // A full queue drops the sample; the exporter counts and reports drops.
    let _ = exporter.try_send(inference_request(revision.as_deref(), span));
}

/// The export of one span Studio itself records about a model call.
fn inference_request(revision: Option<&str>, span: Value) -> Value {
    json!({"resourceSpans":[{
        "resource": own::resource_at("studio", revision),
        "scopeSpans":[{"scope":{"name":"system.studio"},"spans":[span]}]
    }]})
}

pub(crate) fn model_call(row: &sqlx::postgres::PgRow, outcome: &str) {
    use sqlx::Row;
    let created: chrono::DateTime<chrono::Utc> = row.get("created_at");
    let mut attributes = vec![
        ("model.call_id", row.get::<Uuid, _>("call_id").to_string()),
        (
            "conversation.id",
            row.get::<Uuid, _>("conversation_id").to_string(),
        ),
        ("app.tenant_id", row.get::<String, _>("tenant_id")),
        (
            "app.organization_id",
            row.get::<Uuid, _>("org_id").to_string(),
        ),
        ("gen_ai.provider.name", row.get::<String, _>("provider")),
        ("gen_ai.request.model", row.get::<String, _>("model_id")),
        ("inference.outcome", outcome.into()),
    ];
    if let Some(claimed) = row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("claimed_at") {
        attributes.push((
            "model.admission.duration_ms",
            (claimed - created).num_milliseconds().to_string(),
        ));
    }
    record_inference(
        "gen_ai.authority.call",
        created.timestamp_nanos_opt().unwrap_or_default().max(0) as u128,
        attributes,
        outcome != "completed",
    );
}
const MAX_NATIVE_TELEMETRY_BATCH: usize = 64;

/// Accepts either a single span object (level 1+) or `{"spans": [...]}` (level 26+).
/// Rejects empty, oversized, or extra-keyed batch envelopes.
pub(super) fn unpack_spans(payload: Value) -> crate::error::AppResult<Vec<Value>> {
    use crate::error::AppError;
    if let Value::Object(mut map) = payload {
        if let Some(spans) = map.remove("spans") {
            if !map.is_empty() {
                return Err(AppError::Forbidden);
            }
            let Value::Array(spans) = spans else {
                return Err(AppError::Forbidden);
            };
            if spans.is_empty() || spans.len() > MAX_NATIVE_TELEMETRY_BATCH {
                return Err(AppError::Forbidden);
            }
            return Ok(spans);
        }
        return Ok(vec![Value::Object(map)]);
    }
    Err(AppError::Forbidden)
}

/// A signed native callback relays only fixed inference metadata, never guest credentials.
fn native_span(
    context: &crate::intelligence::TelemetryScope,
    session: &str,
    binding: Option<Uuid>,
    mut span: Value,
) -> crate::error::AppResult<Value> {
    use crate::error::AppError;
    let deny = || AppError::Forbidden;
    let hex = |key: &str, len: usize| {
        span[key]
            .as_str()
            .is_some_and(|s| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    if span["name"] != "gen_ai.client.inference" || !hex("traceId", 32) || !hex("spanId", 16) {
        return Err(deny());
    }
    let time = |key: &str| {
        span[key]
            .as_str()
            .and_then(|v| v.parse::<u128>().ok())
            .ok_or_else(deny)
    };
    let (start, end) = (time("startTimeUnixNano")?, time("endTimeUnixNano")?);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    if end < start
        || end - start > 3_600_000_000_000
        || end > now + 60_000_000_000
        || start < now.saturating_sub(86_400_000_000_000)
    {
        return Err(deny());
    }
    let attributes = span["attributes"]
        .as_array()
        .filter(|v| v.len() <= 40)
        .ok_or_else(deny)?;
    let mut accepted = Vec::new();
    for attr in attributes {
        let key = attr["key"].as_str().ok_or_else(deny)?;
        let value = &attr["value"];
        match key {
            "conversation.id"
            | "agent.session.id"
            | "agent.invocation.id"
            | "app.organization_id" => continue,
            "model.admission.duration_ms"
            | "model.upstream_headers.duration_ms"
            | "inference.max_chunk_gap_ms"
            | "inference.downstream_wait_ms"
            | "inference.first_byte_ms"
            | "inference.first_token_ms"
            | "inference.waiting_first_token_ms" => {
                let n = value["doubleValue"].as_f64().ok_or_else(deny)?;
                if !n.is_finite() || !(0.0..=3_600_000.0).contains(&n) {
                    return Err(deny());
                }
                accepted.push(json!({"key":key,"value":{"doubleValue":n}}));
            }
            "gen_ai.usage.input_tokens"
            | "gen_ai.usage.cache_read_tokens"
            | "gen_ai.usage.cache_write_tokens"
            | "gen_ai.usage.output_tokens"
            | "gen_ai.usage.reasoning_tokens" => {
                let n = value["intValue"]
                    .as_str()
                    .and_then(|v| v.parse::<u64>().ok())
                    .or_else(|| value["intValue"].as_u64())
                    .ok_or_else(deny)?;
                accepted.push(json!({"key":key,"value":{"intValue":n.to_string()}}));
            }
            "agent.role" => {
                let role = value["stringValue"].as_str().ok_or_else(deny)?;
                if !matches!(role, "discovery" | "delivery") {
                    return Err(deny());
                }
                accepted.push(json!({"key":key,"value":{"stringValue":role}}));
            }
            "gen_ai.provider.name"
            | "gen_ai.request.model"
            | "model.call_id"
            | "inference.outcome" => {
                let s = value["stringValue"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
                    .ok_or_else(deny)?;
                if key == "inference.outcome"
                    && !["completed", "failed", "cancelled", "incomplete"].contains(&s)
                {
                    return Err(deny());
                }
                accepted.push(json!({"key":key,"value":{"stringValue":s}}));
            }
            "gen_ai.prompt.static_prefix_hash" => {
                // A truncated digest of tool definitions and system prompt, never their text.
                let s = value["stringValue"]
                    .as_str()
                    .filter(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    .ok_or_else(deny)?;
                accepted.push(json!({"key":key,"value":{"stringValue":s}}));
            }
            _ => return Err(deny()),
        }
    }
    for (key, value) in [
        ("app.organization_id", Some(context.organization_id)),
        ("app.project_id", context.project_id),
        ("conversation.id", context.conversation_id),
    ] {
        if let Some(value) = value {
            accepted.push(json!({"key":key,"value":{"stringValue":value.to_string()}}));
        }
    }
    accepted.push(json!({"key":"agent.session.id","value":{"stringValue":session}}));
    if let Some(id) = binding {
        accepted.push(json!({"key":"service.instance.id","value":{"stringValue":id.to_string()}}));
    }
    span["attributes"] = json!(accepted);
    // Reconstruct the span so unrecognized fields cannot carry payloads into telemetry.
    let outcome = accepted_outcome(&span["attributes"]);
    let safe = json!({"name":"gen_ai.client.inference","traceId":span["traceId"],"spanId":span["spanId"],
        "kind":3,"startTimeUnixNano":start.to_string(),"endTimeUnixNano":end.to_string(),"attributes":span["attributes"],
        "status":{"code":if outcome == "completed" { 1 } else { 2 }}});
    Ok(safe)
}

fn accepted_outcome(attributes: &Value) -> &str {
    attributes
        .as_array()
        .and_then(|attrs| attrs.iter().find(|a| a["key"] == "inference.outcome"))
        .and_then(|a| a["value"]["stringValue"].as_str())
        .unwrap_or("unknown")
}

/// The batch's inference spans, each stamped with the caller's own scope, or a refusal for
/// the whole batch. Meters and exports nothing.
fn inference_spans(
    context: &crate::intelligence::TelemetryScope,
    session: &str,
    binding: Option<Uuid>,
    payload: Value,
) -> crate::error::AppResult<Vec<Value>> {
    unpack_spans(payload)?
        .into_iter()
        .map(|span| native_span(context, session, binding, span))
        .collect()
}

pub(crate) fn native_inference(
    context: &crate::intelligence::TelemetryScope,
    session: &str,
    binding: Option<Uuid>,
    payload: Value,
) -> crate::error::AppResult<()> {
    let safe_spans = inference_spans(context, session, binding, payload)?;
    for safe in &safe_spans {
        crate::model_access::sessions::usage(safe);
    }
    let Some(exporter) = inference_exporter() else {
        return Err(crate::error::AppError::Unavailable(
            "Inference telemetry export is unavailable.".into(),
        ));
    };
    if exporter.try_send(json!({"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"system-agent"}}]},"scopeSpans":[{"scope":{"name":"system.native.inference"},"spans":safe_spans}]}]})).is_err() {
        tracing::warn!("Studio native telemetry queue full");
        return Err(crate::error::AppError::Unavailable("Inference telemetry export is busy.".into()));
    }
    Ok(())
}

/// One attribute of a span the model broker relays: the accepted copy, `None` for an
/// attribute Studio sets itself from the permit, or a refusal for anything else. The
/// provider's generation id is copied only in a plain form; another form is left out.
fn broker_attribute(key: &str, value: &Value) -> crate::error::AppResult<Option<Value>> {
    use crate::error::AppError;
    Ok(match key {
        "model.admission.duration_ms"
        | "model.credentials.duration_ms"
        | "model.configuration.duration_ms"
        | "model.upstream_headers.duration_ms"
        | "inference.first_byte_ms"
        | "inference.first_token_ms"
        | "inference.waiting_first_token_ms"
        | "inference.max_chunk_gap_ms"
        | "inference.downstream_wait_ms"
        | "inference.output_bytes"
        | "gen_ai.usage.input_tokens"
        | "gen_ai.usage.output_tokens"
        | "gen_ai.usage.cache_read_tokens"
        | "gen_ai.usage.cache_write_tokens"
        | "gen_ai.usage.reasoning_tokens"
        | "gen_ai.usage.cost_usd"
        | "http.response.status_code"
        | "http.response.retry_after_ms" => {
            let number = value["doubleValue"]
                .as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .ok_or(AppError::Forbidden)?;
            Some(json!({"key":key,"value":{"doubleValue":number}}))
        }
        "inference.outcome" => {
            let outcome = value["stringValue"].as_str().ok_or(AppError::Forbidden)?;
            if !matches!(
                outcome,
                "completed" | "failed" | "cancelled" | "timed_out" | "unknown" | "rejected"
            ) {
                return Err(AppError::Forbidden);
            }
            Some(json!({"key":key,"value":{"stringValue":outcome}}))
        }
        "error.type" => {
            let code = value["stringValue"].as_str().ok_or(AppError::Forbidden)?;
            if !matches!(
                code,
                "provider_error"
                    | "incomplete_stream"
                    | "timeout"
                    | "upstream_outcome_unknown"
                    | "upstream_unavailable"
                    | "invalid_stream"
                    | "stream_decode"
                    | "output_budget_exceeded"
                    | "authorization"
                    | "billing_rejected"
                    | "billing_unavailable"
                    | "provider_rate_limited"
            ) {
                return Err(AppError::Forbidden);
            }
            Some(json!({"key":key,"value":{"stringValue":code}}))
        }
        // These are authenticated below, rather than copied from a shared process.
        "app.tenant_id"
        | "app.organization_id"
        | "conversation.id"
        | "model.call_id"
        | "model.connection_id"
        | "agent.session.id"
        | "agent.invocation.id"
        | "gen_ai.provider.name"
        | "gen_ai.request.model" => None,
        "gen_ai.response.id" => value["stringValue"]
            .as_str()
            .filter(|id| {
                (1..=128).contains(&id.len())
                    && id.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')
                    })
            })
            .map(|id| json!({"key":key,"value":{"stringValue":id}})),
        _ => return Err(AppError::Forbidden),
    })
}

/// The broker uses its existing lease authority. Ownership is taken from the
/// committed call, so its shared process never selects a tenant's OTLP token.
pub(crate) fn broker_inference(
    row: &sqlx::postgres::PgRow,
    spans: &[Value],
) -> crate::error::AppResult<bool> {
    use crate::error::AppError;
    use sqlx::Row;
    if spans.is_empty() || spans.len() > 33 {
        return Err(AppError::Forbidden);
    }
    let mut accepted = Vec::with_capacity(spans.len());
    for span in spans {
        let name = span["name"].as_str().ok_or(AppError::Forbidden)?;
        if !matches!(
            name,
            "gen_ai.client.inference"
                | "model.admission"
                | "model.credentials"
                | "model.configuration"
                | "model.upstream_headers"
        ) {
            return Err(AppError::Forbidden);
        }
        let hex = |key: &str, length| {
            span[key]
                .as_str()
                .is_some_and(|s| s.len() == length && s.bytes().all(|b| b.is_ascii_hexdigit()))
        };
        if !hex("traceId", 32) || !hex("spanId", 16) {
            return Err(AppError::Forbidden);
        }
        let nanos = |key: &str| {
            span[key]
                .as_str()
                .and_then(|s| s.parse::<u128>().ok())
                .ok_or(AppError::Forbidden)
        };
        let start = nanos("startTimeUnixNano")?;
        let end = nanos("endTimeUnixNano")?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        if end < start
            || end - start > 3_600_000_000_000
            || end > now + 60_000_000_000
            || start < now.saturating_sub(86_400_000_000_000)
        {
            return Err(AppError::Forbidden);
        }
        let mut attributes = Vec::new();
        for attr in span["attributes"].as_array().into_iter().flatten() {
            let key = attr["key"].as_str().ok_or(AppError::Forbidden)?;
            if let Some(accepted) = broker_attribute(key, &attr["value"])? {
                attributes.push(accepted);
            }
        }
        for (key, value) in [
            ("app.tenant_id", row.get::<String, _>("tenant_id")),
            (
                "app.organization_id",
                row.get::<Uuid, _>("org_id").to_string(),
            ),
            (
                "conversation.id",
                row.get::<Uuid, _>("conversation_id").to_string(),
            ),
            ("model.call_id", row.get::<Uuid, _>("call_id").to_string()),
            ("agent.session.id", row.get::<String, _>("session_id")),
            ("gen_ai.provider.name", row.get::<String, _>("provider")),
            ("gen_ai.request.model", row.get::<String, _>("model_id")),
        ] {
            attributes.push(json!({"key":key,"value":{"stringValue":value}}));
        }
        let outcome = accepted_outcome(&json!(attributes)).to_owned();
        if name == "gen_ai.client.inference" {
            let code = attributes
                .iter()
                .find(|a| a["key"] == "error.type")
                .and_then(|a| a["value"]["stringValue"].as_str())
                .unwrap_or("");
            // Committed settlement owns the operation count. Retried telemetry
            // delivery must not count the same model call a second time.
            if !code.is_empty() {
                crate::platform_telemetry::record_error(
                    "inference",
                    "model_call",
                    code,
                    code,
                    &format!("Model broker reported {code}"),
                    span["traceId"].as_str(),
                );
            }
        }
        let mut safe = json!({"name":name,"traceId":span["traceId"],"spanId":span["spanId"],
            "kind":3,"startTimeUnixNano":start.to_string(),"endTimeUnixNano":end.to_string(),"attributes":attributes,
            "status":{"code":if outcome == "completed" { 1 } else if name == "gen_ai.client.inference" { 2 } else { 0 }}});
        if hex("parentSpanId", 16) {
            safe["parentSpanId"] = span["parentSpanId"].clone();
        }
        accepted.push(safe);
    }
    Ok(inference_exporter().is_some_and(|sender| {
        sender
            .try_send(json!({"resourceSpans":[{
        "resource":{"attributes":[{"key":"service.name","value":{"stringValue":"model-broker"}}]},
        "scopeSpans":[{"scope":{"name":"system.model-broker"},"spans":accepted}]}]}))
            .is_ok()
    }))
}

#[cfg(test)]
mod native_tests {
    use super::*;

    #[tokio::test]
    async fn http_requests_keep_the_callers_trace_and_scope_application_work() {
        use tower::ServiceExt;
        let app = axum::Router::new()
            .route(
                "/version",
                axum::routing::get(|| async {
                    axum::Json(crate::system_mcp::telemetry::current_context())
                }),
            )
            .layer(axum::middleware::from_fn(observe));
        let response = app
            .oneshot(
                axum::http::Request::get("/version")
                    .header(
                        "traceparent",
                        "00-0123456789abcdef0123456789abcdef-0123456789abcdef-01",
                    )
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let returned = response.headers()["traceparent"]
            .to_str()
            .unwrap()
            .to_owned();
        let fields: Vec<_> = returned.split('-').collect();
        assert_eq!(fields[1], "0123456789abcdef0123456789abcdef");
        assert_ne!(fields[2], "0123456789abcdef");
        let bytes = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body[0], fields[1]);
        assert_eq!(body[1], fields[2]);
    }

    /// The layers in the router's order. Studio gives a request without a trace header one of
    /// its own, whose parent span nobody ever sends.
    #[tokio::test]
    async fn only_a_header_the_caller_sent_names_a_parent_span() {
        use crate::system_mcp::telemetry::{Trace, observe as observe_mcp};
        use axum::{Json, Router, middleware::from_fn, routing::get};
        use tower::ServiceExt;
        let context = || async {
            let request = studio_core::onboarding::current().unwrap();
            Json((Trace::current().unwrap().context(), request.trace_id))
        };
        let app = Router::new()
            .route("/mcp", get(context))
            .route_layer(from_fn(observe_mcp))
            .route("/version", get(context))
            .layer(from_fn(observe))
            .layer(from_fn(studio_core::onboarding::middleware));
        let ask = async |path: &str, header: Option<&str>| {
            let mut request = axum::http::Request::get(path);
            if let Some(header) = header {
                request = request.header("traceparent", header);
            }
            let request = request.body(axum::body::Body::empty()).unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            let returned = response.headers()["traceparent"].to_str().unwrap();
            let http_span = returned.split('-').nth(2).unwrap().to_owned();
            let bytes = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            type Context = ((String, String, Option<String>), String);
            let ((trace, _, parent), logged) = serde_json::from_slice::<Context>(&bytes).unwrap();
            (trace, logged, parent, http_span)
        };

        let (trace, logged, parent, _) = ask("/version", None).await;
        assert_eq!(trace, logged, "the span keeps the trace ID the logs use");
        assert_eq!(parent, None, "a header Studio made names no parent");
        let (trace, logged, parent, http_span) = ask("/mcp", None).await;
        assert_eq!(trace, logged);
        assert_eq!(parent, Some(http_span), "MCP work belongs to its request");

        let (sent, span) = ("0123456789abcdef".repeat(2), "0123456789abcdef");
        let header = format!("00-{sent}-{span}-01");
        for path in ["/version", "/mcp"] {
            let (trace, _, parent, _) = ask(path, Some(&header)).await;
            assert_eq!((trace.as_str(), parent.as_deref()), (&*sent, Some(span)));
        }
    }

    #[tokio::test]
    async fn malformed_http_trace_context_starts_a_fresh_trace() {
        use tower::ServiceExt;
        for parent in [
            "00-00000000000000000000000000000000-0123456789abcdef-01",
            "00-0123456789abcdef0123456789abcdef-0000000000000000-01",
            "00-0123456789abcdef0123456789abcdef-0123456789abcdef-zz",
            "untrusted-header",
        ] {
            let app = axum::Router::new()
                .route("/", axum::routing::get(|| async { "ok" }))
                .layer(axum::middleware::from_fn(observe));
            let response = app
                .oneshot(
                    axum::http::Request::get("/")
                        .header("traceparent", parent)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let fields: Vec<_> = response.headers()["traceparent"]
                .to_str()
                .unwrap()
                .split('-')
                .collect();
            assert_ne!(fields[1], "0123456789abcdef0123456789abcdef");
            assert_ne!(fields[1], "00000000000000000000000000000000");
            assert_eq!(fields[1].len(), 32);
            assert_eq!(fields[2].len(), 16);
        }
    }

    #[tokio::test]
    async fn duplicate_traceparents_are_ignored_by_http_and_mcp() {
        use tower::ServiceExt;
        let parent = "00-0123456789abcdef0123456789abcdef-0123456789abcdef-01";
        for duplicate in [
            parent,
            "00-fedcba9876543210fedcba9876543210-fedcba9876543210-01",
        ] {
            let app = axum::Router::new()
                .route(
                    "/version",
                    axum::routing::get(|| async {
                        axum::Json(crate::system_mcp::telemetry::current_context())
                    }),
                )
                .layer(axum::middleware::from_fn(
                    crate::system_mcp::telemetry::observe,
                ))
                .layer(axum::middleware::from_fn(observe));
            let response = app
                .oneshot(
                    axum::http::Request::get("/version")
                        .header("traceparent", parent)
                        .header("traceparent", duplicate)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let returned = response.headers()["traceparent"]
                .to_str()
                .unwrap()
                .to_owned();
            let trace = returned.split('-').nth(1).unwrap();
            assert_ne!(trace, "0123456789abcdef0123456789abcdef");
            assert_ne!(trace, "fedcba9876543210fedcba9876543210");
            let body = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            let context: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(context[0], trace);
        }
    }

    #[tokio::test]
    async fn http_timing_is_available_without_an_exporter() {
        use tower::ServiceExt;
        let app = axum::Router::new()
            .route("/", axum::routing::get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(observe));
        let response = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let timing = response.headers()["server-timing"].to_str().unwrap();
        let duration: f64 = timing.strip_prefix("studio;dur=").unwrap().parse().unwrap();
        assert!(duration.is_finite() && duration >= 0.0);
    }

    #[test]
    fn native_telemetry_replaces_claimed_identity_and_rejects_payloads() {
        let org = Uuid::new_v4();
        let project = Uuid::new_v4();
        let conversation = Uuid::new_v4();
        let context = crate::intelligence::TelemetryScope {
            organization_id: org,
            conversation_id: Some(conversation),
            project_id: Some(project),
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let mut input = json!({"name":"gen_ai.client.inference","traceId":"a".repeat(32),"spanId":"b".repeat(16),
            "startTimeUnixNano":(now-1_000_000).to_string(),"endTimeUnixNano":now.to_string(),
            "attributes":[{"key":"conversation.id","value":{"stringValue":"forged"}},
            {"key":"inference.first_token_ms","value":{"doubleValue":1.0}}],"private":"never export"});
        let safe = native_span(&context, "session", None, input.clone()).unwrap();
        let encoded = safe.to_string();
        assert!(
            encoded.contains(&conversation.to_string()) && encoded.contains(&project.to_string())
        );
        assert!(!encoded.contains("forged") && !encoded.contains("never export"));
        input["attributes"] = json!([{"key":"gen_ai.prompt.static_prefix_hash","value":{"stringValue":"0123456789abcdef"}}]);
        assert!(
            native_span(&context, "session", None, input.clone())
                .unwrap()
                .to_string()
                .contains("0123456789abcdef")
        );
        input["attributes"] = json!([{"key":"gen_ai.prompt.static_prefix_hash","value":{"stringValue":"system prompt text"}}]);
        assert!(native_span(&context, "session", None, input.clone()).is_err());
        input["attributes"] = json!([{"key":"prompt","value":{"stringValue":"x"}}]);
        assert!(native_span(&context, "session", None, input.clone()).is_err());
        input["attributes"] =
            json!([{"key":"inference.first_token_ms","value":{"doubleValue":-1}}]);
        assert!(native_span(&context, "session", None, input).is_err());
    }

    #[test]
    fn unpack_spans_accepts_single_and_bounded_batch_and_rejects_invalid() {
        let single = json!({"name": "span"});
        assert_eq!(unpack_spans(single.clone()).unwrap(), vec![single.clone()]);

        let batch = json!({"spans": [single.clone(), single.clone()]});
        assert_eq!(unpack_spans(batch).unwrap().len(), 2);

        assert!(unpack_spans(json!({"spans": []})).is_err());
        assert!(unpack_spans(json!({"spans": [single.clone()], "extra": true})).is_err());
        assert!(unpack_spans(json!({"spans": "not-an-array"})).is_err());
        let oversized: Vec<Value> = (0..=MAX_NATIVE_TELEMETRY_BATCH)
            .map(|_| single.clone())
            .collect();
        assert!(unpack_spans(json!({"spans": oversized})).is_err());
    }

    #[test]
    fn broker_spans_keep_the_generation_id_retry_wait_and_rate_limit_code() {
        // The broker has sent these since it began logging each call's generation id; Studio
        // refused the whole sample for them, so every relayed sample was dropped.
        let string = |v: &str| json!({ "stringValue": v });
        let number = |v: f64| json!({ "doubleValue": v });
        assert_eq!(
            broker_attribute(
                "gen_ai.response.id",
                &string("gen-1796767474-YalkjR6hoEXiQ2sjgMu0")
            )
            .unwrap(),
            Some(
                json!({"key":"gen_ai.response.id","value":{"stringValue":"gen-1796767474-YalkjR6hoEXiQ2sjgMu0"}})
            )
        );
        assert_eq!(
            broker_attribute("http.response.retry_after_ms", &number(3000.0)).unwrap(),
            Some(json!({"key":"http.response.retry_after_ms","value":{"doubleValue":3000.0}}))
        );
        assert_eq!(
            broker_attribute("model.configuration.duration_ms", &number(42.0)).unwrap(),
            Some(json!({"key":"model.configuration.duration_ms","value":{"doubleValue":42.0}}))
        );
        assert!(
            broker_attribute("error.type", &string("provider_rate_limited"))
                .unwrap()
                .is_some()
        );
        // An id in another form is left out rather than refusing the sample.
        for odd in ["", "has space", "line\nbreak", &"x".repeat(129)] {
            assert_eq!(
                broker_attribute("gen_ai.response.id", &string(odd)).unwrap(),
                None
            );
        }
        assert_eq!(
            broker_attribute("gen_ai.response.id", &number(1.0)).unwrap(),
            None
        );
        // Everything else stays as strict as before.
        assert!(broker_attribute("http.response.retry_after_ms", &number(-1.0)).is_err());
        assert!(broker_attribute("error.type", &string("anything_else")).is_err());
        assert!(broker_attribute("gen_ai.input.messages", &string("hello")).is_err());
        assert_eq!(
            broker_attribute("model.call_id", &string("claimed")).unwrap(),
            None
        );
    }
}
