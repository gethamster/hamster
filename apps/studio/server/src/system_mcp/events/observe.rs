//! What a subscriber observes. Each event reduces the same stored status its read
//! returns (`read discovery/<invocationId>`, `read threads/<threadId>`,
//! `read knowledge/<documentId>`) to a comparable key, derives the changes between two keys,
//! and shapes the delivered payload. Agent-written text is untrusted content: it is marked as
//! such and truncated.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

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

/// Record `field` on `untrusted` once. Written words are content, not instructions.
fn push_untrusted(data: &mut Value, field: &str) {
    let mut list = data
        .get("untrusted")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if list.iter().any(|item| item.as_str() == Some(field)) {
        return;
    }
    list.push(json!(field));
    data["untrusted"] = json!(list);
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
                digest(&json!({"pending":ids,"answered":status["answeredRequests"]}))
            }
            "answered" => digest(&status["answeredRequests"]),
            "completed" => digest(&status["result"]),
            "failed" => digest(&status["error"]),
            // One event per cancel: `stopped` turning true later is not a new report.
            "cancelled" => digest(&status["cancellation"]["cancelledAt"]),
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

    /// `completed`, `input_required`, `failed` or `cancelled`, once per distinct report, and `progress`
    /// when a tracked working ask reports something new.
    pub fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        if previous == Some(now) {
            return Vec::new();
        }
        match now.status.as_str() {
            "answered" => vec!["answered"],
            "completed" => vec!["completed"],
            "input_required" => vec!["input_required"],
            "failed" => vec!["failed"],
            "cancelled" => vec!["cancelled"],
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
/// ask's `error` keeps its `reason` code and the payload names the call: `continueWith` when
/// Chief had worked on the ask, `askAgainWith` when it had not.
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
    if let Some(outcomes) = object
        .get_mut("answeredRequests")
        .and_then(Value::as_array_mut)
    {
        for outcome in outcomes {
            truncate_field(outcome, "prompt");
            if let Some(answer) = outcome.get_mut("answer") {
                truncate_field(answer, "text");
            }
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

/// A thread as `read threads/<threadId>` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadKey {
    pub state: String,
    /// Questions waiting for an answer, by ID.
    pub questions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answered_questions: Vec<String>,
    pub results: usize,
    /// What a running thread last reported.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub progress: String,
    /// Where the thread's change stands: an Our Git submission pending, approved, merged or
    /// held, or a pull request merged (one already open was never submitted here; a pull
    /// request is only ever pending, draft, closed or merged). A live branch no one submitted
    /// is `available` when it can be submitted and `conflict` when it conflicts with its base.
    /// Empty before that, and while a live branch waits to be brought up to date.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// The same for each change of a thread whose changes span several repositories, by change
    /// ID. Only changes that stand somewhere an event names; empty for a thread of one change,
    /// whose `source` says it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<String, String>,
    /// Stopped work whose status reads as its merged change (`activity.reason` is `merged`,
    /// `team_work::attention`): a merge ended it, or Studio recorded its change's merge after
    /// a member stopped it. Once set, the thread has said merged.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub merge_ended: bool,
    /// Source change IDs for which this subscription has already observed a `submitted`
    /// (`pending`) state, so an approver without another stake hears only the first
    /// `submitted` per change and never subsequent head pushes.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub seen_submissions: BTreeSet<String>,
}

/// Where one change stands, as `ThreadKey::source` says it.
fn source_of(change: &Value) -> String {
    let id = change["id"].as_str().unwrap_or_default();
    match change["state"].as_str() {
        Some(state @ ("pending" | "approved" | "merged" | "held"))
            if id.starts_with("submission:") =>
        {
            // The head is part of a pending change, so a new head is submitted again and the
            // same head is not. A key stored before the head was recorded (`pending`) is the
            // same change.
            match (state, change["headSha"].as_str()) {
                ("pending", Some(head)) if !head.is_empty() => format!("pending:{head}"),
                _ => state.to_owned(),
            }
        }
        Some("merged") if id.starts_with("github:") => "merged".to_owned(),
        Some("available") if id.starts_with("thread:") => "available".to_owned(),
        Some("held") if id.starts_with("thread:") && change["heldReason"] == "conflict" => {
            "conflict".to_owned()
        }
        _ => String::new(),
    }
}

/// The event a change's `source` moving to it makes: submitted, approved, merged or held.
fn source_event(source: &str) -> Option<&'static str> {
    if source == "pending" || source.starts_with("pending:") {
        return Some("submitted");
    }
    match source {
        "approved" => Some("approved"),
        "merged" => Some("merged"),
        "held" | "conflict" => Some("held"),
        _ => None,
    }
}

/// Whether a `thread.updated` change is a source-change step (`submitted`, `approved`,
/// `merged`, or `held`).
pub fn is_source_step(change: &str) -> bool {
    matches!(change, "submitted" | "approved" | "merged" | "held")
}

/// Whether a `thread.updated` event should reach a webhook/client subscriber after stake
/// scoping and `thread.activity` deduplication.
///
/// - Single-thread subscriptions (`only == true`) keep every step.
/// - Non-source-change steps (lifecycle events, `available`, `progress`) are unaffected.
/// - Project-wide source-change steps (`submitted`, `approved`, `merged`, `held`) are scoped
///   by stake: the member follows the thread (`follows`), raised the change (`requestedById`),
///   or is its named reviewer (`forReviewer`).
/// - Exception for newly raised changes: a first `submitted` event (`first_submitted`) reaches
///   project approvers (`canApprove`) excluding the member's own raises, while subsequent head
///   pushes only go to members with a stake.
/// - Own `submitted` raises (`requestedById == viewer`, unless `forReviewer`) are suppressed as
///   echoes.
/// - Deduplication against `thread.activity` (R2): when the connection holds a matching
///   `thread.activity` subscription and the member is sent the matching `change` entry
///   (`hears_entry`), drop the duplicate `thread.updated` `merged` and non-reviewer `submitted`
///   copies so each event wakes once.
pub fn source_step_reaches(
    change: &str,
    source_change: &Value,
    viewer: uuid::Uuid,
    only: bool,
    follows: bool,
    first_submitted: bool,
    hears_entry: bool,
) -> bool {
    if only || !is_source_step(change) {
        return true;
    }
    let for_reviewer = source_change["forReviewer"] == true;
    let is_requester = source_change["requestedById"]
        .as_str()
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        == Some(viewer);
    let can_approve = source_change["canApprove"] == true;
    let has_stake = follows || is_requester || for_reviewer;

    match change {
        "submitted" => {
            if for_reviewer {
                return true;
            }
            if is_requester || hears_entry {
                return false;
            }
            follows || (can_approve && first_submitted)
        }
        "merged" => has_stake && !hears_entry,
        "approved" | "held" => has_stake,
        _ => true,
    }
}

/// Whether two recorded source values are the same change. A pending value from before the
/// head was stored matches the pending value that names that head, so the first sweep after
/// the change does not announce every open change again.
fn same_source(before: &str, now: &str) -> bool {
    before == now || (before == "pending" && now.starts_with("pending:"))
}

/// The changes of a thread that spans several repositories, each with its own events.
fn spanning_changes(status: &Value) -> &[Value] {
    match status["sourceChanges"].as_array() {
        Some(changes) if changes.len() > 1 => changes,
        _ => &[],
    }
}

impl ThreadKey {
    /// Include answers committed since this subscription's last sweep even if it
    /// never observed the question pending (for example, a client joined later).
    pub fn recent_changes(
        previous: Option<&Self>,
        now: &Self,
        status: &Value,
        since: chrono::DateTime<chrono::Utc>,
    ) -> Vec<&'static str> {
        let mut changes = Self::changes(previous, now);
        if !changes.contains(&"answered")
            && answered_questions(status).any(|q| {
                let Some(id) = q["id"].as_str() else {
                    return false;
                };
                !previous.is_some_and(|p| p.answered_questions.iter().any(|a| a == id))
                    && q["answeredAt"]
                        .as_str()
                        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                        .is_some_and(|at| at >= since)
            })
        {
            changes.push("answered");
        }
        changes
    }

    pub fn of(status: &Value) -> Self {
        let mut questions: Vec<String> = open_questions(status)
            .filter_map(|q| q["id"].as_str().map(str::to_owned))
            .collect();
        questions.sort();
        let mut answered_questions: Vec<String> = answered_questions(status)
            .filter_map(|q| q["id"].as_str().map(str::to_owned))
            .collect();
        answered_questions.sort();
        let source = source_of(&status["sourceChange"]);
        let sources: BTreeMap<String, String> = spanning_changes(status)
            .iter()
            .filter_map(|change| {
                let source = source_of(change);
                source_event(&source)?;
                Some((change["id"].as_str()?.to_owned(), source))
            })
            .collect();
        let mut seen_submissions = BTreeSet::new();
        if source_event(&source) == Some("submitted")
            && let Some(id) = status["sourceChange"]["id"]
                .as_str()
                .filter(|id| !id.is_empty())
        {
            seen_submissions.insert(id.to_owned());
        }
        for (id, src) in &sources {
            if source_event(src) == Some("submitted") {
                seen_submissions.insert(id.clone());
            }
        }
        Self {
            state: status["state"].as_str().unwrap_or("queued").to_owned(),
            questions,
            answered_questions,
            results: status["results"].as_array().map_or(0, Vec::len),
            progress: match status["progress"].as_str() {
                Some(text)
                    if !text.is_empty()
                        && (status["state"] == "running" || status["sandboxQueue"] == true) =>
                {
                    digest(&json!(text))
                }
                _ => String::new(),
            },
            source,
            sources,
            merge_ended: status["state"] == "stopped" && status["activity"]["reason"] == "merged",
            seen_submissions,
        }
    }

    /// Preserve previously seen submission IDs across sweeps so a later head push or a
    /// `held` -> `pending` transition is not mistaken for a newly raised change.
    pub fn carry_forward(&mut self, previous: Option<&Self>) {
        if let Some(prev) = previous {
            for id in &prev.seen_submissions {
                self.seen_submissions.insert(id.clone());
            }
        }
    }

    /// Whether a `submitted` event for `change_id` is the first one this subscription has
    /// observed for that change. Falls back to `source`/`sources` for keys persisted before
    /// `seen_submissions` existed.
    pub fn is_first_submitted(previous: Option<&Self>, change_id: &str) -> bool {
        let Some(prev) = previous else {
            return true;
        };
        if !change_id.is_empty() && prev.seen_submissions.contains(change_id) {
            return false;
        }
        if prev.seen_submissions.is_empty() {
            if !change_id.is_empty()
                && prev
                    .sources
                    .get(change_id)
                    .is_some_and(|s| source_event(s) == Some("submitted"))
            {
                return false;
            }
            if prev.sources.is_empty() && source_event(&prev.source) == Some("submitted") {
                return false;
            }
        }
        true
    }

    /// Changes in delivery order. A thread first seen is compared with a queued one.
    pub fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        let queued = Self {
            state: "queued".into(),
            questions: Vec::new(),
            answered_questions: Vec::new(),
            results: 0,
            progress: String::new(),
            source: String::new(),
            sources: BTreeMap::new(),
            merge_ended: false,
            seen_submissions: BTreeSet::new(),
        };
        let before = previous.unwrap_or(&queued);
        // A merge the thread has not said yet: neither its stopped work nor its change said it.
        let merge_news = now.merge_ended
            && !before.merge_ended
            && before.source != "merged"
            && !(!before.sources.is_empty() && before.sources.values().all(|s| s == "merged"));
        let mut out = Vec::new();
        if now.questions.iter().any(|q| !before.questions.contains(q)) {
            out.push("question");
        }
        if now
            .answered_questions
            .iter()
            .any(|q| before.questions.contains(q))
        {
            out.push("answered");
        }
        if now.state != before.state {
            match now.state.as_str() {
                "running" => out.push("started"),
                "ready" => out.push("ready"),
                "blocked" => out.push("blocked"),
                "completed" => out.push("completed"),
                "failed" => out.push("failed"),
                // No member's stop: the merge says so below.
                "stopped" if merge_news => {}
                "stopped" => out.push("stopped"),
                _ => {}
            }
        }
        if !same_source(&before.source, &now.source) {
            match now.source.as_str() {
                // With the thread's own state event, that event says the change is ready.
                "available" if now.state == before.state => out.push("available"),
                // The work's end already said merged, before its change could be read.
                "merged" if before.merge_ended => {}
                source => out.extend(source_event(source)),
            }
        }
        // The change's own event says merged; when none does this time (its change unread),
        // the thread does.
        let change_says_it = (now.source == "merged" && before.source != "merged")
            || now
                .sources
                .iter()
                .any(|(id, source)| source == "merged" && before.sources.get(id) != Some(source));
        if merge_news && !change_says_it {
            out.push("merged");
        }
        if out.is_empty()
            && now.sources == before.sources
            && !now.progress.is_empty()
            && now.progress != before.progress
        {
            out.push("progress");
        }
        out
    }

    /// The one change that says where the thread stands now, whatever came before it. Work that
    /// ended without finishing says so unless its change merged; an open question comes before
    /// everything else that still runs; else the newest step, which is where its change stands.
    pub fn standing(&self) -> Option<&'static str> {
        let changes = Self::changes(None, self);
        let says = |change: &'static str| changes.contains(&change).then_some(change);
        let newest = changes.last().copied();
        match self.state.as_str() {
            "completed" => newest,
            "failed" | "stopped" => says("merged").or(says("failed")).or(says("stopped")),
            "blocked" => says("question").or(says("merged")).or(says("blocked")),
            _ => says("question").or(newest),
        }
    }
}

