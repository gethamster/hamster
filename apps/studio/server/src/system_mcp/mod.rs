//! System MCP on Studio's public origin. Studio answers `/mcp` itself through the official
//! `rmcp` SDK's Streamable HTTP service: each request is authenticated with the member's
//! agent token here, and each tool runs its Studio operation in-process under that grant.
//! Studio is also the OAuth issuer at the same origin.
use crate::{
    AppState,
    agent_access::{self, Grant, OperationGuard},
    error::AppError,
};
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use serde_json::json;
use std::sync::Arc;

/// Who decides a proposal, as the `update` tool's description, the knowledge refusal and the
/// capture ask say it. The ontology says it in the same words (`tools::tests` checks).
macro_rules! people_decide {
    () => {
        "A person's accept, reject or retire decision on a knowledge document is recorded with update knowledge/<documentId>/decision?key=<key>&revision=<revision> and the decision as body: it runs under their own approve permission and adapts to the document's standing"
    };
}

mod access;
mod capabilities;
pub(crate) mod decision_documents;
mod delivery;
/// `update delivery` as an agent's call runs it, without the MCP transport.
#[cfg(test)]
pub(crate) async fn delivery_execute_for_tests(
    state: &crate::AppState,
    grant: &crate::agent_access::Grant,
    args: &serde_json::Value,
) -> crate::error::AppResult<serde_json::Value> {
    delivery::execute(state, grant, delivery::SAVE, args).await
}
mod connect_setup;
pub mod events;
pub(crate) mod feedback;
pub(crate) mod hosted_feedback;
pub(crate) mod links;
pub(crate) mod mcp_apps;
mod media;
mod media_reads;
mod models;
mod overview;
mod people;
mod prompts;
mod server;
pub(crate) mod setup;
pub(crate) mod signals;
pub(crate) mod source;
mod source_export;
pub(crate) mod telemetry;
mod tools;
mod variables;
pub(crate) use mcp_apps::DECIDE_ON_REQUEST_AUDIT;
#[cfg(test)]
pub(crate) use tools::THREAD_LIST_UNTRUSTED;
pub(crate) use tools::{FORBIDDEN_RECOVERY, change_operation, project_path};

pub const METADATA_PATH: &str = "/.well-known/oauth-protected-resource/mcp";
const ROOT_METADATA_PATH: &str = "/.well-known/oauth-protected-resource";
const SCOPE: &str = "system:access";
/// Room for `create media`'s inline fallback: one 1 MiB image as base64 (about 1.4 MB) and
/// its call.
const BODY_MAX_BYTES: usize = 1536 * 1024;

/// The caller's verified grant for one HTTP request, and its revocation guard until a tool
/// takes it. Nothing outlives the request: every request authenticates again.
#[derive(Clone)]
struct Access {
    grant: Grant,
    guard: Arc<tokio::sync::Mutex<Option<OperationGuard>>>,
}

pub fn router(state: AppState) -> Router<AppState> {
    let assets = mcp_apps::assets(&state.config.web_dir);
    Router::new()
        .route_service("/mcp", service(state.clone()))
        // Inside authentication: only verified requests are buffered for the rewrite.
        .route_layer(middleware::from_fn(capabilities::rewrite_results))
        .route_layer(middleware::from_fn_with_state(state, authorize))
        .route_layer(middleware::from_fn(telemetry::observe))
        .route(METADATA_PATH, get(metadata))
        // RFC 9728 places `/mcp`'s metadata at METADATA_PATH; some clients probe the root.
        .route(ROOT_METADATA_PATH, get(metadata))
        // The MCP Apps view's static files; a missing one is a 404, never the web app.
        .merge(assets)
}

/// No server sessions: every tool is one request, answered as JSON unless a handler streams
/// notifications first. 2026-07-28 requests are stateless by definition; older ones are
/// served the same way, so any Studio replica can answer any request.
fn service(state: AppState) -> StreamableHttpService<server::SystemMcp, NeverSessionManager> {
    StreamableHttpService::new(
        move || {
            Ok(server::SystemMcp {
                state: state.clone(),
            })
        },
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_max_request_body_bytes(BODY_MAX_BYTES)
            // Ingress and proxies rewrite Host; DNS rebinding is refused by Origin in `authorize`.
            .disable_allowed_hosts(),
    )
}

