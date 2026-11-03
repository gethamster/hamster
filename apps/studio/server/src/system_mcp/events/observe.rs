//! What a subscriber observes. Each event reduces the same stored status its read
//! returns (`read discovery/<invocationId>`, `read threads/<threadId>`) to a comparable key, derives the changes
//! between two keys, and shapes the delivered payload. Agent-written text is untrusted
//! content: it is marked as such and truncated.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::system_mcp::tools::{DISCOVERY_UNTRUSTED, THREAD_UNTRUSTED};

/// Longest piece of agent-written text a payload carries, in characters.
pub const TEXT_LIMIT: usize = 4000;

fn digest(value: &Value) -> String {
    hex::encode(Sha256::digest(value.to_string().as_bytes()))[..16].to_owned()
}

fn truncated(text: &str) -> (String, bool) {
    let mut chars = text.chars();
    let kept: String = chars.by_ref().take(TEXT_LIMIT).collect();
    let cut = chars.next().is_some();
    (kept, cut)
}

/// Truncate the string at `object[key]`, recording a cut in `object["truncated"]`.
fn truncate_field(object: &mut Value, key: &str) {
    if let Some(text) = object.get(key).and_then(Value::as_str) {
        let (kept, cut) = truncated(text);
        object[key] = json!(kept);
        if cut {
            object["truncated"] = json!(true);
        }
    }
}

/// A Discovery ask as `read discovery/<invocationId>` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvocationKey {
    pub status: String,
    /// What distinguishes two reports of the same status: the pending requests, the answer
    /// or the error.
    pub detail: String,
}

impl InvocationKey {
    pub fn of(status: &Value) -> Self {
        let name = status["status"].as_str().unwrap_or("working").to_owned();
        let detail = match name.as_str() {
            "input_required" => {
                let mut ids: Vec<&String> = status["inputRequests"]
                    .as_object()
                    .map(|requests| requests.keys().collect())
                    .unwrap_or_default();
                ids.sort();
                digest(&json!(ids))
            }
            "completed" => digest(&status["result"]),
            "failed" => digest(&status["error"]),
            _ => String::new(),
        };
        Self {
            status: name,
            detail,
        }
    }

    /// `completed`, `input_required` or `failed`, once per distinct report.
    pub fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        if previous == Some(now) {
            return Vec::new();
        }
        match now.status.as_str() {
            "completed" => vec!["completed"],
            "input_required" => vec!["input_required"],
            "failed" => vec!["failed"],
            _ => Vec::new(),
        }
    }
}

/// The `discovery.updated` payload: the `read discovery/<invocationId>` result and the change.
pub fn invocation_payload(change: &str, status: &Value) -> Value {
    let mut data = status.clone();
    let Some(object) = data.as_object_mut() else {
        return json!({"change": change});
    };
    object.remove("pollAfterMs");
    object.insert("change".into(), json!(change));
    if let Some(result) = object.get_mut("result") {
        let text_only = result
            .as_object()
            .is_some_and(|r| r.len() == 1 && r.get("text").is_some_and(Value::is_string));
        if text_only {
            truncate_field(result, "text");
        } else {
            let serialized = result.to_string();
            let (kept, cut) = truncated(&serialized);
            if cut {
                *result = json!({"text": kept, "truncated": true});
            }
        }
    }
    if let Some(error) = object.get_mut("error") {
        truncate_field(error, "message");
    }
    if let Some(requests) = object
        .get_mut("inputRequests")
        .and_then(Value::as_object_mut)
    {
        for request in requests.values_mut() {
            truncate_field(request, "prompt");
        }
    }
    let carried: Vec<&str> = DISCOVERY_UNTRUSTED
        .into_iter()
        .filter(|field| object.contains_key(*field))
        .collect();
    if !carried.is_empty() {
        object.insert("untrusted".into(), json!(carried));
    }
    data
}

/// A delivery thread as `read threads/<threadId>` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadKey {
    pub state: String,
    /// Questions waiting for an answer, by ID.
    pub questions: Vec<String>,
    pub results: usize,
}

