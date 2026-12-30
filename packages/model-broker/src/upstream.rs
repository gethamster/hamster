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

/// The longest provider wait the broker passes on, just over the native client's whole
/// rate-limit budget of 120 seconds (`apps/agent/src/model_rate_limit.rs`). A larger value is
/// cut to this, so a wait the client can never fit (a reset an hour away) still reaches it as
/// one longer than its budget, and it fails the call at once instead of waiting two minutes
/// for a certain failure.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(121);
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
        // A count that is not a whole number (`NaN` among them) says nothing is used up.
        if single("x-ratelimit-remaining")?.parse::<u64>().ok()? > 0 {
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

/// OpenRouter's error code for a 402 whose calls in flight hold the account's whole
/// balance: a wait helps, unlike a 402 for credit used up.
const IN_FLIGHT_BUDGET: &str = "openrouter_in_flight_budget";

/// How Anthropic's 400 for used-up credit begins; it sends no code for it.
const ANTHROPIC_NO_CREDIT: &str = "Your credit balance is too low";

/// Whether a direct provider says the account is out of credit without a 402: OpenAI's
/// `insufficient_quota` (a 429 no wait clears) and Anthropic's 400, told only by its message.
pub(crate) fn out_of_credit(provider: &str, status: u16, body: &ErrorBody) -> bool {
    if provider.starts_with("openai.") {
        return body.code.as_deref() == Some("insufficient_quota");
    }
    provider == "anthropic.messages"
        && status == 400
        && body
            .message
            .as_deref()
            .is_some_and(|message| message.starts_with(ANTHROPIC_NO_CREDIT))
}

/// Sort a provider's error into a class the client can show. Rate limits are
/// [`crate::contract::CLASS_BUSY`] even when the status is 402 or 503. A 402 for credit
/// used up is [`crate::contract::CLASS_CREDIT`]. OpenRouter's 403 refuses one request (a
/// moderated prompt), so it says nothing about the key. The broker's own billing 402 is not
/// classified here.
pub(crate) fn provider_error_class(provider: &str, status: u16, body: &ErrorBody) -> &'static str {
    let code = body.code.as_deref();
    if out_of_credit(provider, status, body) {
        return crate::contract::CLASS_CREDIT;
    }
    if rate_limited(status, false, code) {
        return crate::contract::CLASS_BUSY;
    }
    match status {
        402 => crate::contract::CLASS_CREDIT,
        403 if provider == "openrouter.chat" => crate::contract::CLASS_OTHER,
        401 | 403 => crate::contract::CLASS_KEY,
        404 => crate::contract::CLASS_MODEL_NOT_FOUND,
        500..=599 => crate::contract::CLASS_PROVIDER,
        _ if model_not_found(code) => crate::contract::CLASS_MODEL_NOT_FOUND,
        _ => crate::contract::CLASS_OTHER,
    }
}

/// Whether a server refused a request because it is longer than the model's context. OpenAI and
/// OpenRouter have a code for it; the others only words: Anthropic, Google, llama.cpp ("exceeds
/// the available context size"), vLLM ("longer than the maximum model length") and Ollama.
/// Adam's rule `model-context-overflow` reads the same words on a direct connection.
pub(crate) fn over_context(status: u16, body: &ErrorBody) -> bool {
    if !matches!(status, 400 | 413) {
        return false;
    }
    if body.code.as_deref() == Some(crate::contract::CODE_OVER_CONTEXT) {
        return true;
    }
    let message = body.message.as_deref().unwrap_or("").to_ascii_lowercase();
    [
        "prompt is too long",
        "input is too long",
        "exceed context limit",
        "maximum context length",
        "exceeds the context window",
        "exceeds the context length",
        "exceeds the available context size",
        "larger than the max context size",
        "longer than the maximum model length",
    ]
    .iter()
    .any(|words| message.contains(words))
        || message.contains("input token count") && message.contains("exceeds the maximum")
}

