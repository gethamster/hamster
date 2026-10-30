//! System MCP on Studio's public origin. Studio forwards `/mcp` to the System agent (the
//! MCP front door) over the installation's private network and answers OAuth discovery
//! itself, as the issuer at the same origin. The System agent authenticates every call.
use crate::{
    AppState,
    error::{AppError, AppResult},
    integrations::clients,
};
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::json;
use std::{sync::OnceLock, time::Duration};

pub const METADATA_PATH: &str = "/.well-known/oauth-protected-resource/mcp";
const SCOPE: &str = "system:access";
/// The headers the MCP Streamable HTTP transport needs; no others cross Studio.
const REQUEST_HEADERS: [&str; 6] = [
    "authorization",
    "content-type",
    "accept",
    "mcp-session-id",
    "mcp-protocol-version",
    "last-event-id",
];
const RESPONSE_HEADERS: [&str; 3] = ["content-type", "mcp-session-id", "cache-control"];

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/mcp", get(forward).post(forward).delete(forward))
        .route(METADATA_PATH, get(metadata))
}

/// Streaming responses stay open as long as the System agent keeps them open.
fn client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .build()
            .expect("System MCP client")
    })
}

fn upstream() -> AppResult<url::Url> {
    let base = studio_core::env::var("STUDIO_SYSTEM_AGENT_URL")
        .map_err(|_| AppError::Unavailable("System MCP is not configured.".into()))?;
    let base = clients::base(&base)?;
    // A containerized Studio reaches the host's System agent through its mapped address.
    let base = clients::retained_transport::configured()?
        .remove(base.as_str())
        .unwrap_or(base);
    base.join("mcp")
        .map_err(|_| AppError::Unavailable("System MCP is not configured.".into()))
}

/// RFC 9728 discovery: where an MCP client learns which authorization server to use.
fn challenge(public_origin: &str, invalid_token: bool) -> String {
    let origin = public_origin.trim_end_matches('/');
    let error = if invalid_token {
        ", error=\"invalid_token\""
    } else {
        ""
    };
    format!("Bearer resource_metadata=\"{origin}{METADATA_PATH}\", scope=\"{SCOPE}\"{error}")
}

async fn forward(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Response> {
    if state.config.agent_mcp_url.is_none() {
        return Err(AppError::NotFound);
    }
    // The System agent checks the request scheme; this hop is private.
    let mut request = client()
        .request(method, upstream()?)
        .header("x-forwarded-proto", "https")
        .body(body);
    for name in REQUEST_HEADERS {
        if let Some(value) = headers.get(name) {
            request = request.header(name, value);
        }
    }
    let upstream = request.send().await.map_err(|error| {
        tracing::warn!(%error, "System MCP forward failed");
        AppError::Unavailable("System MCP is unavailable.".into())
    })?;
    let status = upstream.status();
    let mut response = Response::builder().status(status);
    for name in RESPONSE_HEADERS {
        for value in upstream.headers().get_all(name) {
            response = response.header(name, value);
        }
    }
    if status == StatusCode::UNAUTHORIZED {
        let invalid = upstream
            .headers()
            .get(header::WWW_AUTHENTICATE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.contains("invalid_token"));
        response = response.header(
            header::WWW_AUTHENTICATE,
            challenge(&state.config.public_origin, invalid),
        );
    }
    response
        .body(Body::from_stream(upstream.bytes_stream()))
        .map_err(|error| AppError::Internal(error.into()))
}

async fn metadata(State(state): State<AppState>) -> AppResult<Response> {
    let resource = state
        .config
        .agent_mcp_url
        .as_ref()
        .ok_or(AppError::NotFound)?;
    let mut response = Json(json!({
        "resource": resource,
        "authorization_servers": [state.config.public_origin.trim_end_matches('/')],
        "scopes_supported": [SCOPE],
    }))
    .into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenge_points_clients_at_the_origin_metadata() {
        assert_eq!(
            challenge("https://acme.tryhamster.dev/", false),
            "Bearer resource_metadata=\"https://acme.tryhamster.dev/.well-known/oauth-protected-resource/mcp\", scope=\"system:access\""
        );
        assert!(
            challenge("https://acme.tryhamster.dev", true).ends_with("error=\"invalid_token\"")
        );
    }
}
