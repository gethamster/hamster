//! Serve Our Git under `/git/` from Studio itself: authorize each request with the
//! same checks the edge subrequest used, then stream it to the Git service on loopback.
use super::*;
use axum::{body::Body, extract::Request};

/// Request headers the Git service needs. Everything else stays in Studio.
const REQUEST_HEADERS: [header::HeaderName; 8] = [
    header::AUTHORIZATION,
    header::COOKIE,
    header::CONTENT_TYPE,
    header::CONTENT_ENCODING,
    header::CONTENT_LENGTH,
    header::ACCEPT,
    header::ACCEPT_ENCODING,
    header::HOST,
];
const RESPONSE_HEADERS: [header::HeaderName; 7] = [
    header::CONTENT_TYPE,
    header::CONTENT_ENCODING,
    header::CONTENT_LENGTH,
    header::CACHE_CONTROL,
    header::WWW_AUTHENTICATE,
    header::ETAG,
    header::LAST_MODIFIED,
];

pub(super) async fn serve(State(state): State<AppState>, request: Request) -> Response {
    // An installation without Our Git has no Git routes.
    if std::env::var_os("STUDIO_GIT_AUTH_URL").is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let result = match Config::from_env() {
        Ok(config) => serve_request(&state, request, &config, None).await,
        Err(status) => Err(status),
    };
    result.unwrap_or_else(refusal)
}

/// Git asks for a credential only after a 401 that names a scheme.
fn refusal(status: StatusCode) -> Response {
    let mut response = status.into_response();
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static(r#"Basic realm="Git", charset="UTF-8""#),
        );
    }
    response
}

async fn serve_request(
    state: &AppState,
    request: Request,
    config: &Config,
    identity: Option<&ZitadelClient>,
) -> Result<Response, StatusCode> {
    let address = studio_core::http::client_address(&request).map(|ip| ip.to_string());
    let address = address.as_deref();
    let (parts, body) = request.into_parts();
    let original = parts
        .uri
        .path_and_query()
        .map(|value| value.as_str())
        .ok_or(StatusCode::FORBIDDEN)?;
    // The checks read the request line from these two headers. Set them from the
    // request itself, so a caller cannot name a different path than the one it sent.
    let mut headers = parts.headers;
    headers.insert(
        "x-original-uri",
        HeaderValue::from_str(original).map_err(|_| StatusCode::FORBIDDEN)?,
    );
    headers.insert(
        "x-original-method",
        HeaderValue::from_str(parts.method.as_str()).map_err(|_| StatusCode::FORBIDDEN)?,
    );
    if target(&headers)?.access == Access::Receive {
        return receive::receive_request(state, &headers, body, config, identity, address).await;
    }
    let headers = authorize_request(state, &headers, config, identity, address).await?;
    let url = upstream(config, original)?;
    let mut upstream = streaming_transport()?.request(parts.method.clone(), url);
    // A read sends no body, so it must not announce one.
    let has_body = !matches!(parts.method, Method::GET | Method::HEAD);
    for name in REQUEST_HEADERS {
        let describes_body = [
            header::CONTENT_TYPE,
            header::CONTENT_ENCODING,
            header::CONTENT_LENGTH,
        ]
        .contains(&name);
        if !has_body && describes_body {
            continue;
        }
        if let Some(value) = headers.get(&name) {
            upstream = upstream.header(name, value);
        }
    }
    if let Some(value) = headers.get("git-protocol") {
        upstream = upstream.header("git-protocol", value);
    }
    let https = std::env::var("STUDIO_PUBLIC_ORIGIN").is_ok_and(|v| v.starts_with("https://"));
    upstream = upstream.header("x-forwarded-proto", if https { "https" } else { "http" });
    if has_body {
        upstream = upstream.body(reqwest::Body::wrap_stream(body.into_data_stream()));
    }
    let upstream = upstream
        .send()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let status = upstream.status();
    let response_headers = upstream.headers().clone();
    let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
    *response.status_mut() = status;
    for name in RESPONSE_HEADERS {
        if let Some(value) = response_headers.get(&name) {
            response.headers_mut().insert(name, value.clone());
        }
    }
    Ok(response)
}

/// The Git service URL for a request line `target` accepted: the same path and query,
/// byte for byte, without the `/git` prefix.
fn upstream(config: &Config, original: &str) -> Result<url::Url, StatusCode> {
    let rest = original.strip_prefix("/git").ok_or(StatusCode::FORBIDDEN)?;
    let rest = if rest.is_empty() || rest.starts_with('?') {
        format!("/{rest}")
    } else {
        rest.to_owned()
    };
    let origin = config.auth_url.origin().ascii_serialization();
    let url = url::Url::parse(&format!("{origin}{rest}")).map_err(|_| StatusCode::FORBIDDEN)?;
    // Refuse anything the URL parser would rewrite: what is sent must be what was checked.
    let sent = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_owned(),
    };
    if sent != rest {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(url)
}

#[cfg(test)]
#[path = "public_tests.rs"]
mod tests;
