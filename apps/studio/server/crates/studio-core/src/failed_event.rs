//! What Studio keeps of an agent's failed event.
//!
//! The agent takes a model server's own words out of a failure before it writes the event. An
//! agent from before that copies them into `message` and `details`, and such events are also
//! stored. That text is the server's own, so [`without_answer`] takes
//! those fields out before an event is stored, and again where stored events are read or sent.
//!
//! Whether the server refused the key can only be read from its answer. It is decided first
//! and stays as `details.keyRefused`, which every reader uses.

use serde_json::{Map, Value, json};

use crate::error::ModelRefusal;
use crate::turn_failure::TurnFailure;

/// The fields of a failure Studio and its readers use, besides `message`, `details` and the
/// typed `failure`, whose sentences are the harness's own.
const FIELDS: [&str; 6] = [
    "code",
    "failure",
    "sequence",
    "sessionId",
    "stepIndex",
    "turnId",
];

/// The fields of `details` that say what kind of failure it was and never hold an answer.
const DETAILS: [&str; 9] = [
    "errorId",
    "finishReason",
    "keyRefused",
    "name",
    "personFacingReason",
    "retryable",
    "semanticErrorId",
    "statusCode",
    "upstreamStatusCode",
];

/// The server chooses its error's type, so only the types that are well known stay.
const UPSTREAM_TYPES: [&str; 14] = [
    "api_error",
    "authentication_error",
    "billing_error",
    "internal_server_error",
    "invalid_request_error",
    "model_broker_error",
    "model_not_found",
    "not_found_error",
    "overloaded_error",
    "permission_error",
    "rate_limit_error",
    "rate_limit_exceeded",
    "server_error",
    "timeout_error",
];

/// How a model server's answer says that it does not know the key.
const KEY_REFUSALS: [&str; 3] = ["invalid_api_key", "invalid api key", "incorrect api key"];

/// Whether the model server refused the key of the call that `data` records. A 401 is always
/// about the key. A 403 can also be a permission, a region or a blocked request, so it counts
/// only when the server's answer names the key.
pub fn key_refused(data: &Value) -> bool {
    let details = &data["details"];
    if let Some(refused) = details["keyRefused"].as_bool() {
        return refused;
    }
    let status = details["statusCode"]
        .as_u64()
        .or_else(|| data["failure"]["upstreamStatus"].as_u64());
    match status {
        Some(401) => true,
        Some(403) => {
            details["upstreamType"] == "authentication_error"
                || ["upstreamMessage", "responseBodySnippet"]
                    .iter()
                    .filter_map(|field| details[*field].as_str())
                    .map(str::to_lowercase)
                    .any(|answer| KEY_REFUSALS.iter().any(|words| answer.contains(words)))
        }
        _ => false,
    }
}

/// Takes a model server's own words out of `event`, when it is a failure or carries one of a
/// helper agent. Every other event stays as it is and costs one look at its type. An event
/// that was taken through here before comes out the same.
pub fn without_answer(event: &mut Value) {
    match event["type"].as_str() {
        Some("step.failed" | "turn.failed" | "session.failed") => {
            let data = &event["data"];
            if data.is_object() {
                event["data"] = kept(data);
            }
        }
        Some("subagent.event") => {
            if let Some(event) = event.pointer_mut("/data/event") {
                without_answer(event);
            }
        }
        _ => {}
    }
}

fn kept(data: &Value) -> Value {
    let mut kept = chosen(data, &FIELDS);
    // An earlier agent sends Studio's own sentence, or the sandbox's code, as the message.
    let message = data["message"]
        .as_str()
        .filter(|message| ModelRefusal::is_own_message(message))
        .map_or_else(|| TurnFailure::from_data(data).reason, str::to_owned);
    kept.insert("message".into(), json!(message));
    if data["details"].is_object() {
        let mut details = chosen(&data["details"], &DETAILS);
        for field in ["gatewayType", "upstreamType"] {
            if let Some(kind) = data["details"][field]
                .as_str()
                .filter(|kind| UPSTREAM_TYPES.contains(kind))
            {
                details.insert(field.into(), json!(kind));
            }
        }
        if key_refused(data) {
            details.insert("keyRefused".into(), json!(true));
        }
        kept.insert("details".into(), Value::Object(details));
    } else if key_refused(data) {
        kept.insert("details".into(), json!({"keyRefused": true}));
    }
    Value::Object(kept)
}

