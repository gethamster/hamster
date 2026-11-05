//! What a subscriber observes. Each event reduces the same stored status its read
//! returns (`read discovery/<invocationId>`, `read threads/<threadId>`,
//! `read knowledge/<documentId>`) to a comparable key, derives the changes between two keys,
//! and shapes the delivered payload. Agent-written text is untrusted content: it is marked as
//! such and truncated.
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
    /// What a working ask last reported doing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub progress: String,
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
        let progress = match status["progress"]["summary"].as_str() {
            Some(summary) if name == "working" => digest(&json!(summary)),
            _ => String::new(),
        };
        Self {
            status: name,
            detail,
            progress,
        }
    }

    /// `completed`, `input_required` or `failed`, once per distinct report, and `progress`
    /// when a tracked working ask reports something new.
    pub fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        if previous == Some(now) {
            return Vec::new();
        }
        match now.status.as_str() {
            "completed" => vec!["completed"],
            "input_required" => vec!["input_required"],
            "failed" => vec!["failed"],
            _ if !now.progress.is_empty()
                && previous.is_none_or(|before| before.progress != now.progress) =>
            {
                vec!["progress"]
            }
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
    /// What a running thread last reported.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub progress: String,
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
            progress: match status["progress"].as_str() {
                Some(text) if !text.is_empty() && status["state"] == "running" => {
                    digest(&json!(text))
                }
                _ => String::new(),
            },
        }
    }

    /// Changes in delivery order. A thread first seen is compared with a queued one.
    pub fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        let queued = Self {
            state: "queued".into(),
            questions: Vec::new(),
            results: 0,
            progress: String::new(),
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
        if out.is_empty() && !now.progress.is_empty() && now.progress != before.progress {
            out.push("progress");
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
            let mut question = json!({"id": q["id"], "question": q["question"], "respondentId": q["respondentId"]});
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

/// The standing of a document the member can no longer read, or that no longer exists.
pub const GONE: &str = "gone";

/// A knowledge document as `read knowledge/<documentId>` reports it to one member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionKey {
    /// `proposed`, `accepted`, `historical`, `reference`, or `gone`.
    pub standing: String,
    /// Whether the member may accept or reject proposals.
    pub decider: bool,
}

impl DecisionKey {
    /// `status` is the `knowledge.get` result (or a listed summary as its `document`), with
    /// Studio's `decider`.
    pub fn of(status: &Value) -> Self {
        Self {
            standing: status["document"]["standing"]
                .as_str()
                .unwrap_or(GONE)
                .to_owned(),
            decider: status["decider"] == true,
        }
    }

    fn waiting(&self) -> bool {
        self.standing == "proposed" && self.decider
    }

    /// `requested` when a proposal starts waiting for a member who may decide it; then, only
    /// for that member, `accepted`, `rejected` (a rejected proposal is historical) or
    /// `withdrawn` (removed, unreadable, or no longer proposed).
    pub fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        let was_waiting = previous.is_some_and(Self::waiting);
        if now.waiting() {
            return if was_waiting {
                Vec::new()
            } else {
                vec!["requested"]
            };
        }
        if !was_waiting {
            return Vec::new();
        }
        match now.standing.as_str() {
            "accepted" => vec!["accepted"],
            "historical" => vec!["rejected"],
            GONE | "reference" => vec!["withdrawn"],
            _ => Vec::new(),
        }
    }
}

/// The `decision.requested` payload: the change, the document's standing and whether this
/// member can decide it now. A document the member can no longer read carries nothing of it.
pub fn decision_payload(change: &str, status: &Value) -> Value {
    let document = &status["document"];
    let standing = document["standing"].as_str().unwrap_or(GONE);
    let mut data = json!({"documentId": document["id"], "change": change, "standing": standing, "untrusted": []});
    if standing == GONE {
        return data;
    }
    data["canDecide"] = json!(status["decider"] == true && standing == "proposed");
    if document["title"].is_string() {
        data["title"] = document["title"].clone();
        truncate_field(&mut data, "title");
        data["untrusted"] = json!(["title"]);
    }
    data
}