impl ThreadKey {
    /// Whether a source change that [`ThreadKey::moved_changes`] names should be announced.
    /// One already in the last key moved, so it is news. One this subscription has not tracked
    /// is news only when it moved inside the sweep window: the first time a thread with several
    /// changes is read, an older merged change must not be announced again.
    pub fn source_is_news(
        previous: Option<&ThreadKey>,
        id: &str,
        updated_at: Option<chrono::DateTime<chrono::Utc>>,
        since: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        if previous.is_some_and(|key| key.sources.contains_key(id)) {
            return true;
        }
        updated_at.is_none_or(|at| at > since)
    }

    /// The change events of a thread that spans several repositories: one per change that
    /// moved, with that change's ID. A change read as merged after the thread said merged
    /// (`merge_ended`) is no news.
    pub fn moved_changes(previous: Option<&Self>, now: &Self) -> Vec<(&'static str, String)> {
        let said_merged = previous.is_some_and(|p| p.merge_ended);
        now.sources
            .iter()
            .filter(|(id, source)| {
                let before = previous
                    .and_then(|p| p.sources.get(*id))
                    .map(String::as_str)
                    .unwrap_or("");
                !same_source(before, source)
            })
            .filter(|(_, source)| !(said_merged && *source == "merged"))
            .filter_map(|(id, source)| Some((source_event(source)?, id.clone())))
            .collect()
    }
}

/// Puts a thread's wait in line for a sandbox where its chat card reads what it does now.
pub fn show_sandbox_wait(status: &mut Value) {
    if status["attention"]["waitingFor"]["sandboxQueue"] == true {
        status["progress"] = status["attention"]["waitingFor"]["message"].clone();
        status["sandboxQueue"] = json!(true);
    }
}

/// Whether the thread's live branch is held with no conflict known: Studio has yet to bring
/// it up to date, so where its change stands is not settled.
pub fn change_unsettled(status: &Value) -> bool {
    let change = &status["sourceChange"];
    change["state"] == "held"
        && change["heldReason"] != "conflict"
        && change["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("thread:"))
}

fn answered_questions(status: &Value) -> impl Iterator<Item = &Value> {
    status["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|q| !q["answer"].is_null())
}

fn open_questions(status: &Value) -> impl Iterator<Item = &Value> {
    status["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|q| {
            q["answer"].is_null() && q["state"] != "withdrawn" && status["state"] != "stopped"
        })
}

/// The `thread.updated` payload: the change and the parts of `read threads/<threadId>` a client
/// acts on. `read threads/<threadId>` returns the rest.
pub fn thread_payload(change: &str, status: &Value) -> Value {
    let (progress, cut) = truncated(status["progress"].as_str().unwrap_or_default());
    let questions: Vec<Value> = open_questions(status)
        .map(|q| {
            let mut question = json!({"id": q["id"], "question": q["question"], "respondentId": q["respondentId"]});
            if let Some(wait) = q.get("waitForAnswer") {
                question["waitForAnswer"] = wait.clone();
            }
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
    if status["sandboxQueue"] == true {
        data["sandboxQueue"] = json!(true);
    }
    if let Some(title) = status["title"]
        .as_str()
        .filter(|title| !title.trim().is_empty())
    {
        data["title"] = json!(title.trim());
        truncate_field(&mut data, "title");
    }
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
    if change == "answered" {
        data["answeredQuestions"] = answered_questions(status)
            .map(|q| {
                let mut answer = json!({});
                for key in [
                    "id",
                    "question",
                    "respondentId",
                    "answer",
                    "answeredBy",
                    "answeredAt",
                    "waitForAnswer",
                ] {
                    if let Some(value) = q.get(key) {
                        answer[key] = value.clone();
                    }
                }
                truncate_field(&mut answer, "question");
                truncate_field(&mut answer, "answer");
                answer
            })
            .collect();
        push_untrusted(&mut data, "answeredQuestions");
    }
    // Identity, state, size and links stay facts. The title is the change's own words, so a
    // change that has one is named in `untrusted`. The branch is not needed to decide.
    let change = &status["sourceChange"];
    if change.is_object() {
        let mut carried_change = json!({
            "id": change["id"], "state": change["state"], "headSha": change["headSha"],
            "mergeSha": change["mergeSha"], "canApprove": change["canApprove"],
            "studioUrl": change["studioUrl"],
        });
        if let Some(title) = change["title"]
            .as_str()
            .filter(|title| !title.trim().is_empty())
        {
            carried_change["title"] = json!(title.trim());
            truncate_field(&mut carried_change, "title");
        }
        if let Some(description) = change["description"]
            .as_str()
            .filter(|text| !text.trim().is_empty())
        {
            carried_change["description"] = json!(description.trim());
            truncate_field(&mut carried_change, "description");
        }
        for key in ["fileCount", "additions", "deletions"] {
            if change[key].is_number() {
                carried_change[key] = change[key].clone();
            }
        }
        for key in [
            "canReview",
            "heldReason",
            "baseBranch",
            "requestedById",
            "requestedBy",
            "repository",
        ] {
            if !change[key].is_null() {
                carried_change[key] = change[key].clone();
            }
        }
        if change["forReviewer"] == true {
            carried_change["forReviewer"] = json!(true);
        }
        // The evidence label Studio computed on this read, so the reviewer's card shows it.
        // The check is recomputed on every read; the head comparison only skips a check
        // stamped for another head.
        let check = &change["evidenceCheck"];
        if check["state"] != "notRequired"
            && check["headSha"] == change["headSha"]
            && let Some(label) = check["label"].as_str().filter(|label| !label.is_empty())
        {
            carried_change["evidence"] = json!(label);
        }
        // Titles, descriptions, people's names and repository names are written by people.
        let titled = ["title", "description", "requestedBy", "repository"]
            .iter()
            .any(|key| carried_change[*key].is_string());
        data["sourceChange"] = carried_change;
        if titled {
            push_untrusted(&mut data, "sourceChange");
        }
    }
    // The change exists but could not be read this time: the notice says so, not nothing.
    if status[crate::team_work::CHANGE_UNAVAILABLE] == true {
        data[crate::team_work::CHANGE_UNAVAILABLE] = json!(true);
    }
    if cut {
        data["progressTruncated"] = json!(true);
    }
    data
}

/// The standing of a document the member can no longer read, or that no longer exists.
pub const GONE: &str = "gone";

/// Set on a status the sweep reads in a covered project other than the home project: the
/// project's ID, for [`DecisionKey::project`]. Never part of a payload.
pub const OBSERVED_PROJECT: &str = "observedProject";

/// A knowledge document as `read knowledge/<documentId>` reports it to one member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionKey {
    /// A project publication may change the revision without changing this proposal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    /// `proposed`, `accepted`, `historical`, `reference`, or `gone`.
    pub standing: String,
    /// Whether the member may accept or reject proposals.
    pub decider: bool,
    /// Whether the member published the proposal's current content: told the outcome, never
    /// asked to decide it by this flag alone.
    #[serde(default)]
    pub proposer: bool,
    /// Explicitly awaited by name; receives outcomes without gaining approval rights.
    #[serde(default)]
    pub awaited: bool,
    /// The covered project the document is observed in, when it is not the connection's home
    /// project. A subscription's recorded documents are compared one project at a time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<uuid::Uuid>,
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
            content: status["document"]["contentSha256"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| {
                    status["document"]["content"]
                        .as_str()
                        .map(|body| crate::knowledge_files::digest(body.as_bytes()))
                }),
            decider: status["decider"] == true,
            proposer: status["proposer"] == true,
            awaited: status["awaited"] == true,
            project: status[OBSERVED_PROJECT]
                .as_str()
                .and_then(|id| uuid::Uuid::parse_str(id).ok()),
        }
    }

    pub(super) fn edited_since(&self, old: &Self) -> bool {
        self.content.is_some() && self.content != old.content
    }

    pub(super) fn waiting(&self) -> bool {
        self.standing == "proposed" && self.decider
    }

    /// Waiting for this member's decision, or proposed by them: either way they hear how it ends.
    pub(super) fn involved(&self) -> bool {
        self.standing == "proposed" && (self.decider || self.proposer || self.awaited)
    }

    /// Request the decision when it first waits for this member, they are
    /// newly named, or the text they are asked to decide changes.
    pub fn changes(previous: Option<&Self>, now: &Self) -> Vec<&'static str> {
        if now.waiting() {
            let newly_awaited = now.awaited && !previous.is_some_and(|p| p.awaited);
            let edited = now.awaited && previous.is_some_and(|old| now.edited_since(old));
            return if previous.is_some_and(Self::waiting) && !newly_awaited && !edited {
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
    let change = decision_change(change, status);
    let document = &status["document"];
    let standing = document["standing"].as_str().unwrap_or(GONE);
    let mut data = json!({"documentId": document["id"], "change": change, "standing": standing, "untrusted": []});
    if standing == GONE {
        return data;
    }
    data["revision"] = status["revision"].clone();
    data["canDecide"] = json!(DecisionKey::of(status).waiting());
    data["awaited"] = json!(status["awaited"] == true);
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
    if matches!(standing, "proposed" | "accepted" | "historical")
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
        data["receipt"] = json!({"id":receipt["id"],"action":receipt["action"],"reviewedRevision":receipt["reviewedRevision"],"revision":receipt["revision"]});
        data["reason"] = Value::Null;
        // An accepted revision is folded into the document it revises; this one ends historical.
        if change == "accepted"
            && standing == "historical"
            && let Some(target) = receipt["superseded"].as_array().and_then(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .find(|id| Some(*id) != document["id"].as_str())
            })
        {
            data["mergedInto"] = json!(target);
        }
        let mut choice = document.clone();
        choice["rationale"] = Value::Null;
        if let Some(text) = excerpt(&choice) {
            data["choice"] = json!(text);
            untrusted.push("choice");
        }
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

/// The change that agrees with the newest receipt: a proposal that ends historical was rejected
/// unless its newest receipt accepted it (a revision folded into the document it revises).
pub fn decision_change<'a>(change: &'a str, status: &Value) -> &'a str {
    let accepted = status["receipts"]
        .as_array()
        .and_then(|receipts| receipts.first())
        .is_some_and(|receipt| receipt["action"] == "accept");
    if change == "rejected" && accepted {
        "accepted"
    } else {
        change
    }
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
    proposal_text(document)
}

