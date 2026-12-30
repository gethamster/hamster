use super::*;
use adam::model::http::api_error;
use adam_harness::model_call_error::{
    classify_model_call_error, describe_model_call_failure, extract_model_call_error_details,
};

/// A key and a text only the server wrote. Neither may be in what is kept.
const KEY: &str = "made-up-key-4417-of-this-test";
const TEXT: &str = "SERVER-ANSWER-7731";

/// Each answer Adam's own tests sort by, and more that differ only in a word. `{x}` is where
/// the server repeats the key and adds its own text.
const BODIES: &[&str] = &[
    "",
    "<html>{x}</html>",
    "{x} Incorrect API key provided",
    r#"{"error":"{x}"}"#,
    r#"{"error":"credential_unavailable","message":"{x}"}"#,
    r#"{"message":"{x}","type":"invalid_request_error"}"#,
    r#"{"error":{"message":"{x}","type":"a_new_error","code":"a_new_code"}}"#,
    r#"{"error":{"message":"{x}","type":"requests","code":"rate_limit_exceeded"}}"#,
    r#"{"error":{"message":"{x} Incorrect API key provided","type":"invalid_request_error","code":"invalid_api_key"}}"#,
    r#"{"error":{"message":"{x} Invalid API key","type":"authentication_error"}}"#,
    r#"{"error":{"message":"{x} Invalid OIDC token","type":"authentication_error"}}"#,
    r#"{"type":"error","error":{"message":"{x}","type":"authentication_error"}}"#,
    r#"{"error":{"message":"AI Gateway authentication failed: Invalid API key {x}"}}"#,
    r#"{"error":{"message":"AI Gateway authentication failed: Invalid OIDC token {x}"}}"#,
    r#"{"error":{"message":"AI Gateway authentication failed {x}"}}"#,
    r#"{"error":{"message":"{x}","type":"permission_error"}}"#,
    r#"{"error":{"message":"{x}","type":"overloaded_error"}}"#,
    r#"{"error":{"message":"{x}","type":"timeout_error"}}"#,
    r#"{"error":{"message":"{x}","type":"model_not_found"}}"#,
    r#"{"error":{"message":"{x}","type":"internal_server_error"}}"#,
    r#"{"error":{"message":"{x}","type":"insufficient_funds"}}"#,
    r#"{"error":{"message":"A positive credit balance is required {x}"}}"#,
    r#"{"error":{"message":"{x}","type":"quota_for_entity_exceeded"}}"#,
    r#"{"error":{"message":"Project budget exceeded. {x}"}}"#,
    r#"{"error":{"message":"AI Gateway requires a valid credit card on file {x}"}}"#,
    r#"{"error":{"message":"Free tier users do not have access to this model. {x}"}}"#,
    r#"{"error":{"message":"Free tier requests on this model are rate-limited. {x}"}}"#,
    r#"{"error":{"message":"API key is missing {x}"}}"#,
    r#"{"error":{"message":"Your input exceeds the context window of this model. {x}","type":"invalid_request_error","code":"context_length_exceeded"}}"#,
    r#"{"error":{"message":"Stream rejected {x}","code":"context_length_exceeded"}}"#,
    r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 208310 tokens > 200000 maximum {x}"}}"#,
    r#"{"error":{"code":400,"message":"request (33012 tokens) exceeds the available context size (32768 tokens) {x}","type":"exceed_context_size_error"}}"#,
    r#"{"error":{"code":400,"message":"input (33012 tokens) is larger than the max context size (32768 tokens). {x}","type":"exceed_context_size_error"}}"#,
    r#"{"error":{"message":"This model's maximum context length is 32768 tokens. {x}","type":"BadRequestError","code":400}}"#,
    r#"{"error":{"message":"The decoder prompt (length 33012) is longer than the maximum model length of 32768. {x}","type":"BadRequestError","code":400}}"#,
    r#"{"error":{"message":"the input length exceeds the context length {x}","code":null}}"#,
    r#"{"error":{"message":"The input token count 1100000 exceeds the maximum number of tokens {x}"}}"#,
    r#"{"error":{"message":"Input is too long {x}"}}"#,
    r#"{"error":{"message":"The context window of this server is small {x}"}}"#,
    r#"{"error":{"message":"{x}","type":"invalid_request_error","code":"cyber_policy"}}"#,
    r#"{"error":{"message":"{x}","type":"invalid_request_error","code":"bio_policy"}}"#,
    r#"{"error":{"message":"{x}","type":"invalid_request_error","code":"content_policy_violation"}}"#,
    r#"{"error":{"message":"{x} content management policy","type":null,"code":"content_filter"}}"#,
    r#"{"error":{"message":"your prompt was flagged as potentially violating our usage policy {x}","code":"invalid_prompt"}}"#,
    r#"{"type":"error","error":{"type":"invalid_request_error","message":"Output blocked by content filtering policy {x}"}}"#,
    r#"{"error":{"code":403,"message":"a/b requires moderation on a router. Your input was flagged for \"x\" {x}","metadata":{"flagged_input":"{x}"}}}"#,
    r#"{"error":{"message":"tool type 'web_search_20250305' is not supported {x}"}}"#,
    r#"{"error":{"message":"tool type '{x}' is not supported"}}"#,
    r#"{"error":{"message":"terminated"}}"#,
    r#"{"error":{"message":"fetch failed"}}"#,
    r#"{"type":"error","error":{"code":"insufficient_quota","message":"{x}"}}"#,
    r#"{"type":"response.failed","response":{"id":"{x}","error":{"code":"insufficient_quota","message":"{x}"}}}"#,
    r#"{"type":"response.failed","response":{"error":{"code":"server_error","message":"{x}"}}}"#,
    r#"{"type":"error","code":"rate_limit_exceeded","message":"{x}","param":"{x}"}"#,
    r#"{"error":{"code":429,"message":"{x}","status":"RESOURCE_EXHAUSTED","details":["{x}"]}}"#,
    r#"{"error":{"message":"{x}","type":"model_provider_rate_limited","class":"busy","retryAfterMs":1500}}"#,
    r#"{"error":{"message":"{x}","type":"model_broker_error","class":"key"}}"#,
    r#"{"error":{"message":"{x}","type":"model_relay_outcome_unknown"}}"#,
];
const STATUSES: &[u16] = &[
    400, 401, 402, 403, 404, 408, 409, 413, 422, 429, 500, 502, 503, 504, 529,
];

