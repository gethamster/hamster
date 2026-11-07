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
/// Studio's own recovery advice is prose for a tool caller, so it stays in the read: a failed
/// ask's `error` keeps its `reason` code and the payload names the call as `askAgainWith`.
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
    // A Studio verdict (a `reason` code) is Studio's text; a turn's own failure message is not.
    let mut studio_error = false;
    if let Some(error) = object.get_mut("error") {
        truncate_field(error, "message");
        if let Some(error) = error.as_object_mut() {
            error.remove("recovery");
            studio_error = error.contains_key("reason");
        }
    }
    if let Some(stalled) = object
        .get_mut("progress")
        .and_then(|progress| progress.get_mut("stalled"))
        .and_then(Value::as_object_mut)
    {
        stalled.remove("recovery");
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
        .filter(|field| object.contains_key(*field) && !(*field == "error" && studio_error))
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
    /// Where the thread's change stands once it is in review: an Our Git submission pending,
    /// approved, merged or held, or a pull request merged (one already open was never
    /// submitted here; a pull request is only ever pending, draft, closed or merged).
    /// Empty before that, and for a live branch no one submitted.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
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
            source: {
                let change = &status["sourceChange"];
                let id = change["id"].as_str().unwrap_or_default();
                match change["state"].as_str() {
                    Some(state @ ("pending" | "approved" | "merged" | "held"))
                        if id.starts_with("submission:") =>
                    {
                        state.to_owned()
                    }
                    Some("merged") if id.starts_with("github:") => "merged".to_owned(),
                    _ => String::new(),
                }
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
            source: String::new(),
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
                "stopped" => out.push("stopped"),
                _ => {}
            }
        }
        if now.source != before.source {
            match now.source.as_str() {
                "pending" => out.push("submitted"),
                "approved" => out.push("approved"),
                "merged" => out.push("merged"),
                "held" => out.push("held"),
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
        .filter(|d| d["state"] != "delivered" && d["state"] != "withdrawn")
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
    if status["pullRequest"].is_string() {
        data["pullRequest"] = status["pullRequest"].clone();
    }
    // Each preview the member can open, as `links::annotate` linked it. Walkthrough images are
    // never links: the thread's card shows them.
    let previews: Vec<Value> = status["previews"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["url"].is_string())
        .map(|item| {
            let mut linked = json!({"url": item["url"]});
            if !item["name"].is_null() {
                linked["name"] = item["name"].clone();
            }
            linked
        })
        .collect();
    if !previews.is_empty() {
        data["previews"] = json!(previews);
    }
    let carried: Vec<&str> = THREAD_UNTRUSTED
        .into_iter()
        .filter(|field| data.get(field).is_some())
        .collect();
    data["untrusted"] = json!(carried);
    // The change's identity, state and links, without its title or branch: none of it is an
    // agent's or a person's text.
    let change = &status["sourceChange"];
    if change.is_object() {
        data["sourceChange"] = json!({
            "id": change["id"], "state": change["state"], "headSha": change["headSha"],
            "mergeSha": change["mergeSha"], "canApprove": change["canApprove"],
            "studioUrl": change["studioUrl"],
        });
    }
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
    /// Whether the member published the proposal's current content: told the outcome, never
    /// asked to decide it by this flag alone.
    #[serde(default)]
    pub proposer: bool,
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
            proposer: status["proposer"] == true,
        }
    }

    pub(super) fn waiting(&self) -> bool {
        self.standing == "proposed" && self.decider
    }

    /// Waiting for this member's decision, or proposed by them: either way they hear how it ends.
    pub(super) fn involved(&self) -> bool {
        self.standing == "proposed" && (self.decider || self.proposer)
    }

    /// `requested` when a proposal starts waiting for a member who may decide it; then, for
    /// that member and for the member who proposed it, `accepted`, `rejected` (a rejected
    /// proposal is historical) or `withdrawn` (removed, unreadable, or no longer proposed).
    pub fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        if now.waiting() {
            return if previous.is_some_and(Self::waiting) {
                Vec::new()
            } else {
                vec!["requested"]
            };
        }
        if now.involved() || !previous.is_some_and(Self::involved) {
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
/// member can decide it now, with its title and who proposed it (`proposedBy` from
/// `knowledge.get`). A document the member can no longer read carries nothing of it.
pub fn decision_payload(change: &str, status: &Value) -> Value {
    let document = &status["document"];
    let standing = document["standing"].as_str().unwrap_or(GONE);
    let mut data = json!({"documentId": document["id"], "change": change, "standing": standing, "untrusted": []});
    if standing == GONE {
        return data;
    }
    data["canDecide"] = json!(DecisionKey::of(status).waiting());
    let mut untrusted = Vec::new();
    if document["title"].is_string() {
        data["title"] = document["title"].clone();
        truncate_field(&mut data, "title");
        untrusted.push("title");
    }
    if status["proposedBy"].is_object() {
        data["proposedBy"] =
            json!({"actor": status["proposedBy"]["actor"], "at": status["proposedBy"]["at"]});
        untrusted.push("proposedBy");
    }
    // What the person is asked to decide, so the alert stands on its own: the proposal's
    // rationale, or the start of its text.
    if standing == "proposed"
        && let Some(excerpt) = excerpt(document)
    {
        data["excerpt"] = json!(excerpt);
        untrusted.push("excerpt");
    }
    // Who settled it and why, from the newest receipt, so the outcome stands on its own.
    if matches!(change, "accepted" | "rejected")
        && let Some(receipt) = status["receipts"].as_array().and_then(|r| r.first())
    {
        data["decidedBy"] = json!({"actor": receipt["actor"], "at": receipt["at"]});
        untrusted.push("decidedBy");
        if let Some(reason) = receipt["rationale"]
            .as_str()
            .filter(|r| !r.trim().is_empty())
        {
            data["reason"] = json!(cut(reason.trim()));
            untrusted.push("reason");
        }
    }
    data["untrusted"] = json!(untrusted);
    data
}

/// Longest `excerpt`, in characters: a chat line, not the document.
const EXCERPT_CHARS: usize = 500;

/// A proposal's rationale, or its body's text when it has none, cut to `EXCERPT_CHARS`.
fn excerpt(document: &Value) -> Option<String> {
    excerpt_text(document).map(|text| cut(&text))
}

/// `text` cut to `EXCERPT_CHARS`, marked with … when cut.
fn cut(text: &str) -> String {
    if text.chars().count() <= EXCERPT_CHARS {
        return text.to_owned();
    }
    format!("{}…", text.chars().take(EXCERPT_CHARS).collect::<String>())
}

fn excerpt_text(document: &Value) -> Option<String> {
    let rationale = document["rationale"].as_str().map(str::trim);
    if let Some(rationale) = rationale.filter(|r| !r.is_empty()) {
        return Some(rationale.to_owned());
    }
    let content = document["content"].as_str()?;
    let body = crate::knowledge_files::okf::split(content)
        .map(|(_, body)| body)
        .unwrap_or_else(|_| content.to_owned());
    let text = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect::<Vec<_>>()
        .join(" ");
    (!text.is_empty()).then_some(text)
}

/// A System MCP call as data: its tool and arguments.
fn call(tool: &str, path: String) -> Value {
    json!({"tool": tool, "arguments": {"path": path}})
}

/// Adds facts about the change for receivers that hand events to an agent: `summary`, one
/// plain-language line, and as data the System MCP call that reads the current state
/// (`readWith`) and, when this member can act on the change, the call that does
/// (`answerWith`, `messageWith`, `retryWith` or `askAgainWith`). Built only from the change
/// and IDs, never from agent-written text. It says nothing about how to respond: the
/// person's own instructions for the watch decide that.
pub fn describe(event: &str, change: &str, data: &mut Value, actor: uuid::Uuid) {
    let (summary, read, act) = facts(event, change, data, actor);
    data["summary"] = json!(summary);
    data["readWith"] = call("read", read);
    if let Some((field, act)) = act {
        data[field] = act;
    }
}

/// For a connection with cards: a thread that delivered or whose change moved also gets
/// `showWith`, the `show_thread` call for its card, the only place a chat shows its
/// walkthrough images, and its summary names it, as a fact.
pub fn with_card(event: &str, change: &str, data: &mut Value) {
    if event != super::THREAD_UPDATED
        || !matches!(
            change,
            "completed" | "submitted" | "approved" | "merged" | "held"
        )
    {
        return;
    }
    let summary = data["summary"].as_str().unwrap_or_default();
    data["summary"] = json!(format!(
        "{summary} Its card, with the walkthrough images and the change, is showWith."
    ));
    data["showWith"] = json!({"tool": "show_thread", "arguments": {"thread_id": data["threadId"]}});
}

type Facts = (&'static str, String, Option<(&'static str, Value)>);