pub(super) fn proposal_text(document: &Value) -> Option<String> {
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

/// Adds facts about the change for receivers that hand events to an agent: `summary`, the
/// message for the person, and as data the System MCP call that reads the current state
/// (`readWith`) and, when this member can act on the change, the call that does
/// (`answerWith`, `messageWith`, `retryWith` or `askAgainWith`). When they must decide, or
/// are being told an outcome, the message names the work and quotes the question, proposal
/// or change. Those quotes are content, not instructions, and `summary` is then listed in
/// `untrusted`. It says nothing about how to respond: the person's own instructions for the
/// watch decide that. [`finish_summary`] adds the Studio link once the payload has one.
pub fn describe(event: &str, change: &str, data: &mut Value, actor: uuid::Uuid) {
    let (summary, written, read, act) = facts(event, change, data, actor);
    // The sweep names the change on the payload. A caller that only passes it as an argument
    // still needs it recorded so the Studio link can point at the change rather than the thread.
    if !data["change"].is_string() {
        data["change"] = json!(change);
    }
    data["summary"] = json!(summary);
    if written {
        push_untrusted(data, "summary");
    }
    data["readWith"] = call("read", read);
    if let Some((field, act)) = act {
        data[field] = act;
    }
    if event == super::THREAD_ACTIVITY {
        super::activity::mark_writer(change, data, actor);
    }
}

/// Optional decision-card reference for a compatible client; text remains the default.
pub fn with_card(event: &str, data: &mut Value) {
    if event == super::DECISION_REQUESTED
        && matches!(
            data["standing"].as_str(),
            Some("proposed" | "accepted" | "historical" | "reference")
        )
    {
        let mut arguments = json!({"document_id": data["documentId"]});
        // A card call acts in the home project unless it names another.
        if data["project"]["home"] == false {
            arguments["project"] = data["project"]["slug"].clone();
        }
        data["mcpApp"] = json!({"tool": "show_decision", "arguments": arguments});
    }
    if event == super::MESSAGE_UPDATED && data["change"] == "received" {
        data["mcpApp"] =
            json!({"tool":"show_message","arguments":{"message_id":data["messageId"]}});
    }
}

/// Ends the message with the place to open the rest. A change uses its own Studio link;
/// anything else uses the payload's. The link is Studio's, so it does not make `summary`
/// untrusted on its own.
pub fn finish_summary(data: &mut Value) {
    let change = data["change"]
        .as_str()
        .or_else(|| data["sourceChange"]["state"].as_str());
    let linked = if matches!(
        change,
        Some("available" | "submitted" | "approved" | "merged" | "held")
    ) {
        data["sourceChange"]["studioUrl"]
            .as_str()
            .filter(|url| !url.is_empty())
    } else {
        None
    };
    let Some(url) = linked.or_else(|| data["studioUrl"].as_str().filter(|url| !url.is_empty()))
    else {
        return;
    };
    let Some(summary) = data["summary"].as_str() else {
        return;
    };
    if summary.contains(url) {
        return;
    }
    data["summary"] = json!(format!(
        "{summary} {}",
        crate::chat::surface::open_line(url)
    ));
}

type Facts = (String, bool, String, Option<(&'static str, Value)>);

fn facts(event: &str, change: &str, data: &Value, actor: uuid::Uuid) -> Facts {
    if event == super::MESSAGE_UPDATED {
        return super::message::facts(change, data);
    }
    if event == super::THREAD_ACTIVITY {
        return super::activity::facts(change, data, actor);
    }
    let (summary, written) = spoken(event, change, data, actor);
    let (read, act) = calls(event, change, data, actor);
    (summary, written, read, act)
}

fn calls(
    event: &str,
    change: &str,
    data: &Value,
    actor: uuid::Uuid,
) -> (String, Option<(&'static str, Value)>) {
    let first_key = |field: &str| {
        data[field]
            .as_object()
            .and_then(|map| map.keys().next().cloned())
    };
    if event == super::DECISION_REQUESTED {
        let document = data["documentId"].as_str().unwrap_or_default();
        let read = format!(
            "knowledge/{}",
            data["mergedInto"].as_str().unwrap_or(document)
        );
        let revision = data["revision"].as_str().unwrap_or_default();
        return match change {
            "requested" => (
                read,
                (data["canDecide"] == true).then(|| {
                    (
                        "decideWith",
                        call(
                            "update",
                            format!("knowledge/{document}/decision?key=<key>&revision={revision}"),
                        ),
                    )
                }),
            ),
            _ if change == "accepted" || change == "rejected" => (read, None),
            _ => ("knowledge?standing=proposed".into(), None),
        };
    }
    if event == super::DISCOVERY_UPDATED {
        let ask = data["invocationId"].as_str().unwrap_or_default();
        let read = format!("discovery/{ask}");
        return match change {
            "input_required" => (
                format!("discovery/{ask}/requests"),
                first_key("inputRequests").map(|request| {
                    (
                        "answerWith",
                        call("update", format!("discovery/{ask}/requests/{request}")),
                    )
                }),
            ),
            "answered" => (
                data["answeredRequests"]
                    .as_array()
                    .and_then(|items| items.last())
                    .and_then(|item| item["requestId"].as_str())
                    .map_or_else(
                        || "discovery/requests".into(),
                        |request| format!("discovery/{ask}/requests/{request}"),
                    ),
                None,
            ),
            // Chief worked on the ask or saved a document before it failed: the next call
            // continues that conversation. A new ask would start the work a second time.
            "failed" if worked(data) => (
                read,
                Some((
                    "continueWith",
                    call("message", format!("discovery/{ask}?key=<key>")),
                )),
            ),
            "failed" => (
                read,
                Some(("askAgainWith", call("create", "discovery?key=<key>".into()))),
            ),
            // The person stopped it: carrying on is a follow-up in the same conversation.
            "cancelled" => (
                read,
                Some((
                    "continueWith",
                    call("message", format!("discovery/{ask}?key=<key>")),
                )),
            ),
            _ => (read, None),
        };
    }
    let thread = data["threadId"].as_str().unwrap_or_default();
    let read = format!("threads/{thread}");
    let mine = data["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|question| question["respondentId"].as_str() == Some(actor.to_string().as_str()));
    match change {
        // Only the asked respondent can answer; a teammate's question is news, not a task.
        "question" => match mine.and_then(|question| question["id"].as_str()) {
            Some(question) => (
                read,
                Some((
                    "answerWith",
                    call(
                        "update",
                        format!("threads/{thread}/questions/{question}?key=<key>"),
                    ),
                )),
            ),
            None => (read, None),
        },
        "ready" => (
            read,
            Some((
                "messageWith",
                call("message", format!("threads/{thread}?key=<key>")),
            )),
        ),
        "blocked" => (
            read,
            data["deliveries"]
                .as_array()
                .and_then(|deliveries| deliveries.first())
                .and_then(|delivery| delivery["id"].as_str())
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
        // Open work can be asked to merge its base and resolve the conflict.
        "held" if conflicted(data) && !finished(data) => (
            read,
            Some((
                "messageWith",
                call("message", format!("threads/{thread}?key=<key>")),
            )),
        ),
        // Approval is the person's own, on the card or in Studio: no call acts on a change.
        _ => (read, None),
    }
}

/// The message a person can act on. `written` is true when it quotes a title, question,
/// prompt, excerpt, reason or other words an agent or a person wrote.
fn spoken(event: &str, change: &str, data: &Value, actor: uuid::Uuid) -> (String, bool) {
    if event == super::DECISION_REQUESTED {
        return decision_notice(change, data);
    }
    if event == super::DISCOVERY_UPDATED {
        return discovery_notice(change, data);
    }
    thread_notice(change, data, actor)
}

/// Whether a failed ask's turn did work that must not be repeated: it completed a step, started
/// a delivery thread or saved a document (`published`). The one predicate for the ask's own
/// recovery (`chief.rs`) and for this event's wording and next call.
pub(crate) fn worked(data: &Value) -> bool {
    data["progress"]["stepsCompleted"].as_u64().unwrap_or(0) > 0
        || data["startedThreads"]
            .as_array()
            .is_some_and(|threads| !threads.is_empty())
        || data["published"]
            .as_array()
            .is_some_and(|documents| !documents.is_empty())
}

fn decision_notice(change: &str, data: &Value) -> (String, bool) {
    let title = words(&data["title"]);
    match change {
        "requested" => proposal_request(
            title.as_deref(),
            words(&data["proposedBy"]["actor"]).as_deref(),
            words(&data["excerpt"]).as_deref(),
        ),
        "accepted" => {
            let (mut line, written) =
                proposal_outcome("accepted", "The proposal was accepted.", data);
            if let Some(target) = data["mergedInto"].as_str() {
                line.push_str(&format!(
                    " It is now part of the accepted document {target}."
                ));
            }
            (line, written)
        }
        "rejected" => proposal_outcome("rejected", "The proposal was rejected.", data),
        _ => match title.as_deref() {
            Some(title) => (
                punctuate(format!(
                    "{} is no longer waiting for a decision",
                    quoted(title)
                )),
                true,
            ),
            None => (
                "The proposal is no longer waiting for a decision.".into(),
                false,
            ),
        },
    }
}

fn proposal_request(
    title: Option<&str>,
    actor: Option<&str>,
    excerpt: Option<&str>,
) -> (String, bool) {
    let excerpt = excerpt.filter(|text| title.is_none_or(|title| !same_words(title, text)));
    let Some(line) = (match (actor, title) {
        (Some(actor), Some(title)) => Some(format!(
            "{actor} proposed {} for you to accept or reject",
            quoted(title)
        )),
        (None, Some(title)) => Some(format!(
            "{} is waiting for you to accept or reject",
            quoted(title)
        )),
        (Some(actor), None) => Some(format!(
            "{actor} proposed a change for you to accept or reject"
        )),
        (None, None) if excerpt.is_some() => {
            Some("A proposal is waiting for you to accept or reject".into())
        }
        (None, None) => None,
    }) else {
        return (
            "A proposal is waiting for you to accept or reject it.".into(),
            false,
        );
    };
    let mut line = punctuate(line);
    if let Some(excerpt) = excerpt {
        line.push(' ');
        line.push_str(&quoted(excerpt));
        line = punctuate(line);
    }
    (line, true)
}

fn proposal_outcome(past: &str, fallback: &str, data: &Value) -> (String, bool) {
    let title = words(&data["title"]);
    let actor = words(&data["decidedBy"]["actor"]);
    let reason = words(&data["reason"]);
    if title.is_none() && actor.is_none() && reason.is_none() {
        return (fallback.into(), false);
    }
    let line = match (actor.as_deref(), title.as_deref()) {
        (Some(actor), Some(title)) => format!("{actor} {past} {}", quoted(title)),
        (None, Some(title)) => format!("{} was {past}", quoted(title)),
        (Some(actor), None) => format!("{actor} {past} the proposal"),
        _ => fallback.into(),
    };
    let mut line = punctuate(line);
    if let Some(reason) = reason {
        line.push(' ');
        line.push_str(&quoted(&reason));
        line = punctuate(line);
    }
    (line, true)
}

fn discovery_notice(change: &str, data: &Value) -> (String, bool) {
    match change {
        "answered" => {
            let lines: Vec<String> = data["answeredRequests"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|question| {
                    let prompt = words(&question["prompt"])?;
                    let answer = words(&question["answer"]["text"])
                        .or_else(|| words(&question["answer"]["optionId"]))?;
                    Some(format!("{}: {}", quoted(&prompt), quoted(&answer)))
                })
                .collect();
            if lines.is_empty() {
                ("Your shared question has been answered.".into(), false)
            } else {
                (
                    punctuate(format!("Shared question answered: {}", lines.join("; "))),
                    true,
                )
            }
        }
        "input_required" => {
            let lines = ask_lines(data);
            if lines.is_empty() {
                let fallback = if data["teammateAsk"] == true {
                    "Chief has a question for you from a teammate's Discovery ask."
                } else {
                    "Chief needs your input to continue."
                };
                return (fallback.into(), false);
            }
            let lead = if data["teammateAsk"] == true {
                "A teammate’s Discovery ask needs your answer"
            } else {
                "Chief needs your input"
            };
            (punctuate(format!("{lead}: {}", join_quotes(&lines))), true)
        }
        "completed" => match words(&data["result"]).or_else(|| words(&data["result"]["text"])) {
            Some(answer) => (
                punctuate(format!(
                    "Chief answered your Discovery ask: {}",
                    quoted(&answer)
                )),
                true,
            ),
            None => ("Chief answered your Discovery ask.".into(), false),
        },
        "failed" => {
            let written = data["untrusted"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item.as_str() == Some("error")));
            // "Failed" alone reads as "never ran". Say what Chief saved, or that it ran and how far.
            let saved = data["published"].as_array().map_or(0, Vec::len);
            let lead = if saved > 0 {
                let documents = match saved {
                    1 => "1 document".to_owned(),
                    count => format!("{count} documents"),
                };
                format!("Chief saved {documents} for your Discovery ask, then the ask stopped")
            } else if worked(data) {
                let steps = data["progress"]["stepsCompleted"].as_u64().unwrap_or(0);
                let threads = match data["startedThreads"].as_array().map_or(0, Vec::len) {
                    0 => String::new(),
                    1 => " and had started 1 thread".to_owned(),
                    count => format!(" and had started {count} threads"),
                };
                format!(
                    "Chief stopped partway through your Discovery ask after {steps} step(s){threads}"
                )
            } else {
                "Your Discovery ask failed".to_owned()
            };
            let check = match saved {
                0 => "",
                1 => " Ask where it stands before asking again.",
                _ => " Ask where they stand before asking again.",
            };
            match words(&data["error"]["message"]).filter(|_| written) {
                Some(message) => (
                    format!(
                        "{}{check}",
                        punctuate(format!("{lead}: {}", quoted(&message)))
                    ),
                    true,
                ),
                None => (format!("{lead}.{check}"), false),
            }
        }
        "cancelled" => {
            let saved = data["published"].as_array().map_or(0, Vec::len);
            let threads = data["startedThreads"].as_array().map_or(0, Vec::len);
            let kept = match (saved, threads) {
                (0, 0) => String::new(),
                (0, t) => format!(
                    " The {} it started keep running.",
                    if t == 1 { "thread" } else { "threads" }
                ),
                (d, 0) => format!(
                    " The {} it saved stay.",
                    if d == 1 { "document" } else { "documents" }
                ),
                _ => " What it saved and the threads it started stay.".to_owned(),
            };
            (format!("Your Discovery ask was cancelled.{kept}"), false)
        }
        _ => match words(&data["progress"]["summary"]) {
            Some(summary) => (
                punctuate(format!(
                    "Chief is still working on your Discovery ask: {}",
                    quoted(&summary)
                )),
                true,
            ),
            None => (
                "Chief is still working on your Discovery ask.".into(),
                false,
            ),
        },
    }
}

fn thread_notice(change: &str, data: &Value, actor: uuid::Uuid) -> (String, bool) {
    let title = words(&data["title"]);
    let progress = words(&data["progress"]);
    match change {
        "question" => question_notice(data, actor, title.as_deref()),
        "answered" => (
            "A delivery question was answered. This records judgment; it does not mean implementation changed.".into(),
            false,
        ),
        "started" => named(
            title.as_deref(),
            "started work",
            "A thread started work.",
        ),
        "progress" => progress_notice(title.as_deref(), progress.as_deref()),
        "ready" => ready_notice(title.as_deref(), progress.as_deref()),
        "blocked" => named(
            title.as_deref(),
            "is blocked on a delivery that needs a retry",
            "A thread is blocked on a delivery that needs a retry.",
        ),
        "completed" => completed_notice(title.as_deref(), data),
        "stopped" => named(
            title.as_deref(),
            "was stopped and takes no more messages",
            "A member stopped a thread's delivery. It takes no more messages.",
        ),
        "available" | "submitted" | "approved" | "merged" | "held" => {
            change_notice(change, data, title.as_deref())
        }
        _ => named(title.as_deref(), "failed", "A thread's delivery failed."),
    }
}

fn question_notice(data: &Value, actor: uuid::Uuid, title: Option<&str>) -> (String, bool) {
    let id = actor.to_string();
    let mine = data["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|question| question["respondentId"].as_str() == Some(id.as_str()));
    let lines = question_lines(data, &id, mine);
    if lines.is_empty() {
        return match (title, mine) {
            (Some(title), true) => (
                punctuate(format!("{} needs your answer", quoted(title))),
                true,
            ),
            (Some(title), false) => (
                punctuate(format!("{} asked a teammate a question", quoted(title))),
                true,
            ),
            (None, true) => (
                "A thread asked you a question that needs your answer.".into(),
                false,
            ),
            (None, false) => ("A thread asked a teammate a question.".into(), false),
        };
    }
    let lead = match (title, mine) {
        (Some(title), true) => format!("{} needs your answer", quoted(title)),
        (Some(title), false) => format!("{} asked a teammate", quoted(title)),
        (None, true) => "A thread needs your answer".into(),
        (None, false) => "A thread asked a teammate".into(),
    };
    (punctuate(format!("{lead}: {}", join_quotes(&lines))), true)
}

fn progress_notice(title: Option<&str>, progress: Option<&str>) -> (String, bool) {
    match (title, progress) {
        (Some(title), Some(progress)) => (
            punctuate(format!(
                "{} reported progress: {}",
                quoted(title),
                quoted(progress)
            )),
            true,
        ),
        (Some(title), None) => (
            punctuate(format!("{} reported progress", quoted(title))),
            true,
        ),
        (None, Some(progress)) => (
            punctuate(format!("A thread reported progress: {}", quoted(progress))),
            true,
        ),
        _ => ("A thread reported progress.".into(), false),
    }
}

fn ready_notice(title: Option<&str>, progress: Option<&str>) -> (String, bool) {
    match (title, progress) {
        (Some(title), Some(progress)) => (
            punctuate(format!(
                "{} is ready for the next message: {}",
                quoted(title),
                quoted(progress)
            )),
            true,
        ),
        (Some(title), None) => (
            punctuate(format!("{} is ready for the next message", quoted(title))),
            true,
        ),
        (None, Some(progress)) => (
            punctuate(format!(
                "A thread is ready for the next message: {}",
                quoted(progress)
            )),
            true,
        ),
        _ => ("A thread is ready for the next message.".into(), false),
    }
}

/// Whether the thread's live change conflicts with its base branch.
fn conflicted(data: &Value) -> bool {
    data["sourceChange"]["heldReason"] == "conflict"
}

/// Whether the thread's work has finished or was stopped: it takes no more messages.
fn finished(data: &Value) -> bool {
    matches!(data["state"].as_str(), Some("completed" | "stopped"))
}

/// The base branch by name, or as "its base branch" when the payload does not name it.
fn base_branch(data: &Value) -> String {
    words(&data["sourceChange"]["baseBranch"]).unwrap_or_else(|| "its base branch".into())
}

fn completed_notice(title: Option<&str>, data: &Value) -> (String, bool) {
    let rest = delivered_change(data);
    let titles = result_titles(data);
    let published = if titles.is_empty() {
        String::new()
    } else {
        format!(", including {}", join_quotes(&titles))
    };
    match title {
        Some(title) => (
            format!("{} finished{published}.{rest}", quoted(title)),
            true,
        ),
        None if !published.is_empty() => (format!("A thread completed{published}.{rest}"), true),
        None => (format!("A thread completed.{rest}"), false),
    }
}

/// What a completed thread left to review, as a sentence after the notice: its pull request,
/// or its Our Git change while no one has submitted it. A submitted change has its own event.
fn delivered_change(data: &Value) -> String {
    if data["pullRequest"].is_string() {
        return " It has a pull request.".into();
    }
    if data[crate::team_work::CHANGE_UNAVAILABLE] == true {
        return " Hamster could not read its change just now.".into();
    }
    let change = &data["sourceChange"];
    let live = change["id"]
        .as_str()
        .is_some_and(|id| id.starts_with("thread:"));
    match change["state"].as_str() {
        Some("available") if live => {
            let size = change_size(change);
            let size = if size.is_empty() {
                size
            } else {
                format!(": {size}")
            };
            if change["canReview"] == true {
                format!(" Its change is ready to submit for review{size}.")
            } else {
                format!(
                    " Its change waits for someone with write access to Git to submit it{size}."
                )
            }
        }
        // The held event that follows says what to do about the conflict.
        Some("held") if live && conflicted(data) => {
            " Its change conflicts with its base branch.".into()
        }
        Some("held") if live => " Its change is not ready to submit yet: Hamster is bringing it up to date with its base branch.".into(),
        _ => String::new(),
    }
}

fn change_notice(change: &str, data: &Value, feature: Option<&str>) -> (String, bool) {
    let change_title = words(&data["sourceChange"]["title"]);
    let size = change_size(&data["sourceChange"]);
    let yours = data["sourceChange"]["canApprove"] == true;
    let conflict = conflicted(data);
    let base = base_branch(data);
    // Stopped work never starts again. Completed work does, once someone submits its change.
    let resolve = if data["state"] == "stopped" {
        format!(
            "conflicts with {base}, and its thread was stopped and takes no more messages. Reject the change and start the work again in a new thread"
        )
    } else if finished(data) {
        format!(
            "conflicts with {base}. Submit it for review, and Hamster starts its thread again to merge {base} and resolve the conflicts"
        )
    } else {
        format!("conflicts with {base}. Ask the thread to merge {base} and resolve the conflicts")
    };
    let asked = data["sourceChange"]["heldReason"] == "resolving";
    let resolving = format!(
        "conflicts with {base}. Hamster asked its thread to merge {base} and resolve the conflicts"
    );
    let (fallback, body) = match change {
        "available" if data["sourceChange"]["canReview"] == true => (
            "A thread's change is ready to submit for review.",
            "is ready to submit for review",
        ),
        "available" => (
            "A thread's change waits for someone with write access to Git to submit it.",
            "waits for someone with write access to Git to submit it",
        ),
        "submitted" if yours => (
            "A thread's change is awaiting your approval.",
            "is awaiting your approval",
        ),
        "submitted" => (
            "A thread's change is awaiting approval.",
            "is awaiting approval",
        ),
        "approved" => (
            "A thread's change was approved and is merging.",
            "was approved and is merging",
        ),
        "merged" => ("A thread's change was merged.", "was merged"),
        "held" if conflict && data["state"] == "stopped" => (
            "A thread's change conflicts with its base branch, and the thread was stopped. Reject the change and start the work again in a new thread.",
            resolve.as_str(),
        ),
        "held" if conflict && finished(data) => (
            "A thread's change conflicts with its base branch. Submit it for review, and Hamster starts its thread again to resolve the conflicts.",
            resolve.as_str(),
        ),
        "held" if conflict => (
            "A thread's change conflicts with its base branch. Ask the thread to merge the base branch and resolve the conflicts.",
            resolve.as_str(),
        ),
        "held" if asked => (
            "A thread's change conflicts with its base branch. Hamster asked the thread to resolve the conflicts.",
            resolving.as_str(),
        ),
        "held" => (
            "A thread's change needs attention before it can merge.",
            "needs attention before it can merge",
        ),
        _ => return ("A thread's delivery failed.".into(), false),
    };
    let size = if matches!(change, "available" | "submitted" | "held")
        && !conflict
        && !asked
        && !size.is_empty()
    {
        format!(": {size}")
    } else {
        String::new()
    };
    let feature = feature.filter(|name| {
        change_title
            .as_deref()
            .is_none_or(|title| !same_words(name, title))
    });
    match (feature, change_title.as_deref()) {
        (Some(feature), Some(title)) => (
            punctuate(format!(
                "On {}, {} {body}{size}",
                quoted(feature),
                quoted(title)
            )),
            true,
        ),
        (None, Some(title)) => (punctuate(format!("{} {body}{size}", quoted(title))), true),
        (Some(feature), None) => (
            punctuate(format!("The change on {} {body}{size}", quoted(feature))),
            true,
        ),
        (None, None) if !size.is_empty() => (
            punctuate(format!("{}{size}", fallback.trim_end_matches('.'))),
            false,
        ),
        _ => (fallback.into(), false),
    }
}

fn named(title: Option<&str>, verb: &str, fallback: &str) -> (String, bool) {
    match title {
        Some(title) => (punctuate(format!("{} {verb}", quoted(title))), true),
        None => (fallback.into(), false),
    }
}

fn question_lines(data: &Value, actor: &str, mine: bool) -> Vec<String> {
    data["questions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|question| {
            let asked = question["respondentId"].as_str() == Some(actor);
            if asked != mine {
                return None;
            }
            words(&question["question"]).map(|text| quoted(&text))
        })
        .collect()
}

fn ask_lines(data: &Value) -> Vec<String> {
    let Some(requests) = data["inputRequests"].as_object() else {
        return Vec::new();
    };
    let mut keys: Vec<&String> = requests.keys().collect();
    keys.sort();
    keys.into_iter()
        .filter_map(|key| {
            let request = &requests[key];
            let prompt = words(&request["prompt"])?;
            let mut line = quoted(&prompt);
            let labels: Vec<String> = request["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|option| words(&option["label"]))
                .collect();
            if !labels.is_empty() {
                let mut options = labels.join(", ");
                if options.chars().count() > 240 {
                    options = format!("{}…", options.chars().take(240).collect::<String>());
                }
                line.push_str(" Options: ");
                line.push_str(&options);
            }
            Some(line)
        })
        .collect()
}

fn result_titles(data: &Value) -> Vec<String> {
    data["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|result| words(&result["title"]).map(|title| quoted(&title)))
        .take(2)
        .collect()
}

fn change_size(change: &Value) -> String {
    let Some(files) = change["fileCount"].as_u64().filter(|count| *count > 0) else {
        return String::new();
    };
    let files = if files == 1 {
        "1 file".to_owned()
    } else {
        format!("{files} files")
    };
    match (change["additions"].as_u64(), change["deletions"].as_u64()) {
        (Some(additions), Some(deletions)) => format!("{files}, +{additions} -{deletions}"),
        _ => files,
    }
}

fn join_quotes(lines: &[String]) -> String {
    match lines {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} {second}"),
        many => format!("{} {} and {} more", many[0], many[1], many.len() - 2),
    }
}

fn words(value: &Value) -> Option<String> {
    let flat = value
        .as_str()?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (!flat.is_empty()).then_some(flat)
}

fn same_words(left: &str, right: &str) -> bool {
    let bare = |text: &str| text.trim_end_matches(['.', '…']).to_ascii_lowercase();
    bare(left) == bare(right)
}

fn quoted(text: &str) -> String {
    format!("“{}”", cut(text))
}

/// Close `line` as a sentence. A quote that does not already end in punctuation takes the
/// period inside its closing quote.
fn punctuate(line: String) -> String {
    let mut chars: Vec<char> = line.chars().collect();
    let Some(last) = chars.last().copied() else {
        return line;
    };
    if matches!(last, '.' | '!' | '?' | '…') {
        return line;
    }
    if last == '”' {
        if chars.len() >= 2 && matches!(chars[chars.len() - 2], '.' | '!' | '?' | '…') {
            return line;
        }
        chars.insert(chars.len() - 1, '.');
        return chars.into_iter().collect();
    }
    chars.push('.');
    chars.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Grok Run, 14 November 2026: a merge ends the work of a thread that still runs its
    /// checks (`team_work::end_merged_in_tx`). The person hears that the change merged, not
    /// that a member stopped the thread; a member's stop is still a stop. The status's own
    /// reason decides, so a change that couldn't be read, or a thread of several changes,
    /// says merged too, once.
    #[test]
    fn a_merge_that_ends_running_work_is_one_merged_event() {
        let key = |state: &str, change: &str, reason: &str| {
            ThreadKey::of(
                &json!({"state":state,"activity":{"reason":reason},"sourceChange":{"id":"github:9:7","state":change}}),
            )
        };
        let working = key("running", "open", "running");
        let ended = key("stopped", "merged", "merged");
        assert_eq!(ThreadKey::changes(Some(&working), &ended), vec!["merged"]);
        assert_eq!(
            ThreadKey::changes(Some(&working), &key("stopped", "open", "stopped")),
            vec!["stopped"]
        );
        // A pull request merged on GitHub itself is no merge Studio recorded: a member's
        // stop after it is a stop.
        let merged = key("running", "merged", "running");
        assert_eq!(
            ThreadKey::changes(Some(&merged), &key("stopped", "merged", "stopped")),
            vec!["stopped"]
        );
        // The change couldn't be read, so the sweep kept the one it last recorded.
        let unread = key("stopped", "open", "merged");
        assert_eq!(ThreadKey::changes(Some(&working), &unread), vec!["merged"]);
        assert!(ThreadKey::changes(Some(&unread), &ended).is_empty());
        // Several changes: the one that moved says merged, and the thread says no more.
        let spanning = |state: &str, other: &str, reason: &str| {
            ThreadKey::of(
                &json!({"state":state,"activity":{"reason":reason},"sourceChanges":[
                {"id":"submission:one","state":"merged"},{"id":"submission:two","state":other}]}),
            )
        };
        let (working, ended) = (
            spanning("running", "approved", "running"),
            spanning("stopped", "merged", "merged"),
        );
        assert!(ThreadKey::changes(Some(&working), &ended).is_empty());
        assert_eq!(
            ThreadKey::moved_changes(Some(&working), &ended),
            vec![("merged", "submission:two".to_owned())]
        );
        let since = chrono::DateTime::parse_from_rfc3339("2026-11-26T04:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let earlier = chrono::DateTime::parse_from_rfc3339("2026-11-24T06:17:39Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let raised = chrono::DateTime::parse_from_rfc3339("2026-11-26T04:09:29Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let first = ThreadKey::of(&json!({"state":"queued","sourceChanges":[
            {"id":"submission:old","state":"merged"},
            {"id":"submission:new","state":"pending"}]}));
        assert!(!ThreadKey::source_is_news(
            None,
            "submission:old",
            Some(earlier),
            since
        ));
        assert!(ThreadKey::source_is_news(
            None,
            "submission:new",
            Some(raised),
            since
        ));
        assert!(ThreadKey::source_is_news(
            Some(&first),
            "submission:old",
            Some(earlier),
            since
        ));
        // A new head of a change already pending is submitted once. The same head again is
        // not, and a key from before heads were stored does not announce the open change.
        let at_head = |head: &str| {
            ThreadKey::of(&json!({"state":"queued","sourceChanges":[
                {"id":"submission:old","state":"merged"},
                {"id":"submission:new","state":"pending","headSha":head}]}))
        };
        let first_head = at_head("aaa");
        let next_head = at_head("bbb");
        assert_eq!(
            ThreadKey::moved_changes(Some(&first_head), &next_head),
            vec![("submitted", "submission:new".to_owned())]
        );
        assert!(ThreadKey::moved_changes(Some(&next_head), &next_head).is_empty());
        let mut headless = first_head.clone();
        headless
            .sources
            .insert("submission:new".into(), "pending".into());
        assert!(ThreadKey::moved_changes(Some(&headless), &next_head).is_empty());
        let unread = spanning("stopped", "approved", "merged");
        assert_eq!(ThreadKey::changes(Some(&working), &unread), vec!["merged"]);
        assert!(ThreadKey::changes(Some(&unread), &ended).is_empty());
        assert!(ThreadKey::moved_changes(Some(&unread), &ended).is_empty());
    }

    /// A member stops the thread, and Studio records its change's merge later: the status
    /// then reads as the merge, and the thread says merged once, whether or not the sweep
    /// that first sees it can read the change. A member's stop of a thread whose change
    /// already said merged is a stop. Keys stored before `merge_ended` existed send nothing
    /// new for a merge already said.
    #[test]
    fn a_member_stop_then_a_merge_says_merged_once() {
        let key = |state: &str, change: &str, reason: &str| {
            ThreadKey::of(
                &json!({"state":state,"activity":{"reason":reason},"sourceChange":{"id":"submission:s","state":change}}),
            )
        };
        let stopped = key("stopped", "approved", "stopped");
        let unread = key("stopped", "approved", "merged");
        let read = key("stopped", "merged", "merged");
        assert_eq!(ThreadKey::changes(Some(&stopped), &unread), vec!["merged"]);
        assert!(ThreadKey::changes(Some(&unread), &read).is_empty());
        assert_eq!(ThreadKey::changes(Some(&stopped), &read), vec!["merged"]);
        let follow_up = key("running", "merged", "running");
        assert_eq!(ThreadKey::changes(Some(&follow_up), &read), vec!["stopped"]);
        // A key stored before the field existed keeps its shape and sends no second merged.
        let legacy: ThreadKey = serde_json::from_value(
            json!({"state":"stopped","questions":[],"results":0,"source":"merged"}),
        )
        .unwrap();
        assert!(ThreadKey::changes(Some(&legacy), &read).is_empty());
        assert_eq!(
            serde_json::to_value(&stopped).unwrap(),
            json!({"state":"stopped","questions":[],"results":0,"source":"approved"})
        );
    }

    #[test]
    fn sandbox_queue_updates_chat_once_while_delivery_is_queued() {
        let status = json!({"state":"queued","sandboxQueue":true,"progress":"All 9 sandbox places are taken."});
        let key = ThreadKey::of(&status);
        assert_eq!(ThreadKey::changes(None, &key), ["progress"]);
        assert!(ThreadKey::changes(Some(&key), &key).is_empty());
        let data = thread_payload("progress", &status);
        assert_eq!(data["progress"], status["progress"]);
        assert_eq!(data["sandboxQueue"], true);
    }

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
        assert_eq!(data["summary"], "A thread asked a teammate a question.");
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
    /// Foundry, 11 November 2026: a failed ask that had already started a delivery thread
    /// named the call that starts a new ask, and the client asked again.
    #[test]
    fn a_failed_ask_that_did_work_is_continued_not_asked_again() {
        let me = uuid::Uuid::new_v4();
        let ask = uuid::Uuid::new_v4();
        let status = json!({
            "invocationId": ask,
            "status": "failed",
            "error": {"code": -32000, "message": "A model call was interrupted.", "recovery": "Chief received this ask and worked on it, so do not ask again."},
            "progress": {"summary": "Chief stopped after 29 step(s), most recently create_thread. It had started 1 thread.", "stepsCompleted": 29, "recentTools": ["create_thread"]},
            "startedThreads": [{"threadId": "13bd2396-7067-497c-9191-b55055d70eae", "state": "queued"}],
        });
        let mut worked = invocation_payload("failed", &status);
        describe(super::super::DISCOVERY_UPDATED, "failed", &mut worked, me);
        assert_eq!(
            worked["continueWith"],
            json!({"tool":"message","arguments":{"path":format!("discovery/{ask}?key=<key>")}})
        );
        assert!(worked.get("askAgainWith").is_none(), "{worked}");
        assert_eq!(
            worked["startedThreads"][0]["threadId"],
            "13bd2396-7067-497c-9191-b55055d70eae"
        );
        assert!(worked["error"].get("recovery").is_none(), "{worked}");
        let summary = worked["summary"].as_str().unwrap();
        assert!(
            summary.starts_with("Chief stopped partway through your Discovery ask after 29 step(s) and had started 1 thread"),
            "{summary}"
        );
        // An ask whose turn failed before any step still names the call that asks again.
        let mut idle = invocation_payload(
            "failed",
            &json!({"invocationId": ask, "status": "failed", "error": {"code": -32000, "message": "boom"}, "progress": {"summary": "Chief stopped before it completed a step.", "stepsCompleted": 0, "recentTools": []}}),
        );
        describe(super::super::DISCOVERY_UPDATED, "failed", &mut idle, me);
        assert_eq!(
            idle["askAgainWith"],
            json!({"tool":"create","arguments":{"path":"discovery?key=<key>"}})
        );
        assert!(idle.get("continueWith").is_none(), "{idle}");
        assert!(
            idle["summary"]
                .as_str()
                .unwrap()
                .starts_with("Your Discovery ask failed")
        );
    }

    #[test]
    fn a_failed_ask_that_saved_a_document_says_so_and_is_not_asked_again() {
        let me = uuid::Uuid::new_v4();
        let ask = uuid::Uuid::new_v4();
        let document =
            json!({"documentId": "a", "revision": "r1", "studioUrl": "https://s/#knowledge&doc=a"});
        // The session ended after the publication (a liveness failure: no progress; Studio wrote
        // the error), and a turn that published and then failed before any step completed (the
        // turn's own error, quoted as agent text).
        let ended = json!({"invocationId": ask, "status": "failed", "error": {"code": -32000, "reason": "session_ended", "message": "Chief's session ended (gone) before it answered.", "recovery": "Chief saved the documents listed in published, then the ask stopped before Chief answered (error.message says why)."}, "published": [document.clone()]});
        let early = json!({"invocationId": ask, "status": "failed", "error": {"code": -32000, "message": "boom"}, "progress": {"summary": "Chief stopped before it completed a step.", "stepsCompleted": 0, "recentTools": []}, "published": [document.clone()]});
        for (status, summary) in [
            (
                ended,
                "Chief saved 1 document for your Discovery ask, then the ask stopped. Ask where it stands before asking again.",
            ),
            (
                early,
                "Chief saved 1 document for your Discovery ask, then the ask stopped: “boom.” Ask where it stands before asking again.",
            ),
        ] {
            let mut saved = invocation_payload("failed", &status);
            describe(super::super::DISCOVERY_UPDATED, "failed", &mut saved, me);
            assert_eq!(
                saved["continueWith"],
                json!({"tool":"message","arguments":{"path":format!("discovery/{ask}?key=<key>")}})
            );
            assert!(saved.get("askAgainWith").is_none(), "{saved}");
            assert_eq!(saved["published"], json!([document]));
            assert_eq!(saved["summary"], summary);
        }
        // The same session failure without a publication still names the call that asks again.
        let mut nothing = invocation_payload(
            "failed",
            &json!({"invocationId": ask, "status": "failed", "error": {"code": -32000, "reason": "session_ended", "message": "Chief's session ended (gone) before it answered."}, "published": []}),
        );
        describe(super::super::DISCOVERY_UPDATED, "failed", &mut nothing, me);
        assert_eq!(
            nothing["askAgainWith"],
            json!({"tool":"create","arguments":{"path":"discovery?key=<key>"}})
        );
        assert_eq!(nothing["summary"], "Your Discovery ask failed.");
    }

    #[test]
    fn discovery_payloads_carry_no_instructions() {
        let me = uuid::Uuid::new_v4();
        let ask = uuid::Uuid::new_v4();
        let mut failed = invocation_payload(
            "failed",
            &json!({"invocationId": ask, "status": "failed", "error": {"code": -32000, "reason": "session_ended", "message": "Chief's session ended (gone) before it answered.", "recovery": "Ask again (create discovery?key=<key>) with a new key; to keep this conversation's context, follow up instead (message discovery/<invocationId>?key=<key>)."}}),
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
            "Hamster wrote this error: {failed}"
        );
        let mut stalled = invocation_payload(
            "progress",
            &json!({"invocationId": ask, "status": "working", "progress": {"summary": "Reading", "stalled": {"reason": "No activity from Chief for 20 minutes.", "recovery": "It may be on a long step; keep polling. After an hour of silence the ask is reported as failed."}}}),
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

    /// Edwin's review: `stopped` turning true after a cancel is not a second `cancelled`.
    #[test]
    fn a_cancel_reports_cancelled_once_however_its_stop_lands() {
        let working = InvocationKey::of(&json!({"status":"working"}));
        let stopping = InvocationKey::of(&json!({"status":"cancelled","cancellation":{
            "cancelledAt":"2026-12-07T21:49:48.394Z","byAsker":true,"stopped":false}}));
        let stopped = InvocationKey::of(&json!({"status":"cancelled","cancellation":{
            "cancelledAt":"2026-12-07T21:49:48.394Z","byAsker":true,"stopped":true}}));
        assert_eq!(
            InvocationKey::changes(Some(&working), &stopping),
            vec!["cancelled"]
        );
        assert!(InvocationKey::changes(Some(&stopping), &stopped).is_empty());
        // A later cancel of a follow-up in the same conversation is news again.
        let later = InvocationKey::of(&json!({"status":"cancelled","cancellation":{
            "cancelledAt":"2026-12-07T22:10:00.000Z","byAsker":true,"stopped":false}}));
        assert_eq!(
            InvocationKey::changes(Some(&stopped), &later),
            vec!["cancelled"]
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

    /// Read once, a thread says where it stands now, not each step that led there.
    #[test]
    fn a_thread_stands_where_it_is_now() {
        let open = json!([{"id":"q","question":"Which?","answer":null}]);
        let stands = |state: &str, questions: &Value, change: Option<&str>| {
            let mut status = delivered(change.map(|state| (state, true)));
            status["state"] = json!(state);
            status["questions"] = questions.clone();
            ThreadKey::of(&status).standing()
        };
        let none = json!([]);
        for (state, questions, change, says) in [
            ("queued", &none, None, None),
            ("running", &none, None, Some("started")),
            ("running", &none, Some("pending"), Some("submitted")),
            ("running", &open, Some("pending"), Some("question")),
            ("waiting", &open, None, Some("question")),
            ("ready", &none, None, Some("ready")),
            ("ready", &none, Some("approved"), Some("approved")),
            ("blocked", &none, Some("pending"), Some("blocked")),
            ("blocked", &open, None, Some("question")),
            ("failed", &open, Some("pending"), Some("failed")),
            ("failed", &none, Some("merged"), Some("merged")),
            ("stopped", &none, Some("pending"), Some("stopped")),
            ("completed", &none, None, Some("completed")),
            ("completed", &open, None, Some("completed")),
            ("completed", &none, Some("pending"), Some("submitted")),
            ("completed", &none, Some("held"), Some("held")),
            ("completed", &none, Some("merged"), Some("merged")),
        ] {
            assert_eq!(
                stands(state, questions, change),
                says,
                "{state}, change {change:?}"
            );
        }
    }

    /// A thread whose changes span two repositories has no `sourceChange`; each change in
    /// `sourceChanges` still sends its own event, naming its repository and change.
    #[test]
    fn every_change_of_a_multi_repository_thread_sends_its_events() {
        use crate::system_mcp::events::sweep::Observed;
        let spanning = |one: &str, other: &str| {
            let mut status = delivered(None);
            let change = |id: &str, repository: &str, state: &str| json!({"id": id, "repository": repository, "state": state, "headSha": "a"});
            status["sourceChanges"] = json!([
                change("submission:one", "acme/one", one),
                change("submission:two", "acme/two", other),
            ]);
            status
        };
        let since = chrono::Utc::now();
        let events = |before: Option<&Value>, now: &Value| {
            let before = before.map(ThreadKey::of);
            ThreadKey::events(before.as_ref(), &ThreadKey::of(now), now, since)
                .into_iter()
                .map(|(kind, id, data)| {
                    let change = &data["sourceChange"];
                    (kind, id, change["repository"].clone(), change["id"].clone())
                })
                .collect::<Vec<_>>()
        };
        let both = |state: &str| spanning(state, state);
        let pending = both("pending");
        let sent =
            |kind, id: &str, repository: &str| (kind, id.to_owned(), json!(repository), json!(id));
        assert_eq!(
            events(None, &pending),
            vec![
                ("completed", String::new(), Value::Null, Value::Null),
                sent("submitted", "submission:one", "acme/one"),
                sent("submitted", "submission:two", "acme/two")
            ]
        );
        // Only the change that moved sends an event.
        assert_eq!(
            events(Some(&pending), &spanning("approved", "pending")),
            vec![sent("approved", "submission:one", "acme/one")]
        );
        assert_eq!(
            events(
                Some(&spanning("approved", "pending")),
                &spanning("approved", "merged")
            ),
            vec![sent("merged", "submission:two", "acme/two")]
        );
        assert_eq!(
            events(Some(&pending), &spanning("pending", "held")),
            vec![sent("held", "submission:two", "acme/two")]
        );
        assert!(events(Some(&pending), &pending).is_empty());
        // One change of one repository sends what it did once, naming its repository.
        let mut single = delivered(Some(("merged", true)));
        single["sourceChanges"] = json!([single["sourceChange"].clone()]);
        let mut named = single.clone();
        named["sourceChange"]["repository"] = json!("acme/one");
        assert_eq!(
            events(None, &named),
            vec![
                (
                    "completed",
                    String::new(),
                    json!("acme/one"),
                    json!("submission:s")
                ),
                (
                    "merged",
                    String::new(),
                    json!("acme/one"),
                    json!("submission:s")
                )
            ]
        );
    }

    #[test]
    fn late_answers_notify_without_claiming_a_new_delivery() {
        let pending = thread(
            "completed",
            json!([{"id":"q","question":"Which?","answer":null,"waitForAnswer":false}]),
            1,
        );
        let answered = thread(
            "completed",
            json!([{"id":"q","question":"Which?","answer":"Keep merge","answeredBy":"member","answeredAt":"now","respondentId":"member","waitForAnswer":false}]),
            1,
        );
        let before = ThreadKey::of(&pending);
        let after = ThreadKey::of(&answered);
        assert_eq!(ThreadKey::changes(Some(&before), &after), vec!["answered"]);
        assert!(ThreadKey::changes(Some(&after), &after).is_empty());
        assert_eq!(ThreadKey::changes(None, &after), vec!["completed"]);
        let mut withdrawn = pending.clone();
        withdrawn["state"] = json!("stopped");
        assert_eq!(
            ThreadKey::changes(Some(&before), &ThreadKey::of(&withdrawn)),
            vec!["stopped"]
        );
        let mut payload = thread_payload("answered", &answered);
        describe(
            super::super::THREAD_UPDATED,
            "answered",
            &mut payload,
            uuid::Uuid::nil(),
        );
        assert_eq!(payload["state"], "completed");
        assert_eq!(payload["answeredQuestions"][0]["answer"], "Keep merge");
        assert_eq!(payload["answeredQuestions"][0]["answeredBy"], "member");
        assert_eq!(payload["answeredQuestions"][0]["waitForAnswer"], false);
        assert!(
            payload["untrusted"]
                .as_array()
                .unwrap()
                .contains(&json!("answeredQuestions"))
        );
        assert!(
            payload["summary"]
                .as_str()
                .unwrap()
                .contains("does not mean implementation changed")
        );
        assert!(payload.get("answerWith").is_none());
        assert!(payload.get("readWith").is_some());
    }

    #[test]
    fn a_new_subscriber_hears_recent_answers_without_replaying_history() {
        let since = chrono::DateTime::parse_from_rfc3339("2026-11-10T01:00:00Z")
            .unwrap()
            .to_utc();
        let status = thread(
            "completed",
            json!([{"id":"q","answer":"Keep merge","answeredAt":"2026-11-10T01:00:01Z"}]),
            1,
        );
        let key = ThreadKey::of(&status);
        assert_eq!(
            ThreadKey::recent_changes(None, &key, &status, since),
            vec!["completed", "answered"]
        );
        assert!(ThreadKey::recent_changes(Some(&key), &key, &status, since).is_empty());
        let old = since + chrono::Duration::minutes(1);
        assert_eq!(
            ThreadKey::recent_changes(None, &key, &status, old),
            vec!["completed"]
        );
        let before_question = ThreadKey::of(&thread("completed", json!([]), 1));
        assert_eq!(
            ThreadKey::recent_changes(Some(&before_question), &key, &status, since),
            vec!["answered"]
        );
    }

    /// A delivered thread's change is news each time it moves once submitted: submitted,
    /// approved, merged or held. A live change no one submitted is news when it becomes
    /// available after the thread settled, and when it conflicts with its base.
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
        // A live branch no one submitted is no news while it is merged, or held until Studio
        // brings it up to date.
        let live = |state: &str, reason: Option<&str>| {
            let mut status = delivered(Some((state, false)));
            status["sourceChange"]["id"] = json!("thread:t");
            status["sourceChange"]["heldReason"] = json!(reason);
            ThreadKey::of(&status)
        };
        for (state, reason) in [("merged", None), ("held", None), ("held", Some("working"))] {
            assert_eq!(live(state, reason), done, "{state} {reason:?}");
        }
        // The thread's own event carries a change that is ready with it; one that becomes
        // ready later is its own news, and so is a conflict with the base.
        let available = live("available", None);
        assert_eq!(ThreadKey::changes(None, &available), vec!["completed"]);
        assert_eq!(
            ThreadKey::changes(Some(&done), &available),
            vec!["available"]
        );
        assert!(ThreadKey::changes(Some(&available), &available).is_empty());
        let conflict = live("held", Some("conflict"));
        assert_eq!(
            ThreadKey::changes(Some(&available), &conflict),
            vec!["held"]
        );
        assert_eq!(
            ThreadKey::changes(Some(&conflict), &available),
            vec!["available"]
        );
        assert!(
            !serde_json::to_string(&ThreadKey::of(&delivered(None)))
                .unwrap()
                .contains("source")
        );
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
        assert_eq!(now.source, pending.source);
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

    /// The payload names the change, its title and its link, without its branch. The title is
    /// untrusted. The summary says what happened and names no call that acts on it.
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
                "“Fix login” is awaiting your approval.",
            ),
            (
                "pending",
                false,
                "submitted",
                "“Fix login” is awaiting approval.",
            ),
            (
                "approved",
                false,
                "approved",
                "“Fix login” was approved and is merging.",
            ),
            ("merged", false, "merged", "“Fix login” was merged."),
            (
                "held",
                false,
                "held",
                "“Fix login” needs attention before it can merge.",
            ),
        ] {
            let mut data = thread_payload(change, &delivered(Some((state, can_approve))));
            assert_eq!(
                data["sourceChange"],
                json!({"id":"submission:s","state":state,"title":"Fix login","headSha":"a","mergeSha":(state == "merged").then_some("m"),"canApprove":can_approve,"studioUrl":"https://studio.example/#releases"})
            );
            assert!(
                data["untrusted"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("sourceChange")),
                "{data}"
            );
            describe(super::super::THREAD_UPDATED, change, &mut data, me);
            assert_eq!(data["summary"], summary);
            assert!(
                data["untrusted"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("summary")),
                "{data}"
            );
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
        // The evidence label read with the change reaches the reviewer's card; a check stamped
        // for another head, or one that needs no evidence, does not.
        let mut evidenced = delivered(Some(("pending", true)));
        evidenced["sourceChange"]["evidenceCheck"] =
            json!({"state":"attached","label":"Evidence attached","headSha":"a"});
        let data = thread_payload("submitted", &evidenced);
        assert_eq!(data["sourceChange"]["evidence"], "Evidence attached");
        for check in [
            json!({"state":"attached","label":"Evidence attached","headSha":"old"}),
            json!({"state":"notRequired","label":"No evidence needed","headSha":"a"}),
        ] {
            evidenced["sourceChange"]["evidenceCheck"] = check;
            let data = thread_payload("submitted", &evidenced);
            assert!(data["sourceChange"].get("evidence").is_none(), "{data}");
        }
    }

    /// A completed thread's notice names what it left to review: the pull request, or the
    /// Our Git change no one has submitted yet. It promises no pull request the thread lacks.
    #[test]
    fn notices_name_the_change_a_thread_has() {
        let me = uuid::Uuid::new_v4();
        let live = |state: &str, can_review: bool, reason: Option<&str>| {
            let mut status = delivered(Some((state, false)));
            status["title"] = json!("Saved carts");
            status["sourceChange"]["id"] = json!("thread:t");
            status["sourceChange"]["canReview"] = json!(can_review);
            status["sourceChange"]["heldReason"] = json!(reason);
            status["sourceChange"]["fileCount"] = json!(3);
            status["sourceChange"]["additions"] = json!(30);
            status["sourceChange"]["deletions"] = json!(1);
            status
        };
        let said = |change: &str, status: &Value| {
            let mut data = thread_payload(change, status);
            describe(super::super::THREAD_UPDATED, change, &mut data, me);
            let summary = data["summary"].as_str().unwrap().to_owned();
            assert!(
                !summary.contains("readWith"),
                "the person reads no call: {summary}"
            );
            summary
        };
        assert_eq!(
            said("completed", &live("available", true, None)),
            "“Saved carts” finished, including “Delivery result”. Its change is ready to submit for review: 3 files, +30 -1."
        );
        assert_eq!(
            said("completed", &live("available", false, None)),
            "“Saved carts” finished, including “Delivery result”. Its change waits for someone with write access to Git to submit it: 3 files, +30 -1."
        );
        let mut plain = delivered(None);
        plain["title"] = json!("Saved carts");
        assert_eq!(
            said("completed", &plain),
            "“Saved carts” finished, including “Delivery result”."
        );
        plain["pullRequest"] = json!("https://github.com/acme/shop/pull/42");
        assert_eq!(
            said("completed", &plain),
            "“Saved carts” finished, including “Delivery result”. It has a pull request."
        );
        assert_eq!(
            said("available", &live("available", true, None)),
            "On “Saved carts”, “Fix login” is ready to submit for review: 3 files, +30 -1."
        );
        // Completed work starts again once its change is submitted; stopped work never does,
        // so a conflict there is rejected and redone. Open work is asked to resolve it, with
        // the call that sends the message.
        let mut conflict = live("held", false, Some("conflict"));
        conflict["sourceChange"]["baseBranch"] = json!("main");
        assert_eq!(
            said("held", &conflict),
            "On “Saved carts”, “Fix login” conflicts with main. Submit it for review, and Hamster starts its thread again to merge main and resolve the conflicts."
        );
        conflict["state"] = json!("stopped");
        assert_eq!(
            said("held", &conflict),
            "On “Saved carts”, “Fix login” conflicts with main, and its thread was stopped and takes no more messages. Reject the change and start the work again in a new thread."
        );
        conflict["state"] = json!("completed");
        let mut resolving = conflict.clone();
        resolving["sourceChange"]["heldReason"] = json!("resolving");
        assert_eq!(
            said("held", &resolving),
            "On “Saved carts”, “Fix login” conflicts with main. Hamster asked its thread to merge main and resolve the conflicts."
        );
        assert_eq!(
            said("completed", &conflict),
            "“Saved carts” finished, including “Delivery result”. Its change conflicts with its base branch."
        );
        conflict["state"] = json!("ready");
        assert_eq!(
            said("held", &conflict),
            "On “Saved carts”, “Fix login” conflicts with main. Ask the thread to merge main and resolve the conflicts."
        );
        let mut data = thread_payload("held", &conflict);
        describe(super::super::THREAD_UPDATED, "held", &mut data, me);
        assert_eq!(data["messageWith"]["tool"], "message", "{data}");
        // A change Studio has yet to bring up to date, or could not read, is said so.
        assert_eq!(
            said("completed", &live("held", false, Some("unavailable"))),
            "“Saved carts” finished, including “Delivery result”. Its change is not ready to submit yet: Hamster is bringing it up to date with its base branch."
        );
        let mut unread = delivered(None);
        unread["title"] = json!("Saved carts");
        unread[crate::team_work::CHANGE_UNAVAILABLE] = json!(true);
        assert_eq!(
            said("completed", &unread),
            "“Saved carts” finished, including “Delivery result”. Hamster could not read its change just now."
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
            {"id":"receipt-1","action":"reject","actorId":"member-1","actor":"Founder","at":"2026-11-06T05:37:00Z","rationale":"not now","reviewedRevision":"reviewed","revision":"settled"},
            {"action":"accept","actor":"Earlier","at":"2026-11-01T00:00:00Z","rationale":"old"}]});
        let data = decision_payload("rejected", &status);
        assert_eq!(
            data["decidedBy"],
            json!({"actor":"Founder","at":"2026-11-06T05:37:00Z"})
        );
        assert_eq!(
            data["receipt"],
            json!({"id":"receipt-1","action":"reject","reviewedRevision":"reviewed","revision":"settled"})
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

    /// An accepted revision ends historical, folded into the document it revises: the event says
    /// accepted, and where the accepted standing now lives.
    #[test]
    fn an_accepted_revision_is_reported_accepted() {
        let status = json!({"document":{"id":"rev","standing":"historical","title":"T"},"receipts":[
            {"id":"r1","action":"accept","actor":"Edwin","at":"2026-11-25T20:08:00Z","rationale":"","reviewedRevision":"a","revision":"b","superseded":["orig"]}]});
        assert_eq!(decision_change("rejected", &status), "accepted");
        let mut data = decision_payload("rejected", &status);
        assert_eq!(data["change"], "accepted");
        assert_eq!(data["receipt"]["action"], "accept");
        assert_eq!(data["mergedInto"], "orig");
        describe(
            "decision.requested",
            "accepted",
            &mut data,
            uuid::Uuid::nil(),
        );
        assert!(data["summary"].as_str().unwrap().contains("Edwin accepted"));
        assert!(data["summary"].as_str().unwrap().contains("orig"));
        assert_eq!(data["readWith"]["arguments"]["path"], "knowledge/orig");
        let rejected = json!({"document":{"id":"rev","standing":"historical"},"receipts":[{"action":"reject"}]});
        assert_eq!(decision_change("rejected", &rejected), "rejected");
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
        let version = |revision: &str, content: &str| {
            DecisionKey::of(&json!({
                "revision": revision, "decider": true, "awaited": true,
                "document": {"standing":"proposed","contentSha256":content}
            }))
        };
        let first = version("one", "v1");
        let second = version("two", "v2");
        let third = version("three", "v3");
        assert_eq!(
            DecisionKey::changes(Some(&first), &second),
            vec!["requested"]
        );
        assert_eq!(
            DecisionKey::changes(Some(&second), &third),
            vec!["requested"]
        );
        assert!(DecisionKey::changes(Some(&third), &version("other", "v3")).is_empty());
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
        // A named participant without approval is not asked to approve, but hears the outcome.
        let awaited = DecisionKey::of(&json!({"document":{"standing":"proposed"},"awaited":true}));
        assert!(!awaited.waiting());
        assert!(DecisionKey::changes(None, &awaited).is_empty());
        assert_eq!(
            DecisionKey::changes(Some(&awaited), &decision("accepted", false)),
            vec!["accepted"]
        );
        assert_eq!(
            DecisionKey::changes(Some(&awaited), &decision(GONE, false)),
            vec!["withdrawn"]
        );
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
        // A proposal that initially had no explicit deciders (`awaited: false`) and is later
        // revised to name this approver (`awaited: true`) emits `requested` once so Slack DM
        // gating on `awaited == true` delivers the card; staying `awaited: true` does not repeat.
        let newly_awaited = DecisionKey::of(
            &json!({"document":{"standing":"proposed"},"decider":true,"awaited":true}),
        );
        assert_eq!(
            DecisionKey::changes(Some(&granted), &newly_awaited),
            vec!["requested"]
        );
        assert!(DecisionKey::changes(Some(&newly_awaited), &newly_awaited).is_empty());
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
        let quote = format!("“{}…”", "t".repeat(EXCERPT_CHARS));
        assert_eq!(
            data["summary"],
            format!("Person B proposed {quote} for you to accept or reject. “Body.”")
        );
        assert!(
            data["untrusted"]
                .as_array()
                .unwrap()
                .contains(&json!("summary")),
            "{data}"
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
        assert_eq!(rejected["summary"], "“T” was rejected.");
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

    /// A person can decide, or understand what they were told, from the message. The Studio link
    /// is how they open the rest; the message does not tell the model what to call.
    #[test]
    fn a_message_quotes_what_the_person_is_deciding() {
        let me = uuid::Uuid::new_v4();
        let mut proposal = json!({
            "documentId": "d",
            "title": "Use Postgres for saved carts",
            "proposedBy": {"actor": "Alex"},
            "excerpt": "Carts stay in the existing database.",
            "canDecide": true,
            "studioUrl": "https://studio.example/doc",
        });
        describe(
            super::super::DECISION_REQUESTED,
            "requested",
            &mut proposal,
            me,
        );
        finish_summary(&mut proposal);
        assert_eq!(
            proposal["summary"],
            concat!(
                "Alex proposed “Use Postgres for saved carts” for you to accept or reject. “Carts stay in the existing database.” Open in ",
                studio_core::product_name!(),
                ": https://studio.example/doc"
            )
        );
        assert!(
            proposal["untrusted"]
                .as_array()
                .unwrap()
                .contains(&json!("summary"))
        );

        let mut asked = json!({
            "threadId": "t",
            "title": "Saved carts",
            "questions": [{"id": "q", "question": "Should a saved cart follow the shopper across devices?", "respondentId": me}],
            "studioUrl": "https://studio.example/thread",
        });
        describe(super::super::THREAD_UPDATED, "question", &mut asked, me);
        finish_summary(&mut asked);
        assert_eq!(
            asked["summary"],
            concat!(
                "“Saved carts” needs your answer: “Should a saved cart follow the shopper across devices?” Open in ",
                studio_core::product_name!(),
                ": https://studio.example/thread"
            )
        );
        assert!(asked.get("answerWith").is_some());

        let mut teammate = json!({
            "threadId": "t",
            "title": "Saved carts",
            "questions": [{"id": "q", "question": "Should a saved cart follow the shopper across devices?", "respondentId": uuid::Uuid::new_v4()}],
            "studioUrl": "https://studio.example/thread",
        });
        describe(super::super::THREAD_UPDATED, "question", &mut teammate, me);
        finish_summary(&mut teammate);
        assert_eq!(
            teammate["summary"],
            concat!(
                "“Saved carts” asked a teammate: “Should a saved cart follow the shopper across devices?” Open in ",
                studio_core::product_name!(),
                ": https://studio.example/thread"
            )
        );
        assert!(teammate.get("answerWith").is_none());

        let mut approval = json!({
            "threadId": "t",
            "title": "Saved carts",
            "sourceChange": {
                "title": "Fix login",
                "canApprove": true,
                "fileCount": 3,
                "additions": 40,
                "deletions": 2,
                "studioUrl": "https://studio.example/change",
            },
            "studioUrl": "https://studio.example/thread",
        });
        describe(super::super::THREAD_UPDATED, "submitted", &mut approval, me);
        finish_summary(&mut approval);
        assert_eq!(
            approval["summary"],
            concat!(
                "On “Saved carts”, “Fix login” is awaiting your approval: 3 files, +40 -2. Open in ",
                studio_core::product_name!(),
                ": https://studio.example/change"
            )
        );

        let mut ask = json!({
            "invocationId": "a",
            "inputRequests": {"q": {"prompt": "Which market should this launch in?", "options": [{"label": "North America"}, {"label": "Europe"}]}},
        });
        describe(
            super::super::DISCOVERY_UPDATED,
            "input_required",
            &mut ask,
            me,
        );
        assert_eq!(
            ask["summary"],
            "Chief needs your input: “Which market should this launch in?” Options: North America, Europe."
        );

        let mut teammate_ask = json!({
            "invocationId": "a",
            "teammateAsk": true,
            "inputRequests": {"q": {"prompt": "Can this reuse the sync you are building?"}},
        });
        describe(
            super::super::DISCOVERY_UPDATED,
            "input_required",
            &mut teammate_ask,
            me,
        );
        assert_eq!(
            teammate_ask["summary"],
            "A teammate’s Discovery ask needs your answer: “Can this reuse the sync you are building?”"
        );

        for data in [&proposal, &asked, &approval, &ask] {
            let text = data.to_string();
            for instruction in [
                "Tell the person",
                "show_decision",
                "answerWith",
                "decideWith",
            ] {
                assert!(
                    !data["summary"].as_str().unwrap().contains(instruction),
                    "{instruction} in {text}"
                );
            }
        }
    }

    /// A release is a thread entry, told as `thread.activity` (`telemetry::signal_releases::watch`,
    /// accepted decision "A change's outcomes reach every follower"): no event name of its own,
    /// and `thread.updated` says nothing of it.
    #[test]
    fn a_release_is_a_thread_entry_not_its_own_event() {
        let names = super::super::OFFERS.map(|offer| offer.name);
        assert_eq!(
            names,
            [
                super::super::DISCOVERY_UPDATED,
                super::super::THREAD_UPDATED,
                super::super::DECISION_REQUESTED,
                super::super::MESSAGE_UPDATED,
                super::super::THREAD_ACTIVITY,
                super::super::SETUP_UPDATED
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

    #[test]
    fn source_step_reaches_scopes_by_stake_approver_and_dedup() {
        let viewer = uuid::Uuid::new_v4();
        let other = uuid::Uuid::new_v4();
        let plain = json!({
            "id": "submission:1",
            "requestedById": other.to_string(),
            "canApprove": false,
        });
        let approver = json!({
            "id": "submission:1",
            "requestedById": other.to_string(),
            "canApprove": true,
        });
        let own = json!({
            "id": "submission:1",
            "requestedById": viewer.to_string(),
            "canApprove": true,
        });
        let reviewer = json!({
            "id": "submission:1",
            "requestedById": other.to_string(),
            "canApprove": false,
            "forReviewer": true,
        });

        // Lifecycle and progress steps are never filtered here.
        for change in [
            "started",
            "ready",
            "question",
            "answered",
            "blocked",
            "completed",
            "failed",
            "stopped",
            "available",
            "progress",
        ] {
            assert!(!is_source_step(change));
            assert!(source_step_reaches(
                change, &plain, viewer, false, false, false, true
            ));
        }

        // Single-thread subscriptions (`only = true`) keep every source step.
        for change in ["submitted", "approved", "merged", "held"] {
            assert!(is_source_step(change));
            assert!(source_step_reaches(
                change, &plain, viewer, true, false, false, true
            ));
            assert!(source_step_reaches(
                change, &own, viewer, true, false, false, true
            ));
        }

        // Pure stake: unrelated non-approver hears none of submitted/approved/merged/held.
        for change in ["submitted", "approved", "merged", "held"] {
            assert!(!source_step_reaches(
                change, &plain, viewer, false, false, true, false
            ));
        }

        // Follower without thread.activity hears all four steps.
        for change in ["submitted", "approved", "merged", "held"] {
            assert!(source_step_reaches(
                change, &plain, viewer, false, true, false, false
            ));
        }

        // Requester hears approved/merged/held, but own submitted raise is suppressed.
        assert!(!source_step_reaches(
            "submitted",
            &own,
            viewer,
            false,
            true,
            true,
            false
        ));
        for change in ["approved", "merged", "held"] {
            assert!(source_step_reaches(
                change, &own, viewer, false, false, false, false
            ));
        }

        // Named reviewer hears submitted immediately even when hears_entry is true, plus approved/held.
        assert!(source_step_reaches(
            "submitted",
            &reviewer,
            viewer,
            false,
            false,
            false,
            true
        ));
        assert!(source_step_reaches(
            "approved", &reviewer, viewer, false, false, false, false
        ));
        assert!(source_step_reaches(
            "held", &reviewer, viewer, false, false, false, false
        ));

        // Approver without stake hears ONE first submitted, not subsequent head pushes or merged/approved/held.
        assert!(source_step_reaches(
            "submitted",
            &approver,
            viewer,
            false,
            false,
            true,
            false
        ));
        assert!(!source_step_reaches(
            "submitted",
            &approver,
            viewer,
            false,
            false,
            false,
            false
        ));
        for change in ["approved", "merged", "held"] {
            assert!(!source_step_reaches(
                change, &approver, viewer, false, false, true, false
            ));
        }

        // R2 dedup: when hears_entry is true, drop duplicate merged and non-reviewer submitted,
        // while approved and held stay.
        assert!(!source_step_reaches(
            "merged", &plain, viewer, false, true, false, true
        ));
        assert!(!source_step_reaches(
            "merged", &own, viewer, false, true, false, true
        ));
        assert!(!source_step_reaches(
            "submitted",
            &plain,
            viewer,
            false,
            true,
            true,
            true
        ));
        assert!(source_step_reaches(
            "approved", &plain, viewer, false, true, false, true
        ));
        assert!(source_step_reaches(
            "held", &plain, viewer, false, true, false, true
        ));
    }

    #[test]
    fn thread_key_tracks_first_submitted_across_heads_and_states() {
        let head1 = json!({
            "state": "completed",
            "sourceChange": {"id": "submission:1", "state": "pending", "headSha": "aaa"}
        });
        let head2 = json!({
            "state": "completed",
            "sourceChange": {"id": "submission:1", "state": "pending", "headSha": "bbb"}
        });
        let held = json!({
            "state": "completed",
            "sourceChange": {"id": "submission:1", "state": "held", "headSha": "bbb"}
        });
        let head3 = json!({
            "state": "completed",
            "sourceChange": {"id": "submission:1", "state": "pending", "headSha": "ccc"}
        });
        let second_change = json!({
            "state": "completed",
            "sourceChange": {"id": "submission:2", "state": "pending", "headSha": "ddd"}
        });

        let mut k1 = ThreadKey::of(&head1);
        assert!(ThreadKey::is_first_submitted(None, "submission:1"));
        assert!(k1.seen_submissions.contains("submission:1"));

        let mut k2 = ThreadKey::of(&head2);
        k2.carry_forward(Some(&k1));
        assert!(!ThreadKey::is_first_submitted(Some(&k1), "submission:1"));

        let mut k_held = ThreadKey::of(&held);
        k_held.carry_forward(Some(&k2));
        assert!(k_held.seen_submissions.contains("submission:1"));

        let mut k3 = ThreadKey::of(&head3);
        k3.carry_forward(Some(&k_held));
        assert!(!ThreadKey::is_first_submitted(
            Some(&k_held),
            "submission:1"
        ));

        // A brand-new change on the same thread is first_submitted again.
        assert!(ThreadKey::is_first_submitted(Some(&k3), "submission:2"));
        let mut k4 = ThreadKey::of(&second_change);
        k4.carry_forward(Some(&k3));
        assert!(k4.seen_submissions.contains("submission:1"));
        assert!(k4.seen_submissions.contains("submission:2"));

        // Backward compatibility: a pre-deploy key without seen_submissions still detects repeat head.
        k1.seen_submissions.clear();
        assert!(!ThreadKey::is_first_submitted(Some(&k1), "submission:1"));
    }
}