fn model_not_found(code: Option<&str>) -> bool {
    matches!(
        code,
        Some(
            "model_not_found"
                | "not_found"
                | "not_found_error"
                | "invalid_model"
                | "model_not_available"
        )
    )
}

/// Whether a provider's error status is a rate limit the client should wait out: a 429; a
/// 503 that sent `Retry-After` (OpenRouter's answer when no provider meets the routing
/// requirements and providers gave a retry hint); or a 402 that sent `Retry-After` or is
/// `openrouter_in_flight_budget`. Rate-limit headers alone never make a 402 or a 503 a rate
/// limit: a 402 for credit used up must read as that, not as a limit a wait clears.
pub(crate) fn rate_limited(status: u16, sent_retry_after: bool, code: Option<&str>) -> bool {
    match status {
        429 => true,
        503 => sent_retry_after,
        402 => sent_retry_after || code == Some(IN_FLIGHT_BUDGET),
        _ => false,
    }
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

/// What a provider's error body says about the call: its id, the provider's error code
/// (OpenRouter's `error.metadata.provider_code`, or else `error.metadata.error_type`), the
/// provider that answered (`error.metadata.provider_name`), and the message, cut to
/// [`MESSAGE_LIMIT`] plain characters. The broker logs the message only for a rate limit:
/// any other provider message can quote the request.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ErrorBody {
    pub id: Option<String>,
    pub code: Option<String>,
    pub provider_name: Option<String>,
    pub message: Option<String>,
}

/// The most characters of a provider's message the broker keeps.
const MESSAGE_LIMIT: usize = 160;
/// How OpenRouter's temporary limit for new accounts begins
/// (https://openrouter.ai/docs/api-reference/limits).
const NEW_ACCOUNT_LIMIT: &str = "Rate limit reached: new accounts are limited to";

impl ErrorBody {
    /// Whether the message is OpenRouter's limit for new accounts, which a bigger plan or
    /// an invoiced account lifts, unlike a provider's own limit.
    pub(crate) fn new_account_limit(&self) -> bool {
        self.message
            .as_deref()
            .is_some_and(|message| message.starts_with(NEW_ACCOUNT_LIMIT))
    }
}

/// A provider's message as one short line: printable ASCII only, whitespace collapsed,
/// at most [`MESSAGE_LIMIT`] characters. Empty is none.
fn plain_message(message: &str) -> Option<String> {
    let line = message
        .chars()
        .map(|c| if c.is_ascii_graphic() { c } else { ' ' })
        .collect::<String>();
    let mut words: Vec<String> = Vec::new();
    for word in line.split_whitespace() {
        // The word after `Bearer` is a token, whatever its shape.
        let after_bearer = words
            .last()
            .is_some_and(|last| last.eq_ignore_ascii_case("bearer"));
        words.push(if after_bearer {
            "***".to_owned()
        } else {
            masked(word)
        });
    }
    let line: String = words.join(" ").chars().take(MESSAGE_LIMIT).collect();
    (!line.is_empty()).then_some(line)
}

/// The prefixes of the keys a provider may quote back: OpenRouter's, OpenAI's and
/// Anthropic's (`sk-`), Stripe-style live keys (`sk_live_`) and Google's (`AIza`).
const KEY_PREFIXES: [&str; 3] = ["sk-", "sk_live_", "AIza"];
/// The URL parameters whose value is a credential.
const SECRET_PARAMETERS: [&str; 4] = ["key=", "token=", "api_key=", "access_token="];