/// RFC 9728 discovery: where an MCP client learns which authorization server to use.
fn challenge(public_origin: &str, invalid_token: bool) -> String {
    let origin = public_origin.trim_end_matches('/');
    let error = if invalid_token {
        ", error=\"invalid_token\", error_description=\"The sign-in is not valid or has expired. A connection lasts 30 days and does not renew. Sign in to this server again.\""
    } else {
        ""
    };
    format!("Bearer resource_metadata=\"{origin}{METADATA_PATH}\", scope=\"{SCOPE}\"{error}")
}

/// Refuse foreign browser origins, then resolve the bearer token for this request. Other
/// methods reach the SDK, which answers 405: there is no stream or session to open.
async fn authorize(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    if request.method() != Method::POST {
        return next.run(request).await;
    }
    if !origin_allowed(&state.config.public_origin, request.headers()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error": "Origin not allowed."})),
        )
            .into_response();
    }
    let started = std::time::Instant::now();
    let authenticated = authenticate(&state, request.headers()).await;
    if let Some(trace) = telemetry::Trace::current() {
        trace.duration("mcp.authentication.duration_ms", started.elapsed());
    }
    let (grant, guard) = match authenticated {
        Ok(access) => access,
        Err(response) => return *response,
    };
    studio_core::onboarding::record_actor(Some(grant.actor_id), Some(grant.org_id));
    if let Some(trace) = telemetry::Trace::current() {
        trace.attribute("app.organization_id", json!(grant.org_id.to_string()));
        trace.attribute("app.project_id", json!(grant.project_id.to_string()));
        trace.attribute("mcp.connection.id", json!(grant.id.to_string()));
        let linked = studio_core::onboarding::lookup_oauth_grant(grant.id);
        trace.set_grant_context(
            grant.actor_id,
            grant.org_id,
            grant.project_id,
            &grant.client_id,
            linked.as_ref().map(|l| l.client_name.clone()),
            linked.map(|l| l.onboarding_session_id),
        );
    }
    request.extensions_mut().insert(Access {
        grant,
        guard: Arc::new(tokio::sync::Mutex::new(Some(guard))),
    });
    next.run(request).await
}

/// Non-browser clients send no Origin; a browser may only call from Studio's own origin.
fn origin_allowed(public_origin: &str, headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let actual = origin
        .to_str()
        .ok()
        .and_then(|origin| url::Url::parse(origin).ok())
        .map(|url| url.origin());
    let expected = url::Url::parse(public_origin).ok().map(|url| url.origin());
    actual.is_some() && actual == expected
}

async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(Grant, OperationGuard), Box<Response>> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let token = match (values.next(), values.next()) {
        (Some(value), None) => value
            .to_str()
            .ok()
            .and_then(|value| value.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token.trim())
            .filter(|token| !token.is_empty()),
        _ => None,
    };
    let Some(token) = token else {
        return Err(Box::new(unauthorized(state, false)));
    };
    agent_access::authenticate_token(state, token)
        .await
        .map_err(|error| {
            Box::new(match error {
                AppError::Unauthorized => unauthorized(state, true),
                error => error.into_response(),
            })
        })
}

fn unauthorized(state: &AppState, invalid_token: bool) -> Response {
    let mut response = AppError::Unauthorized.into_response();
    if let Ok(value) = HeaderValue::from_str(&challenge(&state.config.public_origin, invalid_token))
    {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
    response
}

async fn metadata(State(state): State<AppState>) -> Response {
    let mut response = Json(json!({
        "resource": state.config.agent_mcp_url(),
        "authorization_servers": [state.config.origin()],
        "scopes_supported": [SCOPE],
    }))
    .into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests;
