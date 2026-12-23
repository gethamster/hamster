//! Why a tool call failed, as a short code for its `agent.action` span.
//!
//! Adam reports every failed tool as `ACTION_RESULT_FAILED`. The tool knows the cause, so it
//! records a code here under the call's own identity, and the span takes it when it ends. A
//! code is a fixed name or an HTTP status: never the call's input, its result or its message.
use crate::client::CapabilityError;
use std::{
    collections::{HashMap, VecDeque},
    sync::Mutex,
};

/// Codes held for spans that have not ended yet.
const LIMIT: usize = 1024;

/// One call: its session, turn and call ID. Some models reuse call IDs between turns.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CallKey {
    pub(crate) session: String,
    pub(crate) turn: String,
    pub(crate) call: String,
}

#[derive(Default)]
struct Failures {
    codes: HashMap<CallKey, String>,
    order: VecDeque<CallKey>,
}

static FAILURES: Mutex<Option<Failures>> = Mutex::new(None);

pub(crate) fn record(key: CallKey, code: String) {
    let mut held = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    let held = held.get_or_insert_default();
    if held.codes.insert(key.clone(), code).is_none() {
        held.order.push_back(key);
    }
    while held.order.len() > LIMIT {
        if let Some(oldest) = held.order.pop_front() {
            held.codes.remove(&oldest);
        }
    }
}

pub(crate) fn take(key: &CallKey) -> Option<String> {
    let mut held = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    let held = held.as_mut()?;
    let code = held.codes.remove(key)?;
    held.order.retain(|other| other != key);
    Some(code)
}

/// The code for a failed tool call: Studio's own code, else its status, else the kind of
/// failure inside the agent.
pub(crate) fn code(error: &anyhow::Error) -> String {
    for cause in error.chain() {
        if let Some(refused) = cause.downcast_ref::<CapabilityError>() {
            return refused
                .code
                .clone()
                .unwrap_or_else(|| format!("studio_{}", refused.status.as_u16()));
        }
        if cause.is::<serde_json::Error>() {
            return "tool_input_invalid".into();
        }
        if cause.is::<reqwest::Error>() {
            return "studio_unreachable".into();
        }
    }
    "tool_failed".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    fn key(turn: &str) -> CallKey {
        CallKey {
            session: "failures-test".into(),
            turn: turn.into(),
            call: "search:0".into(),
        }
    }

    #[test]
    fn a_code_belongs_to_one_call_of_one_turn_and_is_taken_once() {
        record(key("one"), "studio_400".into());
        record(key("two"), "project_unclear".into());
        assert_eq!(take(&key("two")).as_deref(), Some("project_unclear"));
        assert_eq!(take(&key("one")).as_deref(), Some("studio_400"));
        assert_eq!(take(&key("one")), None);
    }

    #[test]
    fn a_code_never_holds_the_words_of_the_failure() {
        let refused = |code: Option<&str>| {
            anyhow::Error::from(CapabilityError {
                capability: "projects.search".into(),
                status: reqwest::StatusCode::BAD_REQUEST,
                message: "private words".into(),
                code: code.map(str::to_owned),
                retryable: None,
            })
        };
        assert_eq!(
            code(&refused(Some("search_query_missing"))),
            "search_query_missing"
        );
        assert_eq!(
            code(&Err::<(), _>(refused(None)).context("more").unwrap_err()),
            "studio_400"
        );
        let input = serde_json::from_str::<u8>("\"private words\"").unwrap_err();
        assert_eq!(code(&input.into()), "tool_input_invalid");
        assert_eq!(code(&anyhow::anyhow!("private words")), "tool_failed");
    }
}