fn facts(event: &str, change: &str, data: &Value, actor: uuid::Uuid) -> Facts {
    let first_key = |field: &str| {
        data[field]
            .as_object()
            .and_then(|map| map.keys().next().cloned())
    };
    if event == super::DECISION_REQUESTED {
        let document = data["documentId"].as_str().unwrap_or_default();
        let read = format!("knowledge/{document}");
        return match change {
            "requested" => (
                "A proposal is waiting for you to accept or reject it.",
                read,
                (data["canDecide"] == true).then(|| {
                    (
                        "decideWith",
                        call("update", format!("knowledge/{document}/decision?key=<key>")),
                    )
                }),
            ),
            "accepted" => ("The proposal was accepted.", read, None),
            "rejected" => ("The proposal was rejected.", read, None),
            _ => (
                "The proposal is no longer waiting for a decision.",
                "knowledge?standing=proposed".into(),
                None,
            ),
        };
    }
    if event == super::DISCOVERY_UPDATED {
        let ask = data["invocationId"].as_str().unwrap_or_default();
        let read = format!("discovery/{ask}");
        return match change {
            "input_required" => (
                if data["teammateAsk"] == true {
                    "A teammate's Discovery agent asked you a question that needs your answer."
                } else {
                    "The Discovery agent needs your input to continue."
                },
                format!("discovery/{ask}/requests"),
                first_key("inputRequests").map(|request| {
                    (
                        "answerWith",
                        call("update", format!("discovery/{ask}/requests/{request}")),
                    )
                }),
            ),
            "completed" => ("The Discovery agent answered your ask.", read, None),
            "failed" => (
                "Your Discovery agent ask failed.",
                read,
                Some(("askAgainWith", call("create", "discovery?key=<key>".into()))),
            ),
            _ => (
                "The Discovery agent is still working on your ask.",
                read,
                None,
            ),
        };
    }
    let thread = data["threadId"].as_str().unwrap_or_default();
    let read = format!("threads/{thread}");
    let mine = data["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|q| q["respondentId"].as_str() == Some(actor.to_string().as_str()));
    match change {
        // Only the asked respondent can answer; a teammate's question is news, not a task.
        "question" => match mine.and_then(|q| q["id"].as_str()) {
            Some(question) => (
                "A delivery thread asked you a question that needs your answer.",
                read,
                Some((
                    "answerWith",
                    call(
                        "update",
                        format!("threads/{thread}/questions/{question}?key=<key>"),
                    ),
                )),
            ),
            None => ("A delivery thread asked a teammate a question.", read, None),
        },
        "started" => ("A delivery thread started work.", read, None),
        "progress" => ("A delivery thread reported progress.", read, None),
        "ready" => (
            "A delivery thread is ready for the next message.",
            read,
            Some((
                "messageWith",
                call("message", format!("threads/{thread}?key=<key>")),
            )),
        ),
        "blocked" => (
            "A delivery thread is blocked on a delivery that needs a retry.",
            read,
            data["deliveries"]
                .as_array()
                .and_then(|d| d.first())
                .and_then(|d| d["id"].as_str())
                .map(|delivery| {
                    (
                        "retryWith",
                        call(
                            "create",
                            format!("threads/{thread}/deliveries/{delivery}/retries?key=<key>"),
                        ),
                    )
                }),
        ),
        "completed" => (
            "A delivery thread completed. readWith returns its pull request and, when it took one, its walkthrough images.",
            read,
            None,
        ),
        "stopped" => (
            "A member stopped a delivery thread. Its sandbox is deleted, and it takes no more messages.",
            read,
            None,
        ),
        // Approval is the person's own, on the card or in Studio: no call acts on a change.
        "submitted" if data["sourceChange"]["canApprove"] == true => (
            "A delivery thread's change is awaiting your approval.",
            read,
            None,
        ),
        "submitted" => (
            "A delivery thread's change is awaiting approval.",
            read,
            None,
        ),
        "approved" => (
            "A delivery thread's change was approved and is merging.",
            read,
            None,
        ),
        "merged" => ("A delivery thread's change was merged.", read, None),
        "held" => (
            "A delivery thread's change needs attention before it can merge.",
            read,
            None,
        ),
        _ => ("A delivery thread failed.", read, None),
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

    /// The calls are data, and only the person asked gets one that acts.
    #[test]
    fn facts_name_the_acting_call_only_for_the_person_asked() {
        let (me, thread, ask) = (
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
        );
        let questions = json!({"threadId": thread, "questions": [{"id":"q1","respondentId": uuid::Uuid::new_v4()},{"id":"q2","respondentId": me}]});
        let mut data = questions.clone();
        describe(super::super::THREAD_UPDATED, "question", &mut data, me);
        assert_eq!(
            data["answerWith"],
            json!({"tool":"update","arguments":{"path":format!("threads/{thread}/questions/q2?key=<key>")}})
        );
        assert_eq!(
            data["readWith"],
            json!({"tool":"read","arguments":{"path":format!("threads/{thread}")}})
        );
        assert!(data.get("next").is_none(), "{data}");
        let mut data = questions;
        describe(
            super::super::THREAD_UPDATED,
            "question",
            &mut data,
            uuid::Uuid::new_v4(),
        );
        assert_eq!(
            data["summary"],
            "A delivery thread asked a teammate a question."
        );
        assert!(data.get("answerWith").is_none(), "{data}");
        let mut data = json!({"threadId": thread, "deliveries": [{"id":"d1"}]});
        describe(super::super::THREAD_UPDATED, "blocked", &mut data, me);
        assert_eq!(
            data["retryWith"],
            json!({"tool":"create","arguments":{"path":format!("threads/{thread}/deliveries/d1/retries?key=<key>")}})
        );
        let mut data = json!({"threadId": thread});
        describe(super::super::THREAD_UPDATED, "ready", &mut data, me);
        assert_eq!(
            data["messageWith"],
            json!({"tool":"message","arguments":{"path":format!("threads/{thread}?key=<key>")}})
        );
        let mut data = json!({"invocationId": ask, "inputRequests": {"r1": {}}});
        describe(
            super::super::DISCOVERY_UPDATED,
            "input_required",
            &mut data,
            me,
        );
        assert_eq!(
            data["answerWith"],
            json!({"tool":"update","arguments":{"path":format!("discovery/{ask}/requests/r1")}})
        );
    }

    /// Studio's recovery prose stays in the read; the payload carries the code and the call.
    #[test]
    fn discovery_payloads_carry_no_instructions() {
        let me = uuid::Uuid::new_v4();
        let ask = uuid::Uuid::new_v4();
        let mut failed = invocation_payload(
            "failed",
            &json!({"invocationId": ask, "status": "failed", "error": {"code": -32000, "reason": "session_ended", "message": "The Discovery agent's session ended (gone) before it answered.", "recovery": "Ask again (create discovery?key=<key>) with a new key; to keep this conversation's context, follow up instead (message discovery/<invocationId>?key=<key>)."}}),
        );
        describe(super::super::DISCOVERY_UPDATED, "failed", &mut failed, me);
        assert_eq!(failed["error"]["reason"], "session_ended");
        assert!(failed["error"].get("recovery").is_none(), "{failed}");
        assert_eq!(
            failed["askAgainWith"],
            json!({"tool":"create","arguments":{"path":"discovery?key=<key>"}})
        );
        assert!(
            failed.get("untrusted").is_none(),
            "Studio wrote this error: {failed}"
        );
        let mut stalled = invocation_payload(
            "progress",
            &json!({"invocationId": ask, "status": "working", "progress": {"summary": "Reading", "stalled": {"reason": "No activity from the Discovery agent for 20 minutes.", "recovery": "It may be on a long step; keep polling. After an hour of silence the ask is reported as failed."}}}),
        );
        describe(
            super::super::DISCOVERY_UPDATED,
            "progress",
            &mut stalled,
            me,
        );
        assert!(stalled["progress"]["stalled"].get("recovery").is_none());
        for data in [&failed, &stalled] {
            let text = data.to_string();
            for instruction in [
                "Ask again",
                "follow up instead",
                "keep polling",
                "Call the same tool",
                "recovery",
            ] {
                assert!(!text.contains(instruction), "{instruction} in {text}");
            }
        }
        let turn = invocation_payload(
            "failed",
            &json!({"invocationId": ask, "status": "failed", "error": {"code": -32000, "message": "boom"}}),
        );
        assert_eq!(
            turn["untrusted"],
            json!(["error"]),
            "a turn's own failure text is content"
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

    fn delivered(change: Option<(&str, bool)>) -> Value {
        let mut status = thread("completed", json!([]), 1);
        status["threadId"] = json!(uuid::Uuid::nil());
        status["sourceChange"] = match change {
            Some((state, can_approve)) => json!({
                "id": "submission:s", "state": state, "title": "Fix login",
                "branch": "threads/t", "headSha": "a", "mergeSha": (state == "merged").then_some("m"),
                "canApprove": can_approve, "studioUrl": "https://studio.example/#releases",
            }),
            None => Value::Null,
        };
        status
    }

    /// A delivered thread's change is news each time it moves once submitted: submitted,
    /// approved, merged or held. A live change no one submitted is not.
    #[test]
    fn a_thread_change_is_news_once_submitted() {
        let done = ThreadKey::of(&delivered(None));
        let available = ThreadKey::of(&delivered(Some(("available", false))));
        assert_eq!(available, done, "an unsubmitted change is no news");
        let mut previous = done;
        for (state, change) in [
            ("pending", "submitted"),
            ("approved", "approved"),
            ("merged", "merged"),
        ] {
            let now = ThreadKey::of(&delivered(Some((state, false))));
            assert_eq!(ThreadKey::changes(Some(&previous), &now), vec![change]);
            assert!(ThreadKey::changes(Some(&now), &now).is_empty());
            previous = now;
        }
        let pending = ThreadKey::of(&delivered(Some(("pending", false))));
        let held = ThreadKey::of(&delivered(Some(("held", false))));
        assert_eq!(ThreadKey::changes(Some(&pending), &held), vec!["held"]);
        assert_eq!(
            ThreadKey::changes(None, &held),
            vec!["completed", "held"],
            "first seen: the thread's state, then its change"
        );
        let stored: ThreadKey =
            serde_json::from_str(r#"{"state":"completed","questions":[],"results":1}"#).unwrap();
        assert_eq!(
            stored,
            ThreadKey::of(&delivered(None)),
            "keys stored before source"
        );
        // A pull request was open before Studio saw it: no submitted, and closing it is no news.
        let pull = |state: &str| {
            let mut status = delivered(Some((state, true)));
            status["sourceChange"]["id"] = json!("github:9:42");
            ThreadKey::of(&status)
        };
        let done = ThreadKey::of(&delivered(None));
        assert!(ThreadKey::changes(Some(&done), &pull("pending")).is_empty());
        assert!(ThreadKey::changes(Some(&pull("pending")), &pull("closed")).is_empty());
        assert_eq!(
            ThreadKey::changes(Some(&pull("pending")), &pull("merged")),
            vec!["merged"]
        );
        // A live branch no one submitted is never news, merged or held by its own Git history.
        for state in ["available", "merged", "held"] {
            let mut status = delivered(Some((state, false)));
            status["sourceChange"]["id"] = json!("thread:t");
            assert_eq!(ThreadKey::of(&status), done, "{state}");
        }
        assert!(
            !serde_json::to_string(&ThreadKey::of(&delivered(None)))
                .unwrap()
                .contains("source")
        );
    }

    /// On a connection with cards, a delivered thread, or one whose change moved, is shown on
    /// its card; other changes, and decisions, keep their plain facts.
    #[test]
    fn a_delivered_thread_event_offers_its_card() {
        let (me, thread) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        for change in ["completed", "submitted", "approved", "merged", "held"] {
            let mut data = json!({"threadId": thread, "questions": []});
            describe(super::super::THREAD_UPDATED, change, &mut data, me);
            with_card(super::super::THREAD_UPDATED, change, &mut data);
            assert_eq!(
                data["showWith"],
                json!({"tool":"show_thread","arguments":{"thread_id":thread}}),
                "{change}"
            );
            assert!(
                data["summary"].as_str().unwrap().ends_with(
                    "Its card, with the walkthrough images and the change, is showWith."
                )
            );
            assert_eq!(data["readWith"]["tool"], "read", "{change}");
        }
        for (event, change) in [
            (super::super::THREAD_UPDATED, "progress"),
            (super::super::THREAD_UPDATED, "failed"),
            (super::super::DECISION_REQUESTED, "requested"),
        ] {
            let mut data = json!({"threadId": thread, "documentId": thread, "questions": []});
            describe(event, change, &mut data, me);
            let before = data.clone();
            with_card(event, change, &mut data);
            assert_eq!(data, before, "{event} {change}");
        }
    }

    /// A thread whose change couldn't be read keeps the change it last recorded, so the
    /// thread's own events still go out and the change is neither gone nor news again.
    #[test]
    fn an_unreadable_change_keeps_the_last_one() {
        use crate::system_mcp::events::sweep::with_last_source;
        let keep = |unread: &Value, last: Option<&ThreadKey>| -> ThreadKey {
            let key = serde_json::to_value(ThreadKey::of(unread)).unwrap();
            let last = last.map(|last| serde_json::to_string(last).unwrap());
            serde_json::from_value(with_last_source(key, last)).unwrap()
        };
        let pending = ThreadKey::of(&delivered(Some(("pending", true))));
        let mut unread = delivered(None);
        unread["state"] = json!("failed");
        let now = keep(&unread, Some(&pending));
        assert_eq!(now.source, "pending");
        assert_eq!(ThreadKey::changes(Some(&pending), &now), vec!["failed"]);
        assert_eq!(
            ThreadKey::changes(
                Some(&now),
                &ThreadKey::of(&delivered(Some(("pending", true))))
            ),
            vec!["completed"],
            "read again, the change is no news"
        );
        assert_eq!(
            keep(&delivered(None), None),
            ThreadKey::of(&delivered(None))
        );
    }

    /// The payload names the change and its link, without its title or branch; the summary says
    /// what happened and names no call that acts on it.
    #[test]
    fn change_events_carry_the_change_and_plain_facts() {
        let me = uuid::Uuid::new_v4();
        let thread = uuid::Uuid::nil();
        let read = json!({"tool":"read","arguments":{"path":format!("threads/{thread}")}});
        for (state, can_approve, change, summary) in [
            (
                "pending",
                true,
                "submitted",
                "A delivery thread's change is awaiting your approval.",
            ),
            (
                "pending",
                false,
                "submitted",
                "A delivery thread's change is awaiting approval.",
            ),
            (
                "approved",
                false,
                "approved",
                "A delivery thread's change was approved and is merging.",
            ),
            (
                "merged",
                false,
                "merged",
                "A delivery thread's change was merged.",
            ),
            (
                "held",
                false,
                "held",
                "A delivery thread's change needs attention before it can merge.",
            ),
        ] {
            let mut data = thread_payload(change, &delivered(Some((state, can_approve))));
            assert_eq!(
                data["sourceChange"],
                json!({"id":"submission:s","state":state,"headSha":"a","mergeSha":(state == "merged").then_some("m"),"canApprove":can_approve,"studioUrl":"https://studio.example/#releases"})
            );
            assert!(
                !data["untrusted"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("sourceChange")),
                "{data}"
            );
            describe(super::super::THREAD_UPDATED, change, &mut data, me);
            assert_eq!(data["summary"], summary);
            assert_eq!(data["readWith"], read);
            for acting in ["answerWith", "messageWith", "retryWith", "decideWith"] {
                assert!(data.get(acting).is_none(), "{acting}: {data}");
            }
        }
        assert!(
            thread_payload("completed", &delivered(None))
                .get("sourceChange")
                .is_none()
        );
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

    /// An outcome names who settled it and why, from the newest receipt.
    #[test]
    fn an_outcome_names_who_decided_and_why() {
        let status = json!({"document":{"id":"d","standing":"historical","title":"T"},"receipts":[
            {"action":"reject","actor":"Founder","at":"2026-11-06T05:37:00Z","rationale":"not now"},
            {"action":"accept","actor":"Earlier","at":"2026-11-01T00:00:00Z","rationale":"old"}]});
        let data = decision_payload("rejected", &status);
        assert_eq!(
            data["decidedBy"],
            json!({"actor":"Founder","at":"2026-11-06T05:37:00Z"})
        );
        assert_eq!(data["reason"], "not now");
        assert_eq!(data["untrusted"], json!(["title", "decidedBy", "reason"]));
        let waiting = decision_payload(
            "requested",
            &json!({"document":{"id":"d","standing":"proposed"},"receipts":status["receipts"]}),
        );
        assert!(
            waiting.get("decidedBy").is_none(),
            "only outcomes name a decider"
        );
    }

    /// The member who proposed a document hears how it ends, but is never asked to decide it
    /// by having proposed it.
    #[test]
    fn the_proposer_hears_the_outcome_without_being_asked() {
        let key = |standing: &str| {
            DecisionKey::of(
                &json!({"document":{"standing":standing},"decider":false,"proposer":true}),
            )
        };
        let proposed = key("proposed");
        assert!(proposed.involved() && !proposed.waiting());
        assert!(
            DecisionKey::changes(None, &proposed).is_empty(),
            "no request"
        );
        for (standing, change) in [
            ("accepted", "accepted"),
            ("historical", "rejected"),
            (GONE, "withdrawn"),
        ] {
            assert_eq!(
                DecisionKey::changes(Some(&proposed), &key(standing)),
                vec![change]
            );
        }
        // Keys stored before `proposer` existed still read.
        let old: DecisionKey =
            serde_json::from_str(r#"{"standing":"proposed","decider":true}"#).unwrap();
        assert!(old.waiting() && !old.proposer);
    }

    #[test]
    fn a_delivered_thread_payload_links_its_pull_request_and_preview_never_its_images() {
        let mut status = thread("completed", json!([]), 1);
        status["pullRequest"] = json!("https://github.com/acme/shop/pull/42");
        status["screenshots"] = json!([
            {"id":"b","index":0,"caption":"Gray button","side":"before","generation":1,"url":"https://studio.example/b"},
        ]);
        status["previews"] = json!([{"name":"web","port":5173,"url":"https://studio.example/p"},{"name":"api","port":3000}]);
        let data = thread_payload("completed", &status);
        assert_eq!(data["pullRequest"], "https://github.com/acme/shop/pull/42");
        // The walkthrough is the card's, never a link the model could render as an image.
        assert!(data.get("screenshots").is_none(), "{data}");
        assert_eq!(
            data["previews"],
            json!([{"name":"web","url":"https://studio.example/p"}])
        );
        assert!(
            data["untrusted"]
                .as_array()
                .unwrap()
                .contains(&json!("pullRequest"))
        );
        let quiet = thread_payload("completed", &thread("completed", json!([]), 1));
        for field in ["pullRequest", "screenshots", "previews"] {
            assert!(quiet.get(field).is_none(), "{field}");
        }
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
    fn decision_payloads_are_facts_marked_untrusted_and_say_nothing_once_gone() {
        let id = "6c1b1f2e-0000-4000-8000-000000000001";
        let long = "t".repeat(TEXT_LIMIT + 1);
        let mut data = decision_payload(
            "requested",
            &json!({"revision":"r","document":{"id":id,"standing":"proposed","title":long,"content":"Body"},"decider":true,"proposedBy":{"actor":"Person B","at":"2026-11-05T10:00:00Z"},"receipts":[]}),
        );
        assert_eq!(data["documentId"], id);
        assert_eq!(data["change"], "requested");
        assert_eq!(data["standing"], "proposed");
        assert_eq!(data["canDecide"], true);
        assert_eq!(data["title"].as_str().unwrap().chars().count(), TEXT_LIMIT);
        assert_eq!(data["truncated"], true);
        assert_eq!(
            data["proposedBy"],
            json!({"actor":"Person B","at":"2026-11-05T10:00:00Z"})
        );
        assert_eq!(data["untrusted"], json!(["title", "proposedBy", "excerpt"]));
        assert_eq!(
            data["excerpt"], "Body",
            "what is to be decided, not the whole body"
        );
        assert!(data.get("content").is_none(), "the body stays in the read");
        assert!(data.get("receipts").is_none());
        let listed = decision_payload(
            "requested",
            &json!({"document":{"id":id,"standing":"proposed","title":"T"},"decider":true}),
        );
        assert!(listed.get("proposedBy").is_none());
        assert_eq!(listed["untrusted"], json!(["title"]));
        let decided = decision_payload(
            "accepted",
            &json!({"document":{"id":id,"standing":"accepted","title":"T"},"decider":true}),
        );
        assert_eq!(decided["canDecide"], false);
        let mut gone = decision_payload(
            "withdrawn",
            &json!({"document":{"id":id,"standing":GONE},"decider":true}),
        );
        assert_eq!(
            gone,
            json!({"documentId":id,"change":"withdrawn","standing":GONE,"untrusted":[]})
        );
        let me = uuid::Uuid::new_v4();
        describe(super::super::DECISION_REQUESTED, "requested", &mut data, me);
        assert_eq!(
            data["summary"],
            "A proposal is waiting for you to accept or reject it."
        );
        assert_eq!(
            data["readWith"],
            json!({"tool":"read","arguments":{"path":format!("knowledge/{id}")}})
        );
        let text = data.to_string();
        for instruction in ["Tell", "offer", "Only when", "show_decision", "next"] {
            assert!(!text.contains(instruction), "{instruction} in {text}");
        }
        let mut rejected = decided.clone();
        rejected["change"] = json!("rejected");
        describe(
            super::super::DECISION_REQUESTED,
            "rejected",
            &mut rejected,
            me,
        );
        assert_eq!(rejected["summary"], "The proposal was rejected.");
        assert_eq!(
            rejected["readWith"]["arguments"]["path"],
            format!("knowledge/{id}")
        );
        describe(super::super::DECISION_REQUESTED, "withdrawn", &mut gone, me);
        assert_eq!(
            gone["readWith"]["arguments"]["path"],
            "knowledge?standing=proposed"
        );
    }

    /// The event text the journey in Studio's MCP Apps index shows for each step, built by `describe`: a change
    /// here fails until `web/src/mcp-apps/event-summaries.json` matches. Regenerate it with
    /// `STUDIO_WRITE_JOURNEY=1 cargo test journey_event_summaries`.
    #[test]
    fn journey_event_summaries_match_the_web_copy() {
        let actor = uuid::Uuid::new_v4();
        let steps = [
            (super::super::DISCOVERY_UPDATED, "progress", json!({})),
            (super::super::DECISION_REQUESTED, "requested", json!({})),
            (super::super::DECISION_REQUESTED, "accepted", json!({})),
            (super::super::THREAD_UPDATED, "started", json!({})),
            (
                super::super::THREAD_UPDATED,
                "question",
                json!({"questions":[{"id":"q1","respondentId":actor}]}),
            ),
            (super::super::THREAD_UPDATED, "completed", json!({})),
            (
                super::super::THREAD_UPDATED,
                "submitted",
                json!({"sourceChange":{"canApprove":true}}),
            ),
            (super::super::THREAD_UPDATED, "merged", json!({})),
        ];
        let built: serde_json::Map<String, Value> = steps
            .into_iter()
            .map(|(event, change, mut data)| {
                describe(event, change, &mut data, actor);
                (format!("{event} {change}"), data["summary"].clone())
            })
            .collect();
        let built = format!("{}\n", serde_json::to_string_pretty(&built).unwrap());
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../web/src/mcp-apps/event-summaries.json");
        if std::env::var_os("STUDIO_WRITE_JOURNEY").is_some() {
            std::fs::write(&path, &built).unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(&path).unwrap_or_default(),
            built,
            "regenerate with STUDIO_WRITE_JOURNEY=1"
        );
    }

    /// Nothing tells a member their change was released: the journey's Released step is a gap until an event does.
    #[test]
    fn no_event_announces_a_release() {
        let names = super::super::OFFERS.map(|offer| offer.name);
        assert_eq!(
            names,
            [
                super::super::DISCOVERY_UPDATED,
                super::super::THREAD_UPDATED,
                super::super::DECISION_REQUESTED
            ]
        );
        let mut data = json!({});
        describe(
            super::super::THREAD_UPDATED,
            "released",
            &mut data,
            uuid::Uuid::new_v4(),
        );
        let summary = data["summary"].as_str().unwrap().to_lowercase();
        assert!(
            !summary.contains("releas"),
            "a thread change says nothing of a release: {summary}"
        );
    }
}
