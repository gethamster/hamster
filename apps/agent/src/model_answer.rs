//! What the agent keeps of a model server's failed answer.
//!
//! Adam copies a failed answer into the turn's events, the stored session, the traces and its
//! log. The answer is the server's free text, so it ends here, where a model call returns.
//! The error that goes on holds the status, the codes of [`KNOWN`] and Hamster's own words.
//!
//! Adam sorts a failure by its status, by those codes and by a few phrases. The phrase its
//! rule looks for is written anew ([`phrase`]), so each failure is sorted as before.
//!
//! The agent holds only a reference to its key (`provider_environment`), so it could not find
//! the key in an answer. That is why no part of the answer is kept, also not in its own log.
// Match Adam’s public model boundary without changing its structured provider error.
#![allow(clippy::result_large_err)]

use crate::native_coding::hosted::over_context;
use adam::model::{
    ModelError, ModelResult, ModelStream, ModelStreamPart,
    resolve_framework_tool_from_upstream_type,
};
use adam_harness::{
    error::{ErrorShape, HarnessError},
    model_call_error::extract_unsupported_provider_tool_types,
    semantic_errors::summarize_known_error,
};
use futures::StreamExt;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use system_model_federation as broker;

/// The codes and types Adam, this agent or Studio act on, and those that tell an operator what
/// kind of failure it was. Any other one is written as [`unlisted`].
const KNOWN: &[&str] = &[
    // OpenAI and the servers that speak its API.
    "invalid_request_error",
    "invalid_api_key",
    "insufficient_quota",
    "rate_limit_exceeded",
    "rate_limit_error",
    "model_not_found",
    "server_error",
    "context_length_exceeded",
    "exceed_context_size_error",
    "invalid_prompt",
    "content_policy_violation",
    "content_filter",
    "cyber_policy",
    "bio_policy",
    "requests",
    "tokens",
    "error",
    "response.failed",
    // Anthropic.
    "authentication_error",
    "permission_error",
    "not_found_error",
    "request_too_large",
    "api_error",
    "overloaded_error",
    "timeout_error",
    "billing_error",
    // Vercel's AI Gateway.
    "internal_server_error",
    "insufficient_funds",
    "quota_for_entity_exceeded",
    // Google.
    "INVALID_ARGUMENT",
    "FAILED_PRECONDITION",
    "UNAUTHENTICATED",
    "PERMISSION_DENIED",
    "NOT_FOUND",
    "RESOURCE_EXHAUSTED",
    "INTERNAL",
    "UNAVAILABLE",
    "DEADLINE_EXCEEDED",
    "CONTINUATION_LOOP",
    "CONTINUATION_FAILED",
    // The model broker.
    "model_broker_error",
    broker::OUTCOME_UNKNOWN,
    broker::PROVIDER_RATE_LIMITED,
    broker::CLASS_CREDIT,
    broker::CLASS_KEY,
    broker::CLASS_BUSY,
    broker::CLASS_PROVIDER,
    broker::CLASS_OTHER,
    broker::CLASS_BILLING,
    broker::CLASS_BILLING_ENDED,
    broker::CLASS_CREDIT_HELD,
    // The sandbox's network supervisor (`budgets::sandbox_credential_refusal`).
    "credential_unavailable",
    "credential_endpoint_mismatch",
    "credential_placement_mismatch",
];

/// How a server says that it does not know the key. Studio looks for the same words
/// (`failed_event::key_refused`).
const KEY_REFUSALS: [&str; 3] = ["invalid_api_key", "invalid api key", "incorrect api key"];
const KEY_REFUSED: &str = "The model server refused the key.";
const BROKEN_OFF: &str = "The model server broke off its answer with an error.";

/// The result of a model call without a failed answer's own text, also when the failure comes
/// inside the stream.
pub(crate) fn kept(result: ModelResult<ModelStream>) -> ModelResult<ModelStream> {
    match result {
        Ok(stream) => Ok(stream.map(part).boxed()),
        Err(error) => Err(plain(error)),
    }
}

