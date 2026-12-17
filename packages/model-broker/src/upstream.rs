//! What the broker reads from a provider's response headers and error body: the wait the
//! provider asks for, and the provider's id for the call, so a support report can name it.
//!
//! OpenRouter documents both (https://openrouter.ai/docs/api-reference/errors,
//! https://openrouter.ai/docs/api-reference/limits,
//! https://openrouter.ai/docs/api-reference/streaming): `Retry-After` may come with a 429
//! or a 503, and every response carries its generation id in `X-Generation-Id` and in each
//! stream chunk's `id`.
use reqwest::header::HeaderMap;
use std::time::{Duration, SystemTime};

/// The longest provider wait the broker passes on. A larger value is cut to this; the
/// client fails the call rather than wait that long.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// How much of a provider's error body the broker reads for its id and error code.
const ERROR_BODY_LIMIT: usize = 16 * 1024;
/// How long the broker waits for a provider's error body before it answers without it.
const ERROR_BODY_WAIT: Duration = Duration::from_secs(2);

/// The wait in a `Retry-After` header: delay seconds or an HTTP date (RFC 9110 10.2.3).
/// A date in the past is no wait. A header that is missing, repeated or unreadable is none.
pub(crate) fn retry_after(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let mut values = headers.get_all("retry-after").iter();
    let value = values.next()?.to_str().ok()?.trim();
    if values.next().is_some() {
        return None;
    }
    let wait = if let Ok(seconds) = value.parse::<u64>() {
        Duration::from_secs(seconds)
    } else if let Ok(seconds) = value.parse::<f64>() {
        // Not in the standard, but some providers send fractions of a second.
        if !seconds.is_finite() || seconds < 0.0 {
            return None;
        }
        Duration::from_secs_f64(seconds.min(MAX_RETRY_AFTER.as_secs_f64()))
    } else {
        let at = httpdate::parse_http_date(value).ok()?;
        at.duration_since(now).unwrap_or_default()
    };
    Some(wait.min(MAX_RETRY_AFTER))
}

/// The wait a provider asks for: its `Retry-After`, else the reset of the limit it reports
/// as used up in `X-RateLimit-Remaining` and `X-RateLimit-Reset`.
///
/// OpenRouter answers its own limits (free models, key management) with a 429 that carries
/// `X-RateLimit-Limit`, `X-RateLimit-Remaining` and `X-RateLimit-Reset`, the reset in
/// milliseconds since the Unix epoch, and no `Retry-After`
/// (https://openrouter.ai/docs/api-reference/limits). Before this, the broker read only
/// `Retry-After`, so such a 429 reached the agent with no wait and it backed off on its own
/// schedule, not the provider's.
pub(crate) fn provider_wait(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    retry_after(headers, now).or_else(|| rate_limit_reset(headers, now))
}

/// The wait until `X-RateLimit-Reset` when `X-RateLimit-Remaining` says nothing is left (or
/// is absent). The reset is a Unix time in milliseconds, as OpenRouter sends it, or in
/// seconds, as some providers do; any other value, a repeated header, or a limit with calls
/// left is no wait. A reset in the past is no wait left.
fn rate_limit_reset(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let single = |name: &str| {
        let mut values = headers.get_all(name).iter();
        let value = values.next()?.to_str().ok()?.trim().to_owned();
        values.next().is_none().then_some(value)
    };
    if headers.contains_key("x-ratelimit-remaining") {
        let remaining = single("x-ratelimit-remaining")?.parse::<f64>().ok()?;
        if remaining > 0.0 {
            return None;
        }
    }
    let reset = single("x-ratelimit-reset")?.parse::<u64>().ok()?;
    let at = match reset {
        1_000_000_000_000.. => std::time::UNIX_EPOCH + Duration::from_millis(reset),
        1_000_000_000.. => std::time::UNIX_EPOCH + Duration::from_secs(reset),
        _ => return None,
    };
    Some(
        at.duration_since(now)
            .unwrap_or_default()
            .min(MAX_RETRY_AFTER),
    )
}

/// The rate-limit headers of a provider's error answer, as the broker logs them, so an
/// incident shows whether the provider said how long to wait. Each is its value when it is a
/// short plain number or HTTP date, `-` when it is absent, and `?` when it is anything else;
/// no other header and none of the body is read.
pub(crate) struct RateLimitHeaders {
    pub retry_after: String,
    pub limit: String,
    pub remaining: String,
    pub reset: String,
}