/// A plain-language line for the person and the System call that acts on the change, for
/// receivers that hand events to an agent (a Grok routine, a Cursor automation). Built only
/// from the change and IDs, never from agent-written text.
pub fn guide(event: &str, change: &str, data: &Value, actor: uuid::Uuid) -> (String, String) {
    let first_key = |field: &str| {
        data[field]
            .as_object()
            .and_then(|map| map.keys().next().cloned())
    };
    if event == super::DECISION_REQUESTED {
        let document = data["documentId"].as_str().unwrap_or_default();
        let read = format!("read knowledge/{document}");
        return match change {
            // Text only: some hosts (OpenAI dots) end the run silently on a card result, so
            // the card waits for the person to ask for it.
            "requested" => (
                "A proposal is waiting for you to accept or reject it.".into(),
                format!(
                    "Tell the person there is a new decision waiting for them: its title, who proposed it (proposedBy in {read}) and studioUrl, and offer to open it. Only when they ask, call {} with document_id {document}.",
                    crate::system_mcp::mcp_apps::Card::ShowDecision.name()
                ),
            ),
            "accepted" => ("The proposal was accepted.".into(), read),
            "rejected" => ("The proposal was rejected.".into(), read),
            _ => (
                "The proposal is no longer waiting for a decision.".into(),
                "read knowledge?standing=proposed".into(),
            ),
        };
    }
    if event == super::DISCOVERY_UPDATED {
        let ask = data["invocationId"].as_str().unwrap_or_default();
        return match change {
            "input_required" => (
                if data["teammateAsk"] == true {
                    "A teammate's Discovery agent asked you a question that needs your answer."
                } else {
                    "The Discovery agent needs your input to continue."
                }
                .into(),
                match first_key("inputRequests") {
                    Some(request) => format!(
                        "update discovery/{ask}/requests/{request} with the person's answer as body"
                    ),
                    None => format!("read discovery/{ask}/requests"),
                },
            ),
            "completed" => (
                "The Discovery agent answered your ask.".into(),
                format!("read discovery/{ask}"),
            ),
            "failed" => (
                "Your Discovery agent ask failed.".into(),
                format!("read discovery/{ask}"),
            ),
            _ => (
                "The Discovery agent is still working on your ask.".into(),
                format!("read discovery/{ask}"),
            ),
        };
    }
    let thread = data["threadId"].as_str().unwrap_or_default();
    let read = format!("read threads/{thread}");
    let mine = data["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|q| q["respondentId"].as_str() == Some(actor.to_string().as_str()));
    match change {
        // Only the asked respondent can answer; a teammate's question is news, not a task.
        "question" => match mine.and_then(|q| q["id"].as_str()) {
            Some(question) => (
                "A delivery thread asked you a question that needs your answer.".into(),
                format!(
                    "update threads/{thread}/questions/{question}?key=<key> with the person's answer as body"
                ),
            ),
            None => (
                "A delivery thread asked a teammate a question.".into(),
                read,
            ),
        },
        "started" => ("A delivery thread started work.".into(), read),
        "progress" => ("A delivery thread reported progress.".into(), read),
        "ready" => (
            "A delivery thread is ready for the next message.".into(),
            format!("message threads/{thread}?key=<key> with the next instruction as body"),
        ),
        "blocked" => (
            "A delivery thread is blocked on a delivery that needs a retry.".into(),
            match data["deliveries"]
                .as_array()
                .and_then(|d| d.first())
                .and_then(|d| d["id"].as_str())
            {
                Some(delivery) => {
                    format!("create threads/{thread}/deliveries/{delivery}/retries?key=<key>")
                }
                None => read,
            },
        ),
        "completed" => ("A delivery thread completed.".into(), read),
        _ => ("A delivery thread failed.".into(), read),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_a_change_only_while_working() {
        let running = |text: &str| {
            let status = json!({"state":"running","progress":text});
            ThreadKey::of(&status)
        };
        let (first, second) = (running("Reading"), running("Writing"));
        assert_eq!(ThreadKey::changes(None, &first), vec!["started"]);
        assert_eq!(ThreadKey::changes(Some(&first), &second), vec!["progress"]);
        assert!(ThreadKey::changes(Some(&second), &second).is_empty());
        let waiting = ThreadKey::of(&json!({"state":"waiting","progress":"Writing"}));
        assert!(
            waiting.progress.is_empty(),
            "only a running thread reports progress"
        );
        let working = |summary: &str| {
            let status = json!({"status":"working","progress":{"summary":summary}});
            InvocationKey::of(&status)
        };
        assert_eq!(
            InvocationKey::changes(None, &working("a")),
            vec!["progress"]
        );
        assert!(InvocationKey::changes(Some(&working("a")), &working("a")).is_empty());
        let stored: ThreadKey =
            serde_json::from_str(r#"{"state":"running","questions":[],"results":0}"#).unwrap();
        assert_eq!(
            stored,
            ThreadKey::of(&json!({"state":"running"})),
            "keys stored before progress still compare"
        );
    }

    #[test]
    fn guidance_names_the_call_only_for_the_person_asked() {
        let (me, thread, ask) = (
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        );
        let data = json!({"threadId": thread, "questions": [{"id":"q1","respondentId": uuid::Uuid::new_v4()},{"id":"q2","respondentId": me}]});
        let (_, next) = guide(super::super::THREAD_UPDATED, "question", &data, me);
        assert_eq!(
            next,
            format!(
                "update threads/{thread}/questions/q2?key=<key> with the person's answer as body"
            )
        );
        let (summary, next) = guide(
            super::super::THREAD_UPDATED,
            "question",
            &data,
            uuid::Uuid::new_v4(),
        );
        assert_eq!(
            (summary.as_str(), next),
            (
                "A delivery thread asked a teammate a question.",
                format!("read threads/{thread}")
            )
        );
        let data = json!({"invocationId": ask, "inputRequests": {"r1": {}}});
        let (_, next) = guide(super::super::DISCOVERY_UPDATED, "input_required", &data, me);
        assert_eq!(
            next,
            format!("update discovery/{ask}/requests/r1 with the person's answer as body")
        );
    }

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

    fn decision(standing: &str, decider: bool) -> DecisionKey {
        DecisionKey::of(&json!({"document":{"standing":standing},"decider":decider}))
    }

    #[test]
    fn a_proposal_is_requested_once_and_then_settles_for_its_decider() {
        let waiting = decision("proposed", true);
        assert_eq!(DecisionKey::changes(None, &waiting), vec!["requested"]);
        assert!(DecisionKey::changes(Some(&waiting), &waiting).is_empty());
        // A listed summary and a full read of the same proposal are the same key.
        let read = DecisionKey::of(
            &json!({"document":{"standing":"proposed","content":"Body"},"decider":true}),
        );
        assert_eq!(read, waiting, "a revised body alone is no change");
        for (standing, change) in [
            ("accepted", "accepted"),
            ("historical", "rejected"),
            ("reference", "withdrawn"),
            (GONE, "withdrawn"),
        ] {
            let now = decision(standing, true);
            assert_eq!(DecisionKey::changes(Some(&waiting), &now), vec![change]);
            assert!(
                DecisionKey::changes(None, &now).is_empty(),
                "{standing} never waited"
            );
        }
        let gone = DecisionKey::of(&json!({"document":{"id":"d","standing":GONE}}));
        assert_eq!(gone.standing, GONE);
        let stored: DecisionKey =
            serde_json::from_str(&serde_json::to_string(&waiting).unwrap()).unwrap();
        assert_eq!(stored, waiting);
    }

    #[test]
    fn a_member_who_cannot_decide_is_never_asked() {
        let theirs = decision("proposed", false);
        assert!(DecisionKey::changes(None, &theirs).is_empty());
        for standing in ["accepted", "historical", GONE] {
            let now = decision(standing, false);
            assert!(DecisionKey::changes(Some(&theirs), &now).is_empty());
        }
        // Gaining approve on a waiting proposal asks them; losing it stays quiet.
        let granted = decision("proposed", true);
        assert_eq!(
            DecisionKey::changes(Some(&theirs), &granted),
            vec!["requested"]
        );
        assert!(DecisionKey::changes(Some(&granted), &theirs).is_empty());
        // A proposal brought back after a decision is asked again.
        let accepted = decision("accepted", true);
        assert_eq!(
            DecisionKey::changes(Some(&accepted), &granted),
            vec!["requested"]
        );
    }

    #[test]
    fn decision_payloads_mark_the_title_and_say_nothing_once_gone() {
        let id = "6c1b1f2e-0000-4000-8000-000000000001";
        let long = "t".repeat(TEXT_LIMIT + 1);
        let data = decision_payload(
            "requested",
            &json!({"revision":"r","document":{"id":id,"standing":"proposed","title":long,"content":"Body"},"decider":true}),
        );
        assert_eq!(data["documentId"], id);
        assert_eq!(data["change"], "requested");
        assert_eq!(data["standing"], "proposed");
        assert_eq!(data["canDecide"], true);
        assert_eq!(data["title"].as_str().unwrap().chars().count(), TEXT_LIMIT);
        assert_eq!(data["truncated"], true);
        assert_eq!(data["untrusted"], json!(["title"]));
        assert!(data.get("content").is_none(), "the body stays in the read");
        let decided = decision_payload(
            "accepted",
            &json!({"document":{"id":id,"standing":"accepted","title":"T"},"decider":true}),
        );
        assert_eq!(decided["canDecide"], false);
        let gone = decision_payload(
            "withdrawn",
            &json!({"document":{"id":id,"standing":GONE},"decider":true}),
        );
        assert_eq!(
            gone,
            json!({"documentId":id,"change":"withdrawn","standing":GONE,"untrusted":[]})
        );
        let me = uuid::Uuid::new_v4();
        let (summary, next) = guide(super::super::DECISION_REQUESTED, "requested", &data, me);
        assert_eq!(
            summary,
            "A proposal is waiting for you to accept or reject it."
        );
        assert_eq!(
            next,
            format!(
                "Tell the person there is a new decision waiting for them: its title, who proposed it (proposedBy in read knowledge/{id}) and studioUrl, and offer to open it. Only when they ask, call show_decision with document_id {id}."
            )
        );
        let (summary, next) = guide(super::super::DECISION_REQUESTED, "rejected", &data, me);
        assert_eq!(
            (summary.as_str(), next),
            ("The proposal was rejected.", format!("read knowledge/{id}"))
        );
        let (_, next) = guide(super::super::DECISION_REQUESTED, "withdrawn", &gone, me);
        assert_eq!(next, "read knowledge?standing=proposed");
    }
}
