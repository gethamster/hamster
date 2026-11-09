use http::{HeaderMap, Method, header};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub(crate) const PREFIX: &str = "/sandbox-previews";
pub(crate) const MAX_HEADERS: usize = 32 * 1024;
pub(crate) const MAX_REQUEST: u64 = 32 * 1024 * 1024;
pub(crate) const MAX_RESPONSE: u64 = 64 * 1024 * 1024;

pub(crate) fn digest(value: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(value))
}

pub(crate) fn single<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str, &'static str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next().ok_or("invalid_headers")?;
    if values.next().is_some() {
        return Err("invalid_headers");
    }
    value.to_str().map_err(|_| "invalid_headers")
}

pub(crate) fn bounded_headers(headers: &HeaderMap) -> Result<(), &'static str> {
    if headers.len() > 100
        || headers
            .iter()
            .map(|(k, v)| k.as_str().len() + v.len())
            .sum::<usize>()
            > MAX_HEADERS
    {
        return Err("invalid_headers");
    }
    Ok(())
}

pub(crate) fn session_name(origin: &str) -> String {
    format!("__Host-studio-session-{}", &digest(origin)[..12])
}

fn cookie_value(headers: &HeaderMap, name: &str, length: usize) -> Result<String, &'static str> {
    bounded_headers(headers)?;
    let values = headers
        .get_all(header::COOKIE)
        .iter()
        .map(|v| v.to_str().map_err(|_| "authentication_required"))
        .collect::<Result<Vec<_>, _>>()?;
    let matches = values
        .iter()
        .flat_map(|raw| raw.split(';'))
        .filter_map(|part| part.trim().split_once('='))
        .filter(|(key, _)| *key == name)
        .map(|(_, value)| value)
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [value]
            if value.len() == length
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)) =>
        {
            Ok((*value).into())
        }
        _ => Err("authentication_required"),
    }
}

pub(crate) fn session_cookie(headers: &HeaderMap, origin: &str) -> Result<String, &'static str> {
    let name = session_name(origin);
    Ok(format!("{name}={}", cookie_value(headers, &name, 43)?))
}

pub(crate) fn preview_cookie(headers: &HeaderMap) -> Result<String, &'static str> {
    cookie_value(headers, "__Host-preview", 64)
}

pub(crate) fn csrf(headers: &HeaderMap, origin: &str, expected: &str) -> Result<(), &'static str> {
    let token = single(headers, "x-studio-csrf")?;
    if single(headers, "origin")? != origin
        || expected.len() != 43
        || !bool::from(digest(token).as_bytes().ct_eq(digest(expected).as_bytes()))
    {
        return Err("authorization_denied");
    }
    Ok(())
}

pub(crate) fn sandbox_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Exactly `len` lowercase hex digits.
pub(crate) fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The 12 lowercase hex digits of an isolated release cohort prefix `pv-r<12 hex>`.
pub(crate) fn cohort_suffix(prefix: &str) -> Option<&str> {
    prefix
        .strip_prefix("pv-r")
        .filter(|cohort| lower_hex(cohort, 12))
}

/// The tenant id a `pv-<tenant id>` prefix names. `pv` and release cohorts name none.
pub(crate) fn prefix_tenant(prefix: &str) -> Option<&str> {
    if cohort_suffix(prefix).is_some() {
        return None;
    }
    prefix.strip_prefix("pv-")
}

/// `pv`, a release cohort's `pv-r<12 hex>`, or one tenant's `pv-<tenant id>`. The
/// tenant id is at most 27 bytes so `pv-<id>-<32 hex>` fits one 63-byte DNS label.
pub(crate) fn preview_prefix(value: &str) -> bool {
    value == "pv"
        || cohort_suffix(value).is_some()
        || value
            .strip_prefix("pv-")
            .is_some_and(|tenant| tenant.len() <= 27 && sandbox_name(tenant))
}

pub(crate) fn preview_host(value: &str, domain: &str, prefix: &str) -> bool {
    preview_prefix(prefix)
        && value
            .strip_prefix(prefix)
            .and_then(|suffix| suffix.strip_prefix('-'))
            .and_then(|s| s.strip_suffix(&format!(".{domain}")))
            .is_some_and(|s| lower_hex(s, 32))
}

/// Marks a guest request that `websocket` admitted, for the transport.
#[derive(Clone, Copy)]
pub(crate) struct WebSocket;

/// Whether a guest request is a browser WebSocket handshake. A handshake must be
/// a version 13 GET from the preview's own origin, the same check that unsafe
/// methods get, because browsers do not apply CORS to WebSockets.
pub(crate) fn websocket(
    headers: &HeaderMap,
    method: &Method,
    host: &str,
) -> Result<bool, &'static str> {
    if !headers.contains_key("upgrade") {
        return Ok(false);
    }
    let connection = headers
        .get_all("connection")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| v.trim().eq_ignore_ascii_case("upgrade"));
    if *method != Method::GET
        || !connection
        || !single(headers, "upgrade")?.eq_ignore_ascii_case("websocket")
        || single(headers, "sec-websocket-version")? != "13"
        || single(headers, "sec-websocket-key")?.len() != 24
    {
        return Err("unsupported_request");
    }
    if !headers.contains_key("origin") || single(headers, "origin")? != format!("https://{host}") {
        return Err("authorization_denied");
    }
    Ok(true)
}