fn answered(provider: &str, status: u16, body: &str, retryable: Option<bool>) -> ModelError {
    let body = body.replace("{x}", &format!("{TEXT} {KEY} sk-{KEY}"));
    let ModelError::ApiCall {
        provider,
        status,
        message,
        body,
        data,
        ..
    } = api_error(provider, status, &body)
    else {
        unreachable!()
    };
    ModelError::ApiCall {
        provider,
        status,
        message,
        body,
        data,
        retryable,
    }
}

fn cases() -> impl Iterator<Item = (String, ModelError, ModelError)> {
    ["openai", "openai-compatible", "openrouter", "gateway"]
        .into_iter()
        .flat_map(|provider| STATUSES.iter().map(move |status| (provider, *status)))
        .flat_map(|(provider, status)| BODIES.iter().map(move |body| (provider, status, *body)))
        .flat_map(|(provider, status, body)| {
            [None, Some(true), Some(false)]
                .into_iter()
                .map(move |retryable| {
                    (
                        format!("{provider} {status} {retryable:?} {body}"),
                        answered(provider, status, body, retryable),
                        plain(answered(provider, status, body, retryable)),
                    )
                })
        })
}

fn sorted(error: ModelError) -> impl PartialEq + std::fmt::Debug {
    let retryable = error.is_retryable();
    let failure = HarnessError::from(error);
    let mut tools = extract_unsupported_provider_tool_types(&failure);
    tools.retain(|kind| resolve_framework_tool_from_upstream_type(kind).is_some());
    let details = json!(extract_model_call_error_details(&failure));
    let named = ["gatewayName", "name", "statusCode", "upstreamStatusCode"]
        .map(|field| details[field].clone());
    (
        named,
        classify_model_call_error(&failure),
        describe_model_call_failure(&failure),
        summarize_known_error(&failure).map(|known| (known.id, known.hint)),
        tools,
        retryable,
    )
}