fn chosen(from: &Value, fields: &[&str]) -> Map<String, Value> {
    fields
        .iter()
        .filter_map(|field| Some(((*field).to_owned(), from.get(field)?.clone())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key and a text only the server wrote.
    const KEY: &str = "made-up-key-4417";
    const TEXT: &str = "SERVER-ANSWER-7731";

    /// A failed turn as an earlier agent writes it: the server's text is in every
    /// field that can hold it.
    fn failed(kind: &str, status: u16, upstream_type: &str, words: &str) -> Value {
        let answer = format!("{words} {TEXT} {KEY}");
        json!({"type":kind,"meta":{"id":"evt_1","at":"2026-12-30T10:00:00Z"},"data":{
            "code":"MODEL_CALL_FAILED","message":answer,"turnId":"turn_1","sequence":4,"note":answer,
            "details":{
                "errorId":"e1","name":"Model provider API error","message":answer,"detail":answer,
                "hint":answer,"statusCode":status,"upstreamStatusCode":status,
                "upstreamType":upstream_type,"gatewayType":upstream_type,"gatewayName":answer,
                "apiErrorMessage":answer,"upstreamMessage":answer,"generationId":KEY,
                "responseBodySnippet":json!({"error":{"message":answer}}).to_string()},
            "failure":{"code":"model_call_rejected","effect":"none","retryable":false,
                "upstreamStatus":status,"reason":"The call was rejected.","next":"Check it."}}})
    }

    fn cleaned(mut event: Value) -> Value {
        without_answer(&mut event);
        event
    }

    #[test]
    fn no_field_of_a_failure_keeps_the_servers_words() {
        for kind in ["step.failed", "turn.failed", "session.failed"] {
            for upstream_type in ["invalid_request_error", KEY] {
                let event = cleaned(failed(kind, 400, upstream_type, "Bad request"));
                let text = event.to_string();
                assert!(!text.contains(KEY) && !text.contains(TEXT), "{text}");
            }
        }
    }

    #[test]
    fn a_failure_keeps_what_explains_it() {
        let before = failed("turn.failed", 400, "invalid_request_error", "Bad request");
        let after = cleaned(before.clone());
        assert_eq!(after["meta"], before["meta"]);
        assert_eq!(after["data"]["failure"], before["data"]["failure"]);
        assert_eq!(after["data"]["code"], "MODEL_CALL_FAILED");
        assert_eq!(after["data"]["turnId"], "turn_1");
        assert_eq!(after["data"]["sequence"], 4);
        assert_eq!(
            after["data"]["message"],
            "The model call was rejected before the model answered."
        );
        assert_eq!(
            after["data"]["details"],
            json!({"errorId":"e1","name":"Model provider API error","statusCode":400,
                "upstreamStatusCode":400,"upstreamType":"invalid_request_error",
                "gatewayType":"invalid_request_error"})
        );
        // Every reader reads the same failure as before.
        assert_eq!(
            TurnFailure::from_event(&after),
            TurnFailure::from_event(&before)
        );
    }

    #[test]
    fn a_refused_key_is_decided_before_the_answer_goes() {
        for (status, upstream_type, words, refused) in [
            (401, "invalid_request_error", "No auth", true),
            (403, "authentication_error", "No", true),
            (
                403,
                "invalid_request_error",
                "Incorrect API key provided",
                true,
            ),
            (403, "invalid_request_error", "invalid_api_key", true),
            (403, "permission_error", "This key has no access", false),
            (400, "invalid_request_error", "Invalid API key", false),
        ] {
            let before = failed("turn.failed", status, upstream_type, words);
            assert_eq!(key_refused(&before["data"]), refused, "{status} {words}");
            let once = cleaned(before);
            assert_eq!(key_refused(&once["data"]), refused, "{status} {words}");
            assert_eq!(
                once["data"]["details"]["keyRefused"],
                if refused { json!(true) } else { Value::Null }
            );
            assert_eq!(
                cleaned(once.clone()),
                once,
                "the second time changes nothing"
            );
        }
    }

    #[test]
    fn a_status_in_the_typed_failure_alone_is_enough() {
        let event = cleaned(
            json!({"type":"turn.failed","data":{"code":"MODEL_CALL_FAILED",
            "failure":{"code":"model_call_rejected","upstreamStatus":401}}}),
        );
        assert_eq!(event["data"]["details"], json!({"keyRefused":true}));
    }

    /// An earlier agent says why only in the message, in words Studio knows exactly.
    #[test]
    fn studios_own_message_stays() {
        for own in [
            "credential_unavailable",
            ModelRefusal::TeamModelBusy.sentence(),
            ModelRefusal::EARLIER_SENTENCES[0],
        ] {
            let before =
                json!({"type":"turn.failed","data":{"code":"MODEL_CALL_FAILED","message":own}});
            let after = cleaned(before.clone());
            assert_eq!(after["data"]["message"], own);
            assert_eq!(
                TurnFailure::from_event(&after),
                TurnFailure::from_event(&before)
            );
        }
    }

    #[test]
    fn a_helper_agents_failure_is_covered_and_other_events_stay() {
        let nested = |event: Value| json!({"type":"subagent.event","data":{"callId":"c1","subagentName":"helper","event":event}});
        let inner = failed("step.failed", 401, "authentication_error", "No");
        let text = cleaned(nested(nested(inner))).to_string();
        assert!(!text.contains(KEY) && !text.contains(TEXT), "{text}");
        for event in [
            json!({"type":"message.completed","data":{"message":TEXT,"details":{"upstreamMessage":TEXT}}}),
            json!({"type":"turn.failed"}),
            json!({"type":"subagent.event"}),
            json!("text"),
            Value::Null,
        ] {
            assert_eq!(cleaned(event.clone()), event);
        }
    }

    /// A page of stored history is read with one look at each event's type.
    #[test]
    #[ignore = "a measurement: run it with --release --ignored --nocapture"]
    fn cost_of_a_long_history() {
        let text = "words ".repeat(40);
        let mut events: Vec<Value> = (0..50_000)
            .map(|index| {
                if index % 100 == 0 {
                    failed("turn.failed", 401, "authentication_error", "No")
                } else {
                    json!({"type":"message.appended","data":{"messageDelta":text,"sequence":index}})
                }
            })
            .collect();
        let started = std::time::Instant::now();
        events.iter_mut().for_each(without_answer);
        println!(
            "50000 events, 500 of them failures: {:?}",
            started.elapsed()
        );
    }
}