impl RateLimitHeaders {
    pub(crate) fn read(headers: &HeaderMap) -> Self {
        let value = |name: &str| match headers.get(name) {
            None => "-".to_owned(),
            Some(value) => value
                .to_str()
                .ok()
                .map(str::trim)
                .filter(|value| {
                    !value.is_empty()
                        && value.len() <= 40
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b" .,:-".contains(&b))
                })
                .map_or_else(|| "?".to_owned(), str::to_owned),
        };
        Self {
            retry_after: value("retry-after"),
            limit: value("x-ratelimit-limit"),
            remaining: value("x-ratelimit-remaining"),
            reset: value("x-ratelimit-reset"),
        }
    }
}

/// Whether a provider's error status is a rate limit the client should wait out: a 429,
/// or a 503 that says how long to wait. OpenRouter answers 503 when no provider meets the
/// routing requirements and sends `Retry-After` with it when providers gave a retry hint.
/// A 503 without one is an ordinary provider error.
pub(crate) fn rate_limited(status: u16, retry_after: Option<Duration>) -> bool {
    status == 429 || (status == 503 && retry_after.is_some())
}

/// The provider's id for the call from its response headers (OpenRouter's
/// `X-Generation-Id` or Bedrock’s `x-amzn-requestid`).
pub(crate) fn generation_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-generation-id")
        .or_else(|| headers.get("x-amzn-requestid"))
        .and_then(|value| value.to_str().ok())
        .and_then(valid_id)
}

/// A provider's id as the broker records it: 1 to 128 characters of letters, digits and
/// `-`, `_`, `.`, `:`. Anything else is not recorded, so a log line never carries a
/// provider's free text.
pub(crate) fn valid_id(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')))
    .then(|| value.to_owned())
}

/// What a provider's error body says about the call: its id and the provider's error code
/// (OpenRouter's `error.metadata.provider_code`, or else `error.metadata.error_type`).
/// Never the message, which can quote the request.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ErrorBody {
    pub id: Option<String>,
    pub code: Option<String>,
}

/// Reads at most [`ERROR_BODY_LIMIT`] bytes of an error body, for at most
/// [`ERROR_BODY_WAIT`]. A body that is larger, slower or not JSON gives nothing.
pub(crate) async fn error_body(response: reqwest::Response) -> ErrorBody {
    use futures::StreamExt;
    let read = async {
        let mut body = Vec::new();
        let mut chunks = response.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            body.extend_from_slice(&chunk.ok()?);
            if body.len() > ERROR_BODY_LIMIT {
                return None;
            }
        }
        Some(body)
    };
    match tokio::time::timeout(ERROR_BODY_WAIT, read).await {
        Ok(Some(body)) => parse_error_body(&body),
        _ => ErrorBody::default(),
    }
}