#[test]
fn every_failure_is_sorted_as_it_was_before_its_answer_was_taken_out() {
    let mut count = 0;
    for (case, before, after) in cases() {
        assert_eq!(
            format!("{:?}", sorted(before)),
            format!("{:?}", sorted(after)),
            "{case}"
        );
        count += 1;
    }
    println!("{count} failures sorted before and after");
}

#[test]
fn the_built_in_coding_session_sorts_every_failure_as_before() {
    for (case, before, after) in cases() {
        assert_eq!(
            crate::native_coding::hosted::classify(before),
            crate::native_coding::hosted::classify(after),
            "{case}"
        );
    }
}

/// Neither the event's details, nor its message, nor the log line of the error.
#[test]
fn nothing_the_server_wrote_goes_on() {
    for (case, _, after) in cases() {
        let display = after.to_string();
        let debug = format!("{after:?}");
        let failure = HarnessError::from(after);
        let details = json!(extract_model_call_error_details(&failure)).to_string();
        let message = json!(failure.format("id")).to_string();
        for kept in [display, debug, details, message] {
            for text in [KEY, TEXT, "a_new_", "flagged_input"] {
                assert!(!kept.contains(text), "{case}: {kept}");
            }
        }
    }
}

#[test]
fn an_error_inside_a_stream_keeps_only_its_known_code() {
    let sent = |message: &str, error_type: Option<&str>| {
        let ModelStreamPart::Error {
            message,
            error_type,
        } = part(Ok(ModelStreamPart::Error {
            message: message.into(),
            error_type: error_type.map(str::to_owned),
        }))
        .unwrap()
        else {
            unreachable!()
        };
        (message, error_type)
    };
    assert_eq!(
        sent(KEY, Some("overloaded_error")),
        (BROKEN_OFF.into(), Some("overloaded_error".into()))
    );
    assert_eq!(
        sent(KEY, Some(KEY)),
        (BROKEN_OFF.into(), Some("unlisted".into()))
    );
    assert_eq!(
        sent(KEY, Some("CONTINUATION_LOOP")).1.as_deref(),
        Some("CONTINUATION_LOOP")
    );
    assert_eq!(sent(KEY, None), (BROKEN_OFF.into(), None));
    assert_eq!(plain(ModelError::Other(KEY.into())).to_string(), BROKEN_OFF);
    let unread = plain(ModelError::Parse {
        provider: "openai".into(),
        message: format!("invalid type: string \"{KEY}\""),
    });
    assert!(!unread.to_string().contains(KEY), "{unread}");
}

/// The agent's own errors say what to do, and Studio knows some of them by their exact text.
#[test]
fn an_error_of_the_agents_own_stays_as_it_is() {
    for own in [
        ModelError::config("credential_unavailable"),
        ModelError::call_failed("own", adam_protocol::FailureEffect::None, false, Some(5)),
        ModelError::AdmissionRefused {
            reason: "model_provider_rate_limited".into(),
            message: "own".into(),
            retryable: true,
        },
        ModelError::Aborted,
    ] {
        let before = format!("{own:?}");
        assert_eq!(format!("{:?}", plain(own)), before);
    }
}

/// Studio reads from the event whether the server refused the key. An earlier Studio reads it
/// from the same fields.
#[test]
fn a_refused_key_can_still_be_read_from_the_details() {
    let refused = |status, body: &str| {
        let failure = HarnessError::from(plain(answered("openai", status, body, None)));
        let details = json!(extract_model_call_error_details(&failure));
        details["upstreamType"] == "authentication_error"
            || details["responseBodySnippet"]
                .as_str()
                .is_some_and(names_key)
    };
    for body in [
        "Incorrect API key provided: {x}",
        r#"{"error":"Invalid API key {x}"}"#,
        r#"{"error":{"message":"{x}","code":"invalid_api_key"}}"#,
        r#"{"error":{"message":"Incorrect API key provided: {x}"}}"#,
        r#"{"message":"Incorrect API key provided: {x}"}"#,
        r#"{"error":{"message":"{x}","type":"authentication_error"}}"#,
    ] {
        assert!(refused(403, body), "{body}");
    }
    for body in [
        "",
        "{x}",
        r#"{"error":{"message":"The region is blocked {x}","type":"permission_error"}}"#,
    ] {
        assert!(!refused(403, body), "{body}");
    }
}