fn part(part: ModelResult<ModelStreamPart>) -> ModelResult<ModelStreamPart> {
    match part {
        Ok(ModelStreamPart::Error {
            message,
            error_type,
        }) => {
            let error_type = error_type.as_deref().map(token);
            let failure = HarnessError::Shape(ErrorShape {
                message: message.clone(),
                error_type: error_type.clone(),
                ..Default::default()
            });
            Ok(ModelStreamPart::Error {
                message: phrase(&failure, None, &message)
                    .unwrap_or(BROKEN_OFF)
                    .to_owned(),
                error_type,
            })
        }
        Ok(part) => Ok(part),
        Err(error) => Err(plain(error)),
    }
}

/// `error` without anything the server wrote. An error of the agent's own stays as it is.
pub(crate) fn plain(error: ModelError) -> ModelError {
    match error {
        ModelError::ApiCall { .. } => answer(error),
        // Inside a stream this is the text of the provider's own error event.
        ModelError::Other(message) => ModelError::Other(
            phrase(&HarnessError::message(message.clone()), None, &message)
                .unwrap_or(BROKEN_OFF)
                .to_owned(),
        ),
        // The parser's message can quote what it read.
        ModelError::Parse { provider, .. } => ModelError::Parse {
            provider,
            message: "the answer could not be read".into(),
        },
        own => own,
    }
}

fn answer(error: ModelError) -> ModelError {
    let shared = Arc::new(error);
    let failure = HarnessError::Model(shared.clone());
    let ModelError::ApiCall {
        provider,
        status,
        message,
        body,
        data,
        retryable,
    } = shared.as_ref()
    else {
        unreachable!("only an answer is made plain");
    };
    let known = phrase(&failure, Some(*status), message);
    let words = known.unwrap_or_else(|| sentence(*status));
    let read = data
        .as_ref()
        .cloned()
        .or_else(|| serde_json::from_str(body).ok());
    let mut kept = read.as_ref().map(|answer| codes(answer, words));
    let mut said = kept.clone();
    if *status == 403 && [message, body].iter().any(|text| names_key(text)) {
        say_key_refused(&mut said, words);
    }
    if let Some(Value::Object(kept)) = &mut kept {
        let tools: Vec<_> = extract_unsupported_provider_tool_types(&failure)
            .into_iter()
            .filter(|kind| resolve_framework_tool_from_upstream_type(kind).is_some())
            .map(|kind| format!("tool type '{kind}' is not supported"))
            .collect();
        if !tools.is_empty() {
            kept.insert("unsupported".into(), json!(tools));
        }
    }
    let error = kept.as_ref().map(|kept| kept.get("error").unwrap_or(kept));
    tracing::warn!(
        %provider,
        status,
        code = error.and_then(|error| error["code"].as_str()).unwrap_or("-"),
        kind = error.and_then(|error| error["type"].as_str()).unwrap_or("-"),
        "the model server answered with an error; its own words are not kept"
    );
    ModelError::ApiCall {
        provider: provider.clone(),
        status: *status,
        message: words.to_owned(),
        body: said.map(|said| said.to_string()).unwrap_or_default(),
        data: kept,
        retryable: *retryable,
    }
}

/// The parts of an answer that Adam and the agent read, with only known codes in them.
fn codes(answer: &Value, words: &str) -> Value {
    let Value::Object(fields) = answer else {
        return json!({});
    };
    let mut kept = Map::new();
    for (key, value) in fields {
        let value = match (key.as_str(), value) {
            ("error" | "response", Value::Object(_)) => codes(value, words),
            // Some servers and the sandbox's supervisor answer `{"error": "<code or text>"}`.
            ("error", Value::String(text)) if KNOWN.contains(&text.as_str()) => json!(text),
            ("error" | "message", Value::String(_)) => json!(words),
            ("type" | "code" | "class", Value::String(text)) => json!(token(text)),
            ("code" | "retryAfterMs", Value::Number(number)) => json!(number),
            _ => continue,
        };
        kept.insert(key.clone(), value);
    }
    Value::Object(kept)
}