pub(crate) fn parse_error_body(body: &[u8]) -> ErrorBody {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return ErrorBody::default();
    };
    let metadata = &value["error"]["metadata"];
    ErrorBody {
        id: value["id"]
            .as_str()
            .or_else(|| value["request_id"].as_str())
            .and_then(valid_id),
        code: metadata["provider_code"]
            .as_str()
            .or_else(|| metadata["error_type"].as_str())
            .and_then(valid_id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(*name, HeaderValue::from_str(value).unwrap());
        }
        map
    }

    #[test]
    fn reads_retry_after_as_seconds_or_an_http_date() {
        let now = httpdate::parse_http_date("Wed, 02 Dec 2026 21:28:07 GMT").unwrap();
        let wait = |value: &str| retry_after(&headers(&[("retry-after", value)]), now);
        assert_eq!(wait("7"), Some(Duration::from_secs(7)));
        assert_eq!(wait(" 0 "), Some(Duration::ZERO));
        assert_eq!(wait("1.5"), Some(Duration::from_millis(1500)));
        assert_eq!(
            wait("Wed, 02 Dec 2026 21:28:37 GMT"),
            Some(Duration::from_secs(30))
        );
        assert_eq!(wait("Wed, 02 Dec 2026 21:00:00 GMT"), Some(Duration::ZERO));
        assert_eq!(wait("99999999"), Some(MAX_RETRY_AFTER));
        assert_eq!(wait("-1"), None);
        assert_eq!(wait("soon"), None);
        assert_eq!(retry_after(&HeaderMap::new(), now), None);
        assert_eq!(
            retry_after(&headers(&[("retry-after", "1"), ("retry-after", "2")]), now),
            None
        );
    }

    /// OpenRouter's own 429 (https://openrouter.ai/docs/api-reference/limits) has no
    /// `Retry-After`: its wait is the reset of the limit it reports used up, in milliseconds.
    #[test]
    fn reads_the_reset_of_a_used_up_rate_limit_when_there_is_no_retry_after() {
        let now = std::time::UNIX_EPOCH + Duration::from_millis(1_797_542_400_000);
        let openrouter = |remaining: &str, reset: &str| {
            provider_wait(
                &headers(&[
                    ("x-ratelimit-limit", "20"),
                    ("x-ratelimit-remaining", remaining),
                    ("x-ratelimit-reset", reset),
                ]),
                now,
            )
        };
        assert_eq!(
            openrouter("0", "1797542430000"),
            Some(Duration::from_secs(30))
        );
        // Seconds since the epoch, as some providers send it.
        assert_eq!(openrouter("0", "1797542405"), Some(Duration::from_secs(5)));
        // A reset already past: no wait left.
        assert_eq!(openrouter("0", "1797542300000"), Some(Duration::ZERO));
        // Calls left on this limit: it is not the one that was hit.
        assert_eq!(openrouter("3", "1797542430000"), None);
        // Not a time.
        assert_eq!(openrouter("0", "30"), None);
        assert_eq!(openrouter("0", "soon"), None);
        // No remaining count: the reset alone is the wait.
        assert_eq!(
            provider_wait(&headers(&[("x-ratelimit-reset", "1797542460000")]), now),
            Some(Duration::from_secs(60))
        );
        // `Retry-After` wins when both are sent.
        assert_eq!(
            provider_wait(
                &headers(&[
                    ("retry-after", "7"),
                    ("x-ratelimit-remaining", "0"),
                    ("x-ratelimit-reset", "1797542430000"),
                ]),
                now,
            ),
            Some(Duration::from_secs(7))
        );
        assert_eq!(provider_wait(&HeaderMap::new(), now), None);
    }

    #[test]
    fn logs_only_plain_rate_limit_header_values() {
        let read = RateLimitHeaders::read(&headers(&[
            ("x-ratelimit-limit", "20"),
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "1797542430000"),
            ("authorization", "Bearer sk-or-secret"),
        ]));
        assert_eq!(
            [read.retry_after, read.limit, read.remaining, read.reset],
            ["-", "20", "0", "1797542430000"]
        );
        let odd = RateLimitHeaders::read(&headers(&[
            ("retry-after", "Wed, 02 Dec 2026 21:28:37 GMT"),
            ("x-ratelimit-reset", "secret=abc\"x"),
        ]));
        assert_eq!(odd.retry_after, "Wed, 02 Dec 2026 21:28:37 GMT");
        assert_eq!(odd.reset, "?");
    }

    #[test]
    fn a_429_or_a_503_with_a_wait_is_a_rate_limit() {
        let wait = Some(Duration::from_secs(1));
        assert!(rate_limited(429, None));
        assert!(rate_limited(429, wait));
        assert!(rate_limited(503, wait));
        assert!(!rate_limited(503, None));
        assert!(!rate_limited(502, wait));
        assert!(!rate_limited(408, None));
    }

    #[test]
    fn records_only_well_formed_ids_and_codes() {
        assert_eq!(
            generation_id(&headers(&[("x-amzn-requestid", "abc-123")])),
            Some("abc-123".into())
        );
        assert_eq!(
            generation_id(&headers(&[("x-amzn-requestid", "bad id")])),
            None
        );
        assert_eq!(
            generation_id(&headers(&[("x-generation-id", "gen-1764710887-AbC123")])),
            Some("gen-1764710887-AbC123".into())
        );
        assert_eq!(
            generation_id(&headers(&[("x-generation-id", "gen 1 <script>")])),
            None
        );
        assert_eq!(valid_id(&"a".repeat(129)), None);
        assert_eq!(
            parse_error_body(
                br#"{"id":"gen-9","error":{"code":429,"message":"Rate limit exceeded: secret prompt","metadata":{"error_type":"rate_limit_exceeded","provider_code":"rate_limited"}}}"#
            ),
            ErrorBody {
                id: Some("gen-9".into()),
                code: Some("rate_limited".into())
            }
        );
        assert_eq!(
            parse_error_body(
                br#"{"error":{"code":429,"metadata":{"error_type":"rate_limit_exceeded"}}}"#
            ),
            ErrorBody {
                id: None,
                code: Some("rate_limit_exceeded".into())
            }
        );
        assert_eq!(parse_error_body(b"<html>"), ErrorBody::default());
    }
}