impl ThreadKey {
    pub fn of(status: &Value) -> Self {
        let mut questions: Vec<String> = open_questions(status)
            .filter_map(|q| q["id"].as_str().map(str::to_owned))
            .collect();
        questions.sort();
        Self {
            state: status["state"].as_str().unwrap_or("queued").to_owned(),
            questions,
            results: status["results"].as_array().map_or(0, Vec::len),
        }
    }

    /// Changes in delivery order. A thread first seen is compared with a queued one.
    pub fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        let queued = Self {
            state: "queued".into(),
            questions: Vec::new(),
            results: 0,
        };
        let before = previous.unwrap_or(&queued);
        let mut out = Vec::new();
        if now.questions.iter().any(|q| !before.questions.contains(q)) {
            out.push("question");
        }
        if now.state != before.state {
            match now.state.as_str() {
                "running" => out.push("started"),
                "ready" => out.push("ready"),
                "blocked" => out.push("blocked"),
                "completed" => out.push("completed"),
                "failed" => out.push("failed"),
                _ => {}
            }
        }
        out
    }
}

fn open_questions(status: &Value) -> impl Iterator<Item = &Value> {
    status["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|q| q["answer"].is_null())
}

/// The `thread.updated` payload: the change and the parts of `read threads/<threadId>` a client
/// acts on. `read threads/<threadId>` returns the rest.
pub fn thread_payload(change: &str, status: &Value) -> Value {
    let (progress, cut) = truncated(status["progress"].as_str().unwrap_or_default());
    let questions: Vec<Value> = open_questions(status)
        .map(|q| {
            let mut question = json!({"id": q["id"], "question": q["question"]});
            truncate_field(&mut question, "question");
            question
        })
        .collect();
    let results: Vec<Value> = status["results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let mut result = Map::new();
            for key in ["fileId", "title", "path", "revision"] {
                if let Some(value) = r.get(key) {
                    result.insert(key.into(), value.clone());
                }
            }
            Value::Object(result)
        })
        .collect();
    let deliveries: Vec<Value> = status["deliveries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["state"] != "delivered")
        .cloned()
        .collect();
    let mut data = json!({
        "threadId": status["threadId"],
        "change": change,
        "state": status["state"],
        "progress": progress,
        "questions": questions,
        "results": results,
        "deliveries": deliveries,
    });
    let carried: Vec<&str> = THREAD_UNTRUSTED
        .into_iter()
        .filter(|field| data.get(field).is_some())
        .collect();
    data["untrusted"] = json!(carried);
    if cut {
        data["progressTruncated"] = json!(true);
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invocation_reports_each_distinct_outcome_once() {
        let working = InvocationKey::of(&json!({"status":"working","pollAfterMs":2000}));
        assert!(InvocationKey::changes(None, &working).is_empty());
        let asking = InvocationKey::of(
            &json!({"status":"input_required","inputRequests":{"q1":{"prompt":"?"}}}),
        );
        assert_eq!(
            InvocationKey::changes(Some(&working), &asking),
            vec!["input_required"]
        );
        assert!(InvocationKey::changes(Some(&asking), &asking).is_empty());
        let asking_again = InvocationKey::of(
            &json!({"status":"input_required","inputRequests":{"q1":{},"q2":{}}}),
        );
        assert_eq!(
            InvocationKey::changes(Some(&asking), &asking_again),
            vec!["input_required"]
        );
        let done = InvocationKey::of(&json!({"status":"completed","result":{"text":"A"}}));
        assert_eq!(InvocationKey::changes(None, &done), vec!["completed"]);
        assert!(InvocationKey::changes(Some(&done), &done).is_empty());
        let failed = InvocationKey::of(&json!({"status":"failed","error":{"message":"x"}}));
        assert_eq!(InvocationKey::changes(Some(&done), &failed), vec!["failed"]);
        let stored: InvocationKey =
            serde_json::from_str(&serde_json::to_string(&failed).unwrap()).unwrap();
        assert_eq!(stored, failed);
    }

    #[test]
    fn invocation_payloads_mark_and_truncate_agent_text() {
        let long = "x".repeat(TEXT_LIMIT + 10);
        let id = "6c1b1f2e-0000-4000-8000-000000000001";
        let data = invocation_payload(
            "completed",
            &json!({"invocationId":id,"status":"completed","createdAt":"t","result":{"text":long}}),
        );
        assert_eq!(data["change"], "completed");
        assert_eq!(data["invocationId"], id);
        assert_eq!(
            data["result"]["text"].as_str().unwrap().chars().count(),
            TEXT_LIMIT
        );
        assert_eq!(data["result"]["truncated"], true);
        assert_eq!(data["untrusted"], json!(["result"]));
        let structured = invocation_payload(
            "completed",
            &json!({"status":"completed","result":{"items":[long]}}),
        );
        assert_eq!(structured["result"]["truncated"], true);
        let small = invocation_payload(
            "completed",
            &json!({"status":"completed","result":{"ok":1}}),
        );
        assert_eq!(small["result"], json!({"ok":1}));
        let asking = invocation_payload(
            "input_required",
            &json!({"status":"input_required","inputRequests":{"q":{"prompt":long}},"pollAfterMs":1}),
        );
        assert!(asking.get("pollAfterMs").is_none());
        assert_eq!(asking["inputRequests"]["q"]["truncated"], true);
        assert_eq!(asking["untrusted"], json!(["inputRequests"]));
    }

    fn thread(state: &str, questions: Value, results: usize) -> Value {
        json!({"threadId":"t","state":state,"progress":"p","questions":questions,"results":vec![json!({"fileId":"f","title":"Delivery result","path":"x.md","revision":"r","deliveryPrincipal":"hidden"}); results],"deliveries":[{"id":"d","state":"delivered"},{"id":"e","state":"exhausted"}]})
    }

    #[test]
    fn thread_transitions_follow_the_stored_state() {
        let running = ThreadKey::of(&thread("running", json!([]), 0));
        assert_eq!(ThreadKey::changes(None, &running), vec!["started"]);
        assert!(ThreadKey::changes(Some(&running), &running).is_empty());
        let asked = ThreadKey::of(&thread(
            "waiting",
            json!([{"id":"q1","question":"Which?","answer":null},{"id":"q0","question":"Old","answer":"done"}]),
            0,
        ));
        assert_eq!(asked.questions, vec!["q1"]);
        assert_eq!(ThreadKey::changes(Some(&running), &asked), vec!["question"]);
        let ready = ThreadKey::of(&thread("ready", json!([]), 0));
        assert_eq!(ThreadKey::changes(Some(&asked), &ready), vec!["ready"]);
        let done = ThreadKey::of(&thread("completed", json!([]), 1));
        assert_eq!(ThreadKey::changes(Some(&ready), &done), vec!["completed"]);
        for (state, change) in [("failed", "failed"), ("blocked", "blocked")] {
            let now = ThreadKey::of(&thread(state, json!([]), 0));
            assert_eq!(ThreadKey::changes(Some(&running), &now), vec![change]);
        }
        let queued = ThreadKey::of(&thread("queued", json!([]), 0));
        assert!(ThreadKey::changes(Some(&ready), &queued).is_empty());
    }

    #[test]
    fn thread_payloads_carry_what_a_client_acts_on() {
        let long = "q".repeat(TEXT_LIMIT + 1);
        let data = thread_payload(
            "question",
            &thread(
                "waiting",
                json!([{"id":"q1","question":long,"answer":null}]),
                1,
            ),
        );
        assert_eq!(data["change"], "question");
        assert_eq!(data["questions"][0]["id"], "q1");
        assert_eq!(data["questions"][0]["truncated"], true);
        assert_eq!(
            data["results"][0],
            json!({"fileId":"f","title":"Delivery result","path":"x.md","revision":"r"})
        );
        assert_eq!(data["deliveries"], json!([{"id":"e","state":"exhausted"}]));
        assert_eq!(
            data["untrusted"],
            json!(["results", "progress", "questions"])
        );
    }
}