/// A known code as it is. An unknown one keeps only what Adam reads from its form: a gateway
/// error's type ends with `_error`.
fn token(text: &str) -> String {
    match text {
        "" => "",
        known if KNOWN.contains(&known) => known,
        kind if kind.ends_with("_error") => "unlisted_error",
        _ => "unlisted",
    }
    .to_owned()
}

/// Puts the code for a refused key into the body Studio reads, where the server said so only
/// in its text. Adam reads the codes from the answer's data, which stays as it was.
fn say_key_refused(said: &mut Option<Value>, words: &str) {
    let said = said.get_or_insert_with(|| json!({}));
    if !said["error"].is_object() {
        said["error"] = json!({"message": words});
    }
    said["error"]["code"] = json!(KEY_REFUSALS[0]);
}

fn names_key(text: &str) -> bool {
    let text = text.to_lowercase();
    KEY_REFUSALS.iter().any(|words| text.contains(words))
}

fn sentence(status: u16) -> &'static str {
    match status {
        401 => KEY_REFUSED,
        408 | 504 => "The model server did not answer in time.",
        429 => "The model server limits calls.",
        500.. => "The model server has a problem.",
        _ => "The model server did not accept the call.",
    }
}

/// The words by which Adam's catalog and the built-in coding session sort this failure, when
/// they read the message and not only a code. `None`: they do not read it.
fn phrase(failure: &HarnessError, status: Option<u16>, message: &str) -> Option<&'static str> {
    let gateway = message.to_lowercase().contains("ai gateway authentication");
    let known = summarize_known_error(failure).map(|summary| summary.id);
    match known.as_deref() {
        Some("gateway-billing-required") => {
            Some("AI Gateway requires a valid credit card on file.")
        }
        Some("gateway-credit-exhausted") => Some("A positive credit balance is required."),
        Some("gateway-budget-exhausted") => Some("Project budget exceeded."),
        Some("gateway-free-tier-model-restricted") => {
            Some("Free tier users do not have access to this model.")
        }
        Some("gateway-free-tier-rate-limited") => {
            Some("Free tier requests on this model are rate-limited.")
        }
        Some("gateway-auth-invalid-api-key") if gateway => {
            Some("AI Gateway authentication failed: Invalid API key.")
        }
        Some("gateway-auth-invalid-api-key") => Some("The model server answered: Invalid API key."),
        Some("gateway-auth-invalid-oidc-token") if gateway => {
            Some("AI Gateway authentication failed: Invalid OIDC token.")
        }
        Some("gateway-auth-invalid-oidc-token") => {
            Some("The model server answered: Invalid OIDC token.")
        }
        Some("gateway-auth-missing-credentials") if gateway => {
            Some("AI Gateway authentication failed.")
        }
        Some("model-context-overflow") if over_context(message) => {
            Some("The request exceeds the context window of the model.")
        }
        // The built-in coding session does not read these as an overflow.
        Some("model-context-overflow") => Some("The input is too long for the model."),
        Some("model-provider-api-key-missing") => Some("The API key is missing."),
        Some("model-request-content-policy-refused") => {
            Some("The request was blocked by content filtering policy.")
        }
        // Adam compares these exactly.
        Some("network-request-failed") => ["fetch failed", "socket hang up", "terminated"]
            .into_iter()
            .find(|exact| *exact == message.trim()),
        _ if matches!(status, Some(400 | 413)) && over_context(message) => {
            Some("The model server names its context window.")
        }
        _ => None,
    }
}

#[cfg(test)]
#[path = "model_answer_tests.rs"]
mod tests;
