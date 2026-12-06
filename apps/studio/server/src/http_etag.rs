//! Shared viewer-scoped weak ETag (`W/"<sha256>"`) and RFC 9110 §13.1.2 `If-None-Match`
//! (`304 Not Modified`) helpers for Studio HTTP JSON endpoints.
use crate::error::AppResult;
use axum::{
    Json,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// RFC 9110 §13.1.2 weak comparison for `If-None-Match`.
pub(crate) fn etag_matches(if_none_match: &str, current: &str) -> bool {
    fn strip_weak(tag: &str) -> &str {
        let trimmed = tag.trim();
        trimmed.strip_prefix("W/").unwrap_or(trimmed)
    }
    let current_opaque = strip_weak(current);
    if_none_match.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == "*" || strip_weak(candidate) == current_opaque
    })
}

/// Computes a per-viewer weak ETag (`W/"<sha256>"`) from `viewer_id` and pre-serialized JSON bytes.
pub(crate) fn viewer_etag_bytes(viewer_id: Uuid, bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(viewer_id.as_bytes());
    hasher.update(bytes);
    format!("W/\"{:x}\"", hasher.finalize())
}

/// Serializes `body` to JSON bytes and computes its per-viewer weak ETag.
pub(crate) fn serialize_and_etag<T: Serialize>(
    viewer_id: Uuid,
    body: &T,
) -> AppResult<(Vec<u8>, String)> {
    let bytes = serde_json::to_vec(body).map_err(anyhow::Error::from)?;
    let etag = viewer_etag_bytes(viewer_id, &bytes);
    Ok((bytes, etag))
}

/// Builds a `304 Not Modified` (empty body) or `200 OK` (JSON bytes) response with
/// `ETag`, `Cache-Control: private, no-cache`, and `Vary: Cookie, Authorization`.
pub(crate) fn conditional_bytes_response(
    headers: &HeaderMap,
    json_bytes: Vec<u8>,
    etag: String,
) -> Response {
    let fresh = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| etag_matches(value, &etag));
    let mut response = if fresh {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mut res = (StatusCode::OK, json_bytes).into_response();
        res.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        res
    };
    attach_cache_headers(response.headers_mut(), &etag);
    response
}

/// Builds a `304 Not Modified` or `200 OK` `Json<T>` response with viewer-scoped cache headers.
#[allow(dead_code)]
pub(crate) fn conditional_json_response<T: Serialize>(
    headers: &HeaderMap,
    body: T,
    etag: String,
) -> Response {
    let fresh = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| etag_matches(value, &etag));
    let mut response = if fresh {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        Json(body).into_response()
    };
    attach_cache_headers(response.headers_mut(), &etag);
    response
}

fn attach_cache_headers(response_headers: &mut HeaderMap, etag: &str) {
    response_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    response_headers.insert(
        header::VARY,
        HeaderValue::from_static("Cookie, Authorization"),
    );
    if let Ok(value) = HeaderValue::from_str(etag) {
        response_headers.insert(header::ETAG, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_etag_is_distinct_per_viewer_and_matches_weakly() {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let payload = serde_json::json!({"id": "doc-1", "title": "Hello"});
        let (_, tag_a) = serialize_and_etag(a, &payload).unwrap();
        let (_, tag_b) = serialize_and_etag(b, &payload).unwrap();
        assert_ne!(tag_a, tag_b);
        assert!(etag_matches(&tag_a, &tag_a));
        assert!(etag_matches(tag_a.trim_start_matches("W/"), &tag_a));
        assert!(etag_matches(&format!("\"other\", {tag_a}"), &tag_a));
        assert!(etag_matches("*", &tag_a));
        assert!(!etag_matches(&tag_b, &tag_a));
    }
}
