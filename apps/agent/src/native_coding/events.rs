//! The session's JSONL events, in the shapes `coding::summarize` reads: Claude's `system`
//! init and `result`, plus one line for each tool call and wait. Every line grows the
//! output file, which is what the supervisor counts as progress.
use serde_json::{Value, json};
use std::io::Write;
use std::sync::Mutex;

/// Characters of a tool call's detail shown in its event line.
const DETAIL_CHARS: usize = 200;

pub(crate) struct Events {
    out: Mutex<Box<dyn Write + Send>>,
}

impl Events {
    pub(crate) fn stdout() -> Self {
        Self::to(Box::new(std::io::stdout()))
    }

    pub(crate) fn to(out: Box<dyn Write + Send>) -> Self {
        Self {
            out: Mutex::new(out),
        }
    }

    fn emit(&self, event: &Value) {
        let mut out = self
            .out
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Events are progress reports; a closed output must not stop the work.
        let _ = writeln!(out, "{event}").and_then(|()| out.flush());
    }

    pub(crate) fn init(&self, session: &str, model: &str) {
        self.emit(&json!({"type":"system","subtype":"init","session_id":session,"model":model}));
    }

    pub(crate) fn tool(&self, name: &str, detail: &str) {
        let detail: String = detail.chars().take(DETAIL_CHARS).collect();
        self.emit(&json!({"type":"tool_use","name":name,"detail":detail}));
    }

    pub(crate) fn text(&self, text: &str) {
        self.emit(&json!({"type":"assistant","text":text}));
    }

    /// A visible wait: the session continues by itself after `seconds`.
    pub(crate) fn waiting(&self, why: &str, seconds: u64) {
        self.emit(
            &json!({"type":"status","subtype":"waiting","message":why,"retry_in_seconds":seconds}),
        );
    }

    /// Something the person should know that does not stop the turn.
    pub(crate) fn notice(&self, message: &str) {
        self.emit(&json!({"type":"status","subtype":"notice","message":message}));
    }

    pub(crate) fn done(&self, session: &str, result: &str) {
        self.emit(&json!({"type":"result","subtype":"success","session_id":session,"is_error":false,"result":result}));
    }

    /// The turn ended without finishing; `result` is a sentence for the person.
    pub(crate) fn failed(&self, session: Option<&str>, result: &str) {
        self.emit(&json!({"type":"result","subtype":"error","session_id":session,"is_error":true,"result":result}));
    }
}
