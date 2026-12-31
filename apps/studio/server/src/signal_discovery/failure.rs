//! Why an analysis failed: the code a job saves, and the sentence a person reads for it.
use serde_json::Value;
use studio_core::error::ModelRefusal;

/// A failed turn whose own reason is missing or not a code.
const TURN_FAILED: &str = "agent_turn_failed";
/// The hand-off was turned off while the job waited or ran.
pub(super) const HANDOFF_OFF: &str = "handoff_off";

pub(super) struct Failure {
    /// Which path of the analysis failed. Signals groups the worker's errors by it.
    pub(super) path: &'static str,
    /// The most exact reason known, saved with the job.
    pub(super) code: String,
}

impl From<&'static str> for Failure {
    fn from(path: &'static str) -> Self {
        Self {
            path,
            code: path.into(),
        }
    }
}

impl Failure {
    /// A turn that did not end well, from the invocation's `error`: its typed code, else why
    /// Studio called it lost. The agent writes the code, so text that is not one is not kept.
    pub(super) fn turn(error: &Value) -> Self {
        let code = [&error["failure"]["code"], &error["reason"]]
            .into_iter()
            .find_map(|code| code.as_str().filter(|code| is_code(code)))
            .unwrap_or(TURN_FAILED);
        Self {
            path: TURN_FAILED,
            code: code.into(),
        }
    }
}

fn is_code(code: &str) -> bool {
    (1..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// What a person reads for a saved code. Jobs from before codes were saved have none.
pub(super) fn sentence(code: Option<&str>) -> &'static str {
    match code {
        None => "Hamster could not finish this investigation. The reason was not saved.",
        Some("job_expired") => {
            "This investigation did not finish within 2 hours, so Hamster stopped it."
        }
        Some("deadline_expired") => {
            "This investigation took longer than 5 minutes, so Hamster stopped it."
        }
        Some(
            "unparseable_reply"
            | "model_reply_empty"
            | "model_reply_unusable"
            | "model_reply_filtered",
        ) => "The model answered, but Hamster could not use the answer.",
        Some(HANDOFF_OFF) => "Incident analysis was turned off before this investigation finished.",
        Some(code)
            if matches!(
                code,
                "model_call_not_started"
                    | "model_call_rejected"
                    | "model_call_unavailable"
                    | "model_call_failed"
                    | "model_call_outcome_unknown"
                    | "model_configuration_invalid"
                    | "model_context_too_small"
                    | "model_access_refused"
                    | "model_request_refused"
                    | "model_choice_failed"
                    | "credential_unavailable"
            ) || ModelRefusal::from_code(code).is_some() =>
        {
            "Hamster could not use the model, so this investigation did not finish. If this \
             happens again, ask the people who run this Hamster installation to check the model \
             connection."
        }
        Some(_) => "Hamster could not finish this investigation.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_failed_turn_keeps_its_exact_code_and_never_its_text() {
        let code = |error| Failure::turn(&error).code;
        assert_eq!(
            code(json!({"message":"x","failure":{"code":"model_call_not_started"}})),
            "model_call_not_started"
        );
        assert_eq!(code(json!({"reason":"session_ended"})), "session_ended");
        for error in [
            Value::Null,
            json!({"message":"upstream said no"}),
            json!({"failure":{"code":"Upstream: key sk-1 refused"}}),
            json!({"failure":{"code":"a".repeat(65)}}),
            json!({"reason":""}),
        ] {
            assert_eq!(Failure::turn(&error).code, TURN_FAILED);
            assert_eq!(Failure::turn(&error).path, TURN_FAILED);
        }
    }

    #[test]
    fn a_refused_request_is_about_the_model_and_not_its_answer() {
        assert_eq!(
            sentence(Some("model_request_refused")),
            sentence(Some("model_access_refused"))
        );
    }

    #[test]
    fn each_code_reads_as_a_plain_sentence() {
        let known: Vec<&str> = [
            "job_expired",
            "deadline_expired",
            "unparseable_reply",
            "model_reply_empty",
            "model_call_not_started",
            "credential_unavailable",
            HANDOFF_OFF,
        ]
        .into_iter()
        .chain(ModelRefusal::ALL.iter().map(|refusal| refusal.code()))
        .collect();
        let general = sentence(Some("a_code_from_a_newer_agent"));
        assert_eq!(general, "Hamster could not finish this investigation.");
        assert_eq!(sentence(Some(TURN_FAILED)), general);
        assert!(sentence(None).ends_with("The reason was not saved."));
        for code in &known {
            let said = sentence(Some(code));
            assert_ne!(said, general, "{code}");
            assert!(!said.contains(code), "{said}");
            assert!(!said.contains("Send") && !said.contains("Chief"), "{said}");
        }
    }
}