/// The guest's handshake answer, reduced to the WebSocket negotiation headers.
pub(crate) fn websocket_response(headers: &HeaderMap) -> Result<HeaderMap, &'static str> {
    bounded_headers(headers)?;
    if !single(headers, "upgrade")?.eq_ignore_ascii_case("websocket") {
        return Err("unsupported_response");
    }
    let mut result = HeaderMap::new();
    for key in [
        "sec-websocket-accept",
        "sec-websocket-protocol",
        "sec-websocket-extensions",
    ] {
        if headers.contains_key(key) {
            result.insert(
                key,
                single(headers, key)?
                    .parse()
                    .map_err(|_| "invalid_headers")?,
            );
        }
    }
    if !result.contains_key("sec-websocket-accept") {
        return Err("unsupported_response");
    }
    result.insert("upgrade", "websocket".parse().expect("fixed header"));
    result.insert("connection", "upgrade".parse().expect("fixed header"));
    Ok(result)
}

pub(crate) fn guest_headers(headers: &HeaderMap) -> Result<HeaderMap, &'static str> {
    bounded_headers(headers)?;
    if headers.contains_key("upgrade")
        || headers.contains_key("expect")
        || headers.contains_key("trailer")
        || headers.contains_key("transfer-encoding") && headers.contains_key("content-length")
    {
        return Err("unsupported_request");
    }
    let nominated = headers
        .get_all("connection")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|v| v.trim().to_ascii_lowercase())
        .collect::<Vec<_>>();
    let result = headers
        .iter()
        .filter(|(name, _)| {
            let name = name.as_str();
            ![
                "cookie",
                "referer",
                "authorization",
                "proxy-authorization",
                "proxy-authenticate",
                "connection",
                "keep-alive",
                "te",
                "trailer",
                "transfer-encoding",
                "upgrade",
                "host",
            ]
            .contains(&name)
                && !name.starts_with("x-studio-")
                && !name.starts_with("x-openshell-")
                && !name.starts_with("x-preview-")
                && !name.starts_with("x-forwarded-")
                && name != "forwarded"
                && !nominated.iter().any(|v| v == name)
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    Ok(result)
}

pub(crate) fn response_headers(headers: &HeaderMap) -> Result<HeaderMap, &'static str> {
    bounded_headers(headers)?;
    let mut result = guest_headers(headers)?;
    for key in [
        "set-cookie",
        "set-cookie2",
        "clear-site-data",
        "www-authenticate",
        "access-control-allow-origin",
        "access-control-allow-credentials",
    ] {
        result.remove(key);
    }
    result.insert("cache-control", "no-store".parse().expect("fixed header"));
    result.insert(
        "referrer-policy",
        "same-origin".parse().expect("fixed header"),
    );
    result.insert(
        "x-content-type-options",
        "nosniff".parse().expect("fixed header"),
    );
    result.insert("x-frame-options", "DENY".parse().expect("fixed header"));
    result.insert(
        "cross-origin-opener-policy",
        "same-origin".parse().expect("fixed header"),
    );
    result.append(
        "content-security-policy",
        "frame-ancestors 'none'".parse().expect("fixed header"),
    );
    Ok(result)
}

pub(crate) fn method_allowed(method: &Method) -> bool {
    [
        Method::GET,
        Method::HEAD,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
        Method::OPTIONS,
    ]
    .contains(method)
}

/// A top-level document navigation, as Fetch Metadata reports it.
pub(crate) fn navigation(headers: &HeaderMap) -> bool {
    single(headers, "sec-fetch-mode") == Ok("navigate")
        && single(headers, "sec-fetch-dest") == Ok("document")
}

pub(crate) fn guest_origin(
    headers: &HeaderMap,
    method: &Method,
    host: &str,
) -> Result<(), &'static str> {
    let expected = format!("https://{host}");
    let safe = matches!(*method, Method::GET | Method::HEAD);
    if headers.contains_key("origin") {
        if single(headers, "origin")? != expected {
            return Err("authorization_denied");
        }
    } else if !safe {
        return Err("authorization_denied");
    }
    if headers.contains_key("sec-fetch-site")
        && !["same-origin", "none"].contains(&single(headers, "sec-fetch-site")?)
    {
        // Top-level navigation from the owning tenant is allowed; embedded or
        // scripted same-site cross-preview requests must not borrow its cookie.
        if !safe || !navigation(headers) {
            return Err("authorization_denied");
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