/// A word of a provider's message with any credential in it masked: a key (a prefix of
/// [`KEY_PREFIXES`] and at least 8 more key characters) becomes `<prefix>***`, and the value
/// of a `key=` or `token=` URL parameter becomes `***`.
fn masked(word: &str) -> String {
    let key_char = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    for prefix in KEY_PREFIXES {
        if word.match_indices(prefix).any(|(at, _)| {
            word[at + prefix.len()..]
                .bytes()
                .take_while(key_char)
                .count()
                >= 8
        }) {
            return format!("{prefix}***");
        }
    }
    let lower = word.to_ascii_lowercase();
    for parameter in SECRET_PARAMETERS {
        let found = lower.match_indices(parameter).find(|(at, _)| {
            *at == 0 || matches!(lower.as_bytes()[at - 1], b'?' | b'&' | b'(' | b'"' | b'\'')
        });
        if let Some((at, _)) = found {
            let start = at + parameter.len();
            let end = word[start..]
                .find(|c: char| matches!(c, '&' | '"' | '\'' | ')' | ','))
                .map_or(word.len(), |end| start + end);
            return format!("{}***{}", &word[..start], &word[end..]);
        }
    }
    word.to_owned()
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
            .or_else(|| value["error"]["code"].as_str())
            .and_then(valid_id),
        provider_name: metadata["provider_name"].as_str().and_then(valid_id),
        message: value["error"]["message"].as_str().and_then(plain_message),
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
        // Just over the agent's whole rate-limit budget, so it fails such a wait at once.
        assert!(MAX_RETRY_AFTER > Duration::from_secs(120));
        assert!(MAX_RETRY_AFTER <= Duration::from_secs(125));
        assert_eq!(wait("-1"), None);
        assert_eq!(wait("soon"), None);
        assert_eq!(retry_after(&HeaderMap::new(), now), None);
        assert_eq!(
            retry_after(&headers(&[("retry-after", "1"), ("retry-after", "2")]), now),
            None
        );
    }

    #[test]
    fn each_provider_error_has_one_class() {
        use crate::contract::*;
        let openai_quota = r#"{"error":{"message":"You exceeded your current quota, please check your plan and billing details.","type":"insufficient_quota","param":null,"code":"insufficient_quota"}}"#;
        let openai_limit = r#"{"error":{"message":"Rate limit reached","type":"requests","code":"rate_limit_exceeded"}}"#;
        let anthropic_credit = r#"{"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits."}}"#;
        let anthropic_quote = r#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.0: Your credit balance is too low"}}"#;
        let moderated = r#"{"error":{"code":403,"message":"Your chosen model requires moderation and your input was flagged"}}"#;
        let in_flight = r#"{"error":{"metadata":{"provider_code":"openrouter_in_flight_budget"}}}"#;
        let no_model = r#"{"error":{"code":"model_not_found"}}"#;
        for (provider, status, body, class) in [
            ("openai.responses", 429, openai_quota, CLASS_CREDIT),
            ("openai.responses", 429, openai_limit, CLASS_BUSY),
            ("openai.responses", 401, "", CLASS_KEY),
            ("openai.responses", 400, no_model, CLASS_MODEL_NOT_FOUND),
            ("anthropic.messages", 400, anthropic_credit, CLASS_CREDIT),
            ("anthropic.messages", 400, anthropic_quote, CLASS_OTHER),
            ("anthropic.messages", 403, "", CLASS_KEY),
            ("openrouter.chat", 400, anthropic_credit, CLASS_OTHER),
            ("openrouter.chat", 402, "", CLASS_CREDIT),
            ("openrouter.chat", 402, in_flight, CLASS_BUSY),
            ("openrouter.chat", 401, "", CLASS_KEY),
            ("openrouter.chat", 403, moderated, CLASS_OTHER),
            ("openrouter.chat", 429, "", CLASS_BUSY),
            ("openrouter.chat", 503, "", CLASS_PROVIDER),
            ("openrouter.chat", 404, "", CLASS_MODEL_NOT_FOUND),
            ("openrouter.chat", 400, "", CLASS_OTHER),
        ] {
            assert_eq!(
                provider_error_class(provider, status, &parse_error_body(body.as_bytes())),
                class,
                "{provider} {status} {body}"
            );
        }
    }

    /// Every server words it in its own way. A refusal that only quotes such words, and a
    /// server that is out of order, are not this.
    #[test]
    fn a_request_over_the_models_context_is_told_apart_from_a_refusal() {
        for (status, body) in [
            (
                400,
                r#"{"error":{"message":"Your input exceeds the context window of this model.","code":"context_length_exceeded"}}"#,
            ),
            (
                400,
                r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 208310 tokens > 200000 maximum"}}"#,
            ),
            (
                400,
                r#"{"error":{"code":400,"message":"This endpoint's maximum context length is 128000 tokens. However, you requested about 130000 tokens."}}"#,
            ),
            (
                400,
                r#"{"error":{"code":400,"message":"request (33012 tokens) exceeds the available context size (32768 tokens), try increasing it","type":"exceed_context_size_error"}}"#,
            ),
            (
                400,
                r#"{"error":{"code":400,"message":"input (33012 tokens) is larger than the max context size (32768 tokens). skipping","type":"exceed_context_size_error"}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"The decoder prompt (length 33012) is longer than the maximum model length of 32768.","type":"BadRequestError","code":400}}"#,
            ),
            (
                413,
                r#"{"error":{"message":"the input length exceeds the context length"}}"#,
            ),
            (
                400,
                r#"{"error":{"message":"The input token count 1100000 exceeds the maximum number of tokens allowed 1048576."}}"#,
            ),
        ] {
            assert!(
                over_context(status, &parse_error_body(body.as_bytes())),
                "{status} {body}"
            );
        }
        for (status, body) in [
            (
                400,
                r#"{"error":{"message":"Cannot determine type of 'item'"}}"#,
            ),
            (400, r#"{"error":{"message":"max_tokens is too large"}}"#),
            (413, r#"{"error":{"message":"File too large"}}"#),
            (401, r#"{"error":{"message":"maximum context length"}}"#),
            (500, r#"{"error":{"message":"maximum context length"}}"#),
            (400, ""),
        ] {
            assert!(
                !over_context(status, &parse_error_body(body.as_bytes())),
                "{status} {body}"
            );
        }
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
        // A reset an hour away passes on as a wait just over the agent's budget, which the
        // agent fails at once (`model_rate_limit::RateLimitWait::next` gives `None`).
        assert_eq!(openrouter("0", "1797546000000"), Some(MAX_RETRY_AFTER));
        assert!(MAX_RETRY_AFTER > Duration::from_secs(120));
        // Seconds since the epoch, as some providers send it.
        assert_eq!(openrouter("0", "1797542405"), Some(Duration::from_secs(5)));
        // A reset already past: no wait left.
        assert_eq!(openrouter("0", "1797542300000"), Some(Duration::ZERO));
        // Calls left on this limit: it is not the one that was hit.
        assert_eq!(openrouter("3", "1797542430000"), None);
        // Not a time.
        assert_eq!(openrouter("0", "30"), None);
        assert_eq!(openrouter("0", "soon"), None);
        // A remaining count that is not a whole number says nothing is used up.
        for remaining in ["NaN", "-0", "0.0", "lots"] {
            assert_eq!(openrouter(remaining, "1797542430000"), None, "{remaining}");
        }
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

    /// A rate limit's message is kept as one short plain line, so the broker's log says
    /// whose limit it was; OpenRouter's new-account limit is flagged.
    #[test]
    fn keeps_a_short_plain_message_and_flags_the_new_account_limit() {
        let body = parse_error_body(
            br#"{"error":{"code":429,"message":"Rate limit reached: new accounts are limited to 20 requests per minute.\n\t<b>x</b>","metadata":{"error_type":"rate_limit_exceeded","provider_name":"Particle AI"}}}"#,
        );
        assert_eq!(
            body.message.as_deref(),
            Some(
                "Rate limit reached: new accounts are limited to 20 requests per minute. <b>x</b>"
            )
        );
        assert!(body.new_account_limit());
        // A name with a space is not an id-shaped value, so it is not kept.
        assert_eq!(body.provider_name, None);
        let named = parse_error_body(
            br#"{"error":{"code":429,"message":"Provider returned error","metadata":{"provider_name":"particle-ai"}}}"#,
        );
        assert_eq!(named.provider_name.as_deref(), Some("particle-ai"));
        assert!(!named.new_account_limit());
        let long = format!(r#"{{"error":{{"message":"{}"}}}}"#, "é a".repeat(200));
        let kept = parse_error_body(long.as_bytes()).message.unwrap();
        assert!(kept.len() <= MESSAGE_LIMIT && kept.is_ascii(), "{kept}");
        // An API key a provider quotes back never reaches the log.
        let quoted = parse_error_body(
            br#"{"error":{"message":"Key sk-or-v1-abcdef0123456789 (sk-ant-api03-XYZXYZXYZ) is limited; sk-1 ok"}}"#,
        );
        assert_eq!(
            quoted.message.as_deref(),
            Some("Key sk-*** sk-*** is limited; sk-1 ok")
        );
        let more = parse_error_body(
            br#"{"error":{"message":"Authorization: Bearer abc.def-ghi refused for sk_live_0123456789abc and AIzaSyA0123456789xyz at https://x.example/v1?alt=sse&key=SECRET123&n=1 (token=t0ps3cret)"}}"#,
        );
        assert_eq!(
            more.message.as_deref(),
            Some(
                "Authorization: Bearer *** refused for sk_live_*** and AIza*** at https://x.example/v1?alt=sse&key=***&n=1 (token=***)"
            )
        );
        // Words that only look alike stay.
        let plain =
            parse_error_body(br#"{"error":{"message":"monkey=1 tokens=5 Bearer-less ask-me"}}"#);
        assert_eq!(
            plain.message.as_deref(),
            Some("monkey=1 tokens=5 Bearer-less ask-me")
        );
        assert_eq!(
            parse_error_body(br#"{"error":{"message":" \n\t "}}"#).message,
            None
        );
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
        assert!(rate_limited(429, false, None));
        assert!(rate_limited(429, true, None));
        assert!(rate_limited(503, true, None));
        assert!(!rate_limited(503, false, None));
        // OpenRouter's in-flight budget 402 says to wait, by Retry-After or by its code.
        assert!(rate_limited(402, true, None));
        assert!(rate_limited(
            402,
            false,
            Some("openrouter_in_flight_budget")
        ));
        assert!(!rate_limited(502, true, None));
        assert!(!rate_limited(408, false, None));
    }

    /// A 402 for credit used up must not read as rate limiting, even when the answer carries
    /// OpenRouter's rate-limit headers: only `Retry-After` or the in-flight budget code says
    /// a wait helps.
    #[test]
    fn a_402_with_only_a_rate_limit_reset_is_not_a_rate_limit() {
        let now = std::time::UNIX_EPOCH + Duration::from_secs(1_797_542_400);
        let reset_only = headers(&[
            ("x-ratelimit-limit", "20"),
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-reset", "1797542430000"),
        ]);
        assert!(provider_wait(&reset_only, now).is_some());
        let sent = retry_after(&reset_only, now).is_some();
        let credits = parse_error_body(
            br#"{"error":{"code":402,"message":"Insufficient credits","metadata":{"error_type":"insufficient_credits"}}}"#,
        );
        assert!(!rate_limited(402, sent, credits.code.as_deref()));
        assert!(!rate_limited(503, sent, None));
        let in_flight = parse_error_body(
            br#"{"error":{"code":"openrouter_in_flight_budget","message":"Calls in flight hold your balance."}}"#,
        );
        assert!(rate_limited(402, sent, in_flight.code.as_deref()));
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
                code: Some("rate_limited".into()),
                provider_name: None,
                message: Some("Rate limit exceeded: secret prompt".into()),
            }
        );
        assert_eq!(
            parse_error_body(
                br#"{"error":{"code":429,"metadata":{"error_type":"rate_limit_exceeded"}}}"#
            ),
            ErrorBody {
                id: None,
                code: Some("rate_limit_exceeded".into()),
                provider_name: None,
                message: None,
            }
        );
        assert_eq!(parse_error_body(b"<html>"), ErrorBody::default());
    }
}
