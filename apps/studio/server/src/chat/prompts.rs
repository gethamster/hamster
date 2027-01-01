//! Prompt in a direct message: an item that waits for a linked member goes to their direct
//! conversation with the app, and a reply under it, or a button on it, answers it as them.
//!
//! - **Out.** The MCP Events sweep reads each linked member's events with their own access
//!   (`system_mcp::events::chat`) and calls [`record`]. It keeps the items this member can
//!   settle from a reply and inserts one `chat_prompts` row each: the unique key sends an item
//!   once per app and chat user, also across a new link. The worker posts rows that have no
//!   message yet ([`post_next`]), checking that prompts still reach that person.
//! - **Back.** A reply in the thread under a prompt, or a click on its button, answers it
//!   (`reply`, `click`) through the operation an MCP client uses (`team.answer`,
//!   `chief.update`, `messages.respond`, `changes.approve`, `changes.reject`), with the grant of
//!   the member who replied. Proposals and pending changes with a known `headSha` carry inline
//!   action buttons alongside their Studio link.
//! - **Limits.** At most [`HOURLY`] prompts per member and hour; past that, one message says more
//!   wait. No saved Slack profile is Balanced. A saved `none` (Home only, `/hamster dm off`)
//!   sends nothing: the work shows on the app's Home. The organization's direct-message switch
//!   is not a gate. An unlinked chat user gets nothing.
use super::{Install, Message, install, worker};
use crate::chat::status::Status;

mod ended;
mod settled;
use crate::{
    AppState, agent_access,
    agent_access::Grant,
    error::{AppError, AppResult},
    knowledge_files::{acceptance, build},
    system_mcp::events::store::Subscription,
};
use serde_json::{Value, json};
use sqlx::Row;
use studio_core::PRODUCT_NAME;
use uuid::Uuid;

/// New prompts one member gets in an hour.
pub(crate) const HOURLY: i64 = 20;
/// A prompt whose post keeps failing is closed after this many tries.
pub(super) const MAX_POSTS: i32 = 5;
/// A Studio-started ask waits this long for an answer in Studio before it posts as a DM.
const HOLD_MINUTES: i32 = 2;
/// Slack shows at most this much of a section; longer text is cut.
const TEXT_MAX: usize = 2900;
/// Slack's button ceiling. Prompt blocks use the card caps under this: four for a
/// question, two for accept, reject, submit, approve, and ask.
pub(crate) const MAX_BUTTONS: usize = 5;

/// What [`answer`] says when the answer was recorded.
pub(crate) const RECORDED: &str = "I recorded your answer.";

/// The reaction that stands for a typed reply's outcome sentence, put on the person's own
/// reply instead of posting the sentence: a recorded answer is a thumbs up.
pub(crate) fn reaction_for(sentence: &str) -> Option<&'static str> {
    (sentence == RECORDED).then_some(super::worker::ANSWER_TAKEN)
}
/// Outcome note when a DM prompt's project read access is revoked.
const PROJECT_ACCESS_REVOKED_NOTE: &str = "Access to this project is no longer available.";
/// Outcome note when a member can no longer act on a DM prompt (e.g. lost approve permission).
const PERMISSION_REVOKED_NOTE: &str = "You no longer have permission to act on this item.";

/// One item a member can settle from chat, as the prompt row stores it.
#[derive(Debug, PartialEq)]
pub(crate) struct Item {
    pub kind: &'static str,
    pub target: Uuid,
    pub request: String,
    /// What a post needs: `text`, `link`, `options` ([{id,label}]), `freeform`. Never a teammate
    /// message's body, which is read again when the prompt is posted.
    pub detail: Value,
}

fn uuid(value: &Value) -> Option<Uuid> {
    value.as_str().and_then(|v| Uuid::parse_str(v).ok())
}

/// A bold title is at most this long; longer words are cut at a clause and shown whole below.
const TITLE_MAX: usize = 90;
const TITLE_CUT: usize = 80;
/// A teammate message's preview: this many characters or lines, then "…".
const PREVIEW_CHARS: usize = 280;
const PREVIEW_LINES: usize = 3;
/// Raw cap on a proposal's reason stored in `detail.card.why` (Slack's renderer converts Markdown
/// to `mrkdwn` first and then applies span-aware truncation at 200 chars, so storing up to this
/// many raw chars avoids slicing `**bold**`, `` `code` ``, or `[label](url)` before conversion).
const WHY_RAW_CHARS: usize = 1000;

fn flat(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A short title for `text`, and the whole text when the title is only its start. No model
/// writes a title: a long text is cut at its last clause break before [`TITLE_CUT`] characters.
pub(crate) fn headline(text: &str) -> (String, Option<String>) {
    let text = flat(text);
    if text.chars().count() <= TITLE_MAX {
        return (text, None);
    }
    let head: String = text.chars().take(TITLE_CUT).collect();
    let clause = head
        .rfind(['.', ',', ';', ':', '(', '—'])
        .filter(|at| head[..*at].chars().count() >= 30);
    let end = clause.or_else(|| head.rfind(' ')).unwrap_or(head.len());
    let title = head[..end]
        .trim_end()
        .trim_end_matches(['.', ',', ';', ':', '(', '—']);
    (format!("{}…", title.trim_end()), Some(text))
}

/// A teammate message's body for a DM card: full text with outer whitespace trimmed, preserving
/// paragraph breaks and markdown. Slack's card renderer caps the section block at its 3,000-char
/// limit so very long messages stay valid.
fn message_body(body: &str) -> String {
    body.trim().to_owned()
}

/// The start of a teammate's message: at most [`PREVIEW_LINES`] lines and [`PREVIEW_CHARS`]
/// characters.
pub(crate) fn preview(body: &str) -> String {
    let lines: Vec<&str> = body
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let mut shown = lines
        .iter()
        .take(PREVIEW_LINES)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    let mut more = lines.len() > PREVIEW_LINES;
    if shown.chars().count() > PREVIEW_CHARS {
        shown = shown.chars().take(PREVIEW_CHARS).collect();
        more = true;
    }
    if more {
        shown = format!("{}…", shown.trim_end());
    }
    shown
}

fn cut_to(text: &str, chars: usize) -> String {
    if text.chars().count() <= chars {
        return text.to_owned();
    }
    format!(
        "{}…",
        text.chars().take(chars).collect::<String>().trim_end()
    )
}

/// A proposal's reason as (why, source). The agent kit starts a proposal's rationale with
/// "Proposed by <name> from local work on <repository> branch <branch>."; that sentence is where
/// it came from, not why, so it becomes the source line.
fn why(excerpt: &str, by: Option<&str>) -> (Option<String>, Option<String>) {
    let excerpt = flat(excerpt);
    let lead = by.map(|by| format!("Proposed by {by} from "));
    let split = lead
        .as_deref()
        .and_then(|lead| excerpt.strip_prefix(lead))
        .and_then(|rest| rest.split_once(". "));
    let (source, reason) = match split {
        Some((source, reason)) => (Some(format!("From {source}")), reason.to_owned()),
        None => (None, excerpt),
    };
    let reason = (!reason.is_empty()).then(|| cut_to(&reason, WHY_RAW_CHARS));
    (reason, source)
}

/// The grey hint under a card: how a reply answers it.
fn hint(options: bool, freeform: bool) -> &'static str {
    match (options, freeform) {
        (false, true) => "Reply to answer",
        (true, true) => "Or reply with your own answer",
        (_, false) => "",
    }
}

/// When an event happened, in seconds since 1970.
fn at(value: &Value) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|at| at.timestamp())
}

fn on_thread(title: &Value) -> String {
    match title.as_str().map(flat).filter(|title| !title.is_empty()) {
        Some(title) => format!(" · on “{}”", cut_to(&title, 60)),
        None => String::new(),
    }
}

/// Whether an event's `to` list explicitly targets `viewer`.
fn addressed_to(data: &Value, viewer: Option<&str>) -> bool {
    viewer.is_some()
        && data["to"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|member| member["memberId"].as_str() == viewer)
}

/// Whether a change entry says that `viewer`'s own approval no longer counts.
fn dropped_approval_of(data: &Value, viewer: Option<&str>) -> bool {
    data["data"]["approvalDropped"] == true && addressed_to(data, viewer)
}

/// Whether a balanced profile would keep this event. True only for the pairs [`items_for`] turns
/// into a question, direct message, decision, proposal, review, or targeted thread comment.
/// [`items_for`] still applies its own `answerWith`, `decideWith`, and `reviewWith` checks. A
/// decision request counts only when `awaited` is true (this member was explicitly named as a
/// decider). A nudge, idle notice, or thread comment counts only when it is explicitly addressed
/// to `viewer` (and never to its own author).
pub(crate) fn aimed_at(event: &Value, viewer: Option<&str>) -> bool {
    let data = &event["data"];
    let change = data["change"].as_str().unwrap_or_default();
    match (event["name"].as_str().unwrap_or_default(), change) {
        ("message.updated", "received")
        | ("thread.updated", "question")
        | ("discovery.updated", "input_required")
        | ("thread.activity", "review_requested") => true,
        ("decision.requested", "requested") => data["awaited"] == true,
        ("thread.updated", "submitted") => data["sourceChange"]["forReviewer"] == true,
        ("thread.activity", "nudge" | "idle") => addressed_to(data, viewer),
        ("thread.activity", "change") => dropped_approval_of(data, viewer),
        ("thread.activity", "comment") => {
            data["about"].is_null()
                && addressed_to(data, viewer)
                && data["by"]["memberId"].as_str() != viewer
        }
        ("thread.activity", "participant_added") => {
            addressed_to(data, viewer)
                && data["by"]["memberId"].as_str() != viewer
                && data["data"]["reason"]
                    .as_str()
                    .is_some_and(|r| !r.trim().is_empty())
        }
        _ => false,
    }
}

/// Matches server `intelligence::presentation::inputs::freeform_allowed`: unset `allowFreeform`
/// permits free text only for option-less `question` requests, never when options are offered.
pub(crate) fn discovery_freeform_allowed(request: &Value, has_options: bool) -> bool {
    request["allowFreeform"]
        .as_bool()
        .unwrap_or_else(|| request["kind"].as_str().is_none_or(|k| k == "question") && !has_options)
}

/// Generic fallback conversation title written by the backfill when no better title exists.
const GENERIC_CHIEF_TITLE: &str = "Conversation with Chief";

/// Maximum characters stored for a `discovery_input` card's brief context quote.
const DISCOVERY_CONTEXT_MAX: usize = 320;

fn discovery_project_name(event: &Value) -> Option<String> {
    let data = &event["data"];
    data["project"]["name"]
        .as_str()
        .or_else(|| data["projectName"].as_str())
        .or_else(|| event["projectName"].as_str())
        .map(flat)
        .filter(|name| !name.is_empty())
}

fn discovery_context_eyebrow(project: Option<&str>) -> String {
    match project.map(str::trim).filter(|p| !p.is_empty()) {
        Some(project) => format!("Input needed · {}", cut_to(project, 60)),
        None => "Input needed".to_owned(),
    }
}

fn usable_discovery_title(candidate: &str) -> Option<String> {
    let title = flat(candidate);
    (!title.is_empty() && !title.eq_ignore_ascii_case(GENERIC_CHIEF_TITLE)).then_some(title)
}

fn discovery_thread_meta(
    data: &Value,
    request: &Value,
    fallback_link: &str,
) -> Option<(String, Option<String>)> {
    let link_or = |url: Option<&str>| {
        url.map(str::trim)
            .filter(|u| !u.is_empty())
            .or_else(|| (!fallback_link.is_empty()).then_some(fallback_link))
            .map(str::to_owned)
    };
    if let Some(title) = data["thread"]["title"]
        .as_str()
        .and_then(usable_discovery_title)
    {
        let url = link_or(
            data["thread"]["studioUrl"]
                .as_str()
                .or_else(|| data["thread"]["url"].as_str()),
        );
        return Some((title, url));
    }
    if let Some(title) = data["threadTitle"]
        .as_str()
        .and_then(usable_discovery_title)
    {
        let url = link_or(data["threadUrl"].as_str());
        return Some((title, url));
    }
    if let Some(title) = data["title"].as_str().and_then(usable_discovery_title) {
        return Some((title, link_or(None)));
    }
    // Chief's `ask_question` tool can attach structured links (`action.input.links`) pointing to
    // the thread or item the question is about.
    if let Some(links) = request["action"]["input"]["links"].as_array() {
        let pick = links
            .iter()
            .find(|entry| {
                entry["url"]
                    .as_str()
                    .is_some_and(|u| u.contains("/threads/") || u.contains("thread="))
                    && entry["label"]
                        .as_str()
                        .and_then(usable_discovery_title)
                        .is_some()
            })
            .or_else(|| {
                links.iter().find(|entry| {
                    entry["label"]
                        .as_str()
                        .and_then(usable_discovery_title)
                        .is_some()
                })
            });
        if let Some(entry) = pick
            && let Some(title) = entry["label"].as_str().and_then(usable_discovery_title)
        {
            return Some((title, link_or(entry["url"].as_str())));
        }
    }
    None
}

fn is_boilerplate_discovery_summary(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let product_prefix = format!("{} needs your input", PRODUCT_NAME.to_ascii_lowercase());
    lower.starts_with("chief needs your input")
        || lower.starts_with("chief has a question for you")
        || lower.starts_with("a teammate’s discovery ask needs your answer")
        || lower.starts_with("a teammate's discovery ask needs your answer")
        || lower.starts_with(&product_prefix)
}

/// Extracts a concise context snippet for a `discovery_input` card from the request or event
/// payload, skipping empty text, boilerplate event summaries, and verbatim duplicates of the
/// question itself. The question's own `context` is background Chief writes for agents, never
/// shown to the person (`ask_question`'s definition).
fn discovery_context_quote(
    data: &Value,
    request: &Value,
    asked: &str,
    title: &str,
) -> Option<String> {
    let asked_flat = flat(asked);
    let title_clean = title.trim_end_matches('…').trim();
    let candidates = [
        (request["detail"].as_str(), false),
        (data["preface"].as_str(), false),
        (data["context"].as_str(), false),
        (data["summary"].as_str(), true),
    ];
    for (candidate, is_summary) in candidates {
        let Some(raw) = candidate else { continue };
        let collapsed = flat(raw);
        let stripped = collapsed
            .strip_prefix("Context:")
            .or_else(|| collapsed.strip_prefix("context:"))
            .map(str::trim)
            .unwrap_or(collapsed.as_str());
        if stripped.is_empty() {
            continue;
        }
        if is_summary && is_boilerplate_discovery_summary(stripped) {
            continue;
        }
        if stripped.eq_ignore_ascii_case(&asked_flat)
            || (!title_clean.is_empty() && stripped.eq_ignore_ascii_case(title_clean))
        {
            continue;
        }
        return Some(cut_to(stripped, DISCOVERY_CONTEXT_MAX));
    }
    None
}

fn proposal_item(data: &Value, document: Uuid) -> Item {
    let summary = data["summary"].as_str().unwrap_or_default();
    let link = data["studioUrl"].as_str().unwrap_or_default();
    let by = data["proposedBy"]["actor"].as_str().map(flat);
    let title = flat(data["title"].as_str().unwrap_or("A proposal"));
    let (reason, source) = why(data["excerpt"].as_str().unwrap_or_default(), by.as_deref());
    // The excerpt is the title again when the proposal has no reason of its own.
    let reason = reason.filter(|r| !title.starts_with(r.trim_end_matches('…')));
    let context = match &by {
        Some(by) => format!("For you · proposed by {by}"),
        None => "For you".to_owned(),
    };
    let mut card = json!({
        "kind": "decision",
        "context": context,
        "title": title,
        "why": reason,
        "quote": data["proposalText"],
        "linkWarning": data["linkWarning"],
        "source": source,
        "hint": "Or reply with a reason",
    });
    if let Some(thread_title) = data["thread"]["title"]
        .as_str()
        .map(flat)
        .filter(|t| !t.is_empty())
    {
        let thread_url = data["thread"]["studioUrl"]
            .as_str()
            .filter(|u| !u.is_empty());
        card["thread"] = match thread_url {
            Some(url) => json!({"title": thread_title, "url": url}),
            None => json!({"title": thread_title}),
        };
    }
    let mut options = DECIDE_OPTIONS.clone();
    if data["build"]["threadId"].is_string()
        && let Some(buttons) = options.as_array_mut()
    {
        buttons.push(json!({"id":"build","label":"Accept & build"}));
        if data["build"]["local"] == true {
            buttons.push(json!({"id":"local","label":"Accept & build locally"}));
        } else {
            card["hint"] = json!(format!("{} Or reply with a reason.", build::DISCONNECTED));
        }
    }
    for option in options.as_array_mut().into_iter().flatten() {
        option["revision"] = data["revision"].clone();
    }
    Item {
        kind: "proposal",
        target: document,
        request: data["revision"].as_str().unwrap_or_default().to_owned(),
        detail: json!({"text": summary, "link": link, "options": options, "freeform": true, "decide": true, "build": data["build"],
            "card": card}),
    }
}

/// The items in one event that this member can act on: the payload says so with `answerWith`,
/// `decideWith` (together with `awaited` so only explicitly named deciders receive a DM card),
/// or, for a change waiting for approval, `sourceChange.forReviewer` (this member was named to
/// review it). Who can merge or approve without being named does not send a card.
#[cfg(test)]
pub(crate) fn items(event: &Value) -> Vec<Item> {
    items_for(event, None)
}

/// Like [`items`], with the viewing member's ID so explicitly targeted `thread.activity` comments
/// become a Slack DM card for the mentioned recipient only (never for non-mentioned followers and
/// never as a self-DM).
pub(crate) fn items_for(event: &Value, viewer: Option<&str>) -> Vec<Item> {
    let data = &event["data"];
    let change = data["change"].as_str().unwrap_or_default();
    let summary = data["summary"].as_str().unwrap_or_default();
    let link = data["studioUrl"].as_str().unwrap_or_default();
    let acts = |field: &str| data.get(field).is_some_and(|v| !v.is_null());
    match (event["name"].as_str().unwrap_or_default(), change) {
        // One prompt per open request, so a reply or a click names one request.
        ("discovery.updated", "input_required") if acts("answerWith") => {
            let Some(ask) = uuid(&data["invocationId"]) else {
                return Vec::new();
            };
            let teammate_ask = data["teammateAsk"] == true;
            let project = discovery_project_name(event);
            let eyebrow = discovery_context_eyebrow(project.as_deref());
            data["inputRequests"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(id, request)| {
                    let asked = request["prompt"].as_str().unwrap_or_default();
                    let (title, body) = headline(asked);
                    let thread = discovery_thread_meta(data, request, link);
                    let quote = discovery_context_quote(data, request, asked, &title);
                    let options = options(&request["options"]);
                    let has_options = options.as_array().is_some_and(|o| !o.is_empty());
                    let freeform = discovery_freeform_allowed(request, has_options);
                    let mut card = json!({
                        "kind": "discovery_input",
                        "context": eyebrow,
                        "title": title,
                        "body": body,
                        "hint": hint(has_options, freeform),
                    });
                    if let Some(quote) = quote {
                        card["quote"] = json!(quote);
                    }
                    let mut item_link = link.to_owned();
                    if let Some((thread_title, thread_url)) = thread {
                        if item_link.is_empty()
                            && let Some(url) = thread_url.as_deref().filter(|u| !u.is_empty())
                        {
                            item_link = url.to_owned();
                        }
                        card["thread"] = match thread_url {
                            Some(url) => json!({"title": thread_title, "url": url}),
                            None => json!({"title": thread_title}),
                        };
                    }
                    let mut detail = json!({
                        "text": format!("{PRODUCT_NAME} needs your input:\n{asked}"),
                        "link": item_link,
                        "options": options,
                        "freeform": freeform,
                        "card": card,
                    });
                    if teammate_ask {
                        detail["teammateAsk"] = json!(true);
                    }
                    Item {
                        kind: "discovery_input",
                        target: ask,
                        request: id.clone(),
                        detail,
                    }
                })
                .collect()
        }
        ("thread.updated", "question") if acts("answerWith") => {
            // answerWith names the question this member was asked.
            let path = data["answerWith"]["arguments"]["path"]
                .as_str()
                .unwrap_or_default();
            let question = path
                .split("/questions/")
                .nth(1)
                .and_then(|rest| rest.split('?').next())
                .unwrap_or_default();
            match (uuid(&data["threadId"]), Uuid::parse_str(question).is_ok()) {
                (Some(thread), true) => {
                    let asked = data["questions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|q| q["id"].as_str() == Some(question))
                        .and_then(|q| q["question"].as_str())
                        .unwrap_or(summary);
                    let (title, body) = headline(asked);
                    vec![Item {
                        kind: "thread_question",
                        target: thread,
                        request: question.to_owned(),
                        detail: json!({"text": summary, "link": link, "options": [], "freeform": true,
                            "card": {"context": format!("Question for you{}", on_thread(&data["title"])),
                                "title": title, "body": body, "hint": hint(false, true)}}),
                    }]
                }
                _ => Vec::new(),
            }
        }
        ("message.updated", "received") if acts("answerWith") => {
            let Some(message) = uuid(&data["messageId"]) else {
                return Vec::new();
            };
            let from = data["from"]["name"].as_str().unwrap_or("A teammate");
            // The sender's member id groups their messages into one card (`post_messages`).
            let mut detail = json!({
                "from": from,
                "link": link,
                "options": MESSAGE_ACK_OPTIONS.clone(),
                "freeform": true,
            });
            if let Some(sender) = data["from"]["memberId"].as_str() {
                detail["sender"] = json!(sender);
            }
            vec![Item {
                kind: "message",
                target: message,
                request: String::new(),
                detail,
            }]
        }
        // Accept or reject from chat, at the revision the event names: `decideWith` says this
        // member may decide now and `awaited` says they were explicitly named as a decider, so
        // proposals without explicit deciders do not broadcast DMs to every approver. The
        // decision runs under their approve authority again.
        ("decision.requested", "requested") if acts("decideWith") && data["awaited"] == true => {
            match uuid(&data["documentId"]) {
                Some(document) => {
                    vec![proposal_item(data, document)]
                }
                None => Vec::new(),
            }
        }
        // A proposal shared with this member for review: a reply posts one comment. Accept and
        // reject stay on the decider's own card, so a decider gets none of this.
        ("thread.activity", "review_requested")
            if acts("reviewWith") && !acts("decideWith") && data["about"]["kind"] == "document" =>
        {
            let Some(document) = uuid(&data["about"]["id"]) else {
                return Vec::new();
            };
            let named = data["about"]["title"]
                .as_str()
                .or(data["data"]["title"].as_str());
            let (title, body) = headline(named.unwrap_or("A proposal"));
            let context = match data["by"]["name"].as_str().map(flat) {
                Some(by) => format!("Review for you · asked by {by}"),
                None => "Review for you".to_owned(),
            };
            let note = data["body"].as_str().map(preview).filter(|n| !n.is_empty());
            let revision = data["data"]["revision"]
                .as_str()
                .or(data["revision"].as_str());
            vec![Item {
                kind: "review",
                target: document,
                request: revision.unwrap_or_default().to_owned(),
                detail: json!({"text": summary, "link": link, "options": [], "freeform": true,
                    "card": {"context": context, "title": title, "body": body, "quote": note,
                        "hint": "Reply with a comment"}}),
            }]
        }
        // Named reviewer gets a Change Review card with inline Approve / Reject buttons when
        // `headSha` and `changeId` are present, falling back to a Review link otherwise.
        ("thread.updated", "submitted") if data["sourceChange"]["forReviewer"] == true => {
            match uuid(&data["threadId"]) {
                Some(thread) => vec![approval_item(
                    thread,
                    &data["title"],
                    &data["sourceChange"],
                    data["sourceChange"]["id"].as_str(),
                    link,
                    summary,
                    at(&event["timestamp"]),
                )],
                None => Vec::new(),
            }
        }
        // Named after the change was already waiting: the request is addressed to them.
        ("thread.activity", "review_requested")
            if acts("reviewWith")
                && data["about"]["kind"] == "change"
                && data["data"]["state"] == "pending" =>
        {
            match uuid(&data["threadId"]) {
                Some(thread) => {
                    let facts = &data["data"];
                    let title = facts["threadTitle"].as_str().map(|title| json!(title));
                    vec![approval_item(
                        thread,
                        title.as_ref().unwrap_or(&Value::Null),
                        facts,
                        data["about"]["id"]
                            .as_str()
                            .or_else(|| facts["id"].as_str()),
                        link,
                        summary,
                        at(&event["timestamp"]),
                    )]
                }
                None => Vec::new(),
            }
        }
        // A thread comment that explicitly targets this member (via @mention or `to`).
        // Non-mentioned thread followers never receive a Slack DM (decision 95772e78),
        // and the comment author never receives a self-DM.
        ("thread.activity", "comment")
            if data["about"].is_null()
                && addressed_to(data, viewer)
                && data["by"]["memberId"].as_str() != viewer =>
        {
            let Some(thread) = uuid(&data["threadId"]) else {
                return Vec::new();
            };
            let entry_id = data["entryId"].as_str().unwrap_or_default();
            if entry_id.is_empty() {
                return Vec::new();
            }
            let by = data["by"]["name"]
                .as_str()
                .map(flat)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "A teammate".to_owned());
            let quote = data["body"]
                .as_str()
                .map(preview)
                .filter(|body| !body.is_empty());
            let text = match &quote {
                Some(body) => format!("{by} mentioned you on a thread:\n{body}"),
                None => format!("{by} mentioned you on a thread."),
            };
            let mut card = json!({
                "kind": "comment_mention",
                "context": format!("{by} mentioned you"),
                "at": at(&data["at"]).or_else(|| at(&event["timestamp"])),
                "quote": quote,
                "open": "Open thread",
            });
            if let Some(thread_title) = data["threadTitle"]
                .as_str()
                .map(flat)
                .filter(|t| !t.is_empty())
            {
                card["thread"] = if link.is_empty() {
                    json!({"title": thread_title})
                } else {
                    json!({"title": thread_title, "url": link})
                };
            }
            vec![Item {
                kind: "comment_mention",
                target: thread,
                request: entry_id.chars().take(512).collect(),
                detail: json!({
                    "text": text,
                    "link": link,
                    "options": [],
                    "freeform": false,
                    "card": card,
                }),
            }]
        }
        // An explicit opt-in teammate loop-in from a Slack brainstorm (b2f9c5f0):
        // one targeted notice card with the thread title, who looped them in, the 1-line reason,
        // and an Open in Hamster link. Never sent to non-addressed members or the actor themselves.
        ("thread.activity", "participant_added")
            if addressed_to(data, viewer)
                && data["by"]["memberId"].as_str() != viewer
                && data["data"]["reason"]
                    .as_str()
                    .is_some_and(|r| !r.trim().is_empty()) =>
        {
            let Some(thread) = uuid(&data["threadId"]) else {
                return Vec::new();
            };
            let entry_id = data["entryId"].as_str().unwrap_or_default();
            if entry_id.is_empty() {
                return Vec::new();
            }
            let by = data["by"]["name"]
                .as_str()
                .map(flat)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "A teammate".to_owned());
            let reason = flat(data["data"]["reason"].as_str().unwrap_or_default());
            let thread_title = data["threadTitle"]
                .as_str()
                .map(flat)
                .filter(|t| !t.is_empty());
            let text = match &thread_title {
                Some(title) => format!("{by} looped you into \"{title}\" ({reason})."),
                None => format!("{by} looped you into a {PRODUCT_NAME} thread ({reason})."),
            };
            let mut card = json!({
                "kind": "loop_in",
                "context": format!("{by} looped you in"),
                "at": at(&data["at"]).or_else(|| at(&event["timestamp"])),
                "why": reason,
                "open": format!("Open in {PRODUCT_NAME}"),
            });
            if let Some(title) = thread_title {
                card["title"] = json!(title);
            }
            vec![Item {
                kind: "notice",
                target: thread,
                request: entry_id.chars().take(512).collect(),
                detail: json!({
                    "text": text,
                    "link": link,
                    "options": [],
                    "freeform": false,
                    "notice": true,
                    "card": card,
                }),
            }]
        }
        // A nudge from the Threads list: one card with the thread's title, the note and a link,
        // for the person nudged only.
        ("thread.activity", "nudge")
            if addressed_to(data, viewer) && data["by"]["memberId"].as_str() != viewer =>
        {
            let Some(thread) = uuid(&data["threadId"]) else {
                return Vec::new();
            };
            let entry_id = data["entryId"].as_str().unwrap_or_default();
            if entry_id.is_empty() {
                return Vec::new();
            }
            let by = data["by"]["name"]
                .as_str()
                .map(flat)
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "A teammate".to_owned());
            let note = data["body"]
                .as_str()
                .map(str::trim)
                .filter(|n| !n.is_empty());
            let text = match note {
                Some(note) => format!("{by} nudged you about a thread:\n{note}"),
                None => format!("{by} nudged you about a thread."),
            };
            vec![Item {
                kind: "notice",
                target: thread,
                request: entry_id.chars().take(512).collect(),
                detail: json!({
                    "text": text,
                    "link": link,
                    "options": [],
                    "freeform": false,
                    "notice": true,
                    "card": {
                        "kind": "nudge",
                        "context": format!("{by} nudged you"),
                        "at": at(&data["at"]).or_else(|| at(&event["timestamp"])),
                        "quote": note,
                        "open": format!("Open in {PRODUCT_NAME}"),
                    },
                }),
            }]
        }
        // The change they approved was updated, so it needs a review again.
        ("thread.activity", "change") if dropped_approval_of(data, viewer) => {
            notice_card(event).into_iter().collect()
        }
        _ => Vec::new(),
    }
}

/// One Change Review card. `change` carries the title, head, link and size.
/// Keyed by the stable `change_id` (capped at 512 chars for `chat_prompts.request_id`) rather than
/// `headSha`, so pushing new commits to the same change updates the existing DM card in place
/// instead of posting duplicate cards. Populates inline `Approve` / `Reject` options when both
/// `changeId` and `headSha` are present, keeping a URL-only fallback when `headSha` is absent.
fn approval_item(
    thread: Uuid,
    thread_title: &Value,
    change: &Value,
    change_id: Option<&str>,
    link: &str,
    summary: &str,
    at: Option<i64>,
) -> Item {
    let named = change["title"].as_str().filter(|title| !title.is_empty());
    let (title, body) = headline(named.unwrap_or("A change"));
    let open = change["studioUrl"]
        .as_str()
        .filter(|url| !url.is_empty())
        .unwrap_or(link);
    let stable_id: String = change_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| id.chars().take(512).collect())
        .unwrap_or_default();
    let head_sha = change["headSha"]
        .as_str()
        .map(str::trim)
        .filter(|sha| !sha.is_empty());
    let options = if head_sha.is_some() && !stable_id.is_empty() {
        APPROVAL_OPTIONS.clone()
    } else {
        json!([])
    };
    // Who raised it and where it merges, so the card reads as code to merge, not a proposal.
    // The repository by its own name: Our Git's owner is the installation, not a person.
    let repository = change["repository"]
        .as_str()
        .and_then(|full| full.rsplit('/').next());
    let context = [change["requestedBy"].as_str(), repository]
        .into_iter()
        .flatten()
        .map(flat)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let meta = change_meta(change);
    let open_label = if change["studioUrl"]
        .as_str()
        .is_some_and(|url| !url.is_empty())
    {
        "Review changes"
    } else {
        concat!("Open in ", studio_core::product_name!())
    };
    let mut card = json!({"kind": "approval",
        "context": context,
        "at": at, "title": title, "body": body,
        "source": (!meta.is_empty()).then_some(meta), "open": open_label});
    if let Some(thread_title) = thread_title
        .as_str()
        .map(flat)
        .filter(|title| !title.is_empty())
    {
        card["thread"] = if link.is_empty() {
            json!({"title": thread_title})
        } else {
            json!({"title": thread_title, "url": link})
        };
    }
    let mut detail = json!({
        "text": summary,
        "link": open,
        "options": options,
        "freeform": false,
        "changeId": stable_id,
        "card": card,
    });
    if let Some(sha) = head_sha {
        detail["headSha"] = json!(sha);
    }
    Item {
        kind: "approval",
        target: thread,
        request: stable_id,
        detail,
    }
}

/// A change card's second line: size, evidence and merge target, each only when known.
fn change_meta(change: &Value) -> String {
    // `evidence` from a review request, `evidenceCheck` from a `changes.get` payload.
    let evidence = change["evidence"]
        .as_str()
        .or_else(|| {
            let check = &change["evidenceCheck"];
            (check["state"] != "notRequired")
                .then(|| check["label"].as_str())
                .flatten()
        })
        .map(flat)
        .filter(|label| !label.is_empty());
    [size(change), evidence, merge_target(change)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Where approving a change merges it: "Merges into main", or "Conflicts with main" while it
/// is held on a conflict. `None` when the event does not name the base branch.
fn merge_target(change: &Value) -> Option<String> {
    let base = change["baseBranch"]
        .as_str()
        .map(flat)
        .filter(|base| !base.is_empty())?;
    Some(if change["heldReason"] == "conflict" {
        format!("Conflicts with {base}")
    } else {
        format!("Merges into {base}")
    })
}

/// How big a change is: "2 files, +81 −3". Accepts both event summaries (`fileCount`/`additions`/
/// `deletions`) and `changes.get` payloads (`files` array).
fn size(change: &Value) -> Option<String> {
    if let Some(files) = change["fileCount"].as_u64().filter(|count| *count > 0) {
        let plural = if files == 1 { "" } else { "s" };
        return Some(
            match (change["additions"].as_u64(), change["deletions"].as_u64()) {
                (Some(added), Some(removed)) => {
                    format!("{files} file{plural}, +{added} −{removed}")
                }
                _ => format!("{files} file{plural}"),
            },
        );
    }
    let files = change["files"].as_array().filter(|list| !list.is_empty())?;
    let count = files.len();
    let plural = if count == 1 { "" } else { "s" };
    let has_counts = files
        .iter()
        .any(|f| f["additions"].as_u64().is_some() || f["deletions"].as_u64().is_some());
    Some(if has_counts {
        let added: u64 = files.iter().filter_map(|f| f["additions"].as_u64()).sum();
        let removed: u64 = files.iter().filter_map(|f| f["deletions"].as_u64()).sum();
        format!("{count} file{plural}, +{added} −{removed}")
    } else {
        format!("{count} file{plural}")
    })
}

/// A pending change's two inline review actions.
static APPROVAL_OPTIONS: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| {
    json!([
        {"id": "approve", "label": "Approve and merge", "style": "primary"},
        {"id": "reject", "label": super::surface::label("reject"), "style": "danger"},
    ])
});

/// One-click acknowledge button rendered on Slack DM teammate message cards.
static MESSAGE_ACK_OPTIONS: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| {
    json!([
        {"id": "ack", "label": "Got it", "style": "primary"},
    ])
});

/// The prompt's interactive button options stored in `detail["options"]`.
fn prompt_options(detail: &Value) -> &[Value] {
    detail["options"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// A proposal's two answers, as option ids [`acceptance::action_named`] reads.
static DECIDE_OPTIONS: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| {
    json!([
        {"id": "accept", "label": super::surface::label("accept"), "style": "primary"},
        {"id": "reject", "label": super::surface::label("reject"), "style": "danger"},
    ])
});

/// The request's options, with the `style` hint a recommended (`primary`) or risky (`danger`)
/// option carries, and any non-empty `description`.
fn options(value: &Value) -> Value {
    Value::Array(
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| {
                let mut option = json!({"id": o["id"].as_str()?, "label": o["label"].as_str().unwrap_or(o["id"].as_str()?)});
                if let Some(style) = o["style"].as_str().filter(|s| matches!(*s, "primary" | "danger")) {
                    option["style"] = json!(style);
                }
                if let Some(description) = o["description"]
                    .as_str()
                    .map(str::trim)
                    .filter(|d| !d.is_empty())
                {
                    option["description"] = json!(description);
                }
                Some(option)
            })
            .collect(),
    )
}

/// The prompts an event shows are settled elsewhere, as (kind, target, requests still open).
/// `None` for the requests closes every open prompt of that kind and target.
pub(crate) fn settles(event: &Value) -> Vec<(&'static str, Uuid, Option<Vec<String>>)> {
    let data = &event["data"];
    let change = data["change"].as_str().unwrap_or_default();
    let target = |field: &str| uuid(&data[field]);
    let mut closed = Vec::new();
    match event["name"].as_str().unwrap_or_default() {
        "discovery.updated" => {
            if let Some(ask) = target("invocationId") {
                let open = (change == "input_required").then(|| {
                    data["inputRequests"]
                        .as_object()
                        .map(|m| m.keys().cloned().collect())
                        .unwrap_or_default()
                });
                closed.push(("discovery_input", ask, open));
            }
        }
        "thread.updated" => {
            if let Some(thread) = target("threadId") {
                if change == "answered" {
                    let open = data["questions"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|q| q["answer"].is_null())
                        .filter_map(|q| q["id"].as_str().map(str::to_owned))
                        .collect();
                    closed.push(("thread_question", thread, Some(open)));
                }
                // Nobody can answer a stopped delivery's question. A merge ends the work only once
                // every repository's change is merged, and then no "stopped" event follows it.
                if change == "stopped" || (change == "merged" && data["state"] == "stopped") {
                    closed.push(("thread_question", thread, None));
                }
                if matches!(change, "approved" | "merged" | "rejected") {
                    closed.push(("approval", thread, None));
                }
            }
        }
        "message.updated" => {
            if let Some(message) = target("messageId")
                && data["yourState"].as_str().is_some_and(|s| s != "pending")
            {
                closed.push(("message", message, None));
            }
        }
        "decision.requested" if change != "requested" => {
            if let Some(document) = target("documentId") {
                closed.push(("proposal", document, None));
                closed.push(("review", document, None));
            }
        }
        _ => {}
    }
    closed
}

/// What an event that settles a prompt elsewhere says about it: for a decision, its outcome and
/// who decided (`decidedBy` names a person, never a chat id).
pub(crate) fn elsewhere(event: &Value) -> Value {
    let data = &event["data"];
    let mut outcome = json!({"elsewhere": true, "at": chrono::Utc::now().timestamp()});
    if event["name"] == "decision.requested" {
        outcome["answer"] = match data["change"].as_str() {
            Some("accepted") => json!("Accepted"),
            Some("rejected") => json!("Rejected"),
            Some("retired") => json!("Retired"),
            _ => json!("Withdrawn"),
        };
        if let Some(name) = data["decidedBy"]["actor"].as_str() {
            outcome["name"] = json!(name);
        }
    }
    // A teammate's message: replied to, or only seen.
    if event["name"] == "message.updated" {
        match data["yourState"].as_str() {
            Some("replied") => outcome["answer"] = json!("Replied"),
            Some("acknowledged") => outcome["answer"] = json!("Seen"),
            _ => {}
        }
    }
    // A change to approve: how it ended, whoever ended it.
    if event["name"] == "thread.updated" {
        match data["change"].as_str() {
            Some("approved") => outcome["answer"] = json!("Approved"),
            Some("merged") => outcome["answer"] = json!("Approved · merged"),
            Some("rejected") => outcome["answer"] = json!("Rejected"),
            Some("stopped") => outcome["note"] = json!("No longer open."),
            _ => {}
        }
    }
    // A Discovery ask settled elsewhere: keep the chosen option/answer when a single answered
    // request is reported so the settled card shows what was chosen.
    if event["name"] == "discovery.updated"
        && let Some(answered) = data["answeredRequests"].as_array()
        && answered.len() == 1
    {
        let chosen = answered[0]["answer"]["label"]
            .as_str()
            .or_else(|| answered[0]["answer"]["text"].as_str())
            .or_else(|| answered[0]["answer"]["optionId"].as_str())
            .map(str::trim)
            .filter(|a| !a.is_empty());
        if let Some(chosen) = chosen {
            outcome["answer"] = json!(chosen);
        }
    }
    outcome
}

/// A linked member (`l` a link, `i` its install) who left prompts on. This alone sends nothing:
/// direct messages also need [`SLACK_OPTED_IN`]. The organization's `dm_prompts_enabled` switch
/// is not a gate.
pub(crate) const REACHES: &str = "l.dm_prompts AND i.revoked_at IS NULL";

/// Slack profile `all` for this link: only an explicit saved row.
const SLACK_ALL: &str = "EXISTS(SELECT 1 FROM member_notification_profiles p WHERE p.org_id=i.org_id AND p.member_id=l.actor_id AND p.target='slack' AND p.profile='all')";
/// Direct messages reach the member unless they saved Home only (`none`): no saved profile is
/// Balanced. On Home only the work shows on the app's Home, and the Messages tab holds only what
/// the person asked for.
pub(crate) const SLACK_OPTED_IN: &str = "NOT EXISTS(SELECT 1 FROM member_notification_profiles p WHERE p.org_id=i.org_id AND p.member_id=l.actor_id AND p.target='slack' AND p.profile='none')";

const REVIEW_RECIPIENT: &str = "(CASE WHEN p.kind='review' THEN CASE WHEN p.detail ? 'firstRecipient' \
    THEN COALESCE(p.detail->>'firstRecipient'=$3::text,false) ELSE COALESCE(( \
       SELECT count(DISTINCT share.addressed[1])=1 AND bool_and(share.addressed[1]=$3) \
          AND count(DISTINCT share.project_id)=1 \
       FROM thread_activity share JOIN chat_installs app ON app.id=p.install_id AND app.org_id=share.org_id \
       WHERE share.kind='review_requested' AND share.subject_kind='document' AND share.subject_id=p.target_id::text \
         AND share.data->>'revision'=p.request_id AND p.request_id<>'' AND share.project_id IS NOT NULL \
         AND cardinality(share.addressed)=1 AND share.operation_id LIKE 'share:'||share.actor_id::text||':%' \
         AND (NOT EXISTS(SELECT 1 FROM resources doc WHERE doc.id=p.target_id) OR EXISTS( \
              SELECT 1 FROM resources doc WHERE doc.id=p.target_id AND doc.kind='document' \
                AND doc.org_id=share.org_id AND doc.project_id=share.project_id)) \
    ),false) END ELSE EXISTS(SELECT 1 FROM chat_links history \
    WHERE history.install_id=p.install_id AND history.external_user_id=p.external_user_id \
      AND history.actor_id=$3 AND history.created_at<=p.created_at \
      AND (history.revoked_at IS NULL OR p.created_at<history.revoked_at)) END)";

/// Slack Home's rule for a mention that no longer waits (`views::home::data::mentions`): the member
/// (`$3`) wrote on the thread by hand after it, replied to it, or their agent picked it up.
const MENTION_ANSWERED: &str = "EXISTS(SELECT 1 FROM thread_activity e JOIN thread_activity a ON a.thread_id=e.thread_id \
    WHERE e.thread_id=p.target_id AND e.id::text=p.request_id AND a.actor_id=$3 \
      AND ((a.kind='picked_up' AND a.subject_kind='entry' AND a.subject_id=e.id::text) \
        OR (a.kind='comment' AND a.created_at>e.created_at \
          AND (a.data->>'via' IN ('studio','slack') OR a.data->'replyTo'->>'entryId'=e.id::text))))";

/// A thread question nobody can answer any more: it is answered in Hamster
/// (`chat_prompts.request_id` is `team_questions.id`), or its thread's delivery stopped.
const QUESTION_SETTLED: &str = "(EXISTS(SELECT 1 FROM team_questions q WHERE q.id::text=p.request_id AND q.thread_id=p.target_id \
      AND q.answered_at IS NOT NULL) \
    OR EXISTS(SELECT 1 FROM team_work w WHERE w.thread_id=p.target_id AND w.state='stopped'))";

/// The linked member a chat connection belongs to: (install, chat user, whether their Slack
/// profile is all, whether direct messages reach them).
async fn reached(
    pool: &sqlx::PgPool,
    connection: Uuid,
) -> AppResult<Option<(Uuid, String, bool, bool)>> {
    Ok(sqlx::query_as(&format!(
        "SELECT l.install_id,l.external_user_id,{SLACK_ALL},({REACHES} AND {SLACK_OPTED_IN}) \
         FROM chat_links l JOIN chat_installs i ON i.id=l.install_id \
         WHERE l.connection_id=$1 AND l.revoked_at IS NULL AND i.revoked_at IS NULL"
    ))
    .bind(connection)
    .fetch_optional(pool)
    .await?)
}

/// A compact card for an event that asks nothing of the member (progress, completion, a
/// failure, an outcome), for a member who chose Slack for all their updates (decision 7ae44a52).
/// It is the same card as every other prompt (decision 622a688a): a grey context line, a short
/// bold title, at most a preview of the rest, and a button that opens it. One per event; it waits
/// for nothing, so the member's summary never counts it.
pub(crate) fn notice(event: &Value) -> Option<Item> {
    // Thread activity reaches chat only as an item for one person (`items`), never as a notice.
    // A `decision.requested` ("requested") event reaches chat only for explicitly awaited
    // deciders (`items`), never as a fallback notice on the All profile.
    if matches!(
        event["name"].as_str(),
        Some("webhook.test" | "thread.activity")
    ) || (event["name"] == "decision.requested" && event["data"]["change"] == "requested")
    {
        return None;
    }
    notice_card(event)
}

/// The card of a [`notice`], without its choice of events.
fn notice_card(event: &Value) -> Option<Item> {
    let data = &event["data"];
    let summary = data["summary"].as_str().unwrap_or_default().trim();
    let id = event["eventId"].as_str().unwrap_or_default();
    if summary.is_empty() || id.is_empty() {
        return None;
    }
    let target = ["threadId", "invocationId", "documentId", "messageId"]
        .iter()
        .find_map(|field| uuid(&data[*field]))
        .unwrap_or_else(Uuid::nil);
    let (title, rest) = headline(summary);
    Some(Item {
        kind: "notice",
        target,
        request: id.chars().take(512).collect(),
        detail: json!({
            "text": preview(summary),
            "link": data["studioUrl"].as_str().unwrap_or_default(),
            "options": [],
            "freeform": false,
            "notice": true,
            "card": {"kind": "notice", "context": format!("Update{}", on_thread(&data["title"])),
                "at": at(&event["timestamp"]), "title": title, "body": rest.map(|rest| preview(&rest))},
        }),
    })
}

/// What a Send test direct message says.
pub(crate) const TEST_TEXT: &str = concat!(
    studio_core::product_name!(),
    " test: your ",
    studio_core::product_name!(),
    " updates arrive here as direct messages. Nothing else happened."
);

/// Send test: one direct message to the member's linked Slack account in this organization,
/// posted now so the caller learns whether Slack took it. `None` when Slack does not reach them.
pub(crate) async fn send_test(
    state: &AppState,
    org: Uuid,
    member: Uuid,
) -> AppResult<Option<AppResult<()>>> {
    // A test is asked for. A profile of none, or prompts turned off, does not block it.
    let reached: Option<(Uuid, String)> = sqlx::query_as(
        "SELECT l.install_id,l.external_user_id FROM chat_links l JOIN chat_installs i ON i.id=l.install_id \
         WHERE i.org_id=$1 AND l.actor_id=$2 AND l.revoked_at IS NULL AND i.revoked_at IS NULL \
         ORDER BY l.created_at DESC LIMIT 1",
    )
    .bind(org)
    .bind(member)
    .fetch_optional(&state.pool)
    .await?;
    let Some((install, user)) = reached else {
        return Ok(None);
    };
    let detail = json!({
        "text": TEST_TEXT,
        "link": state.config.origin().trim_end_matches('/'),
        "options": [],
        "freeform": false,
        "notice": true,
        "card": {"kind": "notice", "context": concat!(studio_core::product_name!(), " test"), "title": TEST_TEXT},
    });
    let prompt = Prompt {
        id: Uuid::new_v4(),
        install,
        user,
        kind: "test".into(),
        target: Uuid::new_v4(),
        request: String::new(),
        detail,
        state: "open".into(),
    };
    sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,detail,attempts) VALUES($1,$2,$3,'test',$4,'',$5,1)")
        .bind(prompt.id).bind(prompt.install).bind(&prompt.user).bind(prompt.target).bind(&prompt.detail)
        .execute(&state.pool).await?;
    let sent = post(state, &prompt, None).await;
    // A test is not tried again by the worker: the person asks for another.
    close(&state.pool, prompt.id, "closed").await?;
    Ok(Some(sent))
}

/// Called by the sweep for each event of a chat subscription: closes what the event settles,
/// then records a prompt for each item the member can act on. Nothing is posted here. Returns
/// whether direct messages reach the member: `false` on Home only, where nothing is recorded and
/// only a stop closes anything, so its question is gone when they turn messages on again.
pub(crate) async fn record(
    state: &AppState,
    subscription: &Subscription,
    body: &str,
) -> AppResult<bool> {
    let Some((install, user, all_updates, on)) =
        reached(&state.pool, subscription.grant_id).await?
    else {
        return Ok(false);
    };
    let event: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if !on && (event["name"] != "thread.updated" || event["data"]["change"] != "stopped") {
        return Ok(false);
    }
    // The messages that waited before this link arrive as one event. They are not replayed one
    // by one: the member's summary shows them, read again as the member when it is posted.
    if event["name"] == "message.updated" && event["data"]["change"] == "waiting" {
        touch_summary(&state.pool, install, &user, true).await?;
        return Ok(true);
    }
    let outcome = elsewhere(&event);
    // A change that merges after it was approved shows "merged" on the card that said "approved".
    let merged = event["data"]["change"] == "merged";
    let recipient: Option<Uuid> =
        sqlx::query_scalar("SELECT actor_id FROM agent_connections WHERE id=$1")
            .bind(subscription.grant_id)
            .fetch_optional(&state.pool)
            .await?;
    let viewer = recipient.map(|actor| actor.to_string());
    let mut closing: Vec<_> = settles(&event)
        .into_iter()
        .map(|(kind, target, open)| (kind, target, open, None))
        .collect();
    // Taking a reviewer off closes only their card for that change. Merge and rejection close
    // every card. A withdrawal that names no change closes all of the reviewer's cards.
    if event["name"] == "thread.activity"
        && event["data"]["change"] == "review_withdrawn"
        && event["data"]["to"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|member| member["memberId"].as_str() == viewer.as_deref())
        && let Some(thread) = uuid(&event["data"]["threadId"])
    {
        let change_id = event["data"]["about"]["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        closing.push(("approval", thread, None, change_id));
    }
    let pending_stale_before = chrono::Utc::now().timestamp() - PENDING_STALE_SECS;
    // Nobody answered a question that ended, or that Chief put aside for other words: its card
    // closes with the plain ending. A failed ask leaves the card of an ended question, where a
    // click still carries the conversation on (`ended`).
    let question = |unanswered: &str| {
        format!(
            "(p.kind='discovery_input' AND EXISTS(SELECT 1 FROM intelligence_native_inputs i \
               WHERE i.conversation_id=p.target_id AND i.input_request_id=p.request_id AND {unanswered}))"
        )
    };
    let ended = question(crate::integrations::conversations::questions::ENDED);
    let put_aside = question("i.state='resolved' AND i.reply_operation_id IS NULL");
    let ended_outcome = ended::outcome(event["eventId"].as_str().unwrap_or_default());
    for (kind, target, open, only_change) in closing {
        // A merge ends a delivery's question; it was not approved, so its card says it is closed.
        let outcome = if kind == "thread_question" && merged {
            let mut closed = outcome.clone();
            if let Some(fields) = closed.as_object_mut() {
                fields.remove("answer");
            }
            closed["note"] = json!("No longer open.");
            closed
        } else {
            outcome.clone()
        };
        // Leave an open prompt alone while a non-stale Slack click is in flight (for example,
        // while Chief's workspace is cold-starting) so a concurrent sweep cannot flip the card
        // to "Answered in Hamster" before the click settles or fails.
        sqlx::query(&format!(
            "UPDATE chat_prompts p \
             SET state='closed',detail=(detail-'shown')||jsonb_build_object('outcome',CASE WHEN {ended} OR {put_aside} THEN $12::jsonb ELSE $6::jsonb END),updated_at=now() \
             WHERE p.install_id=$1 AND external_user_id=$2 AND kind=$3 AND target_id=$4 \
               AND NOT ($13 AND {ended}) \
               AND ((state='open' AND (NOT detail ? 'pending' OR COALESCE((detail->'pending'->>'at')::bigint, 0) < $8)) \
                    OR ($7 AND kind='approval' AND state='closed')) \
               AND ($5::text[] IS NULL OR NOT request_id=ANY($5)) \
               AND ($9::text IS NULL OR request_id=$9 OR COALESCE(detail->>'changeId','')='') \
                AND (NOT $10 OR {})",
             REVIEW_RECIPIENT.replace("$3", "$11"),
        ))
        .bind(install)
        .bind(&user)
        .bind(kind)
        .bind(target)
        .bind(open)
        .bind(&outcome)
        .bind(merged)
        .bind(pending_stale_before)
        .bind(only_change)
        .bind(kind == "review" && event["data"]["change"] == "withdrawn" && event["data"]["standing"] == "gone")
        .bind(recipient)
        .bind(&ended_outcome)
        .bind(event["data"]["change"] == "failed")
        .execute(&state.pool)
        .await?;
    }
    let mut items = items_for(&event, viewer.as_deref());
    if items.is_empty()
        && all_updates
        && on
        && let Some(notice) = notice(&event)
        // The incident's own DM already told them; the hand-off thread starting is the same news.
        && !super::incident_notice::already_told(&state.pool, install, &user, &event).await?
    {
        items.push(notice);
    }
    // Enrich comment-mention, loop-in, nudge, and discovery_input cards with accessible project/thread
    // metadata when absent from the event payload.
    let event_thread_id = uuid(&event["data"]["threadId"]);
    for item in &mut items {
        let needs_mention_title =
            item.kind == "comment_mention" && item.detail["card"].get("thread").is_none();
        let needs_title = item.kind == "notice"
            && matches!(
                item.detail["card"]["kind"].as_str(),
                Some("loop_in" | "nudge")
            )
            && item.detail["card"].get("title").is_none();
        if (needs_mention_title || needs_title)
            && let Ok(Some(title)) =
                sqlx::query_scalar::<_, String>("SELECT title FROM workspace_threads WHERE id=$1")
                    .bind(item.target)
                    .fetch_optional(&state.pool)
                    .await
        {
            let title = flat(&title);
            if !title.is_empty() {
                if needs_mention_title {
                    let link = item.detail["link"].as_str().unwrap_or_default();
                    item.detail["card"]["thread"] = if link.is_empty() {
                        json!({"title": title})
                    } else {
                        json!({"title": title, "url": link})
                    };
                }
                if needs_title {
                    item.detail["card"]["title"] = json!(title);
                }
            }
        }
        if item.kind == "discovery_input" {
            let teammate_ask = item.detail["teammateAsk"] == true;
            let needs_project = !item.detail["card"]["context"]
                .as_str()
                .is_some_and(|c| c.contains(" · "));
            let needs_thread = item.detail["card"].get("thread").is_none();
            if needs_project || (needs_thread && !teammate_ask) {
                type DiscoveryMetaRow =
                    (Option<String>, Option<Uuid>, Option<String>, Option<String>);
                let row: Option<DiscoveryMetaRow> = sqlx::query_as(
                    "SELECT p.name, \
                            CASE WHEN c.creator_id = n.actor_id AND r.id IS NOT NULL THEN t.id ELSE NULL END, \
                            CASE WHEN c.creator_id = n.actor_id AND r.id IS NOT NULL THEN t.title ELSE NULL END, \
                            CASE WHEN c.creator_id = n.actor_id THEN c.title ELSE NULL END \
                     FROM agent_conversations c \
                     JOIN agent_connections n \
                       ON n.id = $2 \
                      AND n.org_id = c.org_id \
                      AND n.revoked_at IS NULL \
                     LEFT JOIN projects p \
                       ON p.id = c.project_id \
                      AND p.org_id = c.org_id \
                      AND agent_connection_covers(n.id, p.id) \
                     LEFT JOIN workspace_threads t \
                       ON t.id = COALESCE(c.thread_id, $3) \
                     LEFT JOIN resources r \
                       ON r.id = t.id \
                      AND r.org_id = c.org_id \
                      AND (NOT r.private OR c.thread_id = t.id) \
                      AND (r.project_id IS NULL OR agent_connection_covers(n.id, r.project_id)) \
                     WHERE c.id = $1",
                )
                .bind(item.target)
                .bind(subscription.grant_id)
                .bind(event_thread_id)
                .fetch_optional(&state.pool)
                .await
                .ok()
                .flatten();
                if let Some((project_name, thread_id, thread_title, conv_title)) = row {
                    if needs_project
                        && let Some(project_name) = project_name
                            .as_deref()
                            .map(flat)
                            .filter(|name| !name.is_empty())
                    {
                        item.detail["card"]["context"] =
                            json!(discovery_context_eyebrow(Some(&project_name)));
                    }
                    if needs_thread && !teammate_ask {
                        let origin = state.config.origin().trim_end_matches('/');
                        let current_link = item.detail["link"].as_str().unwrap_or_default();
                        if let (Some(tid), Some(title)) = (
                            thread_id,
                            thread_title.as_deref().and_then(usable_discovery_title),
                        ) {
                            let thread_url = if origin.is_empty() {
                                current_link.to_owned()
                            } else {
                                format!("{origin}/threads/{tid}")
                            };
                            item.detail["card"]["thread"] = if thread_url.is_empty() {
                                json!({"title": title})
                            } else {
                                if current_link.is_empty() {
                                    item.detail["link"] = json!(&thread_url);
                                }
                                json!({"title": title, "url": thread_url})
                            };
                        } else if let Some(title) =
                            conv_title.as_deref().and_then(usable_discovery_title)
                        {
                            let prompt_title = item.detail["card"]["title"]
                                .as_str()
                                .unwrap_or_default()
                                .trim_end_matches('…')
                                .trim();
                            if !title.eq_ignore_ascii_case(prompt_title) {
                                item.detail["card"]["thread"] = if current_link.is_empty() {
                                    json!({"title": title})
                                } else {
                                    json!({"title": title, "url": current_link})
                                };
                            }
                        }
                    }
                }
            }
        }
    }
    // The member who raised a change never gets its card, even when they are named on it.
    let own_change = event["data"]["sourceChange"]["requestedById"]
        .as_str()
        .or(event["data"]["data"]["requestedById"].as_str());
    for mut item in items {
        if item.kind == "approval" && own_change.is_some() && own_change == viewer.as_deref() {
            continue;
        }
        if matches!(item.kind, "proposal" | "review")
            && super::alignment::has_posted_open_card(&state.pool, install, item.target).await?
        {
            continue;
        }
        if started_in_chat(&state.pool, install, &item).await? {
            continue;
        }
        if item.kind == "review" {
            let review_member: Option<Uuid> = sqlx::query_scalar("SELECT l.actor_id FROM chat_links l JOIN agent_connections c ON c.id=l.connection_id AND c.actor_id=l.actor_id JOIN chat_installs i ON i.id=l.install_id AND i.org_id=c.org_id WHERE l.install_id=$1 AND l.external_user_id=$2 AND c.id=$3 AND l.revoked_at IS NULL")
                .bind(install).bind(&user).bind(subscription.grant_id).fetch_optional(&state.pool).await?;
            let Some(member) = review_member else {
                continue;
            };
            if decides(&state.pool, install, &user, member, item.target).await?
                || legacy_review(&state.pool, install, &user, member, &item).await?
            {
                continue;
            }
            use sha2::{Digest, Sha256};
            item.detail["firstRecipient"] = json!(member);
            item.request = format!("review:{member}:{:x}", Sha256::digest(&item.request));
        }
        if studio_started(&state.pool, subscription.grant_id, &item).await? {
            // Answered in Studio: held in case it is, then a DM that carries the question and
            // the link only, with nothing to answer from chat.
            item.detail["hold"] = json!(true);
            item.detail["notify"] = json!(true);
            // The event has no link for it: Chief's chat in Studio is where it is answered.
            let conv_link = format!(
                "{}/#system&conversation={}",
                state.config.origin().trim_end_matches('/'),
                item.target
            );
            item.detail["link"] = json!(&conv_link);
            if item.detail["card"]["thread"].is_object()
                && item.detail["card"]["thread"]["url"]
                    .as_str()
                    .is_none_or(str::is_empty)
            {
                item.detail["card"]["thread"]["url"] = json!(&conv_link);
            }
            item.detail["options"] = json!([]);
            item.detail["freeform"] = json!(false);
            item.detail["card"]["hint"] = json!("");
            item.detail["card"]["open"] =
                json!(concat!("Answer in ", studio_core::product_name!()));
        }
        insert(&state.pool, install, &user, &item).await?;
    }
    // A live summary follows what this event opened or settled.
    touch_summary(&state.pool, install, &user, false).await?;
    worker::wake_prompts();
    Ok(on)
}

/// The request id of a member's one summary row (kind `overflow`).
const SUMMARY: &str = "summary";

/// Marks the member's summary for a fresh render ([`summary_next`]). `create` starts one when
/// the member has none; otherwise only a summary that is already posted is refreshed.
async fn touch_summary(
    pool: &sqlx::PgPool,
    install: Uuid,
    user: &str,
    create: bool,
) -> AppResult<()> {
    if create {
        sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,detail) VALUES($1,$2,$3,'overflow',$4,$5,'{\"summary\":true,\"dirty\":true}') ON CONFLICT (install_id,external_user_id,kind,target_id,request_id) DO UPDATE SET detail=chat_prompts.detail||'{\"dirty\":true}',attempts=0,updated_at=now()")
            .bind(Uuid::new_v4()).bind(install).bind(user).bind(Uuid::nil()).bind(SUMMARY)
            .execute(pool).await?;
    } else {
        sqlx::query("UPDATE chat_prompts SET detail=detail||'{\"dirty\":true}',attempts=0,updated_at=now() WHERE install_id=$1 AND external_user_id=$2 AND kind='overflow' AND target_id=$3 AND request_id=$4 AND message_ts IS NOT NULL")
            .bind(install).bind(user).bind(Uuid::nil()).bind(SUMMARY)
            .execute(pool).await?;
    }
    Ok(())
}

/// An ask or delivery that started in a chat thread of this app asks there, not in a DM.
async fn started_in_chat(pool: &sqlx::PgPool, install: Uuid, item: &Item) -> AppResult<bool> {
    let sql = match item.kind {
        "discovery_input" => {
            "SELECT EXISTS(SELECT 1 FROM chat_asks WHERE install_id=$1 AND invocation_id=$2)"
        }
        "thread_question" => {
            "SELECT EXISTS(SELECT 1 FROM intelligence_channel_threads WHERE connection_id=$1 AND resource_id=$2 AND origin_thread IS NOT NULL)"
        }
        _ => return Ok(false),
    };
    Ok(sqlx::query_scalar(sql)
        .bind(install)
        .bind(item.target)
        .fetch_one(pool)
        .await?)
}

/// A review request to a member who was asked to decide the same proposal: their decision
/// card already takes a reply, so the review card is not sent too.
// ponytail: catches the usual order (the decision ask comes first); a review that arrives
// before the decision ask still posts.
async fn decides(
    pool: &sqlx::PgPool,
    install: Uuid,
    user: &str,
    member: Uuid,
    target: Uuid,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM chat_prompts p WHERE p.install_id=$1 AND p.external_user_id=$2 \
         AND p.kind='proposal' AND p.target_id=$4 AND {REVIEW_RECIPIENT})"
    ))
    .bind(install).bind(user).bind(member).bind(target).fetch_one(pool).await?)
}

async fn legacy_review(
    pool: &sqlx::PgPool,
    install: Uuid,
    user: &str,
    member: Uuid,
    item: &Item,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM chat_prompts p WHERE p.install_id=$1 AND p.external_user_id=$2 \
         AND p.kind='review' AND p.target_id=$4 AND p.request_id=$5 AND {REVIEW_RECIPIENT})"
    ))
    .bind(install).bind(user).bind(member).bind(item.target).bind(&item.request)
    .fetch_one(pool).await?)
}

/// An ask the member started in Studio's own chat: they may answer there, so its prompt waits
/// out [`HOLD_MINUTES`] before it posts.
async fn studio_started(pool: &sqlx::PgPool, connection: Uuid, item: &Item) -> AppResult<bool> {
    if item.kind != "discovery_input" {
        return Ok(false);
    }
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_conversations c JOIN agent_connections n ON n.actor_id=c.creator_id WHERE c.id=$1 AND n.id=$2 AND c.creation_operation NOT LIKE 'mcp-invocation-%')")
        .bind(item.target).bind(connection).fetch_one(pool).await?)
}

/// What [`insert`] did.
#[derive(Debug, PartialEq)]
pub(crate) enum Inserted {
    New,
    /// Already sent to this chat user, under this or an earlier link.
    Again,
    /// Over the hourly limit: recorded without a post of its own, and shown in the member's
    /// summary instead.
    Capped,
}

/// Merges a fresh approval `detail` onto an existing open approval row's `detail` without
/// clobbering richer fields (such as thread-qualified `context` or diff-size `source`) when a
/// sparser `review_requested` event arrives. Returns `(merged_detail, content_changed)` where
/// `content_changed` ignores `card.at` so identical re-events never trigger spurious `chat.update`.
fn merge_approval_detail(existing: &Value, incoming: &Value) -> (Value, bool) {
    let mut merged = incoming.clone();
    // Preserve `quiet` if the existing unposted row was rate-capped.
    if existing["quiet"] == true {
        merged["quiet"] = json!(true);
    }
    // Preserve a richer `card.context` (author · repository) and the thread link when a sparser
    // event (such as `review_requested`, which names no author) arrives.
    let existing_ctx = existing["card"]["context"].as_str().unwrap_or_default();
    let incoming_ctx = merged["card"]["context"].as_str().unwrap_or_default();
    // A card stored before the code change wording ("Change to approve · on …") takes the new.
    if existing_ctx.contains(incoming_ctx) && !existing_ctx.starts_with("Change to approve") {
        merged["card"]["context"] = json!(existing_ctx);
    }
    if !merged["card"]["thread"].is_object() && existing["card"]["thread"].is_object() {
        merged["card"]["thread"] = existing["card"]["thread"].clone();
    }
    // Keep the stored `card.source` when the incoming one says nothing new: a sparser event
    // (no size or evidence) never drops what the card already shows. Evidence belongs to a
    // head, so a new head never keeps the old line.
    let incoming_source = merged["card"]["source"].as_str().unwrap_or_default();
    let incoming_head = merged["headSha"].as_str().unwrap_or_default();
    let same_head = incoming_head.is_empty() || existing["headSha"] == incoming_head;
    if same_head
        && let Some(existing_source) = existing["card"]["source"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        && incoming_source
            .split(" · ")
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .all(|part| existing_source.split(" · ").any(|have| have == part))
    {
        merged["card"]["source"] = json!(existing_source);
    }
    // Preserve `link` if incoming was empty.
    if merged["link"].as_str().unwrap_or_default().is_empty()
        && let Some(existing_link) = existing["link"].as_str().filter(|l| !l.is_empty())
    {
        merged["link"] = json!(existing_link);
    }
    // Preserve `headSha` if incoming omitted it.
    if merged["headSha"].as_str().unwrap_or_default().is_empty()
        && let Some(existing_sha) = existing["headSha"].as_str().filter(|s| !s.is_empty())
    {
        merged["headSha"] = json!(existing_sha);
    }
    // Keep inline Approve / Reject options whenever both `changeId` and `headSha` are known.
    let has_change_id = merged["changeId"]
        .as_str()
        .is_some_and(|id| !id.trim().is_empty());
    let has_head_sha = merged["headSha"]
        .as_str()
        .is_some_and(|sha| !sha.trim().is_empty());
    if has_change_id && has_head_sha && prompt_options(&merged).is_empty() {
        merged["options"] = APPROVAL_OPTIONS.clone();
    }

    let changed = existing["card"]["title"] != merged["card"]["title"]
        || existing["card"]["body"] != merged["card"]["body"]
        || existing["card"]["source"] != merged["card"]["source"]
        || existing["card"]["context"] != merged["card"]["context"]
        || existing["card"]["thread"] != merged["card"]["thread"]
        || existing["card"]["open"] != merged["card"]["open"]
        || existing["link"] != merged["link"]
        || existing["headSha"] != merged["headSha"]
        || existing["options"] != merged["options"];

    if !changed && !existing["card"]["at"].is_null() {
        merged["card"]["at"] = existing["card"]["at"].clone();
    }
    (merged, changed)
}

/// An unnamed approver gets no new DM. Only update a card already sent to
/// the member of this connection, with that member's current access.
pub(crate) async fn refresh_unnamed(
    state: &AppState,
    grant: &Grant,
    document: Uuid,
) -> AppResult<()> {
    let Some((install, user, _, true)) = reached(&state.pool, grant.id).await? else {
        return Ok(());
    };
    if let Some(row) = sqlx::query(&format!(
        "SELECT {PROMPT} FROM chat_prompts WHERE install_id=$1 AND external_user_id=$2
         AND kind='proposal' AND target_id=$3 AND state='open' AND message_ts IS NOT NULL"
    ))
    .bind(install)
    .bind(user)
    .bind(document)
    .fetch_optional(&state.pool)
    .await?
    {
        refresh_changed(state, grant, &prompt(&row), true).await?;
        worker::wake_prompts();
    }
    Ok(())
}

/// A delayed click must never decide new text. Rebuild from the current read,
/// retaining the address and pending claim. Never overwrite a concurrent refresh.
async fn refresh_changed(
    state: &AppState,
    grant: &Grant,
    old: &Prompt,
    dirty: bool,
) -> AppResult<()> {
    let (request, mut detail) =
        match crate::system_mcp::events::current_chat_proposal(state, grant, old.target).await? {
            Some(data) => {
                let item = proposal_item(&data, old.target);
                (item.request, item.detail)
            }
            None => (
                old.request.clone(),
                json!({
                    "options": [], "text": CHANGED, "link": old.detail["link"],
                    "card": {"kind":"decision","title":CHANGED}
                }),
            ),
        };
    detail["dirty"] = json!(dirty);
    sqlx::query(
        "UPDATE chat_prompts SET request_id=$3, attempts=0, updated_at=now(),
         detail=(detail - 'options' - 'card' - 'text' - 'link' - 'build' - 'decide' - 'freeform') || $4::jsonb
         WHERE id=$1 AND request_id=$2 AND state='open'",
    )
    .bind(old.id)
    .bind(&old.request)
    .bind(request)
    .bind(detail)
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// Records one prompt, once, within the hourly limit.
///
/// For `approval` prompts ("Code change to merge"), pushing new commits or receiving a duplicate
/// review event for the same change updates the existing open row in place (marking already-posted
/// cards `dirty` for `chat.update`) instead of inserting a second DM card. If a previously closed
/// approval row sees a new `headSha` (e.g. rejected then re-submitted), it reopens cleanly so a
/// fresh DM card is posted.
pub(crate) async fn insert(
    pool: &sqlx::PgPool,
    install: Uuid,
    user: &str,
    item: &Item,
) -> AppResult<Inserted> {
    if item.kind == "approval" {
        return insert_or_update_approval(pool, install, user, item).await;
    }
    if item.kind == "proposal" {
        // Keep the original DM address. A publication racing the initial post also
        // needs an edit once Slack gives that post a timestamp.
        let updated = sqlx::query(
            "UPDATE chat_prompts SET request_id=$4, attempts=0, updated_at=now(),
             detail=$5::jsonb || (detail - 'options' - 'card' - 'text' - 'link' - 'build') || '{\"dirty\":true}'::jsonb
             WHERE install_id=$1 AND external_user_id=$2 AND kind='proposal' AND target_id=$3
               AND state='open' AND (request_id<>$4 OR detail#>>'{options,0,revision}' IS NULL)")
            .bind(install).bind(user).bind(item.target).bind(&item.request).bind(&item.detail)
            .execute(pool).await?;
        if updated.rows_affected() > 0 {
            return Ok(Inserted::Again);
        }
    }
    let sent: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chat_prompts WHERE install_id=$1 AND external_user_id=$2 AND kind=$3 AND target_id=$4 AND request_id=$5)")
        .bind(install).bind(user).bind(item.kind).bind(item.target).bind(&item.request)
        .fetch_one(pool).await?;
    if sent {
        return Ok(Inserted::Again);
    }
    // The limit counts top-level posts: a sender's messages in an unposted burst share one
    // card, so joining that waiting burst is never capped. A later follow-up after an earlier
    // card was already posted becomes a fresh top-level card and counts toward the limit.
    // The sweep runs alone, so the count and the insert do not race.
    let sender = (item.kind == "message")
        .then(|| item.detail["sender"].as_str())
        .flatten();
    let joins: bool = match sender {
        Some(sender) => sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chat_prompts WHERE install_id=$1 AND external_user_id=$2 AND kind='message' AND state='open' AND message_ts IS NULL AND NOT detail ? 'quiet' AND detail->>'sender'=$3)")
            .bind(install).bind(user).bind(sender).fetch_one(pool).await?,
        None if item.kind == "discovery_input" => sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chat_prompts WHERE install_id=$1 AND external_user_id=$2 AND kind='discovery_input' AND target_id=$3 AND state='open' AND message_ts IS NULL AND NOT detail ? 'quiet')")
            .bind(install).bind(user).bind(item.target).fetch_one(pool).await?,
        None => false,
    };
    let recent: i64 = sqlx::query_scalar("SELECT count(DISTINCT CASE WHEN message_ts IS NOT NULL THEN message_ts WHEN kind='message' AND detail ? 'sender' THEN 's:'||(detail->>'sender') WHEN kind='discovery_input' THEN 'd:'||target_id::text ELSE id::text END) FROM chat_prompts WHERE install_id=$1 AND external_user_id=$2 AND kind NOT IN ('overflow','relink','test') AND NOT detail ?| array['quiet','follow'] AND created_at>now()-interval '1 hour'")
        .bind(install).bind(user).fetch_one(pool).await?;
    // Past the limit the item is still recorded, so it is counted and closed like any other,
    // but `quiet`: it gets no post of its own.
    let capped = !joins && recent >= HOURLY;
    let mut detail = item.detail.clone();
    if capped {
        detail["quiet"] = json!(true);
    }
    let added = sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,detail) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING")
        .bind(Uuid::new_v4()).bind(install).bind(user).bind(item.kind).bind(item.target).bind(&item.request).bind(&detail)
        .execute(pool).await?.rows_affected();
    if capped {
        touch_summary(pool, install, user, true).await?;
        return Ok(Inserted::Capped);
    }
    Ok(if added == 1 {
        Inserted::New
    } else {
        Inserted::Again
    })
}

/// Deduplicates and updates "Code change to merge" DM cards in place for the same change.
async fn insert_or_update_approval(
    pool: &sqlx::PgPool,
    install: Uuid,
    user: &str,
    item: &Item,
) -> AppResult<Inserted> {
    // 1. Exact lookup by stable `(install, user, 'approval', thread, change_id)`.
    let exact: Option<(Uuid, String, String, Value, Option<String>, i32)> = sqlx::query_as(
        "SELECT id,state,request_id,detail,message_ts,attempts FROM chat_prompts \
         WHERE install_id=$1 AND external_user_id=$2 AND kind='approval' AND target_id=$3 AND request_id=$4",
    )
    .bind(install)
    .bind(user)
    .bind(item.target)
    .bind(&item.request)
    .fetch_optional(pool)
    .await?;

    // 2. If no exact row exists, check for an open legacy `headSha`-keyed row on the same thread
    //    (pre-upgrade rows lack `detail ? 'changeId'`) so upgrading never posts a duplicate card.
    let (existing, upgrading_legacy) = match exact {
        Some(row) => (Some(row), false),
        None => {
            let legacy: Option<(Uuid, String, String, Value, Option<String>, i32)> =
                sqlx::query_as(
                    "SELECT id,state,request_id,detail,message_ts,attempts FROM chat_prompts \
                 WHERE install_id=$1 AND external_user_id=$2 AND kind='approval' AND target_id=$3 \
                   AND state='open' AND NOT detail ? 'changeId' \
                 ORDER BY created_at DESC LIMIT 1",
                )
                .bind(install)
                .bind(user)
                .bind(item.target)
                .fetch_optional(pool)
                .await?;
            (legacy, true)
        }
    };

    if let Some((id, state, existing_request, existing_detail, message_ts, attempts)) = existing {
        if state == "open" {
            let (mut merged, changed) = merge_approval_detail(&existing_detail, &item.detail);
            if !changed && !upgrading_legacy {
                return Ok(Inserted::Again);
            }
            // If the card is already posted OR `post_next` has already claimed it (`attempts > 0`),
            // mark `dirty: true` so `refresh_next` updates the posted Slack card in place.
            let needs_refresh = changed && (message_ts.is_some() || attempts > 0);
            if needs_refresh || existing_detail["dirty"] == true {
                merged["dirty"] = json!(true);
            }
            let new_request = if upgrading_legacy {
                &item.request
            } else {
                &existing_request
            };
            // Only reset `attempts` when the card is already posted (`message_ts.is_some()`) so
            // `refresh_next` runs immediately; when `message_ts IS NULL`, preserve `attempts` so
            // `post_next` retry backoff is never bypassed.
            let new_attempts = if changed && message_ts.is_some() {
                0
            } else {
                attempts
            };
            sqlx::query(
                "UPDATE chat_prompts SET request_id=$2,detail=$3,attempts=$4,updated_at=now() WHERE id=$1 AND state='open'",
            )
            .bind(id)
            .bind(new_request)
            .bind(&merged)
            .bind(new_attempts)
            .execute(pool)
            .await?;
            return Ok(Inserted::Again);
        }

        // Existing row is closed (e.g. rejected or review_withdrawn): suppress if the head is the
        // same; if a new head was pushed, reopen cleanly so `post_next` posts a fresh DM card with
        // a notification instead of silently editing a buried settled card.
        let prev_sha = existing_detail["headSha"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(existing_request.as_str());
        let next_sha = item.detail["headSha"].as_str().unwrap_or_default();
        if next_sha.is_empty() || next_sha == prev_sha {
            return Ok(Inserted::Again);
        }
        let recent: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT CASE WHEN message_ts IS NOT NULL THEN message_ts WHEN kind='message' AND detail ? 'sender' THEN 's:'||(detail->>'sender') WHEN kind='discovery_input' THEN 'd:'||target_id::text ELSE id::text END) \
             FROM chat_prompts WHERE install_id=$1 AND external_user_id=$2 AND kind NOT IN ('overflow','relink','test') AND NOT detail ?| array['quiet','follow'] AND created_at>now()-interval '1 hour'",
        )
        .bind(install)
        .bind(user)
        .fetch_one(pool)
        .await?;
        let capped = recent >= HOURLY;
        let mut detail = item.detail.clone();
        if capped {
            detail["quiet"] = json!(true);
        }
        sqlx::query(
            "UPDATE chat_prompts \
             SET state='open',conversation_id=NULL,message_ts=NULL,attempts=0,detail=$2,created_at=now(),updated_at=now() \
             WHERE id=$1 AND state<>'open'",
        )
        .bind(id)
        .bind(&detail)
        .execute(pool)
        .await?;
        if capped {
            touch_summary(pool, install, user, true).await?;
            return Ok(Inserted::Capped);
        }
        return Ok(Inserted::New);
    }

    // No existing row: insert within the hourly limit.
    let recent: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT CASE WHEN message_ts IS NOT NULL THEN message_ts WHEN kind='message' AND detail ? 'sender' THEN 's:'||(detail->>'sender') WHEN kind='discovery_input' THEN 'd:'||target_id::text ELSE id::text END) \
         FROM chat_prompts WHERE install_id=$1 AND external_user_id=$2 AND kind NOT IN ('overflow','relink','test') AND NOT detail ?| array['quiet','follow'] AND created_at>now()-interval '1 hour'",
    )
    .bind(install)
    .bind(user)
    .fetch_one(pool)
    .await?;
    let capped = recent >= HOURLY;
    let mut detail = item.detail.clone();
    if capped {
        detail["quiet"] = json!(true);
    }
    let added = sqlx::query(
        "INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,detail) \
         VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(install)
    .bind(user)
    .bind(item.kind)
    .bind(item.target)
    .bind(&item.request)
    .bind(&detail)
    .execute(pool)
    .await?
    .rows_affected();
    if capped {
        touch_summary(pool, install, user, true).await?;
        return Ok(Inserted::Capped);
    }
    Ok(if added == 1 {
        Inserted::New
    } else {
        Inserted::Again
    })
}

/// Ends each link whose connection ended, or whose member is no longer one, and records the
/// message about each link that ends soon ([`super::link::warn`]). A person whose link ended by
/// age, and who was not told before, gets one "link again" prompt, also on Home only. A link
/// that ended otherwise is told only to a person who gets direct messages, and one that ended
/// more than a day ago too. A person who is no longer a member is told nothing. The link's own
/// id is the prompt's target, so each lapse is told once.
pub(crate) async fn lapse(state: &AppState) -> AppResult<()> {
    let pool = &state.pool;
    let mut tx = pool.begin().await?;
    let over: Vec<(Uuid, bool)> = sqlx::query_as(&format!(
        "SELECT l.id,CASE WHEN c.revoked_at IS NULL AND c.token_hash IS NOT NULL AND c.expires_at<=now() \
           THEN (c.expires_at>now()-interval '1 day' OR ({REACHES} AND {SLACK_OPTED_IN})) AND NOT {} \
           ELSE {REACHES} AND {SLACK_OPTED_IN} END FROM chat_links l \
         JOIN chat_installs i ON i.id=l.install_id JOIN agent_connections c ON c.id=l.connection_id \
         WHERE l.revoked_at IS NULL AND i.revoked_at IS NULL \
         AND (c.revoked_at IS NOT NULL OR c.expires_at<=now() OR c.token_hash IS NULL \
           OR NOT authz_member_valid(i.org_id,l.actor_id))",
        *super::link::TOLD
    ))
    .fetch_all(&mut *tx)
    .await?;
    let links: Vec<Uuid> = over.iter().map(|(link, _)| *link).collect();
    let ended = super::link::end(&mut tx, &links, None).await?;
    for link in &ended {
        if link.reason != "suspended" && over.contains(&(link.id, true)) {
            sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id) VALUES($1,$2,$3,'relink',$4) ON CONFLICT DO NOTHING")
                .bind(Uuid::new_v4()).bind(link.install_id).bind(&link.external_user_id).bind(link.id)
                .execute(&mut *tx).await?;
        }
    }
    super::link::warn(&mut tx).await?;
    tx.commit().await?;
    super::link::watch(state, ended);
    Ok(())
}

/// "`lead` in Supabuild", with the link when there is one: a stack with no Studio origin
/// posts no empty link.
pub(crate) fn in_supabuild(lead: &str, link: &str) -> String {
    if link.is_empty() {
        format!("{lead} in {PRODUCT_NAME}.")
    } else {
        format!("{lead} in [{PRODUCT_NAME}]({link}).")
    }
}

/// `text` without the sentence that shows `link` raw (an event's "Open in Supabuild: <url>").
fn without_link(text: &str, link: &str) -> String {
    let Some(at) = text.find(link).filter(|_| !link.is_empty()) else {
        return text.to_owned();
    };
    let before = &text[..at];
    let start = before.rfind(['.', '?', '!', '”', '\n']).map_or(0, |i| {
        i + before[i..].chars().next().map_or(1, char::len_utf8)
    });
    let after = text[at + link.len()..].trim_start_matches('.');
    format!("{}{after}", &text[..start]).trim_end().to_owned()
}

/// The text of a prompt, with numbered options and how to answer.
pub(crate) fn text(detail: &Value, body: Option<&str>) -> String {
    let mut text = match (detail["from"].as_str(), body) {
        (Some(from), Some(body)) => format!("{from} sent you a message:\n{body}"),
        (Some(from), None) => format!("{from} sent you a message."),
        _ => without_link(
            detail["text"].as_str().unwrap_or_default(),
            detail["link"].as_str().unwrap_or_default(),
        ),
    };
    if text.chars().count() > TEXT_MAX {
        text = text.chars().take(TEXT_MAX).collect::<String>() + "…";
    }
    if detail["notice"] == true {
        let link = detail["link"].as_str().unwrap_or_default();
        return if link.is_empty() {
            text
        } else {
            format!("{text}\n[Open in {PRODUCT_NAME}]({link})")
        };
    }
    let options = detail["options"].as_array().cloned().unwrap_or_default();
    if detail["notify"] == true {
        return format!(
            "{text}\n{}",
            in_supabuild("Answer it", detail["link"].as_str().unwrap_or_default())
        );
    }
    // "Reply in this thread" means the chat thread, so it stays plain; only Supabuild links.
    let link = detail["link"].as_str().unwrap_or_default();
    // Buttons show the options, so the text says only how else to answer.
    if detail["buttons"] == true && !options.is_empty() {
        let reply = match (detail["decide"] == true, detail["freeform"] == true) {
            (true, _) => "Or reply in this thread with accept or reject and a reason.",
            (false, true) => "Or reply in this thread with your own answer.",
            (false, false) => "",
        };
        let open = if link.is_empty() {
            String::new()
        } else {
            format!("[{}]({link})", super::surface::label("openInStudio"))
        };
        return format!("{text}\n{}", [reply, open.as_str()].join(" ").trim());
    }
    for (n, option) in options.iter().enumerate() {
        text.push_str(&format!(
            "\n{}. {}",
            n + 1,
            option["label"].as_str().unwrap_or_default()
        ));
    }
    let reply = match (options.is_empty(), detail["freeform"] == true) {
        _ if detail["decide"] == true => {
            "Reply in this thread with accept or reject and your reason"
        }
        (true, false) => return format!("{text}\n{}", in_supabuild("Decide this", link)),
        (false, false) => "Reply in this thread with the number of your choice",
        (false, true) => "Reply in this thread with a number or your own answer",
        (true, true) => "Reply in this thread to answer",
    };
    if link.is_empty() {
        format!("{text}\n{reply}.")
    } else {
        format!("{text}\n{reply}, or [open it in {PRODUCT_NAME}]({link}).")
    }
}

/// One prompt row as the worker and the reply path read it.
#[derive(Debug)]
pub(crate) struct Prompt {
    pub id: Uuid,
    pub install: Uuid,
    pub user: String,
    pub kind: String,
    pub target: Uuid,
    pub request: String,
    pub detail: Value,
    pub state: String,
}

const PROMPT: &str = "id,install_id,external_user_id,kind,target_id,request_id,detail,state";

fn prompt(row: &sqlx::postgres::PgRow) -> Prompt {
    Prompt {
        id: row.get("id"),
        install: row.get("install_id"),
        user: row.get("external_user_id"),
        kind: row.get("kind"),
        target: row.get("target_id"),
        request: row.get("request_id"),
        detail: row.get("detail"),
        state: row.get("state"),
    }
}

/// A sender's teammate messages are one card: it posts once this long passes with no new
/// message from them, and never later than [`BURST_MAX_SECONDS`] after the first.
const BURST_QUIET_SECONDS: i32 = 45;
const BURST_MAX_SECONDS: i32 = 120;
/// Message cards wait while the member's own ask in their DM runs, at most this long, so its
/// answer is not buried.
const ASK_HOLD_SECONDS: i32 = 180;

/// When an unposted teammate message row `p` is due. Only the oldest unposted row of a sender
/// is ever picked, and [`post_messages`] takes the rest with it. A row [`show_here`] asked
/// for skips the quiet window; a later follow-up after an earlier open card still uses the
/// quiet window so rapid follow-up bursts group into one fresh top-level card. Questions and
/// decisions are never held.
static MESSAGE_DUE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let same = "q.install_id=p.install_id AND q.external_user_id=p.external_user_id AND q.kind='message' AND q.state='open' AND q.detail->>'sender'=p.detail->>'sender'";
    format!(
        "(p.kind<>'message' OR (\
         NOT EXISTS(SELECT 1 FROM chat_asks a JOIN chat_links l ON l.id=a.link_id WHERE a.install_id=p.install_id AND l.external_user_id=p.external_user_id AND a.conversation_id LIKE 'D%' AND a.state IN ('working','posting') AND a.stopped_at IS NULL AND a.started_at>now()-make_interval(secs=>{ASK_HOLD_SECONDS})) \
         AND (p.detail->>'sender' IS NULL OR (\
           NOT EXISTS(SELECT 1 FROM chat_prompts q WHERE {same} AND q.message_ts IS NULL AND NOT q.detail ? 'quiet' AND q.created_at<p.created_at) \
           AND (p.detail ? 'now' OR p.created_at<=now()-make_interval(secs=>{BURST_MAX_SECONDS}) \
             OR NOT EXISTS(SELECT 1 FROM chat_prompts q WHERE {same} AND q.message_ts IS NULL AND NOT q.detail ? 'quiet' AND q.created_at>now()-make_interval(secs=>{BURST_QUIET_SECONDS})))))))"
    )
});

/// How often [`post_next`] runs stale-row cleanup `UPDATE chat_prompts` queries.
const CLEANUP_CADENCE_SECS: u64 = 60;

/// Returns `true` at most once per [`CLEANUP_CADENCE_SECS`] (and always on the first call) so
/// idle pods do not run stale-row cleanup `UPDATE chat_prompts` queries on every poll tick.
fn should_run_cleanup() -> bool {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    // 0 means cleanup has never run yet; stored values are `elapsed_secs + 1`.
    static LAST_RUN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let now = START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs()
        + 1;
    let last = LAST_RUN.load(std::sync::atomic::Ordering::Relaxed);
    if last != 0 && now.saturating_sub(last) < CLEANUP_CADENCE_SECS {
        return false;
    }
    LAST_RUN
        .compare_exchange(
            last,
            now,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        )
        .is_ok()
}

/// Posts the next prompt that has no message yet. Returns whether there was one.
pub(crate) async fn post_next(state: &AppState) -> AppResult<bool> {
    if should_run_cleanup() {
        // A prompt whose posts keep failing ends, so it is not tried for ever. A sender's messages
        // end with it: they were tried with it. An incident notice is tried until it is too old to
        // matter: it may hold incidents nobody was told about.
        sqlx::query("UPDATE chat_prompts q SET state='closed',updated_at=now() FROM chat_prompts p WHERE p.state='open' AND p.message_ts IS NULL AND p.attempts>=$1 AND (NOT p.detail ? 'incidents' OR p.created_at<now()-make_interval(days=>$2)) AND (p.kind='relink' OR NOT p.detail ?| array['quiet','summary']) AND q.state='open' AND q.message_ts IS NULL AND (q.kind='relink' OR NOT q.detail ? 'quiet') AND (q.id=p.id OR (p.kind='message' AND q.kind='message' AND q.install_id=p.install_id AND q.external_user_id=p.external_user_id AND q.detail->>'sender'=p.detail->>'sender'))")
            .bind(MAX_POSTS).bind(super::incident_notice::KEEP_DAYS).execute(&state.pool).await?;
        // Close any queued proposal or document-review DMs once their shared Alignment Channel card
        // has been posted.
        sqlx::query(
            "UPDATE chat_prompts p SET state='closed',updated_at=now() \
             WHERE p.state='open' AND p.message_ts IS NULL AND p.kind IN ('proposal','review') \
               AND EXISTS(SELECT 1 FROM slack_alignment_cards a \
                          WHERE a.install_id=p.install_id AND a.document_id=p.target_id \
                            AND a.state='open' AND a.message_ts IS NOT NULL)",
        )
        .execute(&state.pool)
        .await?;
    }
    let Some(row) = sqlx::query(&format!(
        "UPDATE chat_prompts SET attempts=attempts+CASE WHEN due.covered THEN 0 ELSE 1 END, \
         state=CASE WHEN due.covered THEN 'closed' ELSE state END,updated_at=now() \
         FROM (SELECT p.id AS candidate, p.kind IN ('proposal','review') AND EXISTS( \
             SELECT 1 FROM slack_alignment_cards a WHERE a.install_id=p.install_id AND a.document_id=p.target_id \
               AND a.state='open' AND a.message_ts IS NOT NULL) AS covered \
         FROM chat_prompts p WHERE state='open' AND message_ts IS NULL AND (p.kind='relink' OR NOT detail ?| array['quiet','summary']) AND (detail->>'hold' IS NULL OR created_at<=now()-make_interval(mins=>{HOLD_MINUTES})) AND (p.kind<>'review' OR updated_at<=now()) AND (attempts=0 OR updated_at<now()-make_interval(mins=>LEAST(attempts,{MAX_POSTS})*3)) AND (p.kind NOT IN ('proposal','review') OR NOT EXISTS(SELECT 1 FROM slack_alignment_cards a WHERE a.install_id=p.install_id AND a.document_id=p.target_id AND a.state='open' AND a.message_ts IS NULL)) AND (p.kind<>'discovery_input' OR NOT EXISTS(SELECT 1 FROM chat_prompts q WHERE q.install_id=p.install_id AND q.external_user_id=p.external_user_id AND q.kind='discovery_input' AND q.target_id=p.target_id AND q.state='open' AND q.message_ts IS NULL AND NOT q.detail ? 'quiet' AND (q.created_at, q.id) < (p.created_at, p.id))) AND {} ORDER BY created_at FOR UPDATE SKIP LOCKED LIMIT 1) due WHERE id=due.candidate RETURNING {PROMPT},updated_at",
        *MESSAGE_DUE
    ))
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(false);
    };
    let prompt = prompt(&row);
    // An alignment card can go live between periodic cleanup passes.
    // Close the queued DM without sending or charging an attempt.
    if prompt.state == "closed" {
        return Ok(false);
    }
    if let Err(error) = post(state, &prompt, Some(row.get("updated_at"))).await {
        tracing::warn!(prompt = %prompt.id, %error, "chat prompt not posted; tried again later");
    }
    Ok(true)
}

/// The member's link while they left prompts on: (link, connection). Cards already sent are
/// still edited and closed through it on Home only; a new one needs [`post_link`].
async fn live_link(
    pool: &sqlx::PgPool,
    install: Uuid,
    user: &str,
) -> AppResult<Option<(Uuid, Uuid)>> {
    Ok(sqlx::query_as(&format!("SELECT l.id,l.connection_id FROM chat_links l JOIN chat_installs i ON i.id=l.install_id WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.revoked_at IS NULL AND {REACHES}"))
        .bind(install).bind(user).fetch_optional(pool).await?)
}

/// The connection a new direct message to this chat user reads with, while they get any.
async fn post_link(pool: &sqlx::PgPool, install: Uuid, user: &str) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar(&format!("SELECT l.connection_id FROM chat_links l JOIN chat_installs i ON i.id=l.install_id WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.revoked_at IS NULL AND {REACHES} AND {SLACK_OPTED_IN}"))
        .bind(install).bind(user).fetch_optional(pool).await?)
}

async fn close(pool: &sqlx::PgPool, id: Uuid, to: &str) -> AppResult<bool> {
    Ok(sqlx::query(
        "UPDATE chat_prompts SET state=$2,updated_at=now() WHERE id=$1 AND state='open'",
    )
    .bind(id)
    .bind(to)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

async fn post(
    state: &AppState,
    prompt: &Prompt,
    claimed: Option<chrono::DateTime<chrono::Utc>>,
) -> AppResult<()> {
    let Some(install) = install(state, prompt.install).await? else {
        close(&state.pool, prompt.id, "closed").await?;
        return Ok(());
    };
    if prompt.kind == "relink" {
        return post_relink(state, &install, prompt).await;
    }
    let origin = state.config.origin().trim_end_matches('/').to_owned();
    let mut card = None;
    // Where a card's button opens: the item's own link, or Supabuild itself.
    let mut link = prompt.detail["link"]
        .as_str()
        .filter(|link| !link.is_empty())
        .unwrap_or(&origin)
        .to_owned();
    let (text, section, buttons) = {
        // The setting or the opt-out may have changed since the sweep recorded the prompt. A
        // test was asked for, so it also goes out on Home only.
        let connection = if matches!(prompt.kind.as_str(), "review" | "test") {
            None
        } else if let Some(connection) = post_link(&state.pool, install.id, &prompt.user).await? {
            Some(connection)
        } else {
            close(&state.pool, prompt.id, "closed").await?;
            return Ok(());
        };
        if prompt.kind == "notice"
            && !super::incident_notice::still_told(
                &state.pool,
                install.id,
                &prompt.user,
                prompt.target,
                &prompt.detail,
            )
            .await?
        {
            close(&state.pool, prompt.id, "closed").await?;
            return Ok(());
        }
        if prompt.kind == "overflow" {
            let text = in_supabuild("More items wait for you. Open them", &origin);
            (text.clone(), text, Vec::new())
        } else if prompt.kind == "message"
            && install.app_version >= super::slack::MANIFEST_VERSION_ACTIONS
        {
            return post_messages(
                state,
                &install,
                prompt,
                connection.expect("message link"),
                &origin,
            )
            .await;
        } else if prompt.kind == "discovery_input"
            && install.app_version >= super::slack::MANIFEST_VERSION_ACTIONS
            && prompt.detail["notify"] != true
            && post_discovery_set(state, &install, prompt, &origin).await?
        {
            return Ok(());
        } else {
            let body = if prompt.kind == "message" {
                match message_read(state, connection.expect("message link"), prompt.target).await? {
                    Some(read) => {
                        card = Some(message_card(&prompt.detail, &read));
                        link = message_link(&origin, &read);
                        Some(message_body(read["body"].as_str().unwrap_or_default()))
                    }
                    // Answered elsewhere, or no longer readable: nothing to ask.
                    None => {
                        close(&state.pool, prompt.id, "closed").await?;
                        return Ok(());
                    }
                }
            } else {
                card = prompt.detail.get("card").filter(|c| c.is_object()).cloned();
                None
            };
            let options = prompt.detail["options"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            // No blocks when Slack cannot show them (too many options): the text keeps its numbers.
            let fits = !super::slack::prompt_blocks("", prompt.id, &options).is_empty();
            let actions = install.app_version >= super::slack::MANIFEST_VERSION_ACTIONS;
            // A card needs buttons that work: an older app, or options Slack cannot show, gets
            // the text.
            card = card.filter(|_| actions && (options.is_empty() || fits));
            let buttons = if actions && fits { options } else { Vec::new() };
            let mut shown = prompt.detail.clone();
            shown["buttons"] = json!(!buttons.is_empty());
            (
                match &card {
                    Some(card) => card_text(card),
                    None => text(&prompt.detail, body.as_deref()),
                },
                text(&shown, body.as_deref()),
                buttons,
            )
        }
    };
    if prompt.kind == "review" {
        match (review_delivery(state, prompt).await, claimed) {
            (Ok(Some(true)), _) => {}
            (Ok(Some(false)), _) => return Ok(()),
            (pending, Some(claimed)) => {
                sqlx::query("UPDATE chat_prompts SET attempts=GREATEST(attempts-1,0),updated_at=now()+interval '3 minutes' WHERE id=$1 AND state='open' AND message_ts IS NULL AND updated_at=$2")
                    .bind(prompt.id).bind(claimed).execute(&state.pool).await?;
                return pending.map(|_| ());
            }
            (pending, None) => return pending.map(|_| ()),
        }
    }
    let (conversation, ts) = install
        .provider
        .post_prompt(
            &install,
            &prompt.user,
            None,
            &text,
            &section,
            prompt.id,
            &buttons,
            card.as_ref().map(|card| (card, link.as_str())),
        )
        .await?;
    // A card keeps the link its button opens, so its outcome can link there too: a teammate's
    // message has no link of its own until it is read here. Reset `attempts` so a dirty in-place
    // refresh does not inherit post retry backoff. An incident notice keeps the row's own link
    // and saves how many incidents this message shows: one that joined since is still due.
    sqlx::query(
        "UPDATE chat_prompts SET conversation_id=$2,message_ts=$3,attempts=0,updated_at=now(), \
           detail=detail||CASE WHEN $5::bigint IS NULL THEN $4 \
             ELSE jsonb_build_object('count',$5::bigint,'postedAt',now()) END \
         WHERE id=$1",
    )
    .bind(prompt.id)
    .bind(conversation)
    .bind(ts)
    .bind(posted_link(card.is_some(), &link))
    .bind(super::incident_notice::held(&prompt.detail))
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// Posts a message about the end of a link, once, and closes its row: a reply under it is a new
/// message, not an answer. An earlier try may have reached Slack before its answer was saved, so
/// a later one looks for that message first.
async fn post_relink(state: &AppState, install: &Install, prompt: &Prompt) -> AppResult<()> {
    use super::slack::api;
    let id = prompt.id.to_string();
    let tried: bool = sqlx::query_scalar("SELECT attempts>1 FROM chat_prompts WHERE id=$1")
        .bind(prompt.id)
        .fetch_one(&state.pool)
        .await?;
    let mut posted = None;
    if tried {
        let to = json!({"users": &prompt.user});
        let opened = api::call(&install.token, "conversations.open", to).await?;
        let dm = opened["channel"]["id"].as_str().unwrap_or_default();
        posted = api::find_alignment_card_in_history(&install.token, dm, &id)
            .await?
            .map(|ts| (dm.to_owned(), ts));
    }
    let (conversation, ts) = match posted {
        Some(posted) => posted,
        None => {
            let Some((text, buttons)) = super::link::ending(state, install, prompt).await? else {
                close(&state.pool, prompt.id, "closed").await?;
                return Ok(());
            };
            let blocks = super::slack::prompt_blocks(&text, prompt.id, &buttons);
            let metadata =
                json!({"event_type": "hamster_link_ending", "event_payload": {"card_id": id}});
            api::post_blocks_with_metadata(
                &install.token,
                &prompt.user,
                None,
                &text,
                blocks,
                metadata,
            )
            .await?
        }
    };
    sqlx::query("UPDATE chat_prompts SET conversation_id=$2,message_ts=$3,state='closed',attempts=0,updated_at=now() WHERE id=$1")
        .bind(prompt.id)
        .bind(conversation)
        .bind(ts)
        .execute(&state.pool)
        .await?;
    Ok(())
}

const REVIEWS_UNAVAILABLE: &str = "Some reviews couldn’t be checked. Try Pending again later.";

#[derive(Default)]
struct ReadableReviews {
    projects: std::collections::BTreeMap<Uuid, Uuid>,
    incomplete: bool,
}

#[derive(Default)]
struct ReviewCandidates {
    projects: Vec<(Uuid, Uuid, Uuid, Vec<Uuid>)>,
    incomplete: bool,
}

async fn readable_reviews(
    state: &AppState,
    install: Uuid,
    member: Uuid,
    targets: &[Uuid],
    allow_partial: bool,
) -> AppResult<ReadableReviews> {
    let candidates = stage_reviews(state, install, member, targets, allow_partial).await?;
    finish_reviews(state, member, candidates, allow_partial).await
}

async fn stage_reviews(
    state: &AppState,
    install: Uuid,
    member: Uuid,
    targets: &[Uuid],
    allow_partial: bool,
) -> AppResult<ReviewCandidates> {
    let mut staged = ReviewCandidates::default();
    if targets.is_empty() {
        return Ok(staged);
    }
    let projects: Vec<(Uuid, Uuid, Vec<Uuid>)> = sqlx::query_as(
        "WITH candidate AS (
           SELECT target.id, i.org_id, CASE WHEN r.id IS NOT NULL THEN
             CASE WHEN r.org_id=i.org_id AND r.kind='document' AND r.data->>'format'='okf' THEN r.project_id END
           ELSE share.project_id END AS project_id
           FROM unnest($2::uuid[]) AS target(id)
           CROSS JOIN chat_installs i
           LEFT JOIN resources r ON r.id=target.id
           LEFT JOIN LATERAL (
             SELECT (array_agg(DISTINCT a.project_id))[1] AS project_id
             FROM thread_activity a
             WHERE a.org_id=i.org_id AND a.kind='review_requested' AND a.subject_kind='document'
               AND a.subject_id=target.id::text AND $3=ANY(a.addressed) AND a.project_id IS NOT NULL
             HAVING count(DISTINCT a.project_id)=1
           ) share ON r.id IS NULL
           WHERE i.id=$1 AND i.revoked_at IS NULL
         ) SELECT candidate.org_id, candidate.project_id, array_agg(DISTINCT candidate.id)
         FROM candidate JOIN projects p ON p.id=candidate.project_id AND p.org_id=candidate.org_id
         GROUP BY candidate.org_id, candidate.project_id"
    ).bind(install).bind(targets).bind(member).fetch_all(&state.pool).await?;
    for (org, project, ids) in projects {
        match crate::knowledge_files::published_readable_candidates(
            state, org, project, member, ids,
        )
        .await
        {
            Ok(Some((revision, ids))) if !ids.is_empty() => {
                staged.projects.push((org, project, revision, ids))
            }
            Ok(Some(_)) => {}
            Ok(None) => staged.incomplete = true,
            Err(error) if allow_partial => {
                tracing::warn!(%project, %error, "pending review project visibility check failed");
                staged.incomplete = true;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(staged)
}

async fn finish_reviews(
    state: &AppState,
    member: Uuid,
    staged: ReviewCandidates,
    allow_partial: bool,
) -> AppResult<ReadableReviews> {
    let mut readable = ReadableReviews {
        incomplete: staged.incomplete,
        ..Default::default()
    };
    for (org, project, revision, ids) in staged.projects {
        let checked = async {
            let visible =
                crate::knowledge_files::readable_by_all(state, org, project, &[member], ids)
                    .await?;
            if crate::knowledge_files::head(state, project).await? != Some(revision) {
                return Ok(None);
            }
            Ok(Some(visible))
        }
        .await;
        match checked {
            Ok(Some(visible)) => readable
                .projects
                .extend(visible.into_iter().map(|id| (id, project))),
            Ok(None) => readable.incomplete = true,
            Err(error) if allow_partial => {
                tracing::warn!(%project, %error, "pending review project visibility recheck failed");
                readable.incomplete = true;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(readable)
}

#[derive(sqlx::FromRow, PartialEq, Eq)]
struct ReviewLink {
    link: Uuid,
    connection: Uuid,
    member: Uuid,
    org: Uuid,
    owns: bool,
    enabled: bool,
}

async fn review_dm_link(
    pool: &sqlx::PgPool,
    install: Uuid,
    user: &str,
    member: Uuid,
) -> AppResult<Option<(Uuid, Uuid)>> {
    Ok(sqlx::query_as(&format!("SELECT l.id,l.connection_id FROM chat_links l JOIN chat_installs i ON i.id=l.install_id \
        WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.actor_id=$3 AND l.revoked_at IS NULL AND {REACHES} AND {SLACK_OPTED_IN}"))
        .bind(install).bind(user).bind(member).fetch_optional(pool).await?)
}

async fn review_link(
    pool: &sqlx::PgPool,
    id: Uuid,
    pending: bool,
) -> AppResult<Option<ReviewLink>> {
    let recipient = REVIEW_RECIPIENT.replace("$3", "l.actor_id");
    let opted_in = SLACK_OPTED_IN.replace("i.org_id", "install.org_id");
    Ok(sqlx::query_as(&format!(
        "SELECT l.id AS link,l.connection_id AS connection,l.actor_id AS member,install.org_id AS org, \
         {recipient} AS owns,(l.dm_prompts AND {opted_in}) AS enabled FROM chat_prompts p \
         JOIN chat_links l ON l.install_id=p.install_id AND l.external_user_id=p.external_user_id AND l.revoked_at IS NULL \
         JOIN chat_installs install ON install.id=p.install_id \
         JOIN agent_connections connection ON connection.id=l.connection_id AND connection.actor_id=l.actor_id AND connection.org_id=install.org_id \
         WHERE p.id=$1 AND p.kind='review' AND (NOT $2 OR (p.state='open' AND p.message_ts IS NULL)) AND install.revoked_at IS NULL"
    )).bind(id).bind(pending).fetch_optional(pool).await?)
}

async fn review_connection(state: &AppState, connection: Uuid) -> AppResult<bool> {
    match agent_access::recheck_member(state, connection).await {
        Ok(_) => Ok(true),
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn review_delivery(state: &AppState, prompt: &Prompt) -> AppResult<Option<bool>> {
    let pool = &state.pool;
    if let Some(link) = review_link(pool, prompt.id, true)
        .await?
        .filter(|link| link.owns)
    {
        if !link.enabled {
            if agent_access::connection_matches(state, link.connection, link.member, link.org)
                .await?
                && review_link(pool, prompt.id, true).await?.as_ref() == Some(&link)
            {
                close(pool, prompt.id, "closed").await?;
                return Ok(Some(false));
            }
        } else {
            let allowed = automatic_review(state, prompt, &link, true).await?;
            if allowed != Some(false) {
                return Ok(allowed);
            }
        }
    }
    sqlx::query("UPDATE chat_prompts SET detail=(detail-'now')||'{\"quiet\":true}',attempts=0,updated_at=now() WHERE id=$1 AND state='open' AND message_ts IS NULL")
        .bind(prompt.id).execute(pool).await?;
    Ok(Some(false))
}

async fn review_outcome_allowed(state: &AppState, prompt: &Prompt) -> AppResult<Option<bool>> {
    let pool = &state.pool;
    let link = review_link(pool, prompt.id, false).await?;
    let Some(owner) = link.as_ref().filter(|owner| owner.owns && owner.enabled) else {
        return Ok(Some(false));
    };
    automatic_review(state, prompt, owner, false).await
}

async fn automatic_review(
    state: &AppState,
    prompt: &Prompt,
    owner: &ReviewLink,
    pending: bool,
) -> AppResult<Option<bool>> {
    let staged =
        stage_reviews(state, prompt.install, owner.member, &[prompt.target], false).await?;
    if !review_connection(state, owner.connection).await? {
        return Ok(Some(false));
    }
    let readable = finish_reviews(state, owner.member, staged, false).await?;
    if !agent_access::connection_matches(state, owner.connection, owner.member, owner.org).await?
        || review_link(&state.pool, prompt.id, pending).await?.as_ref() != Some(owner)
    {
        return Ok(Some(false));
    }
    Ok((!readable.incomplete).then(|| readable.projects.contains_key(&prompt.target)))
}

/// What a posted prompt adds to its row: the link its card opens, when it has a card.
fn posted_link(card: bool, link: &str) -> Value {
    if card && !link.is_empty() {
        json!({"link": link})
    } else {
        json!({})
    }
}

/// The summary's button value that posts what waits as cards ([`show_here`]).
const SHOW: &str = "show";

fn pending_reviews(result: AppResult<ReadableReviews>) -> ReadableReviews {
    result.unwrap_or_else(|error| {
        tracing::warn!(%error, "pending review visibility check failed");
        ReadableReviews {
            incomplete: true,
            ..Default::default()
        }
    })
}

async fn show_here_reviews(
    state: &AppState,
    grant: &Grant,
    summary: &Prompt,
) -> AppResult<ReadableReviews> {
    let targets: Vec<Uuid> = if review_dm_link(
        &state.pool,
        summary.install,
        &summary.user,
        grant.actor_id,
    )
    .await?
    .is_some()
    {
        sqlx::query_scalar(&format!(
        "SELECT DISTINCT p.target_id FROM chat_prompts p WHERE p.install_id=$1 AND p.external_user_id=$2 \
         AND p.kind='review' AND p.state='open' AND p.message_ts IS NULL AND p.detail ? 'quiet' AND {REVIEW_RECIPIENT}"
    )).bind(summary.install).bind(&summary.user).bind(grant.actor_id).fetch_all(&state.pool).await?
    } else {
        Vec::new()
    };
    readable_reviews(state, summary.install, grant.actor_id, &targets, true).await
}

/// "Show them here" on the summary: what it counts only in Supabuild gets a card in the DM.
/// Items past the hourly limit lose `quiet`; messages that waited before the link get a row,
/// read as the member (`grant`). Both skip the quiet window but keep one card per sender.
/// Returns how many items will post.
pub(crate) async fn show_here(
    state: &AppState,
    grant: &Grant,
    summary: &Prompt,
) -> AppResult<(u64, bool)> {
    let readable = pending_reviews(show_here_reviews(state, grant, summary).await);
    let visible: Vec<Uuid> = readable.projects.into_keys().collect();
    let mut added = sqlx::query(&format!(
        "UPDATE chat_prompts p SET detail=(p.detail-'quiet')||'{{\"now\":true}}',attempts=0,updated_at=now() \
         WHERE p.install_id=$1 AND p.external_user_id=$2 AND p.state='open' AND p.message_ts IS NULL \
         AND p.detail ? 'quiet' AND p.kind<>'relink' AND (p.kind<>'review' OR ({REVIEW_RECIPIENT} AND p.target_id=ANY($4)))"
    ))
    .bind(summary.install).bind(&summary.user).bind(grant.actor_id).bind(&visible)
    .execute(&state.pool).await?.rows_affected();
    let read = worker::run(
        state,
        grant,
        "messages.list",
        json!({"state": "pending", "limit": 50}),
    )
    .await?;
    for message in read["messages"].as_array().into_iter().flatten() {
        let Some(id) = uuid(&message["messageId"]) else {
            continue;
        };
        let from = message["from"]["name"].as_str().unwrap_or("A teammate");
        let mut detail =
            json!({"from": from, "link": "", "options": [], "freeform": true, "now": true});
        if let Some(sender) = message["from"]["memberId"].as_str() {
            detail["sender"] = json!(sender);
        }
        added += sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,request_id,detail) VALUES($1,$2,$3,'message',$4,'',$5) ON CONFLICT DO NOTHING")
            .bind(Uuid::new_v4()).bind(summary.install).bind(&summary.user).bind(id).bind(&detail)
            .execute(&state.pool).await?.rows_affected();
    }
    Ok((added, readable.incomplete))
}

/// Shows the next settled prompt's outcome on its own message: the answer, who gave it and when,
/// with its buttons gone. Returns whether a prompt was shown. Only persists `detail["shown"]`
/// after `chat.update` succeeds so transient Slack failures retry instead of stranding a card.
pub(crate) async fn show_next(state: &AppState) -> AppResult<bool> {
    // A plain-text prompt asked in someone's own chat thread has no card to update; a set card
    // posted in a channel thread records its own `cardTs` and can be updated in place.
    let Some(row) = sqlx::query(&format!(
        "SELECT {PROMPT},conversation_id,message_ts FROM chat_prompts \
         WHERE detail ? 'outcome' AND NOT detail ? 'shown' \
           AND message_ts IS NOT NULL AND conversation_id IS NOT NULL \
           AND (kind<>'review' OR updated_at<=now()) \
           AND (NOT detail @> '{{\"inThread\":true}}' OR detail ? 'cardTs') \
         ORDER BY updated_at LIMIT 1"
    ))
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(false);
    };
    let prompt = prompt(&row);
    let (conversation, ts): (String, String) = (row.get("conversation_id"), row.get("message_ts"));
    let Some(install) = install(state, prompt.install).await? else {
        sqlx::query("UPDATE chat_prompts SET detail=detail||'{\"shown\":true}'::jsonb WHERE id=$1")
            .bind(prompt.id)
            .execute(&state.pool)
            .await?;
        return Ok(true);
    };
    let shown = render_outcome(state, &install, &prompt, &conversation, &ts).await?;
    if !shown {
        sqlx::query("UPDATE chat_prompts SET updated_at=GREATEST(updated_at,now()) WHERE id=$1")
            .bind(prompt.id)
            .execute(&state.pool)
            .await?;
    }
    Ok(shown)
}

/// Refreshes the next open posted approval or proposal card whose change was updated (`detail.dirty = true`),
/// or incident notice that holds more incidents than its message shows (`detail.count`), by editing
/// the existing Slack DM message in place instead of posting a duplicate card.
/// Returns whether there was one.
pub(crate) async fn refresh_next(state: &AppState) -> AppResult<bool> {
    let Some(row) = sqlx::query(&format!(
        "UPDATE chat_prompts SET detail=detail-'dirty',attempts=attempts+1,updated_at=now() \
         WHERE id=(SELECT id FROM chat_prompts \
           WHERE state='open' AND ((kind IN ('approval','proposal') AND detail @> '{{\"dirty\":true}}') \
               OR (kind='notice' AND jsonb_array_length(detail->'incidents')>COALESCE((detail->>'count')::bigint,1))) \
             AND message_ts IS NOT NULL AND conversation_id IS NOT NULL \
             AND (attempts<$1 OR (detail ? 'incidents' AND created_at>now()-make_interval(days=>$2))) \
             AND (attempts=0 OR updated_at<now()-make_interval(mins=>LEAST(attempts,$1))) \
           ORDER BY updated_at FOR UPDATE SKIP LOCKED LIMIT 1) \
         RETURNING {PROMPT},conversation_id,message_ts,attempts"
    ))
    .bind(MAX_POSTS)
    .bind(super::incident_notice::KEEP_DAYS)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(false);
    };
    let prompt = prompt(&row);
    let (conversation, ts, attempts): (String, String, i32) = (
        row.get("conversation_id"),
        row.get("message_ts"),
        row.get("attempts"),
    );
    let Some(install) = install(state, prompt.install).await? else {
        return Ok(true);
    };
    let origin = state.config.origin().trim_end_matches('/').to_owned();
    let link = prompt.detail["link"]
        .as_str()
        .filter(|l| !l.is_empty())
        .unwrap_or(&origin);
    let options = prompt_options(&prompt.detail);
    let fits = !super::slack::prompt_blocks("", prompt.id, options).is_empty();
    let actions = install.app_version >= super::slack::MANIFEST_VERSION_ACTIONS;
    let card = prompt
        .detail
        .get("card")
        .filter(|c| c.is_object() && actions && (options.is_empty() || fits));
    let buttons: &[Value] = if actions && fits { options } else { &[] };
    let mut shown = prompt.detail.clone();
    shown["buttons"] = json!(!buttons.is_empty());
    let fallback = match card {
        Some(card) => card_text(card),
        None => text(&prompt.detail, None),
    };
    let section = text(&shown, None);
    let told = match prompt.kind.as_str() {
        "notice" => {
            super::incident_notice::still_told(
                &state.pool,
                install.id,
                &prompt.user,
                prompt.target,
                &prompt.detail,
            )
            .await
        }
        _ => Ok(true),
    };
    let edited = match told {
        // They may no longer read it: the message stays as it was when they could.
        Ok(false) => close(&state.pool, prompt.id, "closed").await,
        Ok(true) => {
            install
                .provider
                .restore_prompt(
                    &install,
                    &conversation,
                    &ts,
                    &fallback,
                    &section,
                    prompt.id,
                    buttons,
                    card.map(|c| (c, link)),
                )
                .await
        }
        Err(error) => Err(error),
    };
    if let Some(shown) = super::incident_notice::held(&prompt.detail)
        && let Ok(shows) = edited
    {
        // Only what Slack confirmed counts as shown. A message it will not edit any more (deleted,
        // or too old) is posted again with every incident.
        sqlx::query(
            "UPDATE chat_prompts SET attempts=0,updated_at=now(), \
               detail=CASE WHEN $2 THEN detail||jsonb_build_object('count',$3::bigint) ELSE detail-'count'-'postedAt' END, \
               message_ts=CASE WHEN $2 THEN message_ts END,conversation_id=CASE WHEN $2 THEN conversation_id END \
             WHERE id=$1 AND state='open'",
        )
        .bind(prompt.id)
        .bind(shows)
        .bind(shown)
        .execute(&state.pool)
        .await?;
    } else if let Err(error) = edited {
        tracing::warn!(prompt = %prompt.id, %error, "chat card refresh failed");
        if attempts < MAX_POSTS && super::incident_notice::held(&prompt.detail).is_none() {
            let _ = sqlx::query(
                "UPDATE chat_prompts SET detail=detail||'{\"dirty\":true}'::jsonb,updated_at=now() WHERE id=$1 AND state='open'",
            )
            .bind(prompt.id)
            .execute(&state.pool)
            .await;
        }
    }
    Ok(true)
}

/// Immediately updates a specific settled prompt's Slack message without waiting for Step 6
/// (`show_next`). Returns `true` if the prompt was settled and its card update succeeded (or was
/// deferred to remaining open rows on a grouped message card). Leaves `detail["shown"]` unset on
/// `chat.update` failure so `show_next` retries and reconciles the card.
pub(crate) async fn show_prompt_outcome(
    state: &AppState,
    install: &Install,
    id: Uuid,
) -> AppResult<bool> {
    let Some(row) = sqlx::query(&format!(
        "SELECT {PROMPT},conversation_id,message_ts FROM chat_prompts \
         WHERE id=$1 AND detail ? 'outcome' AND NOT detail ? 'shown' \
           AND message_ts IS NOT NULL AND conversation_id IS NOT NULL \
           AND (kind<>'review' OR updated_at<=now()) \
           AND (NOT detail @> '{{\"inThread\":true}}' OR detail ? 'cardTs') \
           AND (kind <> 'message' OR NOT EXISTS ( \
             SELECT 1 FROM chat_prompts s \
             WHERE s.install_id=chat_prompts.install_id \
               AND s.conversation_id=chat_prompts.conversation_id \
               AND s.message_ts=chat_prompts.message_ts \
               AND s.kind='message' \
               AND s.external_user_id=chat_prompts.external_user_id \
               AND s.state='open' \
           ))"
    ))
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(false);
    };
    let prompt = prompt(&row);
    let (conversation, ts): (String, String) = (row.get("conversation_id"), row.get("message_ts"));
    render_outcome(state, install, &prompt, &conversation, &ts).await
}

/// Rebuilds a settled teammate message card in memory by re-reading every message on the card
/// under the member's current grant (`message_get`), so private message bodies are never stored
/// in `chat_prompts.detail`. Returns `None` when the link/grant is gone or no message is readable,
/// so the caller falls back to `lead()`.
async fn outcome_message_card(
    state: &AppState,
    install: &Install,
    prompt: &Prompt,
    conversation: &str,
    ts: &str,
) -> Option<(Value, String)> {
    let (_, connection) = match live_link(&state.pool, install.id, &prompt.user).await {
        Ok(Some(link)) => link,
        Ok(None) => return None,
        Err(error) => {
            tracing::debug!(prompt = %prompt.id, %error, "live link lookup failed for message outcome");
            return None;
        }
    };
    let mut targets: Vec<Uuid> = match sqlx::query_scalar(
        "SELECT target_id FROM chat_prompts \
         WHERE install_id=$1 AND conversation_id=$2 AND message_ts=$3 AND kind='message' AND external_user_id=$4 \
         ORDER BY created_at",
    )
    .bind(prompt.install)
    .bind(conversation)
    .bind(ts)
    .bind(&prompt.user)
    .fetch_all(&state.pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            tracing::debug!(prompt = %prompt.id, %error, "message card targets lookup failed");
            return None;
        }
    };
    if targets.is_empty() {
        targets.push(prompt.target);
    }
    let mut messages = Vec::new();
    for target in targets {
        match message_get(state, connection, target).await {
            Ok(Some(read)) => messages.push(read),
            Ok(None) => {}
            Err(error) => {
                tracing::debug!(prompt = %prompt.id, message = %target, %error, "message unreadable for outcome card");
            }
        }
    }
    if messages.is_empty() {
        return None;
    }
    messages.sort_by_key(|read| at(&read["sentAt"]));
    let origin = state.config.origin().trim_end_matches('/');
    Some(group_card(&prompt.detail, &messages, origin))
}

async fn render_outcome(
    state: &AppState,
    install: &Install,
    prompt: &Prompt,
    conversation: &str,
    ts: &str,
) -> AppResult<bool> {
    if prompt.detail["setCard"] == true {
        return render_set_outcome(state, install, prompt, conversation, ts).await;
    }
    if prompt.detail["redacted"] == true {
        let note = prompt.detail["outcome"]["note"]
            .as_str()
            .unwrap_or(PROJECT_ACCESS_REVOKED_NOTE);
        let redacted = json!({
            "card": {},
            "outcome": prompt.detail["outcome"],
        });
        let card_ts = prompt.detail["cardTs"].as_str().unwrap_or(ts);
        if let Err(error) = install
            .provider
            .show_outcome(install, conversation, card_ts, note, &redacted)
            .await
        {
            tracing::warn!(prompt = %prompt.id, %error, "redacted chat prompt outcome not shown");
            return Ok(false);
        }
        sqlx::query("UPDATE chat_prompts SET detail=detail||'{\"shown\":true}'::jsonb WHERE id=$1")
            .bind(prompt.id)
            .execute(&state.pool)
            .await?;
        return Ok(true);
    }
    if prompt.kind == "review" {
        let allowed = match review_outcome_allowed(state, prompt).await {
            Ok(allowed) => allowed,
            Err(error) => {
                tracing::warn!(prompt = %prompt.id, %error, "review visibility check failed");
                None
            }
        };
        match allowed {
            Some(true) => {}
            Some(false) => {
                sqlx::query(
                    "UPDATE chat_prompts SET detail=detail||'{\"shown\":true}' WHERE id=$1",
                )
                .bind(prompt.id)
                .execute(&state.pool)
                .await?;
                return Ok(true);
            }
            None => {
                sqlx::query(
                    "UPDATE chat_prompts SET updated_at=now()+interval '3 minutes' WHERE id=$1",
                )
                .bind(prompt.id)
                .execute(&state.pool)
                .await?;
                return Ok(false);
            }
        }
    }
    // A card that holds several messages keeps its look while any of them is still open: the
    // last one to settle shows the outcome.
    let (open, on_card): (Option<bool>, i64) = if prompt.kind == "review" {
        (None, 0)
    } else {
        sqlx::query_as("SELECT bool_or(state='open'),count(*) FROM chat_prompts WHERE install_id=$1 AND conversation_id=$2 AND message_ts=$3 AND kind='message' AND external_user_id=$4")
        .bind(prompt.install).bind(conversation).bind(ts).bind(&prompt.user)
        .fetch_one(&state.pool).await?
    };
    if open == Some(true) {
        sqlx::query("UPDATE chat_prompts SET detail=detail||'{\"shown\":true}'::jsonb WHERE id=$1")
            .bind(prompt.id)
            .execute(&state.pool)
            .await?;
        return Ok(true);
    }
    let question = match prompt.detail["from"].as_str() {
        Some(from) if on_card > 1 => format!("{from} sent you {on_card} messages."),
        _ => lead(&prompt.detail),
    };
    let mut detail = prompt.detail.clone();
    if prompt.kind == "message"
        && let Some((card, link)) =
            outcome_message_card(state, install, prompt, conversation, ts).await
    {
        detail["card"] = card;
        if detail["link"].as_str().unwrap_or_default().is_empty() && !link.is_empty() {
            detail["link"] = json!(link);
        }
    }
    let card_ts = prompt.detail["cardTs"].as_str().unwrap_or(ts);
    if let Err(error) = install
        .provider
        .show_outcome(install, conversation, card_ts, &question, &detail)
        .await
    {
        tracing::warn!(prompt = %prompt.id, %error, "chat prompt outcome not shown");
        return Ok(false);
    }
    if on_card > 1 {
        // One edit for the card, not one per message on it.
        sqlx::query("UPDATE chat_prompts SET detail=detail||'{\"shown\":true}'::jsonb WHERE install_id=$1 AND conversation_id=$2 AND message_ts=$3 AND kind='message' AND external_user_id=$4")
            .bind(prompt.install).bind(conversation).bind(ts).bind(&prompt.user)
            .execute(&state.pool).await?;
    } else {
        sqlx::query("UPDATE chat_prompts SET detail=detail||'{\"shown\":true}'::jsonb WHERE id=$1")
            .bind(prompt.id)
            .execute(&state.pool)
            .await?;
    }
    Ok(true)
}

/// The card's kind as a short label: a code change to merge never reads as a decision.
pub(crate) fn card_tag(card: &Value) -> Option<&'static str> {
    match card["kind"].as_str() {
        Some("approval") => Some("Code change"),
        Some("decision") => Some("Decision"),
        _ => None,
    }
}

/// What a card says where blocks do not show (a notification): its context (with thread title
/// when present) and its title. Both titles are escaped, as the card's blocks do it: this is sent
/// as Slack text, where a raw `<!channel>` or `<@U1>` notifies.
pub(crate) fn card_text(card: &Value) -> String {
    let escape = |title: &str| super::Provider::Slack.escape(title);
    let words = |field: &str| card[field].as_str().filter(|text| !text.is_empty());
    let tagged = [card_tag(card), words("context")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    let context = match (
        (!tagged.is_empty()).then_some(tagged.as_str()),
        card["thread"]["title"]
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty()),
    ) {
        (Some(ctx), Some(thread)) => Some(format!("{ctx} · on “{}”", escape(&cut_to(thread, 60)))),
        (Some(ctx), None) => Some(ctx.to_owned()),
        (None, Some(thread)) => Some(format!("on “{}”", escape(&cut_to(thread, 60)))),
        (None, None) => None,
    };
    let title = words("title").map(escape);
    let text = [context.as_deref(), title.as_deref().or(words("quote"))]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(": ");
    cut_to(&text, TEXT_MAX)
}

/// A teammate message's card, from the message as the member reads it now: who, about which
/// thread, when, and its full body. Nothing of it is stored in the prompt row.
fn message_card(detail: &Value, read: &Value) -> Value {
    let from = read["from"]["name"]
        .as_str()
        .or(detail["from"].as_str())
        .unwrap_or("A teammate");
    // What it replies to, when the member can read that (`message_get`).
    let parent = &read["parent"];
    let replied = match parent["body"].as_str().map(flat).filter(|b| !b.is_empty()) {
        Some(body) => {
            let whose = match (parent["yours"].as_bool(), parent["from"].as_str()) {
                (Some(true), _) => "your message".to_owned(),
                (_, Some(name)) => format!("{name}’s message"),
                _ => "a message".to_owned(),
            };
            format!(" replied to {whose} “{}”", cut_to(&body, PARENT_CHARS))
        }
        None if read["replyTo"].is_string() => " replied".to_owned(),
        None => String::new(),
    };
    json!({
        "context": format!("{from}{replied}{}", on_thread(&read["thread"]["title"])),
        "at": at(&read["sentAt"]),
        "quote": message_body(read["body"].as_str().unwrap_or_default()),
        "hint": concat!("Reply to answer · Mention me to ask ", studio_core::product_name!()),
    })
}

/// How much of the message a reply answers its card quotes.
const PARENT_CHARS: usize = 120;

/// The most messages one card quotes; older ones are counted in "+N more".
const CARD_MESSAGES: usize = 8;

/// One card for a sender's burst of messages, oldest first, each quoted in full. When a burst
/// has more than [`CARD_MESSAGES`] messages, older ones are counted in "+N more". The card opens
/// the newest message's thread when all share one; otherwise it omits the Open in Hamster button.
fn group_card(detail: &Value, messages: &[Value], origin: &str) -> (Value, String) {
    let newest = messages.last().unwrap_or(&Value::Null);
    let mut card = message_card(detail, newest);
    let shown = &messages[messages.len().saturating_sub(CARD_MESSAGES)..];
    card["quote"] = json!(
        shown
            .iter()
            .map(|read| message_body(read["body"].as_str().unwrap_or_default()))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let extra = messages.len() - shown.len();
    if extra > 0 {
        card["source"] = json!(format!("+{extra} more"));
    }
    // The newest message, on its thread when all share one; else no link button.
    let one_thread = messages
        .iter()
        .all(|m| m["thread"]["threadId"] == newest["thread"]["threadId"]);
    let mut at = newest.clone();
    if !one_thread {
        at["thread"] = Value::Null;
    }
    (card, message_link(origin, &at))
}

/// Posts a sender's waiting burst of messages as one top-level card ([`MESSAGE_DUE`] picked the
/// oldest). A later non-burst follow-up from the same sender posts as a fresh top-level card so
/// Slack's native "Reply in thread" action works directly on it, while earlier open cards stay
/// independently answerable in their own threads. Every body is read as the member now.
async fn post_messages(
    state: &AppState,
    install: &Install,
    prompt: &Prompt,
    connection: Uuid,
    origin: &str,
) -> AppResult<()> {
    let sender = prompt.detail["sender"].as_str();
    let mut rows = vec![(prompt.id, prompt.target)];
    if let Some(sender) = sender {
        // This try counts for them too, so no other worker posts them meanwhile.
        let more: Vec<(Uuid, Uuid)> = sqlx::query_as("UPDATE chat_prompts SET attempts=attempts+1,updated_at=now() WHERE id IN (SELECT id FROM chat_prompts WHERE install_id=$1 AND external_user_id=$2 AND kind='message' AND state='open' AND message_ts IS NULL AND NOT detail ? 'quiet' AND detail->>'sender'=$3 AND id<>$4 FOR UPDATE SKIP LOCKED) RETURNING id,target_id")
            .bind(install.id).bind(&prompt.user).bind(sender).bind(prompt.id)
            .fetch_all(&state.pool).await?;
        rows.extend(more);
    }
    let mut reads = Vec::new();
    for (id, target) in rows {
        match message_read(state, connection, target).await? {
            Some(read) => reads.push((id, read)),
            // Answered elsewhere, or no longer readable: nothing to ask.
            None => {
                close(&state.pool, id, "closed").await?;
            }
        }
    }
    if reads.is_empty() {
        return Ok(());
    }
    reads.sort_by_key(|(_, read)| at(&read["sentAt"]));
    let ids: Vec<Uuid> = reads.iter().map(|(id, _)| *id).collect();
    let messages: Vec<Value> = reads.into_iter().map(|(_, read)| read).collect();
    let (card, link) = group_card(&prompt.detail, &messages, origin);
    let text = card_text(&card);
    let ack_options = MESSAGE_ACK_OPTIONS
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let (conversation, ts) = install
        .provider
        .post_prompt(
            install,
            &prompt.user,
            None,
            &text,
            &text,
            prompt.id,
            ack_options,
            Some((&card, &link)),
        )
        .await?;
    // A reply under the card finds every message on it by the card's own id.
    sqlx::query(
        "UPDATE chat_prompts SET conversation_id=$2,message_ts=$3,updated_at=now() WHERE id=ANY($1)",
    )
    .bind(&ids)
    .bind(&conversation)
    .bind(&ts)
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// Whether `prompt` can be rendered as a `radio_buttons` row in a Slack question-set card.
fn can_be_radio_prompt(prompt: &Prompt) -> bool {
    prompt
        .detail
        .get("options")
        .and_then(Value::as_array)
        .is_some_and(|opts| super::slack::can_be_radio_question(prompt.id, opts))
}

/// The full question text for a `discovery_input` prompt (preferring `card.body` -> `card.title` ->
/// `lead`).
fn prompt_question_text(detail: &Value) -> String {
    detail["card"]["body"]
        .as_str()
        .or_else(|| detail["card"]["title"].as_str())
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| lead(detail))
}

/// Groups 2..=5 unposted `discovery_input` rows for the same `(install, user, invocation)` into
/// one Slack `radio_buttons` set card. Returns `true` when posted as a set, or `false` when only
/// one question (or non-radio question) is available so the caller posts a normal single card.
async fn post_discovery_set(
    state: &AppState,
    install: &Install,
    prompt_row: &Prompt,
    origin: &str,
) -> AppResult<bool> {
    if !can_be_radio_prompt(prompt_row) {
        return Ok(false);
    }
    let siblings: Vec<Prompt> = sqlx::query(&format!(
        "WITH claimed AS ( \
           UPDATE chat_prompts SET attempts=attempts+1,updated_at=now() \
           WHERE id IN ( \
             SELECT id FROM chat_prompts \
             WHERE install_id=$1 AND external_user_id=$2 AND kind='discovery_input' \
               AND target_id=$3 AND state='open' AND message_ts IS NULL \
               AND NOT detail ? 'quiet' AND detail->>'notify' IS DISTINCT FROM 'true' \
               AND jsonb_typeof(detail->'options')='array' \
               AND jsonb_array_length(detail->'options') BETWEEN 1 AND $6 \
               AND id<>$4 \
             ORDER BY created_at, id \
             FOR UPDATE SKIP LOCKED \
             LIMIT $5 \
           ) RETURNING {PROMPT}, created_at \
         ) SELECT {PROMPT} FROM claimed ORDER BY created_at, id"
    ))
    .bind(install.id)
    .bind(&prompt_row.user)
    .bind(prompt_row.target)
    .bind(prompt_row.id)
    .bind((super::slack::SET_MAX - 1) as i64)
    .bind(super::slack::RADIO_MAX as i64)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(prompt)
    .filter(can_be_radio_prompt)
    .collect();
    if siblings.is_empty() {
        return Ok(false);
    }

    let mut rows: Vec<&Prompt> = Vec::with_capacity(1 + siblings.len());
    rows.push(prompt_row);
    rows.extend(siblings.iter());

    let link = prompt_row.detail["link"]
        .as_str()
        .filter(|l| !l.is_empty())
        .unwrap_or(origin);

    let question_texts: Vec<String> = rows
        .iter()
        .map(|r| prompt_question_text(&r.detail))
        .collect();
    let option_vecs: Vec<Vec<Value>> = rows
        .iter()
        .map(|r| r.detail["options"].as_array().cloned().unwrap_or_default())
        .collect();
    let set_questions: Vec<super::slack::SetQuestion<'_>> = rows
        .iter()
        .enumerate()
        .map(|(i, r)| super::slack::SetQuestion {
            prompt: r.id,
            question: &question_texts[i],
            options: &option_vecs[i],
            selected: None,
        })
        .collect();

    let (conversation, ts) = install
        .provider
        .post_prompt_set(install, &prompt_row.user, None, &set_questions, link)
        .await?;

    let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
    let mut patch = json!({"setCard": true});
    if !link.is_empty() {
        patch["link"] = json!(link);
    }
    sqlx::query(
        "UPDATE chat_prompts SET conversation_id=$2,message_ts=$3,detail=detail||$4,updated_at=now() WHERE id=ANY($1)",
    )
    .bind(&ids)
    .bind(&conversation)
    .bind(&ts)
    .bind(&patch)
    .execute(&state.pool)
    .await?;
    Ok(true)
}

/// Loads all `discovery_input` rows sharing a set card (`card_ts`), ordered by creation.
async fn load_set_rows(
    pool: &sqlx::PgPool,
    install_id: Uuid,
    conversation: &str,
    card_ts: &str,
    user: &str,
) -> AppResult<Vec<Prompt>> {
    let rows = sqlx::query(&format!(
        "SELECT {PROMPT} FROM chat_prompts p \
         WHERE install_id=$1 AND conversation_id=$2 \
           AND (message_ts=$3 OR detail->>'cardTs'=$3) \
           AND kind='discovery_input' AND (external_user_id=$4 OR {ASKS_ANYONE}) \
         ORDER BY created_at, id"
    ))
    .bind(install_id)
    .bind(conversation)
    .bind(card_ts)
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(prompt).collect())
}

/// Renders or re-renders a question-set card when one or more of its rows settle (either via
/// Slack submit, thread reply, or externally in Studio). Closes the card as a whole when all
/// rows are settled, or re-renders only the remaining open questions when partially settled so
/// stale radios never stay clickable.
async fn render_set_outcome(
    state: &AppState,
    install: &Install,
    prompt_row: &Prompt,
    conversation: &str,
    ts: &str,
) -> AppResult<bool> {
    let card_ts = prompt_row.detail["cardTs"].as_str().unwrap_or(ts);
    let rows = load_set_rows(
        &state.pool,
        prompt_row.install,
        conversation,
        card_ts,
        &prompt_row.user,
    )
    .await?;
    if rows.is_empty() {
        return Ok(false);
    }
    let open_rows: Vec<&Prompt> = rows.iter().filter(|r| r.state == "open").collect();
    let origin = state.config.origin().trim_end_matches('/');
    let link = rows
        .iter()
        .find_map(|r| r.detail["link"].as_str().filter(|l| !l.is_empty()))
        .unwrap_or(origin);

    if open_rows.is_empty() {
        let all_ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();
        if let Some(redacted_row) = rows.iter().find(|r| r.detail["redacted"] == true) {
            let note = redacted_row.detail["outcome"]["note"]
                .as_str()
                .unwrap_or(PROJECT_ACCESS_REVOKED_NOTE);
            let redacted = json!({
                "card": {},
                "outcome": redacted_row.detail["outcome"],
            });
            if let Err(error) = install
                .provider
                .show_outcome(install, conversation, card_ts, note, &redacted)
                .await
            {
                tracing::warn!(prompt = %prompt_row.id, %error, "redacted chat prompt set outcome not shown");
                return Ok(false);
            }
            sqlx::query(
                "UPDATE chat_prompts SET detail=detail||'{\"shown\":true}'::jsonb WHERE id=ANY($1)",
            )
            .bind(&all_ids)
            .execute(&state.pool)
            .await?;
            return Ok(true);
        }
        let at = rows.iter().find_map(|r| r.detail["outcome"]["at"].as_i64());
        let q_texts: Vec<String> = rows
            .iter()
            .map(|r| prompt_question_text(&r.detail))
            .collect();
        let outcomes: Vec<super::slack::SetQuestionOutcome<'_>> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| super::slack::SetQuestionOutcome {
                question: &q_texts[i],
                answer: r.detail["outcome"]["answer"]
                    .as_str()
                    .or_else(|| r.detail["outcome"]["note"].as_str()),
                by: match (
                    r.detail["outcome"]["by"].as_str(),
                    r.detail["outcome"]["name"].as_str(),
                ) {
                    (Some(by), _) => Some(format!("<@{by}>")),
                    (None, name) => name.map(super::slack::escaped),
                },
            })
            .collect();
        if let Err(error) = install
            .provider
            .show_set_outcome(install, conversation, card_ts, &outcomes, at, link)
            .await
        {
            tracing::warn!(prompt = %prompt_row.id, %error, "chat prompt set outcome not shown");
            return Ok(false);
        }
        sqlx::query(
            "UPDATE chat_prompts SET detail=detail||'{\"shown\":true}'::jsonb WHERE id=ANY($1)",
        )
        .bind(&all_ids)
        .execute(&state.pool)
        .await?;
        Ok(true)
    } else {
        // Partially settled (e.g. one question answered in Studio): re-render the card with only
        // the still-open questions so settled radios disappear, then mark settled rows shown.
        if !restore_set_card(state, install, &open_rows, conversation, card_ts, &[]).await {
            return Ok(false);
        }
        let settled_ids: Vec<Uuid> = rows
            .iter()
            .filter(|r| r.state != "open")
            .map(|r| r.id)
            .collect();
        if !settled_ids.is_empty() {
            sqlx::query(
                "UPDATE chat_prompts SET detail=detail||'{\"shown\":true}'::jsonb WHERE id=ANY($1)",
            )
            .bind(&settled_ids)
            .execute(&state.pool)
            .await?;
        }
        Ok(true)
    }
}

/// Restores a question-set card's interactive radios and buttons, preserving any `selected` answers
/// from a failed submit attempt. Returns whether `chat.update` succeeded.
async fn restore_set_card(
    state: &AppState,
    install: &Install,
    open_rows: &[&Prompt],
    conversation: &str,
    card_ts: &str,
    selected: &[(Uuid, String)],
) -> bool {
    if open_rows.is_empty() {
        return true;
    }
    let origin = state.config.origin().trim_end_matches('/');
    let link = open_rows
        .iter()
        .find_map(|r| r.detail["link"].as_str().filter(|l| !l.is_empty()))
        .unwrap_or(origin);
    let question_texts: Vec<String> = open_rows
        .iter()
        .map(|r| prompt_question_text(&r.detail))
        .collect();
    let option_vecs: Vec<Vec<Value>> = open_rows
        .iter()
        .map(|r| r.detail["options"].as_array().cloned().unwrap_or_default())
        .collect();
    let set_questions: Vec<super::slack::SetQuestion<'_>> = open_rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let chosen = selected
                .iter()
                .find(|(id, _)| *id == r.id)
                .map(|(_, opt)| opt.as_str());
            super::slack::SetQuestion {
                prompt: r.id,
                question: &question_texts[i],
                options: &option_vecs[i],
                selected: chosen,
            }
        })
        .collect();
    if let Err(error) = install
        .provider
        .restore_prompt_set(install, conversation, card_ts, &set_questions, link)
        .await
    {
        tracing::warn!(%error, "chat prompt set card not restored");
        return false;
    }
    true
}

/// The question a prompt asked, without its options or how to answer.
pub(crate) fn lead(detail: &Value) -> String {
    if let Some(title) = detail["card"]["title"].as_str() {
        return title.to_owned();
    }
    let text = match detail["from"].as_str() {
        Some(from) => format!("{from} sent you a message."),
        None => without_link(
            detail["text"].as_str().unwrap_or_default(),
            detail["link"].as_str().unwrap_or_default(),
        ),
    };
    if text.chars().count() > TEXT_MAX {
        return text.chars().take(TEXT_MAX).collect::<String>() + "…";
    }
    text
}

/// A teammate's message, read as the member, while it still waits for them.
async fn message_read(
    state: &AppState,
    connection: Uuid,
    message: Uuid,
) -> AppResult<Option<Value>> {
    Ok(message_get(state, connection, message)
        .await?
        .filter(|read| read["yourState"] == "pending"))
}

/// A teammate's message, read as the member, whatever its state. `None` when they cannot read it.
async fn message_get(
    state: &AppState,
    connection: Uuid,
    message: Uuid,
) -> AppResult<Option<Value>> {
    let grant = match agent_access::home_grant(state, connection).await {
        Ok(grant) => grant,
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut read =
        match worker::run(state, &grant, "messages.get", json!({"messageId": message})).await {
            Ok(read) => read,
            Err(AppError::NotFound | AppError::Forbidden) => return Ok(None),
            Err(error) => return Err(error),
        };
    // A reply's card names what it answers, read as the member too; unreadable, it says nothing.
    if let Some(parent) = read["replyTo"].as_str().map(str::to_owned) {
        match worker::run(state, &grant, "messages.get", json!({"messageId": parent})).await {
            Ok(parent) => {
                read["parent"] = json!({
                    "from": parent["from"]["name"],
                    "yours": parent["from"]["memberId"] == grant.actor_id.to_string(),
                    "body": parent["body"],
                });
            }
            Err(error) => tracing::debug!(%error, "replied-to message not readable"),
        }
    }
    Ok(Some(read))
}

/// A summary older than this, or with more than [`SUMMARY_POSTS`] prompts posted after it, is
/// posted again at the bottom instead of edited where nobody looks.
const SUMMARY_HOURS: i32 = 24;
const SUMMARY_POSTS: i64 = 10;
/// A summary is rendered this long after the last change, so a burst is one edit.
const SUMMARY_SETTLE_SECONDS: i32 = 3;
/// A posted summary that still lists something is read again this often: a member who answers in
/// Supabuild gets no event for it, so nothing else would bring the summary to "All caught up".
// ponytail: one read per member with a non-empty summary per interval; an event for the
// member's own answers would replace it.
const SUMMARY_REFRESH_MINUTES: i32 = 5;
/// How many items a summary previews.
const SUMMARY_LINES: usize = 5;
/// A summary line quotes this much of the newest message, or three lines, cut at a word.
const SUMMARY_QUOTE_CHARS: usize = 280;
pub(super) const CAUGHT_UP: &str = "All caught up";

pub(crate) fn caught_up() -> String {
    format!("{CAUGHT_UP} {}", Status::Done.icon())
}

/// The words a member types in the DM to see what waits. Anything else goes to the agent.
const PENDING_WORDS: [&str; 10] = [
    "pending",
    "inbox",
    "whats pending",
    "what is pending",
    "whats waiting",
    "what is waiting",
    "whats waiting for me",
    "what is waiting for me",
    "what needs me",
    "what do i need to do",
];

/// Whether `text` asks only what waits for the member.
pub(crate) fn asks_pending(text: &str) -> bool {
    let words: String = text
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect();
    PENDING_WORDS.contains(&flat(&words).as_str())
}

/// Where one teammate message opens in Hamster: the thread it is about, at the message.
/// Empty when the message has no thread deep link, so cards never show a bare home-page button.
pub(super) fn message_link(origin: &str, read: &Value) -> String {
    let origin = origin.trim_end_matches('/');
    let thread = read["thread"]["threadId"]
        .as_str()
        .filter(|t| !t.is_empty());
    let id = read["messageId"].as_str().filter(|id| !id.is_empty());
    match (thread, id) {
        _ if origin.is_empty() => String::new(),
        (Some(thread), Some(id)) => format!("{origin}/threads/{thread}?message={id}"),
        (Some(thread), None) => format!("{origin}/threads/{thread}"),
        (None, _) => String::new(),
    }
}

/// A member's words for one summary line: Markdown marks dropped, at most [`PREVIEW_LINES`]
/// lines and [`SUMMARY_QUOTE_CHARS`] characters, cut at a word, then made plain, so
/// `<!channel>` or `<@U1>` in them pings nobody.
fn summary_quote(text: &str) -> String {
    let lines: Vec<String> = text
        .lines()
        .filter_map(|line| {
            let plain: String = line
                .chars()
                .filter(|c| !matches!(c, '*' | '_' | '`' | '~'))
                .collect();
            let plain = flat(plain.trim_start_matches(['#', '>', ' ']));
            (!plain.is_empty()).then_some(plain)
        })
        .collect();
    let mut more = lines.len() > PREVIEW_LINES;
    let mut shown = lines
        .into_iter()
        .take(PREVIEW_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    if shown.chars().count() > SUMMARY_QUOTE_CHARS {
        let head: String = shown.chars().take(SUMMARY_QUOTE_CHARS).collect();
        let end = head.rfind([' ', '\n']).unwrap_or(head.len());
        shown = head[..end]
            .trim_end()
            .trim_end_matches([',', '.', ';', ':'])
            .to_owned();
        more = true;
    }
    if more {
        shown.push('…');
    }
    format!(
        "“{}”",
        shown
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    )
}

pub(super) fn counted(count: usize, more: bool, one: &str, many: &str) -> Option<String> {
    let plus = if more { "+" } else { "" };
    match count {
        0 => None,
        1 if !more => Some(format!("1 {one}")),
        _ => Some(format!("{count}{plus} {many}")),
    }
}

/// What waits for the member now. `messages` are the pending ones the text was built from,
/// newest first, so a digest can name them and link to one. The text holds only what the
/// member can read now; it is never stored.
#[derive(Debug, PartialEq)]
pub(crate) struct Waiting {
    pub text: String,
    pub total: usize,
    pub messages: Vec<Value>,
}

/// One sender's digest line. `parent` is who the newest message replies to, when that
/// message can be read.
pub(crate) fn summary_sender_line(
    from: &str,
    count: &str,
    when: &str,
    parent: Option<&str>,
    quote: &str,
) -> String {
    match parent {
        Some(parent) => format!("• {from}{count} {when}, replying to {parent}: {quote}"),
        None => format!("• {from}{count} {when}: {quote}"),
    }
}

/// Where "Open in Hamster" goes: the newest message that names a thread, at that message,
/// else the newest message itself. With nothing to open, the home page.
pub(crate) fn summary_open(origin: &str, messages: &[Value]) -> String {
    let origin = origin.trim_end_matches('/');
    let message = messages
        .iter()
        .find(|message| message["thread"]["threadId"].as_str().is_some())
        .or_else(|| messages.first());
    let Some(message) = message else {
        return origin.to_owned();
    };
    let link = message_link(origin, message);
    if !link.is_empty() && link != origin {
        return link;
    }
    match message["messageId"].as_str() {
        Some(id) if !origin.is_empty() => format!("{origin}/#message={id}"),
        _ => origin.to_owned(),
    }
}

/// The message ids a rendered digest stored, in list order.
pub(crate) fn digest_message_ids(detail: &Value) -> Vec<String> {
    detail["messages"]
        .as_array()
        .map(|ids| {
            ids.iter()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn quoted_message_lines(reads: &[Value]) -> String {
    reads
        .iter()
        .map(|read| {
            format!(
                "Message id: {}\nFrom: {}\nMessage:\n> {}",
                read["messageId"].as_str().unwrap_or_default(),
                read["from"]["name"].as_str().unwrap_or("someone"),
                read["body"]
                    .as_str()
                    .unwrap_or_default()
                    .replace('\n', "\n> ")
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// What Chief is given for a reply under a digest: every message the digest named.
pub(crate) fn digest_context(reads: &[Value]) -> String {
    let fenced = crate::integrations::conversations::host_context::fence_as_data(
        "teammate message",
        &quoted_message_lines(reads),
    );
    format!(
        "Context: the person is replying in chat to a digest of teammate messages. \
         These are the messages it names, newest first. They stay as they are until the person \
         asks you to reply or mark one seen.\n{fenced}\n\nThe person's reply:"
    )
}

/// Quoted phrases a top-level question might be about: text inside straight or curly quotes,
/// at least three characters.
pub(crate) fn quoted_phrases(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (open, close) in [('“', '”'), ('"', '"')] {
        let mut rest = text;
        while let Some(start) = rest.find(open) {
            rest = &rest[start + open.len_utf8()..];
            let Some(end) = rest.find(close) else {
                break;
            };
            let phrase = rest[..end].trim();
            if (3..=80).contains(&phrase.chars().count()) {
                found.push(phrase.to_owned());
            }
            rest = &rest[end + close.len_utf8()..];
        }
    }
    found.sort();
    found.dedup();
    found
}

/// The list call for a quoted phrase: the inbox in any state, not only what still waits.
pub(crate) fn inbox_lookup_args(phrase: &str) -> Value {
    json!({"q": phrase, "limit": 50})
}

/// A reply under a digest that stored its message ids: those messages, unread as seen.
async fn digest_reply_context(
    state: &AppState,
    grant: &Grant,
    prompt: &Prompt,
) -> AppResult<Option<String>> {
    let mut reads = Vec::new();
    for id in digest_message_ids(&prompt.detail) {
        match worker::run(state, grant, "messages.get", json!({"messageId": id})).await {
            Ok(read) => reads.push(read),
            Err(AppError::NotFound | AppError::Forbidden | AppError::ForbiddenBecause(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok((!reads.is_empty()).then(|| digest_context(&reads)))
}

/// Most bytes of inbox quotes a new ask carries, well under the conversation's message limit
/// (`conversations::MESSAGE_MAX`), so the speaker's words and the thread still fit.
pub(crate) const INBOX_CONTEXT_MAX: usize = 8_000;

const INBOX_CONTEXT_LEAD: &str = "Context: the person quoted a line. These are messages in their inbox, in any state, \
     whose words match, newest first. They stay as they are until the person asks you to reply or mark \
     one seen.\n";
const INBOX_CONTEXT_TAIL: &str = "\n\nThe person's message:";

/// Messages in the member's inbox, in any state, that one of `phrases` names, each once.
pub(crate) async fn inbox_matches(
    state: &AppState,
    grant: &Grant,
    phrases: &[String],
) -> AppResult<Vec<Value>> {
    let mut reads = Vec::new();
    for phrase in phrases {
        let listed = worker::run(state, grant, "messages.list", inbox_lookup_args(phrase)).await?;
        let Some(messages) = listed["messages"].as_array() else {
            continue;
        };
        for message in messages {
            if reads
                .iter()
                .any(|read: &Value| read["messageId"] == message["messageId"])
            {
                continue;
            }
            reads.push(message.clone());
        }
    }
    Ok(reads)
}

/// The inbox quotes as context of at most `budget` bytes: newest first, the oldest dropped
/// first, and the newest one's text shortened when even it alone does not fit. `None` when
/// nothing matched or nothing fits.
pub(crate) fn inbox_context(mut reads: Vec<Value>, budget: usize) -> Option<String> {
    let budget = budget.min(INBOX_CONTEXT_MAX);
    let fence_overhead =
        crate::integrations::conversations::host_context::fence_as_data("teammate message", "")
            .len();
    let frame = INBOX_CONTEXT_LEAD.len() + INBOX_CONTEXT_TAIL.len() + fence_overhead;
    let room = budget.checked_sub(frame)?;
    // ISO 8601 times sort as text; a message without one sorts last.
    reads.sort_by(|a, b| b["sentAt"].as_str().cmp(&a["sentAt"].as_str()));
    let mut kept = Vec::new();
    let mut used = 0;
    for read in reads {
        let line = quoted_message_lines(std::slice::from_ref(&read));
        let joiner = if kept.is_empty() { 0 } else { 2 };
        if used + joiner + line.len() <= room {
            used += joiner + line.len();
            kept.push(read);
        } else if kept.is_empty() {
            kept.push(shortened(read, line.len() - room));
            break;
        } else {
            break;
        }
    }
    while !kept.is_empty() {
        let lines = quoted_message_lines(&kept);
        let fenced = crate::integrations::conversations::host_context::fence_as_data(
            "teammate message",
            &lines,
        );
        if INBOX_CONTEXT_LEAD.len() + fenced.len() + INBOX_CONTEXT_TAIL.len() <= budget {
            return Some(format!("{INBOX_CONTEXT_LEAD}{fenced}{INBOX_CONTEXT_TAIL}"));
        }
        if kept.len() == 1 {
            let over =
                (INBOX_CONTEXT_LEAD.len() + fenced.len() + INBOX_CONTEXT_TAIL.len()) - budget;
            let one = kept.pop().unwrap();
            let shortened_one = shortened(one, over);
            let lines = quoted_message_lines(std::slice::from_ref(&shortened_one));
            let fenced = crate::integrations::conversations::host_context::fence_as_data(
                "teammate message",
                &lines,
            );
            return (INBOX_CONTEXT_LEAD.len() + fenced.len() + INBOX_CONTEXT_TAIL.len() <= budget)
                .then(|| format!("{INBOX_CONTEXT_LEAD}{fenced}{INBOX_CONTEXT_TAIL}"));
        }
        kept.pop();
    }
    None
}

/// `read` with its body shorter by at least `over` bytes (plus room for the mark and for the
/// quote marks its new lines get), cut at a character boundary.
fn shortened(mut read: Value, over: usize) -> Value {
    const MARK: &str = " …";
    let body = read["body"].as_str().unwrap_or_default();
    let newlines = body.matches('\n').count() * 2;
    let keep = body.len().saturating_sub(over + MARK.len() + newlines);
    let keep = (0..=keep)
        .rev()
        .find(|i| body.is_char_boundary(*i))
        .unwrap_or(0);
    read["body"] = Value::String(format!("{}{MARK}", &body[..keep]));
    read
}

/// Who `read` replies to, when the member can read that message. Unreadable, the line stays bare.
async fn replied_to_name(state: &AppState, grant: &Grant, read: &Value) -> Option<String> {
    let parent = read["replyTo"].as_str()?;
    match worker::run(state, grant, "messages.get", json!({"messageId": parent})).await {
        Ok(parent) => parent["from"]["name"].as_str().map(str::to_owned),
        Err(error) => {
            tracing::debug!(%error, "replied-to message not readable");
            None
        }
    }
}

/// What waits for the member now: counts by kind and up to [`SUMMARY_LINES`] previews.
/// Teammate messages are read as the member (`grant`), so the text holds only what they
/// can read now; it is never stored. Questions, decisions and changes to approve are the
/// member's own open prompts.
pub(super) async fn manual_waiting(
    state: &AppState,
    install: Uuid,
    user: &str,
    link: Uuid,
    grant: &Grant,
) -> AppResult<Waiting> {
    let (waiting, _, has_reviews) = waiting_items(state, install, user, grant, true).await?;
    if has_reviews
        && (!agent_access::connection_matches(state, grant.id, grant.actor_id, grant.org_id).await?
            || !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM chat_links l JOIN chat_installs i ON i.id=l.install_id \
                 WHERE l.id=$1 AND l.install_id=$2 AND l.external_user_id=$3 AND l.connection_id=$4 \
                   AND l.actor_id=$5 AND i.org_id=$6 AND l.revoked_at IS NULL AND i.revoked_at IS NULL)"
            ).bind(link).bind(install).bind(user).bind(grant.id).bind(grant.actor_id).bind(grant.org_id)
                .fetch_one(&state.pool).await?)
    {
        return Ok(Waiting { text: REVIEWS_UNAVAILABLE.into(), total: 0, messages: Vec::new() });
    }
    Ok(waiting)
}

#[cfg(test)]
async fn waiting(state: &AppState, install: Uuid, user: &str, grant: &Grant) -> AppResult<Waiting> {
    Ok(waiting_items(state, install, user, grant, true).await?.0)
}

async fn waiting_items(
    state: &AppState,
    install: Uuid,
    user: &str,
    grant: &Grant,
    reviews: bool,
) -> AppResult<(Waiting, bool, bool)> {
    let mut prepared = prepare_waiting(state, install, user, grant, reviews).await?;
    let visible = pending_reviews(
        finish_reviews(
            state,
            grant.actor_id,
            std::mem::take(&mut prepared.staged),
            true,
        )
        .await,
    );
    Ok(prepared.render(state, visible))
}

struct PreparedWaiting {
    messages: Vec<Value>,
    rows: Vec<(String, Uuid, Value)>,
    more: bool,
    previews: Vec<String>,
    unlisted_senders: usize,
    staged: ReviewCandidates,
    /// On Home only: whether the app has a Home tab.
    home_only: Option<bool>,
}

/// On Home only no prompt is recorded or settled, so [`prepare_waiting`] can't count them.
/// `Some` for a linked member no direct message reaches: whether their app has a Home tab.
async fn home_only(pool: &sqlx::PgPool, install: Uuid, user: &str) -> AppResult<Option<bool>> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT COALESCE(i.app_version,0)>=$3 FROM chat_links l JOIN chat_installs i ON i.id=l.install_id \
         WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.revoked_at IS NULL AND i.revoked_at IS NULL \
           AND NOT ({REACHES} AND {SLACK_OPTED_IN})"
    ))
    .bind(install)
    .bind(user)
    .bind(super::slack::MANIFEST_VERSION_HOME)
    .fetch_optional(pool)
    .await?)
}

pub(super) async fn pending_teammate_messages(state: &AppState, grant: &Grant) -> AppResult<Value> {
    worker::run(
        state,
        grant,
        "messages.list",
        json!({"state": "pending", "limit": 50}),
    )
    .await
}

async fn prepare_waiting(
    state: &AppState,
    install: Uuid,
    user: &str,
    grant: &Grant,
    reviews: bool,
) -> AppResult<PreparedWaiting> {
    let read = pending_teammate_messages(state, grant).await?;
    let messages = read["messages"].as_array().cloned().unwrap_or_default();
    let more = !read["nextOffset"].is_null();
    let home_only = home_only(&state.pool, install, user).await?;
    let rows: Vec<(String, Uuid, Value)> = sqlx::query_as(&format!(
        "SELECT p.kind,p.target_id,p.detail FROM chat_prompts p WHERE p.install_id=$1 AND p.external_user_id=$2 \
         AND p.state='open' AND p.kind IN ('thread_question','discovery_input','proposal','review','approval','comment_mention') \
         AND (p.kind<>'comment_mention' OR NOT {MENTION_ANSWERED}) \
         AND (p.kind<>'thread_question' OR NOT {QUESTION_SETTLED}) \
         AND (p.kind<>'review' OR ($4 AND {REVIEW_RECIPIENT})) ORDER BY created_at DESC"
    ))
    .bind(install).bind(user).bind(grant.actor_id).bind(reviews).fetch_all(&state.pool).await?;
    let rows = if home_only.is_some() {
        Vec::new()
    } else {
        rows
    };
    // Incidents the hourly limit held back come first: this is all the member hears of them.
    let unsent = super::incident_notice::unsent(&state.pool, install, user).await?;
    let rows: Vec<_> = unsent
        .into_iter()
        .map(|(project, detail)| ("notice".to_owned(), project, detail))
        .chain(rows)
        .collect();
    let targets: Vec<_> = rows
        .iter()
        .filter(|(kind, _, _)| kind == "review")
        .map(|(_, target, _)| *target)
        .collect();
    let staged = match stage_reviews(state, install, grant.actor_id, &targets, true).await {
        Ok(staged) => staged,
        Err(error) => ReviewCandidates {
            incomplete: pending_reviews(Err(error)).incomplete,
            ..Default::default()
        },
    };
    let now = chrono::Utc::now();
    let origin = state.config.origin().trim_end_matches('/');
    // One line per sender, newest message first (the list's order), and one per open item.
    let mut senders: Vec<(&str, Vec<&Value>)> = Vec::new();
    for m in &messages {
        let from = m["from"]["memberId"]
            .as_str()
            .or(m["from"]["name"].as_str())
            .unwrap_or_default();
        match senders.iter_mut().find(|(who, _)| *who == from) {
            Some((_, theirs)) => theirs.push(m),
            None => senders.push((from, vec![m])),
        }
    }
    let sender_slots = senders.len().min(SUMMARY_LINES);
    let mut previews = Vec::new();
    for (_, theirs) in senders.iter().take(sender_slots) {
        let newest = theirs[0];
        let from = newest["from"]["name"].as_str().unwrap_or("A teammate");
        let when = crate::system_mcp::events::message::sent_ago(&newest["sentAt"], now)
            .unwrap_or_else(|| "just now".into());
        // A message about a thread links there, at the message; any other to Hamster.
        let when = match message_link(origin, newest) {
            link if link.is_empty() => when,
            link => format!("[{when}]({link})"),
        };
        let count = match theirs.len() {
            1 => String::new(),
            n => format!(" · {n} messages, newest"),
        };
        let parent = replied_to_name(state, grant, newest).await;
        previews.push(summary_sender_line(
            from,
            &count,
            &when,
            parent.as_deref(),
            &summary_quote(newest["body"].as_str().unwrap_or_default()),
        ));
    }
    let unlisted_senders = senders
        .iter()
        .skip(SUMMARY_LINES)
        .map(|(_, theirs)| theirs.len())
        .sum();
    Ok(PreparedWaiting {
        messages,
        rows,
        more,
        previews,
        unlisted_senders,
        staged,
        home_only,
    })
}

impl PreparedWaiting {
    fn render(self, state: &AppState, visible: ReadableReviews) -> (Waiting, bool, bool) {
        let Self {
            messages,
            rows,
            more,
            mut previews,
            unlisted_senders,
            home_only,
            ..
        } = self;
        let origin = state.config.origin().trim_end_matches('/');
        let see = home_only.map(|home| if home { " on my Home tab or" } else { "" });
        let open = summary_open(origin, &messages);
        let sender_slots = previews.len();
        let rows: Vec<_> = rows
            .into_iter()
            .filter(|(kind, target, _)| kind != "review" || visible.projects.contains_key(target))
            .map(|(kind, _, detail)| (kind, detail))
            .collect();
        let of = |kinds: &[&str]| {
            rows.iter()
                .filter(|(kind, _)| kinds.contains(&kind.as_str()))
                .count()
        };
        let (incidents, questions, decisions, reviews, approvals, mentions) = (
            of(&["notice"]),
            of(&["thread_question", "discovery_input"]),
            of(&["proposal"]),
            of(&["review"]),
            of(&["approval"]),
            of(&["comment_mention"]),
        );
        let total = messages.len() + rows.len();
        if total == 0 {
            return (
                Waiting {
                    text: match see {
                        Some(home) => in_supabuild(&format!("See what needs you{home}"), origin),
                        None if visible.incomplete => REVIEWS_UNAVAILABLE.into(),
                        None => caught_up(),
                    },
                    total: 0,
                    messages,
                },
                visible.incomplete,
                false,
            );
        }
        let counts: Vec<String> = [
            counted(
                incidents,
                false,
                "production incident",
                "production incidents",
            ),
            counted(messages.len(), more, "message", "messages"),
            counted(questions, false, "question", "questions"),
            counted(decisions, false, "decision", "decisions"),
            counted(reviews, false, "review", "reviews"),
            counted(
                approvals,
                false,
                "code change to merge",
                "code changes to merge",
            ),
            counted(mentions, false, "mention", "mentions"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let verb = if total == 1 { "waits" } else { "wait" };
        let mut lines = vec![format!("**{} {verb} for you**", counts.join(" · "))];
        for (kind, detail) in rows.iter().take(SUMMARY_LINES - sender_slots) {
            let what = match kind.as_str() {
                "notice" => "Production incident",
                "proposal" => "Decision",
                "review" => "Review",
                "approval" => "Code change to merge",
                "comment_mention" => "Mention",
                _ => "Question",
            };
            // An incident's names are already code spans that Slack links to nothing.
            let quote = match kind.as_str() {
                "notice" => lead(detail),
                _ => summary_quote(&lead(detail)),
            };
            previews.push(
                match detail["link"].as_str().filter(|link| !link.is_empty()) {
                    Some(link) => format!("• [{what}]({link}): {quote}"),
                    None => format!("• {what}: {quote}"),
                },
            );
        }
        lines.extend(previews);
        // What is not listed, counted, and linked to the same place as Open in Hamster.
        let unlisted = unlisted_senders
            + rows
                .len()
                .saturating_sub(SUMMARY_LINES.saturating_sub(sender_slots));
        if unlisted > 0 || more {
            let plus = if more { "+" } else { "" };
            let and = format!("And {unlisted}{plus} more");
            lines.push(if open.is_empty() {
                format!("{and}.")
            } else {
                format!("[{and}]({open}).")
            });
        }
        if visible.incomplete {
            lines.push(REVIEWS_UNAVAILABLE.into());
        }
        // How to stop these, in the summary only, so cards stay short.
        // ponytail: links Supabuild itself until the member's own Slack settings page has an address.
        let supabuild = if origin.is_empty() {
            PRODUCT_NAME.to_owned()
        } else {
            format!("[{PRODUCT_NAME}]({origin})")
        };
        lines.push(match see {
            Some(home) => in_supabuild(&format!("See what else needs you{home}"), origin),
            None => format!(
                "_Stop these: `/hamster dm off`, or turn off Slack direct messages in {supabuild}._"
            ),
        });
        (
            Waiting {
                text: lines.join("\n"),
                total,
                messages,
            },
            visible.incomplete,
            reviews > 0,
        )
    }
}

fn hashed(text: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish().to_string()
}

/// Renders the next summary marked for it: one live post per member, edited in place as what
/// waits changes (an edit notifies nobody), and "All caught up ✓" at zero. A summary that
/// scrolled far up or is over a day old is posted again and the old one removed. Returns whether
/// there was one.
pub(crate) async fn summary_next(state: &AppState) -> AppResult<bool> {
    let Some(row) = sqlx::query(&format!(
        "UPDATE chat_prompts c SET detail=detail-'dirty',attempts=attempts+1 WHERE id=(SELECT id FROM chat_prompts WHERE kind='overflow' AND detail @> '{{\"summary\":true}}' AND attempts<{MAX_POSTS} AND ((detail @> '{{\"dirty\":true}}' AND updated_at<=now()-make_interval(secs=>{SUMMARY_SETTLE_SECONDS})) OR (message_ts IS NOT NULL AND (detail->>'total')::int>0 AND updated_at<=now()-make_interval(mins=>{SUMMARY_REFRESH_MINUTES}))) ORDER BY updated_at FOR UPDATE SKIP LOCKED LIMIT 1) \
         RETURNING {PROMPT},conversation_id,message_ts,attempts,updated_at, \
         (message_ts IS NOT NULL AND (to_timestamp(message_ts::float8)<now()-make_interval(hours=>{SUMMARY_HOURS}) OR (SELECT count(DISTINCT p.message_ts) FROM chat_prompts p WHERE p.install_id=c.install_id AND p.external_user_id=c.external_user_id AND p.id<>c.id AND p.message_ts IS NOT NULL AND p.conversation_id=c.conversation_id AND p.message_ts::float8>c.message_ts::float8)>{SUMMARY_POSTS})) AS stale"
    ))
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(false);
    };
    let prompt = prompt(&row);
    let at: Option<(String, String)> = row
        .get::<Option<String>, _>("conversation_id")
        .zip(row.get::<Option<String>, _>("message_ts"));
    let stale: bool = row.get::<Option<bool>, _>("stale").unwrap_or(false);
    if let Err(error) = render_summary(
        state,
        &prompt,
        at,
        stale,
        (row.get("attempts"), row.get("updated_at")),
    )
    .await
    {
        tracing::warn!(prompt = %prompt.id, %error, "chat summary not shown; tried again later");
        sqlx::query("UPDATE chat_prompts SET detail=detail||'{\"dirty\":true}',updated_at=now() WHERE id=$1")
            .bind(prompt.id)
            .execute(&state.pool)
            .await?;
    }
    Ok(true)
}

/// What a summary does with its post.
#[derive(Debug, PartialEq)]
enum SummaryStep {
    Keep,
    Edit,
    Post,
}

/// `stale` is a post that scrolled far up or is over a day old. It is posted again only when
/// more waits than `before`: an edit notifies nobody, a new post does. Nothing waiting never
/// gets a new post: the old one says so where it is.
fn summary_step(
    posted: bool,
    unchanged: bool,
    stale: bool,
    total: usize,
    before: u64,
) -> SummaryStep {
    let again = stale && total as u64 > before;
    match posted {
        true if unchanged && !again => SummaryStep::Keep,
        true if !again => SummaryStep::Edit,
        _ if total == 0 => SummaryStep::Keep,
        _ => SummaryStep::Post,
    }
}

/// The summary's link to Hamster, as (text, whether it is a button). An older app's buttons
/// do not work: it gets the link as text. `open` is the message, not the home page.
fn summary_link(text: String, open: &str, total: usize, actions: bool) -> (String, bool) {
    let linked = !open.is_empty() && total > 0;
    if linked && !actions {
        (format!("{text}\n[Open in {PRODUCT_NAME}]({open})"), false)
    } else {
        (text, linked && actions)
    }
}

/// An open message card is checked this often, for this long after it was recorded: a member
/// who answers in Supabuild gets no event for it, so nothing else would close the card.
// ponytail: one list read per member with open cards per interval; an event for the member's
// own answers would replace it.
const MESSAGE_RECHECK_SECONDS: i64 = 300;
const MESSAGE_RECHECK_DAYS: i32 = 7;

/// Closes the message cards of one member whose messages no longer wait for them: answered or
/// marked seen in Supabuild. `show_next` then edits each card in place. Returns whether a
/// member was due.
pub(crate) async fn settle_messages_next(state: &AppState) -> AppResult<bool> {
    let due: Option<(Uuid, String)> = sqlx::query_as(&format!(
        "WITH member AS (SELECT install_id,external_user_id FROM chat_prompts WHERE kind='message' AND state='open' AND message_ts IS NOT NULL AND created_at>now()-make_interval(days=>{MESSAGE_RECHECK_DAYS}) AND coalesce((detail->>'checked')::bigint,0)<=extract(epoch from now())::bigint-{MESSAGE_RECHECK_SECONDS} ORDER BY coalesce((detail->>'checked')::bigint,0) LIMIT 1), \
         stamped AS (UPDATE chat_prompts c SET detail=c.detail||jsonb_build_object('checked',extract(epoch from now())::bigint) FROM member m WHERE c.install_id=m.install_id AND c.external_user_id=m.external_user_id AND c.kind='message' AND c.state='open') \
         SELECT install_id,external_user_id FROM member"
    ))
    .fetch_optional(&state.pool)
    .await?;
    let Some((install, user)) = due else {
        return Ok(false);
    };
    let Some((_, connection)) = live_link(&state.pool, install, &user).await? else {
        return Ok(true);
    };
    let grant = match agent_access::home_grant(state, connection).await {
        Ok(grant) => grant,
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => return Ok(true),
        Err(error) => return Err(error),
    };
    let read = worker::run(
        state,
        &grant,
        "messages.list",
        json!({"state": "pending", "limit": 100}),
    )
    .await?;
    // ponytail: with more than one page waiting, a card not on the first page cannot be told
    // from an answered one, so nothing closes until fewer wait.
    if !read["nextOffset"].is_null() {
        return Ok(true);
    }
    let pending: Vec<Uuid> = read["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| uuid(&m["messageId"]))
        .collect();
    let outcome = json!({"elsewhere": true, "at": chrono::Utc::now().timestamp()});
    let closed = sqlx::query("UPDATE chat_prompts SET state='closed',detail=(detail-'shown')||jsonb_build_object('outcome',$4::jsonb),updated_at=now() WHERE install_id=$1 AND external_user_id=$2 AND kind='message' AND state='open' AND NOT target_id=ANY($3)")
        .bind(install).bind(&user).bind(&pending).bind(&outcome)
        .execute(&state.pool).await?.rows_affected();
    if closed > 0 {
        touch_summary(&state.pool, install, &user, false).await?;
    }
    Ok(true)
}

async fn prepare_summary(
    state: &AppState,
    install: &Install,
    user: &str,
    link: Uuid,
    grant: &Grant,
    allow: bool,
    replacement: bool,
) -> AppResult<(bool, AppResult<Option<(Waiting, bool, bool)>>)> {
    let mut prepared = prepare_waiting(state, install.id, user, grant, allow).await?;
    let review_work = !prepared.staged.projects.is_empty();
    let check = async {
        let connection = grant.id;
        if review_work && !review_connection(state, connection).await? {
            return Ok(None);
        }
        let mut visible = pending_reviews(
            finish_reviews(
                state,
                grant.actor_id,
                std::mem::take(&mut prepared.staged),
                true,
            )
            .await,
        );
        if (review_work || replacement)
            && !agent_access::connection_matches(state, connection, grant.actor_id, grant.org_id)
                .await?
        {
            return Ok(None);
        }
        let review_opt_in: Option<bool> = sqlx::query_scalar(&format!(
            "SELECT {SLACK_OPTED_IN} FROM chat_links l JOIN chat_installs i ON i.id=l.install_id \
             WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.id=$3 AND l.connection_id=$4 \
               AND l.actor_id=$5 AND l.revoked_at IS NULL AND {REACHES}"
        ))
        .bind(install.id)
        .bind(user)
        .bind(link)
        .bind(connection)
        .bind(grant.actor_id)
        .fetch_optional(&state.pool)
        .await?;
        let Some(review_opt_in) = review_opt_in else {
            return Ok(None);
        };
        if replacement && !review_opt_in {
            return Ok(None);
        }
        if allow && !review_opt_in {
            visible = ReadableReviews::default();
        }
        Ok(Some(prepared.render(state, visible)))
    }
    .await;
    Ok((review_work, check))
}

async fn render_summary(
    state: &AppState,
    prompt: &Prompt,
    at: Option<(String, String)>,
    stale: bool,
    claim: (i32, chrono::DateTime<chrono::Utc>),
) -> AppResult<()> {
    let Some(install) = install(state, prompt.install).await? else {
        return Ok(());
    };
    // The setting or the opt-out may have changed: then the summary stays as it is.
    let Some((link, connection)) = live_link(&state.pool, install.id, &prompt.user).await? else {
        return Ok(());
    };
    let grant = match agent_access::home_grant(state, connection).await {
        Ok(grant) => grant,
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => return Ok(()),
        Err(error) => return Err(error),
    };
    let eligible = review_dm_link(&state.pool, install.id, &prompt.user, grant.actor_id).await?
        == Some((link, connection));
    let (review_work, prepared) =
        prepare_summary(state, &install, &prompt.user, link, &grant, eligible, false).await?;
    let (waiting, mut incomplete, _) = match prepared {
        Ok(Some(waiting)) => waiting,
        Ok(None) => return Ok(()),
        Err(error) if review_work => {
            tracing::warn!(prompt = %prompt.id, %error, "review summary authority check failed");
            sqlx::query(&format!("UPDATE chat_prompts SET attempts=GREATEST(attempts-1,0),detail=detail||'{{\"dirty\":true}}', \
                updated_at=now()+make_interval(mins=>{SUMMARY_REFRESH_MINUTES},secs=>-{SUMMARY_SETTLE_SECONDS}) \
                WHERE id=$1 AND attempts=$2 AND updated_at=$3 AND NOT detail ? 'dirty'"))
                .bind(prompt.id).bind(claim.0).bind(claim.1).execute(&state.pool).await?;
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let Waiting {
        text,
        mut total,
        mut messages,
    } = waiting;
    let mut open = summary_open(state.config.origin(), &messages);
    let mut ids: Vec<String> = messages
        .iter()
        .filter_map(|message| message["messageId"].as_str().map(str::to_owned))
        .collect();
    let actions = install.app_version >= super::slack::MANIFEST_VERSION_ACTIONS;
    let (mut text, mut button) = summary_link(text, &open, total, actions);
    let mut hash = hashed(&text);
    let open_button = button.then_some((
        concat!("Open in ", studio_core::product_name!()),
        open.as_str(),
    ));
    let step = summary_step(
        at.is_some(),
        prompt.detail["hash"] == hash.as_str(),
        stale,
        total,
        prompt.detail["total"].as_u64().unwrap_or(0),
    );
    // On Home only a summary already there is kept current; a new one is not sent.
    if step == SummaryStep::Post && !eligible {
        return Ok(());
    }
    // What waits can come here as cards, one per sender.
    let show_value = format!("{}:{SHOW}", prompt.id);
    let show = (total > 0 && actions).then_some(show_value.as_str());
    let mut posted = None;
    let kept = step == SummaryStep::Keep;
    let mut edited = !kept;
    match (step, &at) {
        (SummaryStep::Keep, _) => {}
        (SummaryStep::Edit, Some((conversation, ts))) => {
            edited = install
                .provider
                .update_note(&install, conversation, ts, &text, open_button, show)
                .await?;
        }
        _ => {
            posted = Some(
                install
                    .provider
                    .post_note(&install, &prompt.user, None, &text, open_button, show)
                    .await?,
            );
            if let Some((conversation, ts)) = &at
                && let Err(error) = install
                    .provider
                    .delete_message(&install, conversation, ts)
                    .await
            {
                tracing::debug!(prompt = %prompt.id, %error, "old chat summary not removed");
            }
        }
    }
    if !kept && !edited && total > 0 {
        if !agent_access::connection_matches(state, connection, grant.actor_id, grant.org_id)
            .await?
        {
            return Ok(());
        }
        let eligible = review_dm_link(&state.pool, install.id, &prompt.user, grant.actor_id)
            .await?
            == Some((link, connection));
        let (_, fresh) =
            prepare_summary(state, &install, &prompt.user, link, &grant, eligible, true).await?;
        let Some((fresh, fresh_incomplete, _)) = fresh? else {
            return Ok(());
        };
        if fresh.total == 0 && fresh_incomplete && prompt.detail["total"].as_u64() == Some(0) {
            sqlx::query(&format!("UPDATE chat_prompts SET detail=detail||'{{\"dirty\":true}}', \
                updated_at=now()+make_interval(mins=>{SUMMARY_REFRESH_MINUTES},secs=>-{SUMMARY_SETTLE_SECONDS}) \
                WHERE id=$1 AND attempts=$2 AND updated_at=$3 AND NOT detail ? 'dirty'"))
                .bind(prompt.id).bind(claim.0).bind(claim.1).execute(&state.pool).await?;
        }
        if fresh.total == 0 {
            return Ok(());
        }
        total = fresh.total;
        messages = fresh.messages;
        open = summary_open(state.config.origin(), &messages);
        (text, button) = summary_link(fresh.text, &open, total, actions);
        hash = hashed(&text);
        ids = messages
            .iter()
            .filter_map(|message| message["messageId"].as_str().map(str::to_owned))
            .collect();
        incomplete = fresh_incomplete;
        let button = button.then_some((
            concat!("Open in ", studio_core::product_name!()),
            open.as_str(),
        ));
        edited = true;
        posted = Some(
            install
                .provider
                .post_note(&install, &prompt.user, None, &text, button, show)
                .await?,
        );
    }
    let (conversation, ts) = posted.or(at).unzip();
    sqlx::query(&format!("UPDATE chat_prompts SET conversation_id=$2,message_ts=$3, \
        attempts=CASE WHEN NOT $7 OR $9 THEN 0 WHEN $8 THEN GREATEST(attempts-1,0) ELSE attempts END, \
        updated_at=CASE WHEN $7 AND ($8 OR $9) THEN now()+make_interval(mins=>{SUMMARY_REFRESH_MINUTES},secs=>-{SUMMARY_SETTLE_SECONDS}) ELSE now() END, \
        detail=detail||jsonb_build_object('hash',$4::text,'total',$5::int,'messages',$6::jsonb)||CASE WHEN $7 THEN '{{\"dirty\":true}}'::jsonb ELSE '{{}}'::jsonb END WHERE id=$1"))
        .bind(prompt.id).bind(conversation).bind(ts).bind(hash).bind(total as i32).bind(sqlx::types::Json(ids)).bind(incomplete).bind(kept).bind(edited)
        .execute(&state.pool).await?;
    Ok(())
}

/// What a member gave: typed text, or a button's option id.
#[derive(Debug, PartialEq)]
pub(crate) enum Given {
    Text(String),
    Option(String),
}

/// Words that only acknowledge a teammate's message; they mark it seen without a reply.
const SEEN: [&str; 8] = [
    "ok",
    "okay",
    "seen",
    "thanks",
    "thank you",
    "got it",
    "👍",
    ":+1:",
];

/// Whether `text` only acknowledges a message.
fn is_seen(text: &str) -> bool {
    SEEN.contains(
        &text
            .trim()
            .trim_end_matches(['.', '!'])
            .to_lowercase()
            .as_str(),
    )
}

/// The option a typed reply names: its number, or its label.
pub(super) fn chosen(options: &[Value], text: &str) -> Option<String> {
    let text = text.trim();
    let by_number = text
        .trim_end_matches('.')
        .parse::<usize>()
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|n| options.get(n));
    by_number
        .or_else(|| {
            options.iter().find(|o| {
                o["label"]
                    .as_str()
                    .is_some_and(|label| label.eq_ignore_ascii_case(text))
            })
        })
        .and_then(|o| o["id"].as_str().map(str::to_owned))
}

/// Records `given` as the answer to `prompt`, through the existing operation, as `grant` (the
/// member who replied). Returns the sentence for the reply. A refusal leaves the prompt open; an
/// item already answered elsewhere closes it. An error the member cannot fix is returned, so the
/// event is tried again.
pub(crate) fn build_queued(receipt: &Value) -> bool {
    receipt["replayed"] != true
        && receipt["unchanged"] != true
        && matches!(
            receipt["buildStatus"].as_str(),
            Some("Cloud delivery queued on this thread." | "Build queued for your local agent.")
        )
}

pub(crate) async fn answer(
    state: &AppState,
    grant: &Grant,
    prompt: &Prompt,
    given: Given,
    operation: &str,
) -> AppResult<String> {
    answer_inner(
        state,
        grant,
        prompt,
        given,
        operation,
        Returned::Nothing,
        None,
    )
    .await
}

/// A typed reply's answer to the open `prompt` it is under. `None` when the item was already
/// settled elsewhere: the prompt is closed and the words go on to Chief as a message in that
/// conversation, never refused with "already answered".
async fn answer_reply(
    state: &AppState,
    grant: &Grant,
    prompt: &Prompt,
    text: String,
    operation: &str,
) -> AppResult<Option<String>> {
    match answer_inner(
        state,
        grant,
        prompt,
        Given::Text(text),
        operation,
        Returned::Elsewhere,
        None,
    )
    .await
    {
        Ok(sentence) => Ok(Some(sentence)),
        Err(AppError::Conflict(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Which outcomes [`answer_inner`] returns as an error to its caller rather than as a sentence.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Returned {
    /// Every outcome is a sentence for the member.
    Nothing,
    /// A permission refusal, so a click in a direct conversation can close the card.
    Forbidden,
    /// An item settled elsewhere, after its prompt is closed, so a typed reply goes on to Chief.
    Elsewhere,
}

impl Returned {
    /// `Forbidden` in a direct conversation, where a click's refusal closes the card.
    fn forbidden_when(direct: bool) -> Self {
        if direct {
            Self::Forbidden
        } else {
            Self::Nothing
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn answer_inner(
    state: &AppState,
    grant: &Grant,
    prompt: &Prompt,
    given: Given,
    operation: &str,
    returned: Returned,
    sync_context: Option<(&Install, &str)>,
) -> AppResult<String> {
    let origin = state.config.origin().trim_end_matches('/');
    let link = prompt.detail["link"]
        .as_str()
        .filter(|l| !l.is_empty())
        .unwrap_or(origin)
        .to_owned();
    // A Studio-started ask is answered in Studio, not from chat.
    if prompt.detail["notify"] == true {
        return Ok(in_supabuild("This one is answered", &link));
    }
    let options = prompt.detail["options"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    // What the updated message shows as the answer: an option's label, or the typed words.
    let via_reply = matches!(&given, Given::Text(_));
    let mut shown = match &given {
        Given::Option(id) => label(&options, id),
        Given::Text(text) => chosen(&options, text)
            .map(|id| label(&options, &id))
            .unwrap_or_else(|| text.trim().to_owned()),
    };
    let mut build_thread_id: Option<Uuid> = None;
    let outcome = match prompt.kind.as_str() {
        "thread_question" => {
            let Given::Text(text) = given else {
                return Ok("Reply in this thread with your answer.".into());
            };
            worker::run(state, grant, "team.answer", json!({"threadId": prompt.target, "questionId": prompt.request, "answer": text, "operationId": operation})).await
        }
        "discovery_input" => {
            let response = match given {
                Given::Option(id) if options.iter().any(|o| o["id"] == id.as_str()) => {
                    json!({"requestId": prompt.request, "optionId": id})
                }
                Given::Option(_) => return Ok("That choice is no longer offered.".into()),
                Given::Text(text) => match chosen(&options, &text) {
                    Some(id) => json!({"requestId": prompt.request, "optionId": id}),
                    None if prompt.detail["freeform"] == true => {
                        json!({"requestId": prompt.request, "text": text})
                    }
                    None => {
                        return Ok(format!("Reply with a number from 1 to {}.", options.len()));
                    }
                },
            };
            worker::run(
                state,
                grant,
                "chief.update",
                json!({
                    "invocationId": prompt.target,
                    "responses": [response],
                    "skipSummary": true,
                }),
            )
            .await
        }
        // A teammate message: "seen" or clicking `Got it` marks it acknowledged; any other direct
        // reply sends the exact words to the teammate via `messages.respond`.
        "message" => match given {
            Given::Option(ref id) if id == "ack" => {
                shown = "Seen".into();
                worker::run(
                    state,
                    grant,
                    "messages.respond",
                    json!({"operationId": operation, "messageId": prompt.target}),
                )
                .await
            }
            Given::Text(text) => {
                let trimmed = text.trim();
                if is_seen(trimmed) {
                    shown = "Seen".into();
                    worker::run(
                        state,
                        grant,
                        "messages.respond",
                        json!({"operationId": operation, "messageId": prompt.target}),
                    )
                    .await
                } else {
                    shown = "Replied".into();
                    worker::run(
                        state,
                        grant,
                        "messages.respond",
                        json!({
                            "operationId": operation,
                            "messageId": prompt.target,
                            "body": trimmed,
                        }),
                    )
                    .await
                }
            }
            Given::Option(_) => {
                return Ok("Reply in this thread to answer.".into());
            }
        },
        "proposal" => {
            let picked = match &given {
                Given::Option(id)
                    if matches!(id.as_str(), "build" | "local")
                        && options.iter().any(|o| o["id"] == *id) =>
                {
                    Some((id.as_str(), String::new()))
                }
                Given::Option(id) => acceptance::action_named(id).map(|a| (a, String::new())),
                Given::Text(text) => match chosen(&options, text) {
                    Some(id) => acceptance::action_named(&id).map(|a| (a, String::new())),
                    None => decision_words(text),
                },
            };
            let Some((action, rationale)) = picked else {
                return Ok("Reply with accept or reject, then your reason if you like.".into());
            };
            // "Reject: two queues are clearer", not the words as typed.
            shown = label(
                &options,
                if matches!(action, "build" | "local") {
                    "accept"
                } else {
                    action
                },
            );
            if !rationale.is_empty() {
                shown = format!("{shown}: {rationale}");
            }
            if matches!(action, "build" | "local") {
                build_thread_id = uuid(&prompt.detail["build"]["threadId"]);
            }
            decide(state, grant, prompt, action, rationale, operation).await
        }
        // One comment on the proposal, as the member, keyed by the reply's event: a second
        // delivery of the same reply adds nothing.
        "review" => {
            let comment = match &given {
                Given::Text(text) if !text.trim().is_empty() => text.trim().to_owned(),
                _ => return Ok("Reply in this thread with your comment.".into()),
            };
            worker::run(
                state,
                grant,
                "knowledge.comment",
                json!({"operationId": operation, "id": prompt.target, "body": comment}),
            )
            .await
        }
        // One comment on the thread, as the member, keyed by the reply's event.
        "comment_mention" => {
            let comment = match &given {
                Given::Text(text) if !text.trim().is_empty() => text.trim().to_owned(),
                _ => return Ok("Reply in this thread with your comment.".into()),
            };
            worker::run(
                state,
                grant,
                "threads.comment",
                json!({"threadId": prompt.target, "operationId": operation, "body": comment}),
            )
            .await
        }
        "approval" => {
            let action = match &given {
                Given::Option(id) if matches!(id.as_str(), "approve" | "reject") => id.as_str(),
                Given::Option(_) => return Ok("That choice is no longer offered.".into()),
                Given::Text(_) => return Ok(in_supabuild("Review this change", &link)),
            };
            let change_id = approval_change_id(prompt);
            let head_sha = prompt.detail["headSha"]
                .as_str()
                .map(str::trim)
                .filter(|sha| !sha.is_empty());
            let Some(head_sha) = head_sha.filter(|_| !change_id.is_empty()) else {
                return Ok(in_supabuild("Review this change", &link));
            };
            let op = if action == "approve" {
                "changes.approve"
            } else {
                "changes.reject"
            };
            shown = if action == "approve" {
                "Approved".into()
            } else {
                "Rejected".into()
            };
            worker::run(
                state,
                grant,
                op,
                json!({
                    "changeId": change_id,
                    "headSha": head_sha,
                    "operationId": operation,
                }),
            )
            .await
        }
        // The summary names many items; none of them is answered by a reply under it.
        "overflow" => return Ok(in_supabuild("Open a message to answer it", origin)),
        _ => return Ok(in_supabuild("Decide this", &link)),
    };
    match outcome {
        // A missing message is stale. A message hidden because the clicker isn't
        // a recipient stays open, even in a DM where revoked access closes a card.
        Err(AppError::NotFound)
            if prompt.kind == "message"
                && sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(SELECT 1 FROM team_messages m WHERE m.id=$1 AND m.org_id=$2
                     AND NOT EXISTS(SELECT 1 FROM team_message_recipients r
                                    WHERE r.message_id=m.id AND r.recipient_id=$3))",
                )
                .bind(prompt.target)
                .bind(grant.org_id)
                .bind(grant.actor_id)
                .fetch_one(&state.pool)
                .await? =>
        {
            Ok(format!(
                "{CANNOT_ANSWER} {}",
                in_supabuild("Open it", &link)
            ))
        }
        Ok(receipt) => {
            if prompt.kind == "approval"
                && shown == "Approved"
                && receipt["state"].as_str() == Some("merged")
            {
                shown = "Approved · merged".into();
            }
            let mut answered =
                json!({"answer": shown, "by": prompt.user, "at": chrono::Utc::now().timestamp()});
            if let Some(status) = receipt["buildStatus"].as_str() {
                answered["buildStatus"] = json!(status);
            }
            if prompt.kind == "proposal"
                && let (Some((install, conversation)), Some(thread_id)) =
                    (sync_context, build_thread_id)
                && build_queued(&receipt)
            {
                let source_external =
                    super::audience::conversation_is_external(install, conversation).await;
                match super::thread_list::ensure_sync_link(
                    state,
                    install,
                    thread_id,
                    Some(conversation),
                    source_external,
                )
                .await
                {
                    Ok(Some(sync)) => {
                        answered["syncLink"] = json!({
                            "url": sync.permalink,
                            "channel": sync.channel_id,
                            "studioUrl": sync.studio_url,
                        });
                    }
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            %thread_id,
                            "failed to resolve Slack sync thread link after prompt decision"
                        );
                    }
                }
            }
            // Store the acting member's display name alongside their chat user id so Decision
            // footers render consistently whether settled in Slack or in Hamster Studio.
            if let Ok(Some(actor_name)) = sqlx::query_scalar::<_, Option<String>>(
                "SELECT NULLIF(btrim(name), '') FROM users WHERE id=$1",
            )
            .bind(grant.actor_id)
            .fetch_optional(&state.pool)
            .await
            .map(Option::flatten)
            {
                answered["name"] = json!(actor_name);
            }
            if let Some(event) = operation.strip_prefix("chat:") {
                let suffix = format!(":{}", prompt.id);
                let event = event.strip_suffix(&suffix).unwrap_or(event);
                answered["event"] = json!(event);
            }
            settle(&state.pool, prompt.id, "answered", answered).await?;
            touch_summary(&state.pool, prompt.install, &prompt.user, false).await?;
            Ok(if prompt.kind == "message" {
                if shown == "Seen" {
                    "Marked as seen.".into()
                } else {
                    message_reply_confirmation(&prompt.detail)
                }
            } else if prompt.kind == "comment_mention" {
                comment_mention_confirmation(&prompt.detail)
            } else {
                RECORDED.into()
            })
        }
        Err(AppError::Invalid(reason)) if reason == build::DISCONNECTED => {
            // The receiver disconnected between rendering the card and the click.
            // The click handler restores this still-open version without the dead button.
            let mut detail = prompt.detail.clone();
            if let Some(options) = detail["options"].as_array_mut() {
                options.retain(|option| option["id"] != "local");
            }
            sqlx::query(
                "UPDATE chat_prompts SET detail=jsonb_set(jsonb_set(jsonb_set(detail,
                   '{options}', $3), '{card,hint}', $4), '{build,local}', 'false')
                 WHERE id=$1 AND request_id=$2 AND state='open'",
            )
            .bind(prompt.id)
            .bind(&prompt.request)
            .bind(&detail["options"])
            .bind(json!(build::DISCONNECTED))
            .execute(&state.pool)
            .await?;
            Ok(reason)
        }
        Err(AppError::ConflictWithRecovery { .. }) if prompt.kind == "proposal" => {
            refresh_changed(state, grant, prompt, via_reply).await?;
            Ok(CHANGED.into())
        }
        Err(AppError::ConflictWithRecovery { message, .. } | AppError::Conflict(message))
            if prompt.kind == "approval" =>
        {
            let change_id = approval_change_id(prompt);
            if change_id.is_empty() {
                return Ok(in_supabuild("Review this change", &link));
            }
            reconcile_approval_conflict(state, grant, prompt, change_id, message, &link).await
        }
        // Only this person's answer was refused: the question still waits for another, or the
        // answer that won is still on its way to the agent. Say why and leave the card alone.
        Err(AppError::Conflict(reason)) if undelivered(&state.pool, prompt).await? => {
            Ok(refused_answer(reason))
        }
        Err(AppError::NotFound) if undelivered(&state.pool, prompt).await? => Ok(format!(
            "{CANNOT_ANSWER} {}",
            in_supabuild("Open it", &link)
        )),
        // Another person's answer won. The late one is told who answered, never passed on.
        Err(AppError::Conflict(note)) if answered_by_someone(&note) => {
            answered_outside_slack(state, prompt.target).await?;
            Ok(note)
        }
        Err(AppError::Conflict(_)) => {
            settle(&state.pool, prompt.id, "closed", json!({"elsewhere": true})).await?;
            let sentence = already(&prompt.detail);
            if returned == Returned::Elsewhere {
                return Err(AppError::Conflict(sentence));
            }
            Ok(sentence)
        }
        Err(AppError::ConflictWithRecovery { message, .. }) => {
            settle(
                &state.pool,
                prompt.id,
                "closed",
                json!({
                    "note": message,
                    "at": chrono::Utc::now().timestamp(),
                }),
            )
            .await?;
            touch_summary(&state.pool, prompt.install, &prompt.user, false).await?;
            if returned == Returned::Elsewhere {
                return Err(AppError::Conflict(message));
            }
            Ok(message)
        }
        Err(AppError::NotFound) => {
            let note = "This item is no longer available.";
            settle(
                &state.pool,
                prompt.id,
                "closed",
                json!({
                    "note": note,
                    "at": chrono::Utc::now().timestamp(),
                }),
            )
            .await?;
            touch_summary(&state.pool, prompt.install, &prompt.user, false).await?;
            Ok(format!("{note} {}", in_supabuild("Open it", &link)))
        }
        Err(AppError::Forbidden | AppError::ForbiddenBecause(_)) if prompt.kind == "approval" => {
            Ok(format!(
                "You do not have permission to act on this change. {}",
                in_supabuild("Review it", &link)
            ))
        }
        Err(AppError::Forbidden | AppError::ForbiddenBecause(_))
            if returned == Returned::Forbidden =>
        {
            Err(AppError::Forbidden)
        }
        Err(AppError::Forbidden | AppError::ForbiddenBecause(_)) => Ok(format!(
            "{CANNOT_ANSWER} {}",
            in_supabuild("Open it", &link)
        )),
        // A revised proposal stays open so the same Slack message can be refreshed in place with
        // working buttons for the new text; only reject the click on the old wording.
        Err(AppError::Invalid(reason)) if prompt.kind == "proposal" && reason == CHANGED => {
            Ok(reason)
        }
        Err(AppError::Invalid(reason)) => Ok(format!("I could not record that answer. {reason}")),
        Err(error) => Err(error),
    }
}

/// Whether a refusal says that another person already answered.
fn answered_by_someone(reason: &str) -> bool {
    reason.starts_with(crate::intelligence::presentation::ANSWERED_BY)
}

const CANNOT_ANSWER: &str = "You do not have permission to answer this.";

/// What a person hears whose answer was refused while the question stays open.
fn refused_answer(reason: String) -> String {
    use crate::intelligence::presentation::{AUTHORITY_CHANGED, SENDER_GONE, YOUR_ANSWER};
    if answered_by_someone(&reason)
        || [SENDER_GONE, AUTHORITY_CHANGED].contains(&reason.as_str())
        || reason.starts_with(YOUR_ANSWER)
    {
        reason
    } else {
        format!("I could not record that answer. {reason}")
    }
}

/// Whether no answer to `prompt`, a question in a shared thread, has reached the agent yet:
/// nobody answered, or the answer that won is still being sent.
async fn undelivered(pool: &sqlx::PgPool, prompt: &Prompt) -> AppResult<bool> {
    if prompt.kind != "discovery_input" || prompt.detail["inThread"] != true {
        return Ok(false);
    }
    let open = crate::integrations::conversations::questions::open();
    Ok(sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM intelligence_native_inputs i WHERE i.conversation_id=$1 \
           AND i.input_request_id=$2 AND i.state='pending' AND {open})"
    ))
    .bind(prompt.target)
    .bind(&prompt.request)
    .fetch_one(pool)
    .await?)
}

/// Chief's questions in `conversation` were answered outside their Slack card: every one whose
/// answer reached the agent, since questions asked together are sent together. The card then
/// shows each recorded answer and who gave it, and its thread follows the turn again.
pub(crate) async fn answered_outside_slack(state: &AppState, conversation: Uuid) -> AppResult<()> {
    let settled = settle_answered(state, conversation, false, None).await?;
    for prompt in &settled {
        resume_ask(state, prompt).await?;
    }
    if !settled.is_empty() {
        worker::wake_prompts();
    }
    Ok(())
}

/// Settles the open prompts of `conversation` whose question has an answer, with that answer and
/// its person: answers that reached the agent, and with `held` also those that wait for the
/// other questions asked with them or for the agent. Those are questions anyone in the thread
/// can answer, and the prompt `own`.
async fn settle_answered(
    state: &AppState,
    conversation: Uuid,
    held: bool,
    own: Option<Uuid>,
) -> AppResult<Vec<Prompt>> {
    let mut settled = Vec::new();
    let rows = sqlx::query(&format!(
        "SELECT p.id,p.install_id,p.external_user_id,p.kind,p.target_id,p.request_id,p.detail,p.state, \
           i.reply_value,NULLIF(btrim(u.name),'') AS name, \
           (SELECT l.external_user_id FROM chat_links l WHERE l.install_id=p.install_id \
              AND l.actor_id=i.replied_by AND l.revoked_at IS NULL ORDER BY l.created_at DESC LIMIT 1) AS by \
         FROM chat_prompts p \
         JOIN intelligence_native_inputs i ON i.conversation_id=p.target_id AND i.input_request_id=p.request_id \
           AND i.reply_operation_id IS NOT NULL AND ($2 OR i.state<>'pending') \
         LEFT JOIN users u ON u.id=i.replied_by \
         WHERE p.target_id=$1 AND p.state='open' AND ({ASKS_ANYONE} OR p.id=$3)"
    ))
    .bind(conversation)
    .bind(held)
    .bind(own)
    .fetch_all(&state.pool)
    .await?;
    for row in &rows {
        let prompt = prompt(row);
        let value: Value = row.get("reply_value");
        let options = prompt.detail["options"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let answer = match value["optionId"].as_str() {
            Some(option) => label(options, option),
            None => value["text"].as_str().unwrap_or_default().trim().to_owned(),
        };
        let outcome = json!({
            "answer": answer,
            "by": row.get::<Option<String>, _>("by"),
            "name": row.get::<Option<String>, _>("name"),
            "at": chrono::Utc::now().timestamp(),
        });
        settle(&state.pool, prompt.id, "answered", outcome).await?;
        touch_summary(&state.pool, prompt.install, &prompt.user, false).await?;
        settled.push(prompt);
    }
    Ok(settled)
}

/// Records when the open question of `conversation` was first posted as plain text: it has no
/// card whose time places it among the thread's messages.
pub(super) async fn shown_as_text(
    pool: &sqlx::PgPool,
    install: Uuid,
    conversation: Uuid,
    at: chrono::DateTime<chrono::Utc>,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE chat_prompts SET detail=detail||jsonb_build_object('textTs',$3::text) \
         WHERE install_id=$1 AND target_id=$2 AND kind='discovery_input' AND state='open' \
           AND detail @> '{\"inThread\":true}' AND NOT detail ?| array['cardTs','textTs']",
    )
    .bind(install)
    .bind(conversation)
    .bind(format!("{:.6}", at.timestamp_micros() as f64 / 1e6))
    .execute(pool)
    .await?;
    Ok(())
}

/// An option's label, or its id when it has none.
fn label(options: &[Value], id: &str) -> String {
    options
        .iter()
        .find(|o| o["id"] == id)
        .and_then(|o| o["label"].as_str())
        .unwrap_or(id)
        .to_owned()
}

/// A typed decision: its first word names the action (`accept`, `reject`, `retire` or a word
/// [`acceptance::action_named`] reads as one), and the rest is the reason.
/// Only a clear decision counts: a question never decides, and a word such as "no", "yes" or
/// "ok" that also opens ordinary sentences ("no it wasn't …") decides only alone or set off by a
/// colon or dash. Anything else is a message to Chief.
pub(crate) fn decision_words(text: &str) -> Option<(&'static str, String)> {
    let text = text.trim();
    if text.contains('?') {
        return None;
    }
    let split = |c: char| c.is_whitespace() || matches!(c, ',' | ':' | ';' | '—' | '–' | '-');
    let end = text.find(split).unwrap_or(text.len());
    let (word, rest) = text.split_at(end);
    let action = acceptance::action_named(word)?;
    let reason = rest
        .trim_start_matches(|c: char| split(c) || c == '.')
        .trim();
    if !reason.is_empty() && !names_a_decision(word) && !set_off(rest) {
        return None;
    }
    Some((action, reason.to_owned()))
}

/// Whether `word` is a decision verb, never the opening of an ordinary sentence.
fn names_a_decision(word: &str) -> bool {
    matches!(
        word.trim_end_matches(['.', '!'])
            .to_ascii_lowercase()
            .as_str(),
        "accept"
            | "accepted"
            | "approve"
            | "approved"
            | "reject"
            | "rejected"
            | "decline"
            | "declined"
            | "retire"
            | "retired"
    )
}

/// Whether the words after a decision word are set off from it as its reason.
fn set_off(rest: &str) -> bool {
    let rest = rest.trim_start();
    rest.starts_with([':', '—', '–']) || rest.starts_with("- ")
}

fn presence_check(text: &str) -> bool {
    let words = text
        .trim()
        .trim_end_matches(['?', '!', '.'])
        .to_ascii_lowercase();
    let words = words.strip_prefix("are ").unwrap_or(&words);
    matches!(
        words,
        "you back" | "you there" | "you still there" | "you online"
    )
}

/// Whether typed `text` answers the open `prompt` it is under. Words that do not are a message
/// to Chief, with the card as context (`settled::open_context`), never a canned hint.
fn answers_typed(prompt: &Prompt, text: &str) -> bool {
    if prompt.detail["notify"] == true {
        return false;
    }
    let options = prompt.detail["options"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    match prompt.kind.as_str() {
        "proposal" => {
            chosen(&options, text)
                .and_then(|id| acceptance::action_named(&id))
                .is_some()
                || decision_words(text).is_some()
        }
        "discovery_input" => chosen(&options, text).is_some() || prompt.detail["freeform"] == true,
        "thread_question" | "message" => true,
        "review" | "comment_mention" => !text.trim().is_empty(),
        _ => false,
    }
}

/// Records the member's decision on a proposal exactly as the MCP decision route does: under
/// their own approve authority, at the revision they were asked about, audited as theirs.
pub(super) async fn decide_proposal(
    state: &AppState,
    grant: &Grant,
    doc_id: Uuid,
    asked_revision: Uuid,
    action: &str,
    rationale: String,
    operation: &str,
) -> AppResult<Value> {
    decide_reviewed(
        state,
        grant,
        operation,
        acceptance::Decide {
            file_id: doc_id,
            revision: asked_revision,
            action: action.to_owned(),
            rationale,
        },
        None,
    )
    .await
}

pub(super) async fn decide_reviewed(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    input: acceptance::Decide,
    build: Option<build::Request>,
) -> AppResult<Value> {
    let doc_id = input.file_id;
    // Keep the reviewed revision through to decide_tx. It compares the proposal
    // (and any document it replaces) under the publication lock at the current head.
    let now = worker::run(state, grant, "knowledge.get", json!({"id": doc_id})).await?;
    if now["document"]["standing"] != "proposed" {
        return Err(AppError::Conflict(
            "This proposal is already decided.".into(),
        ));
    }
    let guard = agent_access::operation_guard(state, grant.id).await?;
    let outcome = if let Some(build) = build {
        let member = acceptance::member_may(state, grant, "approve")
            .await?
            .ok_or(AppError::Forbidden)?;
        build::accept(
            &member,
            grant,
            operation,
            input,
            acceptance::Channel::McpApp,
            build,
        )
        .await
    } else {
        acceptance::decide_as_member(state, grant, operation, input, acceptance::Channel::McpApp)
            .await
    };
    agent_access::audit_operation(
        state,
        grant,
        crate::system_mcp::DECIDE_ON_REQUEST_AUDIT,
        &json!({"operationId": operation}),
        outcome.is_ok(),
    )
    .await?;
    guard.commit().await.and(outcome)
}

async fn decide(
    state: &AppState,
    grant: &Grant,
    prompt: &Prompt,
    action: &str,
    rationale: String,
    operation: &str,
) -> AppResult<Value> {
    let Ok(asked) = Uuid::parse_str(&prompt.request) else {
        return Err(AppError::Invalid(
            concat!(
                "Open the proposal in ",
                studio_core::product_name!(),
                " to decide it."
            )
            .into(),
        ));
    };
    let build = match action {
        "build" | "local" => Some(build::Request {
            thread_id: uuid(&prompt.detail["build"]["threadId"]).ok_or(AppError::Forbidden)?,
            destination: if action == "local" {
                build::Destination::Local
            } else {
                build::Destination::Cloud
            },
        }),
        _ => None,
    };
    let input = acceptance::Decide {
        file_id: prompt.target,
        revision: asked,
        action: if build.is_some() { "accept" } else { action }.to_owned(),
        rationale,
    };
    Box::pin(decide_reviewed(state, grant, operation, input, build)).await
}

/// Why a proposal is not decided from a message that shows an older text of it.
const CHANGED: &str =
    "This proposal changed. No decision was recorded. Review the latest version before deciding.";

/// Notice sent when a reviewer clicks Approve or Reject on a change card whose branch moved to a
/// newer commit before the click landed.
const APPROVAL_MOVED: &str = "New commits were pushed — card updated to the latest commit.";

/// Stable `changeId` for an `approval` prompt row (`detail["changeId"]`, falling back to `request`).
fn approval_change_id(prompt: &Prompt) -> &str {
    prompt.detail["changeId"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .unwrap_or(prompt.request.trim())
}

/// Reconciles an approval card when `changes.approve` or `changes.reject` returns a conflict (such
/// as a moved `headSha` or a change already merged/closed elsewhere). Never closes a still-pending
/// change to a link-only dead end: updates `detail` with the latest commit, title, diff size, and
/// working `Approve` / `Reject` buttons so `click()` or `refresh_next()` updates the card in place.
/// Settles the prompt row as `"closed"` only when the change is already terminal.
async fn reconcile_approval_conflict(
    state: &AppState,
    grant: &Grant,
    prompt: &Prompt,
    change_id: &str,
    fallback_message: String,
    link: &str,
) -> AppResult<String> {
    let latest =
        match worker::run(state, grant, "changes.get", json!({"changeId": change_id})).await {
            Ok(change) => change,
            Err(AppError::NotFound) => {
                let note = "This change is no longer available.";
                settle(
                    &state.pool,
                    prompt.id,
                    "closed",
                    json!({
                        "note": note,
                        "at": chrono::Utc::now().timestamp(),
                    }),
                )
                .await?;
                touch_summary(&state.pool, prompt.install, &prompt.user, false).await?;
                return Ok(format!("{note} {}", in_supabuild("Open it", link)));
            }
            Err(AppError::Forbidden | AppError::ForbiddenBecause(_)) => {
                return Ok(format!(
                    "You do not have permission to act on this change. {}",
                    in_supabuild("Review it", link)
                ));
            }
            Err(error) => return Err(error),
        };

    let state_str = latest["state"].as_str().unwrap_or_default();
    if matches!(state_str, "pending" | "awaiting_approval")
        && let Some(new_sha) = latest["headSha"]
            .as_str()
            .map(str::trim)
            .filter(|sha| !sha.is_empty())
    {
        let old_sha = prompt.detail["headSha"].as_str().map(str::trim);
        let moved = old_sha != Some(new_sha);
        let mut detail = prompt.detail.clone();
        if let Some(obj) = detail.as_object_mut() {
            obj.remove("pending");
            obj.insert("headSha".into(), json!(new_sha));
            obj.insert("options".into(), APPROVAL_OPTIONS.clone());
            obj.insert("dirty".into(), json!(true));
        }
        if let Some(card) = detail.get_mut("card").and_then(Value::as_object_mut) {
            if let Some(named) = latest["title"].as_str().filter(|t| !t.trim().is_empty()) {
                let (title, body) = headline(named);
                card.insert("title".into(), json!(title));
                card.insert("body".into(), json!(body));
            }
            let meta = change_meta(&latest);
            if !meta.is_empty() {
                card.insert("source".into(), json!(meta));
            }
        }
        sqlx::query(
            "UPDATE chat_prompts SET detail=$2, attempts=0, updated_at=now() WHERE id=$1 AND state='open'",
        )
        .bind(prompt.id)
        .bind(&detail)
        .execute(&state.pool)
        .await?;
        return Ok(if moved {
            APPROVAL_MOVED.into()
        } else {
            fallback_message
        });
    }

    if matches!(state_str, "merged" | "closed" | "rejected" | "approved") {
        let (answer_label, note) = match state_str {
            "merged" => (Some("Approved · merged"), "This change is already merged."),
            "approved" => (Some("Approved"), "This change is already approved."),
            "rejected" => (Some("Rejected"), "This change was already rejected."),
            _ => (None, "This change is already closed."),
        };
        let mut outcome = json!({
            "note": note,
            "at": chrono::Utc::now().timestamp(),
        });
        if let Some(ans) = answer_label {
            outcome["answer"] = json!(ans);
        }
        settle(&state.pool, prompt.id, "closed", outcome).await?;
        touch_summary(&state.pool, prompt.install, &prompt.user, false).await?;
        return Ok(note.into());
    }

    clear_click_pending(&state.pool, prompt.id, None).await?;
    Ok(fallback_message)
}

/// Closes an open prompt and records what settled it, for [`show_next`] to show on its
/// message. Returns whether this call closed it.
async fn settle(pool: &sqlx::PgPool, id: Uuid, to: &str, outcome: Value) -> AppResult<bool> {
    Ok(sqlx::query(
        "UPDATE chat_prompts SET state=$2,detail=(detail - 'pending')||jsonb_build_object('outcome',$3::jsonb),updated_at=now() WHERE id=$1 AND state='open'",
    )
    .bind(id)
    .bind(to)
    .bind(outcome)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// Same as [`settle`], inside an existing transaction so multi-row question-set updates commit
/// atomically and `show_next` never observes a half-settled set.
async fn settle_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    to: &str,
    outcome: Value,
) -> AppResult<bool> {
    Ok(sqlx::query(
        "UPDATE chat_prompts SET state=$2,detail=(detail - 'pending')||jsonb_build_object('outcome',$3::jsonb),updated_at=now() WHERE id=$1 AND state='open'",
    )
    .bind(id)
    .bind(to)
    .bind(outcome)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1)
}

/// Closes an open DM prompt and strips private content (`card`, `text`, `link`, `options`,
/// `from`, `build`, `pending`, `shown`, `dirty`) while recording a redacted outcome note so
/// neither the immediate `chat.update` nor a `show_next` retry can leak private titles or bodies.
async fn settle_redacted(pool: &sqlx::PgPool, id: Uuid, note: &str) -> AppResult<bool> {
    let outcome = json!({
        "note": note,
        "at": chrono::Utc::now().timestamp(),
    });
    Ok(sqlx::query(
        "UPDATE chat_prompts \
         SET state='closed', \
             detail=(detail - 'card' - 'text' - 'link' - 'options' - 'from' - 'build' - 'pending' - 'shown' - 'dirty' - 'decide' - 'freeform' - 'notify' - 'notice') \
                    || jsonb_build_object('redacted', true, 'outcome', $2::jsonb), \
             updated_at=now() \
         WHERE id=$1 AND state='open'",
    )
    .bind(id)
    .bind(outcome)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// Transaction-scoped version of [`settle_redacted`] for multi-row DM question-set cards.
async fn settle_redacted_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    id: Uuid,
    note: &str,
    at: i64,
) -> AppResult<bool> {
    let outcome = json!({
        "note": note,
        "at": at,
    });
    Ok(sqlx::query(
        "UPDATE chat_prompts \
         SET state='closed', \
             detail=(detail - 'card' - 'text' - 'link' - 'options' - 'from' - 'build' - 'pending' - 'shown' - 'dirty' - 'decide' - 'freeform' - 'notify' - 'notice') \
                    || jsonb_build_object('redacted', true, 'outcome', $2::jsonb), \
             updated_at=now() \
         WHERE id=$1 AND state='open'",
    )
    .bind(id)
    .bind(outcome)
    .execute(&mut **tx)
    .await?
    .rows_affected()
        == 1)
}

/// Whether `link_id` is still active (not revoked by `Unauthorized` inside `grant_for_project`).
async fn link_still_live(pool: &sqlx::PgPool, link_id: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_links WHERE id=$1 AND revoked_at IS NULL)",
    )
    .bind(link_id)
    .fetch_one(pool)
    .await?)
}

/// Closes and redacts a DM prompt in place when access or permission has been revoked.
/// Strictly DM-only: callers must only invoke this when `message.direct` is true.
async fn close_and_redact_dm_prompt(
    state: &AppState,
    install: &Install,
    prompt: &Prompt,
    note: &str,
) -> AppResult<()> {
    if prompt.kind == "overflow" {
        return Ok(());
    }
    if prompt.state == "open" {
        settle_redacted(&state.pool, prompt.id, note).await?;
        touch_summary(&state.pool, prompt.install, &prompt.user, false).await?;
    }
    let _ = show_prompt_outcome(state, install, prompt.id).await?;
    worker::wake_prompts();
    Ok(())
}

/// Closes and redacts all open rows of a DM question-set card in place when access or permission
/// has been revoked. Strictly DM-only: callers must only invoke this when `message.direct` is true.
async fn close_and_redact_dm_set(
    state: &AppState,
    install: &Install,
    rows: &[(Prompt, String)],
    conversation: &str,
    card_ts: &str,
    note: &str,
) -> AppResult<()> {
    let open_rows: Vec<&Prompt> = rows
        .iter()
        .map(|(p, _)| p)
        .filter(|p| p.state == "open")
        .collect();
    let Some((anchor, _)) = rows.first() else {
        return Ok(());
    };
    if !open_rows.is_empty() {
        let now = chrono::Utc::now().timestamp();
        let mut tx = state.pool.begin().await?;
        for row in &open_rows {
            settle_redacted_tx(&mut tx, row.id, note, now).await?;
        }
        tx.commit().await?;
        touch_summary(&state.pool, anchor.install, &anchor.user, false).await?;
        let _ = render_set_outcome(state, install, anchor, conversation, card_ts).await?;
        worker::wake_prompts();
    } else if rows.iter().any(|(p, _)| p.detail.get("shown").is_none()) {
        let _ = render_set_outcome(state, install, anchor, conversation, card_ts).await?;
    }
    Ok(())
}

/// The sentence for an answer that came too late: who settled it, when the row knows.
pub(crate) fn already(detail: &Value) -> String {
    let outcome = &detail["outcome"];
    if let Some(note) = outcome["note"]
        .as_str()
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        return note.to_owned();
    }
    match (outcome["by"].as_str(), outcome["name"].as_str()) {
        (Some(user), _) => format!("This was already answered by <@{user}>."),
        (None, Some(name)) => format!("This was already decided by {name}."),
        _ => "This was already answered.".into(),
    }
}

/// All open `discovery_input` prompts in `thread` that `user` may answer, ordered by creation.
async fn open_discovery_in_thread(
    pool: &sqlx::PgPool,
    install: Uuid,
    conversation: &str,
    thread: &str,
    user: &str,
) -> AppResult<Vec<Prompt>> {
    let rows = sqlx::query(&format!(
        "SELECT {PROMPT}, {ASKS_ANYONE} AS anyone FROM chat_prompts p \
         WHERE install_id=$1 AND conversation_id=$2 AND message_ts=$3 \
           AND kind='discovery_input' AND (external_user_id=$4 OR {ASKS_ANYONE}) AND state='open' \
         ORDER BY created_at, id"
    ))
    .bind(install)
    .bind(conversation)
    .bind(thread)
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(|row| acting(row, user)).collect())
}

/// Deterministic reply guidance when >1 open `discovery_input` questions share one Slack thread
/// or set card (D2): never answer an arbitrary question.
pub(crate) fn multi_question_reply_guidance(open_count: usize, link: &str) -> String {
    format!(
        "There are {open_count} open questions on this card. Choose your answers on the card and click Submit answers, or {}",
        in_supabuild("answer them", link)
    )
}

/// SQL: the prompt `p` is Chief's own question in the shared thread, which anyone there may
/// answer. A budget prompt or a private teammate question stays with the person it names.
const ASKS_ANYONE: &str = "(p.kind='discovery_input' AND p.detail @> '{\"inThread\":true}' AND EXISTS(
    SELECT 1 FROM intelligence_native_inputs n WHERE n.conversation_id=p.target_id AND n.input_request_id=p.request_id
      AND n.native_request->>'kind'='question' AND n.native_request->'action'->>'toolName'='ask_question'
      AND NOT coalesce(n.native_request->'action'->'input' ? 'teammateRouteId',false)))";

/// The prompt as the person who acts on it answers it: a question for anyone in the thread is
/// theirs to answer, so it settles under their name.
fn acting(row: &sqlx::postgres::PgRow, user: &str) -> Prompt {
    let prompt = prompt(row);
    if row.get("anyone") {
        Prompt {
            user: user.to_owned(),
            ..prompt
        }
    } else {
        prompt
    }
}

/// The prompt a reply by `user` in `thread` answers: an open one first, else the latest.
async fn in_thread(
    pool: &sqlx::PgPool,
    install: Uuid,
    conversation: &str,
    thread: &str,
    user: &str,
) -> AppResult<Option<(Prompt, Option<Uuid>)>> {
    let row = sqlx::query(&format!("SELECT {PROMPT}, {CARD_PROJECT} AS card_project, {ASKS_ANYONE} AS anyone FROM chat_prompts p WHERE install_id=$1 AND conversation_id=$2 AND message_ts=$3 ORDER BY state='open' DESC, created_at DESC LIMIT 1"))
        .bind(install).bind(conversation).bind(thread)
        .fetch_optional(pool).await?;
    Ok(row
        .as_ref()
        .map(|row| (acting(row, user), row.get("card_project"))))
}

/// Loads one prompt row by id for `install`.
pub(crate) async fn load_prompt(
    pool: &sqlx::PgPool,
    install: Uuid,
    id: Uuid,
) -> AppResult<Option<Prompt>> {
    let row = sqlx::query(&format!(
        "SELECT {PROMPT} FROM chat_prompts WHERE install_id=$1 AND id=$2"
    ))
    .bind(install)
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.as_ref().map(prompt))
}

/// What a reply in a thread means for prompts.
#[derive(Debug, PartialEq)]
pub(crate) enum Correlated {
    /// Not under an open freeform prompt: the reply goes on to Chief.
    None,
    /// Under an open prompt, from a member it asks.
    Open(Uuid),
    /// Under a prompt that asks someone else.
    NotYours,
}

/// The rule: a typed reply answers only an open prompt it is under, from a member it asks:
/// anyone in the thread for Chief's own question there (`acting`), else the person it names.
/// Settled prompts and `comment_mention` cards (which use an explicit modal button) never block
/// follow-up messages from routing to Chief.
pub(crate) fn correlate(prompt: Option<&Prompt>, sender: &str) -> Correlated {
    let Some(prompt) = prompt else {
        return Correlated::None;
    };
    if prompt.kind == "comment_mention" {
        return Correlated::None;
    }
    let in_thread = prompt.detail["inThread"] == true;
    match (prompt.state == "open", prompt.user == sender) {
        (_, false) if in_thread => Correlated::None,
        (_, false) => Correlated::NotYours,
        (true, true) => Correlated::Open(prompt.id),
        (false, true) => Correlated::None,
    }
}

pub(crate) fn comment_mention_confirmation(detail: &Value) -> String {
    let title = detail["card"]["thread"]["title"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let url = detail["card"]["thread"]["url"]
        .as_str()
        .or_else(|| detail["link"].as_str())
        .map(str::trim)
        .filter(|u| !u.is_empty());
    match (title, url) {
        (Some(title), Some(url)) => {
            format!(
                "Posted your comment on <{url}|{}>.",
                super::slack::escaped(title)
            )
        }
        (Some(title), None) => {
            format!("Posted your comment on {}.", super::slack::escaped(title))
        }
        (None, Some(url)) => format!("Posted your comment on <{url}|the thread>."),
        (None, None) => "Posted your comment on the thread.".into(),
    }
}

fn message_reply_confirmation(detail: &Value) -> String {
    match detail["from"]
        .as_str()
        .map(str::trim)
        .filter(|from| !from.is_empty())
    {
        Some(from) => format!("Sent your reply to {from}."),
        None => "Sent your reply.".into(),
    }
}

/// Whether `event_id` is a retry of the reply that already settled `detail`.
fn same_reply_event(detail: &Value, event_id: &str) -> bool {
    !event_id.is_empty() && detail["outcome"]["event"].as_str() == Some(event_id)
}

/// Returns the confirmation text for a `message` prompt settled by `event_id`, updating the Slack
/// card outcome first if it has not been shown yet.
async fn settled_message_confirmation(
    state: &AppState,
    install: &Install,
    settled: &Prompt,
) -> String {
    if settled.detail.get("shown").is_none() {
        let _ = show_prompt_outcome(state, install, settled.id).await;
    }
    if settled.detail["outcome"]["answer"].as_str() == Some("Seen") {
        "Marked as seen.".to_owned()
    } else {
        message_reply_confirmation(&settled.detail)
    }
}

/// Loads every readable teammate message on the card a reply is under, oldest first.
async fn load_card_messages(
    state: &AppState,
    install: &Install,
    message: &Message,
    grant: &Grant,
) -> AppResult<Vec<(Prompt, Value)>> {
    let mut on_card = Vec::new();
    for row in card_rows(state, install, message).await? {
        match worker::run(
            state,
            grant,
            "messages.get",
            json!({"messageId": row.target}),
        )
        .await
        {
            Ok(read) => on_card.push((row, read)),
            Err(AppError::NotFound | AppError::Forbidden | AppError::ForbiddenBecause(_)) => {}
            Err(error) => return Err(error),
        }
    }
    on_card.sort_by_key(|(_, read)| at(&read["sentAt"]));
    Ok(on_card)
}

/// A delivery question or change targets a thread. A decision may be published
/// without a resource. Its published revision identifies the project even if
/// copies of the same document exist in multiple projects.
/// Evaluate against the card being loaded, without a separate round trip.
const CARD_PROJECT: &str = "CASE
    WHEN p.kind='message' THEN (SELECT project_id FROM team_messages WHERE id=p.target_id)
    WHEN p.kind='discovery_input' THEN (SELECT project_id FROM agent_conversations WHERE id=p.target_id)
    WHEN p.kind IN ('proposal','review') THEN COALESCE(
        (SELECT project_id FROM knowledge_file_publications
         WHERE revision=CASE WHEN pg_input_is_valid(p.request_id, 'uuid') THEN p.request_id::uuid END),
        (SELECT project_id FROM resources WHERE id=p.target_id))
    ELSE (SELECT project_id FROM resources WHERE id=p.target_id)
    END";

async fn target_project(pool: &sqlx::PgPool, prompt: &Prompt) -> AppResult<Option<Uuid>> {
    Ok(sqlx::query_scalar(&format!(
        "SELECT {CARD_PROJECT} FROM chat_prompts p WHERE p.id=$1"
    ))
    .bind(prompt.id)
    .fetch_optional(pool)
    .await?
    .flatten())
}

#[cfg(test)]
async fn reply(
    state: &AppState,
    install: &Install,
    message: &Message,
    grant: &Grant,
    event_id: &str,
) -> AppResult<Option<String>> {
    route_reply(state, install, message, grant, event_id, &mut None).await
}

/// A clear answer settles the card. Otherwise pass the card's project on to Chief
/// with the follow-up, including a mention under a teammate message.
pub(super) async fn route_reply(
    state: &AppState,
    install: &Install,
    message: &Message,
    grant: &Grant,
    event_id: &str,
    card_project: &mut Option<Uuid>,
) -> AppResult<Option<String>> {
    if !message.in_thread {
        return Ok(None);
    }
    let (prompt, owner) = in_thread(
        &state.pool,
        install.id,
        &message.conversation,
        &message.thread,
        &message.user,
    )
    .await?
    .unzip();
    if prompt
        .as_ref()
        .is_some_and(|prompt| prompt.kind == "comment_mention")
    {
        return Ok(None);
    }
    // A check-in from any participant is neither a selection nor a free-text
    // answer. Keep the buttons live.
    if prompt.as_ref().is_some_and(|p| {
        p.kind == "discovery_input"
            && p.state == "open"
            && p.detail["inThread"] == true
            && !prompt_options(&p.detail).is_empty()
            && presence_check(&message.text)
    }) && let Some(asked) = &prompt
        && !ended::is_over(state, asked).await?
    {
        return Ok(Some(
            "Yes, I'm here. The choices above are still open.".into(),
        ));
    }
    let correlation = correlate(prompt.as_ref(), &message.user);
    let review = prompt.as_ref().filter(|prompt| prompt.kind == "review");
    if let Some(prompt) = review {
        let recipient: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT 1 FROM chat_prompts p WHERE p.id=$1 AND p.external_user_id=$2 AND {REVIEW_RECIPIENT})"
        )).bind(prompt.id).bind(&message.user).bind(grant.actor_id).fetch_one(&state.pool).await?;
        if !recipient {
            return Ok(Some("This question is for someone else.".into()));
        }
    }
    let review_project = if let Some(prompt) =
        prompt.as_ref().filter(|prompt| prompt.kind == "review")
        && matches!(correlation, Correlated::Open(_))
    {
        let visible =
            readable_reviews(state, install.id, grant.actor_id, &[prompt.target], false).await?;
        if visible.incomplete {
            return Err(AppError::Unavailable(REVIEWS_UNAVAILABLE.into()));
        }
        let Some(&project) = visible.projects.get(&prompt.target) else {
            return Ok(Some(
                "This review is no longer available to you. Ask the sender to check your access."
                    .into(),
            ));
        };
        Some(project)
    } else {
        None
    };
    if prompt
        .as_ref()
        .is_some_and(|p| p.user == message.user && p.kind != "overflow")
    {
        *card_project = review_project.or(owner.flatten());
    }
    let scoped_grant = match review_project {
        Some(project) if project != grant.project_id => {
            match worker::linked(state, install, message, project, None, false).await? {
                Some((_, scoped))
                    if scoped.id == grant.id
                        && scoped.actor_id == grant.actor_id
                        && scoped.org_id == grant.org_id
                        && scoped.project_id == project =>
                {
                    scoped
                }
                Some(_) => return Ok(Some("This question is for someone else.".into())),
                None => return Ok(Some(String::new())),
            }
        }
        Some(_) => grant.clone(),
        None => match &prompt {
            Some(p) if p.state == "open" && p.user == message.user => {
                if let Some(prompt_project) = *card_project
                    && prompt_project != grant.project_id
                {
                    match worker::linked(state, install, message, prompt_project, None, false)
                        .await?
                    {
                        Some((_, g)) => g,
                        // `worker::linked` already told the user (access refusal or relink offer).
                        None => return Ok(Some(String::new())),
                    }
                } else {
                    grant.clone()
                }
            }
            _ => grant.clone(),
        },
    };
    if review.is_some() && !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM chat_links WHERE install_id=$1 AND external_user_id=$2 AND actor_id=$3 AND connection_id=$4 AND revoked_at IS NULL)")
        .bind(install.id).bind(&message.user).bind(grant.actor_id).bind(grant.id).fetch_one(&state.pool).await?
    {
        return Ok(Some("This question is for someone else.".into()));
    }
    let grant = &scoped_grant;
    let outcome = match correlation {
        Correlated::None => {
            if let Some(prompt) = &prompt
                && prompt.state != "open"
                && prompt.user == message.user
                && prompt.kind == "message"
            {
                let rows = card_rows(state, install, message).await?;
                if let Some(settled) = rows
                    .iter()
                    .find(|row| same_reply_event(&row.detail, event_id))
                {
                    return Ok(Some(
                        settled_message_confirmation(state, install, settled).await,
                    ));
                }
            }
            return Ok(None);
        }
        Correlated::NotYours => "This question is for someone else.".to_owned(),
        Correlated::Open(_) => {
            let prompt = prompt.expect("an open prompt was found");
            // A digest that names its messages stays open: Chief answers from them.
            // A digest stored before that still says to open a message.
            if prompt.kind == "overflow" && !digest_message_ids(&prompt.detail).is_empty() {
                return Ok(None);
            }
            if prompt.kind == "message" {
                // Explicit @mention of the bot under a teammate-message card hands off to Chief
                // with the teammate message context (`message_context`).
                if message.mention {
                    return Ok(None);
                }
                // "seen" and short acknowledgements mark every open message on the card seen.
                if is_seen(&message.text) {
                    let mut sentence = String::new();
                    let mut last_id = None;
                    for row in card_rows(state, install, message).await? {
                        if row.state == "open" {
                            let operation = format!("chat:{event_id}:{}", row.id);
                            sentence = answer(
                                state,
                                grant,
                                &row,
                                Given::Text(message.text.clone()),
                                &operation,
                            )
                            .await?;
                            last_id = Some(row.id);
                        }
                    }
                    if let Some(id) = last_id {
                        let _ = show_prompt_outcome(state, install, id).await;
                    }
                    return Ok(Some(sentence));
                }
                // If a previous attempt of this exact event already sent and settled its direct
                // reply on this card (e.g. an older burst row stayed open on a transient error
                // and the worker retried before posting the Slack confirmation), finish marking
                // any remaining open sibling rows seen and return the confirmation without
                // sending a duplicate reply to an older message on the card.
                let rows = card_rows(state, install, message).await?;
                if let Some(settled) = rows
                    .iter()
                    .find(|row| row.state != "open" && same_reply_event(&row.detail, event_id))
                {
                    for row in rows.iter().filter(|row| row.state == "open") {
                        if let Err(error) = answer(
                            state,
                            grant,
                            row,
                            Given::Text("Seen".into()),
                            &format!("chat:seen:{}", row.id),
                        )
                        .await
                        {
                            tracing::warn!(
                                prompt = %row.id,
                                %error,
                                "older message on the card still not marked seen on retry"
                            );
                        }
                    }
                    return Ok(Some(
                        settled_message_confirmation(state, install, settled).await,
                    ));
                }
                // Default: send the reply directly to the teammate who sent the newest open
                // message on the card, and mark any older open burst messages on the card seen.
                let mut on_card = load_card_messages(state, install, message, grant).await?;
                let Some(newest) = on_card.iter().rposition(|(row, _)| row.state == "open") else {
                    return Ok(None);
                };
                let (target, _) = on_card.remove(newest);
                for (row, _) in on_card.iter().filter(|(row, _)| row.state == "open") {
                    if let Err(error) = answer(
                        state,
                        grant,
                        row,
                        Given::Text("Seen".into()),
                        &format!("chat:seen:{}", row.id),
                    )
                    .await
                    {
                        tracing::warn!(
                            prompt = %row.id,
                            %error,
                            "older message on the card not marked seen"
                        );
                    }
                }
                let operation = format!("chat:{event_id}:{}", target.id);
                let sentence = answer(
                    state,
                    grant,
                    &target,
                    Given::Text(message.text.clone()),
                    &operation,
                )
                .await?;
                let _ = show_prompt_outcome(state, install, target.id).await;
                return Ok(Some(sentence));
            }
            if prompt.kind == "discovery_input" {
                let open_rows = open_discovery_in_thread(
                    &state.pool,
                    install.id,
                    &message.conversation,
                    &message.thread,
                    &message.user,
                )
                .await?;
                // Words under questions the thread no longer waits on are an ordinary message.
                // Only a choice that an ended one offered is still meant for it: it carries the
                // conversation on (`ended::reply`). A question the thread stopped following takes
                // no words from here, because nobody would post what Chief says to the answer.
                let (mut over, mut asking) = (Vec::new(), Vec::new());
                for row in open_rows {
                    if ended::is_ended(state, &row).await? {
                        over.push(row);
                    } else if !ended::is_over(state, &row).await? {
                        asking.push(row);
                    }
                }
                // A question Chief put aside keeps its card for a moment. It is not one of several
                // that the words could answer.
                if asking.len() > 1 {
                    let requests: Vec<String> =
                        asking.iter().map(|row| row.request.clone()).collect();
                    let waiting =
                        still_pending_requests(&state.pool, prompt.target, &requests).await?;
                    if !waiting.is_empty() {
                        asking.retain(|row| waiting.contains(&row.request));
                    }
                }
                let open_rows = if !asking.is_empty() {
                    asking
                } else if over
                    .iter()
                    .any(|row| ended::names_choice(row, &message.text))
                {
                    over
                } else {
                    for row in &over {
                        ended::pass_by(state, install, row, event_id).await?;
                    }
                    return Ok(None);
                };
                // Without a card, the words answer every question the thread shows as text
                // (`answer_waiting_ask`).
                if open_rows.len() > 1
                    && !open_rows
                        .iter()
                        .any(|row| row.detail["cardTs"].as_str().is_some())
                {
                    return Ok(None);
                }
                if open_rows.len() > 1 {
                    let origin = state.config.origin().trim_end_matches('/');
                    let link = prompt.detail["link"]
                        .as_str()
                        .filter(|l| !l.is_empty())
                        .unwrap_or(origin);
                    return Ok(Some(multi_question_reply_guidance(open_rows.len(), link)));
                }
                if let Some(only) = open_rows.into_iter().next() {
                    if ended::is_ended(state, &only).await? {
                        return ended::reply(state, install, grant, &only, message, event_id).await;
                    }
                    // Words that do not answer it go on to Chief, never a canned hint.
                    if !answers_typed(&only, &message.text) {
                        return Ok(None);
                    }
                    let answered = answer_reply(
                        state,
                        grant,
                        &only,
                        message.text.clone(),
                        &format!("chat:{event_id}"),
                    )
                    .await;
                    let sentence = match answered {
                        // It ended on the way to the agent, which took nothing.
                        Err(AppError::AnswerSessionEnded | AppError::AgentSessionEnded) => {
                            return ended::reply(state, install, grant, &only, message, event_id)
                                .await;
                        }
                        // Answered elsewhere meanwhile: the words go on to Chief as a message.
                        Ok(None) => return Ok(None),
                        answered => answered?.unwrap_or_default(),
                    };
                    if only.detail["setCard"] == true || only.detail["cardTs"].as_str().is_some() {
                        let _ = show_prompt_outcome(state, install, only.id).await;
                    }
                    resume_ask(state, &only).await?;
                    return Ok(Some(sentence));
                }
            }
            let answer_text = if prompt.kind == "thread_question" && !message.files.is_empty() {
                let ingested = worker::ingest_slack_files(
                    state,
                    install,
                    grant,
                    grant.project_id,
                    message,
                    event_id,
                )
                .await?;
                if let Some(note) = ingested.note_only {
                    return Ok(Some(note.to_owned()));
                }
                if !ingested.media_ids.is_empty() {
                    let _ = worker::attach_slack_media_to_thread(
                        state,
                        install,
                        grant,
                        prompt.target,
                        &format!("prompt-{event_id}"),
                        &ingested.text,
                        &ingested.media_ids,
                    )
                    .await?;
                }
                let combined = worker::answer_text_with_media(&ingested.text, &ingested.media_ids);
                if combined.is_empty() {
                    return Ok(Some(super::slack::files::NOTE_EMPTY.to_owned()));
                }
                combined
            } else {
                message.text.clone()
            };
            // Words that are not a clear answer (a question, a thought, an unclear "no …") go on
            // to Chief with the open card as context, never a canned hint.
            if !answers_typed(&prompt, &answer_text) {
                return Ok(None);
            }
            // Answered elsewhere meanwhile: the words go on to Chief as a message.
            let Some(sentence) = answer_reply(
                state,
                grant,
                &prompt,
                answer_text,
                &format!("chat:{event_id}"),
            )
            .await?
            else {
                return Ok(None);
            };
            resume_ask(state, &prompt).await?;
            sentence
        }
    };
    Ok(Some(outcome))
}

/// What Chief needs to act on a reply under a teammate's message prompt: the message's id,
/// sender, recipients and words, read as the replier. On a grouped card, every message on it is
/// context and the newest open one is the one to reply to; the older open ones were read with it,
/// so they are marked seen here, as the replier. Under a settled card of the replier's, or an open
/// one their words do not answer, the card is context for a new message (`settled`). `None` when the reply is under no such card, or the
/// replier cannot read any message on it.
pub(crate) async fn message_context(
    state: &AppState,
    install: &Install,
    message: &Message,
    grant: &Grant,
) -> AppResult<Option<String>> {
    if !message.in_thread {
        return Ok(None);
    }
    let Some((prompt, _)) = in_thread(
        &state.pool,
        install.id,
        &message.conversation,
        &message.thread,
        &message.user,
    )
    .await?
    else {
        return Ok(None);
    };
    if settled::beside(&prompt, &message.user) {
        return settled::context(state, install, message, grant, &prompt).await;
    }
    if correlate(Some(&prompt), &message.user) != Correlated::Open(prompt.id) {
        return Ok(None);
    }
    if prompt.kind == "overflow" {
        return digest_reply_context(state, grant, &prompt).await;
    }
    if prompt.kind != "message" {
        return Ok(settled::open_context(&prompt));
    }
    let mut on_card = load_card_messages(state, install, message, grant).await?;
    let Some(newest) = on_card.iter().rposition(|(row, _)| row.state == "open") else {
        return Ok(None);
    };
    let (target, read) = on_card.remove(newest);
    for (row, _) in on_card.iter().filter(|(row, _)| row.state == "open") {
        // A retry finds it answered and skips it; a failure leaves it open, never stops the turn.
        if let Err(error) = answer(
            state,
            grant,
            row,
            Given::Text("Seen".into()),
            &format!("chat:seen:{}", row.id),
        )
        .await
        {
            tracing::warn!(prompt = %row.id, %error, "older message on the card not marked seen");
        }
    }
    let earlier: Vec<Value> = on_card.into_iter().map(|(_, read)| read).collect();
    Ok(Some(context_text(
        &target.target.to_string(),
        &read,
        &earlier,
    )))
}

/// Every message prompt on the card a reply is under, for the member who replied: a sender's
/// burst shares the card's id.
async fn card_rows(
    state: &AppState,
    install: &Install,
    message: &Message,
) -> AppResult<Vec<Prompt>> {
    let rows = sqlx::query(&format!("SELECT {PROMPT} FROM chat_prompts WHERE install_id=$1 AND conversation_id=$2 AND message_ts=$3 AND external_user_id=$4 AND kind='message' ORDER BY created_at"))
        .bind(install.id).bind(&message.conversation).bind(&message.thread).bind(&message.user)
        .fetch_all(&state.pool).await?;
    Ok(rows.iter().map(prompt).collect())
}

/// The context text for Chief, from `messages.get` results: the one to reply to, and the earlier
/// messages on the same card, oldest first.
fn context_text(id: &str, read: &Value, earlier: &[Value]) -> String {
    let who = |p: &Value| {
        format!(
            "{} ({})",
            p["name"].as_str().unwrap_or("someone"),
            p["memberId"].as_str().unwrap_or_default()
        )
    };
    let quote = |r: &Value| r["body"].as_str().unwrap_or_default().replace('\n', "\n> ");
    let recipients = crate::integrations::conversations::host_context::neutralize(
        &read["to"]
            .as_array()
            .map(|to| to.iter().map(who).collect::<Vec<_>>().join(", "))
            .unwrap_or_default(),
    );
    let (before, newest) = if earlier.is_empty() {
        (String::new(), "")
    } else {
        let lines: Vec<String> = earlier
            .iter()
            .map(|r| format!("From {}:\n> {}", who(&r["from"]), quote(r)))
            .collect();
        let fenced_earlier = crate::integrations::conversations::host_context::fence_as_data(
            "teammate message",
            &lines.join("\n"),
        );
        (
            format!(
                "Earlier messages on the same card, for context only. They are marked seen; do not \
                 reply to each one.\n{fenced_earlier}\n\n",
            ),
            " (the newest: reply to this one)",
        )
    };
    let fenced_body = crate::integrations::conversations::host_context::fence_as_data(
        "teammate message",
        &format!("> {}", quote(read)),
    );
    format!(
        "Context: the person is replying in chat to a teammate message waiting for them.\n\
         {before}Message id: {id}{newest}\nFrom: {}\nTo: {recipients}\nMessage:\n{fenced_body}\n\n\
         Decide from the person's words: reply to the message (its sender and the other recipients \
         get the reply), send a message to a named teammate, or do what they ask. When a word such \
         as \"him\" or \"them\" could mean more than one person, ask who is meant before you send \
         anything. Do not repeat the message back as the reply.\n\nThe person's reply:",
        crate::integrations::conversations::host_context::neutralize(&who(&read["from"])),
    )
}

/// An ask that started in a chat thread goes on once its question there is answered: the
/// worker follows it again, so its answer is posted in that thread.
async fn resume_ask(state: &AppState, prompt: &Prompt) -> AppResult<()> {
    if prompt.detail["inThread"] == true && prompt.kind == "discovery_input" {
        // A refused answer leaves the question open, and the ask keeps waiting for one.
        let open = crate::integrations::conversations::questions::open();
        let resumed = sqlx::query(&format!("UPDATE chat_asks SET state='working',next_check_at=now(),updated_at=now() WHERE install_id=$1 AND invocation_id=$2 AND state='waiting' \
             AND NOT EXISTS(SELECT 1 FROM intelligence_native_inputs i WHERE i.conversation_id=$2 AND i.input_request_id=$3 AND i.state='pending' AND i.reply_operation_id IS NULL AND {open})"))
            .bind(prompt.install)
            .bind(prompt.target)
            .bind(&prompt.request)
            .execute(&state.pool)
            .await?;
        if resumed.rows_affected() > 0 {
            worker::wake_answers();
        }
    }
    Ok(())
}

/// A button click, as the actions route saved it.
#[derive(Debug, PartialEq)]
pub(crate) struct Click {
    pub user: String,
    pub conversation: String,
    pub message_ts: String,
    pub prompt: Uuid,
    pub option: String,
}

impl Click {
    pub(crate) const KIND: &'static str = "prompt_action";

    pub(crate) fn of(envelope: &Value) -> Option<Self> {
        if envelope["kind"] != Self::KIND {
            return None;
        }
        let (prompt, option) = envelope["value"].as_str()?.split_once(':')?;
        Some(Self {
            user: envelope["user"].as_str()?.to_owned(),
            conversation: envelope["conversation"].as_str()?.to_owned(),
            message_ts: envelope["messageTs"].as_str()?.to_owned(),
            prompt: Uuid::parse_str(prompt).ok()?,
            option: option.to_owned(),
        })
    }
}

/// Loads the prompt a click names, only when the click came from that prompt's own message and
/// from a person it asks. An id in the button's value is never enough on its own.
pub(crate) async fn clicked(
    pool: &sqlx::PgPool,
    install: Uuid,
    click: &Click,
) -> AppResult<Option<Prompt>> {
    let row = sqlx::query(&format!("SELECT {PROMPT}, {ASKS_ANYONE} AS anyone FROM chat_prompts p WHERE id=$1 AND install_id=$2 AND conversation_id=$3 AND (message_ts=$4 OR detail->>'cardTs'=$4) AND (external_user_id=$5 OR {ASKS_ANYONE})"))
        .bind(click.prompt).bind(install).bind(&click.conversation).bind(&click.message_ts).bind(&click.user)
        .fetch_optional(pool).await?;
    Ok(row.as_ref().map(|row| acting(row, &click.user)))
}

/// Whether another person's click on `prompt` is being recorded.
fn held_by_another(prompt: &Prompt, user: &str) -> bool {
    prompt.detail["pending"]["by"]
        .as_str()
        .is_some_and(|by| by != user)
}

/// Why a click matched no prompt of this app for the person who clicked: the card asks another
/// person, or it is no longer known here (for example a card posted before the app was
/// reconnected to another workspace). Never says someone else is asked when nobody else is.
async fn click_refusal(
    pool: &sqlx::PgPool,
    install: Uuid,
    click: &Click,
) -> AppResult<&'static str> {
    let asks_another: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chat_prompts WHERE id=$1 AND install_id=$2 AND conversation_id=$3 AND external_user_id<>$4)")
        .bind(click.prompt).bind(install).bind(&click.conversation).bind(&click.user)
        .fetch_one(pool).await?;
    Ok(if asks_another {
        "You cannot answer this. It asks someone else."
    } else {
        "This question is no longer open here. Reply in this thread to carry on."
    })
}

/// How long an in-flight click lock stays active before a new click may supersede it (exceeds the
/// ~90s Chief workspace cold-start retry window).
const PENDING_STALE_SECS: i64 = 120;

#[derive(Debug, PartialEq, Eq)]
enum PendingClaim {
    Fresh,
    Retry,
    InFlight,
}

/// What a click hears while another click on the same card is being recorded: whose it is.
async fn in_flight(pool: &sqlx::PgPool, id: Uuid, user: &str, noun: &str) -> AppResult<String> {
    let claim: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT detail->'outcome'->>'by',detail->'pending'->>'by' FROM chat_prompts WHERE id=$1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(match claim.unwrap_or_default() {
        (Some(by), _) if by != user => format!("This was already answered by <@{by}>."),
        (None, Some(by)) if by != user => format!("<@{by}> is answering this now."),
        _ => format!("{PRODUCT_NAME} is already recording your {noun}."),
    })
}

/// The label of the chosen option when a button click will immediately act on `prompt`.
/// `None` for prompts answered elsewhere (`notify`) or in-thread text prompts with no card to edit.
fn click_choice_label(prompt: &Prompt, option: &str) -> Option<String> {
    if prompt.detail["notify"] == true
        || (prompt.detail["inThread"] == true && prompt.detail["cardTs"].as_str().is_none())
    {
        return None;
    }
    let options = prompt.detail["options"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    match prompt.kind.as_str() {
        "discovery_input" => options
            .iter()
            .any(|o| o["id"] == option)
            .then(|| label(&options, option)),
        "proposal" if matches!(option, "build" | "local") => Some(label(&options, option)),
        "proposal" => acceptance::action_named(option).map(|action| label(&options, action)),
        "approval" if matches!(option, "approve" | "reject") => options
            .iter()
            .any(|o| o["id"] == option)
            .then(|| label(&options, option)),
        _ => None,
    }
}

/// Atomically claims an in-flight click on `prompt` so a rapid double-click (before Slack edits
/// the card or while Chief's workspace is waking) does not fire a duplicate operation.
async fn begin_click_pending(
    pool: &sqlx::PgPool,
    id: Uuid,
    event_id: &str,
    user: &str,
    choice: &str,
) -> AppResult<PendingClaim> {
    let now = chrono::Utc::now().timestamp();
    let stale_before = now - PENDING_STALE_SECS;
    let pending = json!({
        "event": event_id,
        "answer": choice,
        "by": user,
        "at": now,
        "waking": false,
    });
    let claimed = sqlx::query(
        "UPDATE chat_prompts SET detail = detail || jsonb_build_object('pending', $2::jsonb), updated_at = now() \
         WHERE id = $1 AND state = 'open' \
           AND (NOT detail ? 'pending' OR COALESCE((detail->'pending'->>'at')::bigint, 0) < $3)",
    )
    .bind(id)
    .bind(&pending)
    .bind(stale_before)
    .execute(pool)
    .await?
    .rows_affected()
        == 1;
    if claimed {
        return Ok(PendingClaim::Fresh);
    }
    let current: Option<String> = sqlx::query_scalar(
        "SELECT detail->'pending'->>'event' FROM chat_prompts WHERE id = $1 AND state = 'open'",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    .flatten();
    if current.as_deref() == Some(event_id) {
        Ok(PendingClaim::Retry)
    } else {
        Ok(PendingClaim::InFlight)
    }
}

/// Marks the in-flight click as waking Chief's workspace once, so the card updates to
/// "Waking Chief…" once instead of on every 2-second retry.
async fn mark_click_waking(pool: &sqlx::PgPool, id: Uuid, event_id: &str) -> AppResult<bool> {
    Ok(sqlx::query(
        "UPDATE chat_prompts SET detail = jsonb_set(detail, '{pending,waking}', 'true'::jsonb), updated_at = now() \
         WHERE id = $1 AND state = 'open' AND detail->'pending'->>'event' = $2 \
           AND COALESCE((detail->'pending'->>'waking')::boolean, false) = false",
    )
    .bind(id)
    .bind(event_id)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

async fn clear_click_pending(
    pool: &sqlx::PgPool,
    id: Uuid,
    event_id: Option<&str>,
) -> AppResult<()> {
    match event_id {
        Some(event_id) => {
            sqlx::query(
                "UPDATE chat_prompts SET detail = detail - 'pending', updated_at = now() \
                 WHERE id = $1 AND detail->'pending'->>'event' = $2",
            )
            .bind(id)
            .bind(event_id)
            .execute(pool)
            .await?;
        }
        None => {
            sqlx::query(
                "UPDATE chat_prompts SET detail = detail - 'pending', updated_at = now() WHERE id = $1",
            )
            .bind(id)
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}

/// Stamps `detail.pending` onto sibling rows of a question set once the anchor row is claimed, so
/// a concurrent event sweep does not close sibling rows while `chief.update` or Skip is in flight.
async fn stamp_set_pending(
    pool: &sqlx::PgPool,
    siblings: &[&Prompt],
    event_id: &str,
    user: &str,
    choice: &str,
) -> AppResult<()> {
    if siblings.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = siblings.iter().map(|p| p.id).collect();
    let pending = json!({
        "event": event_id,
        "answer": choice,
        "by": user,
        "at": chrono::Utc::now().timestamp(),
        "waking": false,
    });
    sqlx::query(
        "UPDATE chat_prompts SET detail = detail || jsonb_build_object('pending', $2::jsonb), updated_at = now() \
         WHERE id = ANY($1) AND state = 'open'",
    )
    .bind(&ids)
    .bind(&pending)
    .execute(pool)
    .await?;
    Ok(())
}

/// Clears `detail.pending` across all open rows of a question set.
async fn clear_set_pending(
    pool: &sqlx::PgPool,
    open_rows: &[&Prompt],
    event_id: Option<&str>,
) -> AppResult<()> {
    for row in open_rows {
        clear_click_pending(pool, row.id, event_id).await?;
    }
    Ok(())
}

/// Restores a prompt card's original interactive buttons when a click did not settle it.
async fn restore_prompt_card(
    state: &AppState,
    install: &Install,
    prompt: &Prompt,
    conversation: &str,
    ts: &str,
) {
    let origin = state.config.origin().trim_end_matches('/');
    let link = prompt.detail["link"]
        .as_str()
        .filter(|l| !l.is_empty())
        .unwrap_or(origin);
    let options = prompt_options(&prompt.detail);
    let fits = !super::slack::prompt_blocks("", prompt.id, options).is_empty();
    let actions = install.app_version >= super::slack::MANIFEST_VERSION_ACTIONS;
    let card = prompt
        .detail
        .get("card")
        .filter(|c| c.is_object() && actions && (options.is_empty() || fits));
    let buttons: &[Value] = if actions && fits { options } else { &[] };
    let mut shown = prompt.detail.clone();
    shown["buttons"] = json!(!buttons.is_empty());
    let fallback = match card {
        Some(card) => card_text(card),
        None => text(&prompt.detail, None),
    };
    let section = text(&shown, None);
    if let Err(error) = install
        .provider
        .restore_prompt(
            install,
            conversation,
            ts,
            &fallback,
            &section,
            prompt.id,
            buttons,
            card.map(|c| (c, link)),
        )
        .await
    {
        tracing::warn!(prompt = %prompt.id, %error, "chat prompt buttons not restored");
        // A failed edit must not strand the transient progress message. Let the
        // normal bounded refresh worker retry only this still-open revision.
        if matches!(prompt.kind.as_str(), "proposal" | "approval") {
            if let Err(error) = sqlx::query(
                "UPDATE chat_prompts SET detail=detail||'{\"dirty\":true}'::jsonb,attempts=0,updated_at=now()
                 WHERE id=$1 AND request_id=$2 AND state='open'",
            )
            .bind(prompt.id)
            .bind(&prompt.request)
            .execute(&state.pool)
            .await
            {
                tracing::warn!(prompt = %prompt.id, %error, "chat prompt refresh not queued");
            }
            worker::wake_prompts();
        }
    } else if prompt.detail["dirty"] == true {
        let _ = sqlx::query(
            "UPDATE chat_prompts SET detail=detail-'dirty',updated_at=now() WHERE id=$1 AND state='open'",
        )
        .bind(prompt.id)
        .execute(&state.pool)
        .await;
    }
}

/// Whether a prompt has an interactive Slack card that can be updated or restored in place.
fn has_editable_card(detail: &Value) -> bool {
    detail["inThread"] != true || detail["cardTs"].as_str().is_some()
}

/// The Slack message `ts` of a prompt's interactive card (`detail.cardTs` for in-thread cards,
/// otherwise `fallback`).
fn card_message_ts<'a>(detail: &'a Value, fallback: &'a str) -> &'a str {
    detail["cardTs"].as_str().unwrap_or(fallback)
}

/// Whether the answers `user` gave to `prompts`, the open questions of one card, are saved and
/// wait to be sent. They are sent when the conversation is read again, so another click could
/// change nothing: the card shows the answers instead of its buttons, and the thread follows the
/// ask, which sends them.
async fn show_saved_answers(
    state: &AppState,
    install: &Install,
    prompts: &[&Prompt],
    user: &str,
) -> AppResult<bool> {
    let Some(first) = prompts.first() else {
        return Ok(false);
    };
    let requests: Vec<&str> = prompts.iter().map(|p| p.request.as_str()).collect();
    let open = crate::integrations::conversations::questions::open();
    let saved: bool = sqlx::query_scalar(&format!(
        "SELECT count(DISTINCT i.input_request_id)=cardinality($4) FROM intelligence_native_inputs i \
           JOIN chat_links l ON l.install_id=$1 AND l.external_user_id=$2 AND l.actor_id=i.replied_by AND l.revoked_at IS NULL \
         WHERE i.conversation_id=$3 AND i.input_request_id=ANY($4) AND i.state='pending' AND i.reply_operation_id IS NOT NULL AND {open}"
    ))
    .bind(install.id)
    .bind(user)
    .bind(first.target)
    .bind(&requests)
    .fetch_one(&state.pool)
    .await?;
    if !saved {
        return Ok(false);
    }
    for settled in settle_answered(state, first.target, true, Some(first.id)).await? {
        resume_ask(state, &settled).await?;
        show_prompt_outcome(state, install, settled.id).await?;
    }
    worker::wake_prompts();
    Ok(true)
}

/// Called when a button click event exhausts all retries: clears the in-flight lock, restores the
/// card's buttons so the person can try again, and sends a clear message.
pub(crate) async fn fail_click(
    state: &AppState,
    install_id: Uuid,
    click: &Click,
    starting: bool,
) -> AppResult<()> {
    let Some(install) = install(state, install_id).await? else {
        return Ok(());
    };
    let Some(prompt) = clicked(&state.pool, install.id, click).await? else {
        return Ok(());
    };
    if prompt.state != "open" || held_by_another(&prompt, &click.user) {
        return Ok(());
    }
    clear_click_pending(&state.pool, prompt.id, None).await?;
    let saved = prompt.kind == "discovery_input"
        && show_saved_answers(state, &install, &[&prompt], &click.user).await?;
    if saved {
        // Its card shows the answer now.
    } else if prompt.kind == "overflow" {
        touch_summary(&state.pool, prompt.install, &prompt.user, false).await?;
        worker::wake_prompts();
    } else if has_editable_card(&prompt.detail) {
        let card_ts = card_message_ts(&prompt.detail, &click.message_ts);
        restore_prompt_card(state, &install, &prompt, &click.conversation, card_ts).await;
    }
    let message = Message {
        user: click.user.clone(),
        conversation: click.conversation.clone(),
        thread: click.message_ts.clone(),
        in_thread: true,
        text: String::new(),
        direct: install.provider.private_conversation(&click.conversation),
        mention: false,
        mentions_other: false,
        files: Vec::new(),
    };
    let note = if saved {
        crate::intelligence::presentation::SAVED.to_owned()
    } else if starting {
        format!("{PRODUCT_NAME} took too long to wake. Try clicking again in a moment.")
    } else {
        format!("{PRODUCT_NAME} couldn't record your answer. Try clicking again in a moment.")
    };
    worker::tell(&install, &message, &note).await
}

/// Whether `event_id` is a retry of the click already pending or settled on `detail`.
fn same_click_event(detail: &Value, event_id: &str) -> bool {
    !event_id.is_empty()
        && (detail["pending"]["event"].as_str() == Some(event_id)
            || detail["outcome"]["event"].as_str() == Some(event_id))
}

/// Acts on a saved button click: answers the prompt as the member who clicked. Immediately
/// updates the card with a transient progress state (removing buttons), records the answer, and
/// shows the settled outcome directly without waiting for `show_next`.
pub(crate) async fn click(
    state: &AppState,
    install: &Install,
    click: Click,
    event_id: &str,
) -> AppResult<bool> {
    let message = Message {
        user: click.user.clone(),
        conversation: click.conversation.clone(),
        thread: click.message_ts.clone(),
        in_thread: true,
        text: String::new(),
        direct: install.provider.private_conversation(&click.conversation),
        mention: false,
        mentions_other: false,
        files: Vec::new(),
    };
    let Some(prompt) = clicked(&state.pool, install.id, &click).await? else {
        let refusal = click_refusal(&state.pool, install.id, &click).await?;
        worker::tell(install, &message, refusal).await?;
        return Ok(true);
    };
    if prompt.kind == "relink" {
        // Before the link is read: the button must work after the link ended too. The answer goes
        // beside the message: nothing in Slack points to a private reply in its thread.
        let message = Message {
            in_thread: false,
            ..message
        };
        super::link::pressed(state, install, &message, prompt.target, &click.option).await?;
        return Ok(true);
    }
    let Some(active) = worker::active_link(state, install, &message, None, false).await? else {
        return Ok(true);
    };
    let acknowledge = prompt.kind == "message" && click.option == "ack";
    // A second physical click has a different event id. Acknowledge silently even
    // when the original card was already settled while Slack still showed its button.
    if prompt.state != "open" {
        if prompt.detail.get("shown").is_none() {
            let _ = show_prompt_outcome(state, install, prompt.id).await;
        }
        if !acknowledge && !same_click_event(&prompt.detail, event_id) {
            worker::tell_private(install, &message, &already(&prompt.detail)).await?;
        }
        return Ok(true);
    }
    let grant = if prompt.kind == "overflow" {
        // Show the same member-wide summary as render_summary.
        worker::member_base_grant(state, &active).await?
    } else if let Some(project) = target_project(&state.pool, &prompt).await? {
        worker::grant_for_project(state, install, &message, &active, project).await?
    } else {
        // A deleted record is not an invitation to guess another project.
        let note = "This item is no longer available.";
        if message.direct {
            close_and_redact_dm_prompt(state, install, &prompt, note).await?;
        } else {
            worker::tell(install, &message, note).await?;
        }
        return Ok(true);
    };
    let Some(grant) = grant else {
        if message.direct && link_still_live(&state.pool, active.link).await? {
            close_and_redact_dm_prompt(state, install, &prompt, PROJECT_ACCESS_REVOKED_NOTE)
                .await?;
        }
        return Ok(true);
    };
    // A question that ended before it was answered carries the answer on as a follow-up.
    if ended::is_ended(state, &prompt).await? {
        let options = prompt.detail["options"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let words = ended::button_follow_up(&prompt, &label(&options, &click.option));
        let sentence =
            ended::carry_on(state, install, &grant, &prompt, &message, &words, event_id).await?;
        if !sentence.is_empty() {
            worker::tell(install, &message, &sentence).await?;
        }
        return Ok(true);
    }
    if ended::is_over(state, &prompt).await? {
        let sentence = ended::refuse_click(state, install, &prompt, event_id).await?;
        worker::tell(install, &message, sentence).await?;
        return Ok(true);
    }
    if prompt.kind == "overflow" && click.option == SHOW {
        if let Err(error) = install
            .provider
            .show_progress(
                install,
                &click.conversation,
                &click.message_ts,
                &lead(&prompt.detail),
                &prompt.detail,
                super::slack::PromptProgress::LoadingItems,
            )
            .await
        {
            tracing::warn!(prompt = %prompt.id, %error, "chat summary progress not shown");
        }
        let (added, incomplete) = show_here(state, &grant, &prompt).await?;
        touch_summary(&state.pool, prompt.install, &prompt.user, false).await?;
        worker::wake_prompts();
        if incomplete {
            worker::tell(install, &message, REVIEWS_UNAVAILABLE).await?;
        } else if added == 0 {
            worker::tell(install, &message, "Everything that waits is already here.").await?;
        }
        return Ok(true);
    }
    if acknowledge {
        // messages.respond checks each message's own project and recipient under
        // the row lock. A sender's card can contain messages from several projects.
        let mut last_id = None;
        for row in card_rows(state, install, &message).await? {
            if row.state == "open" {
                let operation = format!("chat:seen:{}", row.id);
                let _ = answer_inner(
                    state,
                    &grant,
                    &row,
                    Given::Option("ack".into()),
                    &operation,
                    Returned::forbidden_when(message.direct),
                    None,
                )
                .await?;
                last_id = Some(row.id);
            }
        }
        if let Some(id) = last_id {
            let _ = show_prompt_outcome(state, install, id).await;
        }
        worker::wake_prompts();
        return Ok(true);
    }
    let mut click = click;
    if prompt.kind == "proposal" {
        let (action, revision) = click.option.split_once(':').unwrap_or((&click.option, ""));
        if revision != prompt.request
            && (!revision.is_empty() || prompt.detail["options"][0]["revision"].is_string())
        {
            // The sweep may already have saved the newer buttons while Slack
            // still shows the previous message. Repair that same card now.
            if prompt.detail.get("pending").is_none() {
                if revision.is_empty() {
                    // A pre-versioned Slack client cannot tell us which text it saw.
                    refresh_changed(state, &grant, &prompt, true).await?;
                    worker::wake_prompts();
                } else {
                    restore_prompt_card(
                        state,
                        install,
                        &prompt,
                        &click.conversation,
                        &click.message_ts,
                    )
                    .await;
                }
            }
            worker::tell(install, &message, CHANGED).await?;
            return Ok(true);
        }
        if !prompt.detail["options"]
            .as_array()
            .is_some_and(|options| options.iter().any(|o| o["id"] == action))
        {
            worker::tell(
                install,
                &message,
                "That choice is no longer available. Review the updated proposal.",
            )
            .await?;
            return Ok(true);
        }
        if action == "local" && !worker::slack_member_proven(state, install, &grant).await? {
            worker::tell(
                install,
                &message,
                "Slack could not confirm your workspace membership. Open this proposal in Studio to build locally.",
            )
            .await?;
            return Ok(true);
        }
        click.option = action.to_owned();
    }
    let choice = click_choice_label(&prompt, &click.option);
    let mut claimed_pending = false;
    if let Some(ref choice_label) = choice {
        match begin_click_pending(&state.pool, prompt.id, event_id, &click.user, choice_label)
            .await?
        {
            PendingClaim::InFlight => {
                let note = in_flight(&state.pool, prompt.id, &click.user, "answer").await?;
                worker::tell(install, &message, &note).await?;
                return Ok(true);
            }
            PendingClaim::Fresh => {
                claimed_pending = true;
                if let Err(error) = install
                    .provider
                    .show_progress(
                        install,
                        &click.conversation,
                        &click.message_ts,
                        &lead(&prompt.detail),
                        &prompt.detail,
                        super::slack::PromptProgress::Recording {
                            choice: choice_label,
                        },
                    )
                    .await
                {
                    tracing::warn!(prompt = %prompt.id, %error, "chat prompt progress not shown");
                }
            }
            PendingClaim::Retry => {
                claimed_pending = true;
            }
        }
    }
    match answer_inner(
        state,
        &grant,
        &prompt,
        Given::Option(click.option.clone()),
        &format!("chat:{event_id}"),
        Returned::forbidden_when(message.direct),
        Some((install, &click.conversation)),
    )
    .await
    {
        Ok(sentence) => {
            resume_ask(state, &prompt).await?;
            let shown = show_prompt_outcome(state, install, prompt.id).await?;
            if !shown && claimed_pending {
                clear_click_pending(&state.pool, prompt.id, Some(event_id)).await?;
                if let Some(now) = clicked(&state.pool, install.id, &click).await?
                    && now.state == "open"
                {
                    restore_prompt_card(
                        state,
                        install,
                        &now,
                        &click.conversation,
                        &click.message_ts,
                    )
                    .await;
                }
            }
            // A card settled elsewhere meanwhile: only the person who pressed sees the note.
            if sentence == already(&prompt.detail) {
                worker::tell_private(install, &message, &sentence).await?;
            } else if sentence != RECORDED {
                worker::tell(install, &message, &sentence).await?;
            }
            worker::wake_prompts();
            Ok(true)
        }
        Err(AppError::Forbidden) if message.direct => {
            close_and_redact_dm_prompt(state, install, &prompt, PERMISSION_REVOKED_NOTE).await?;
            worker::tell(install, &message, PERMISSION_REVOKED_NOTE).await?;
            Ok(true)
        }
        Err(error) => {
            if crate::team_work::workspace::is_starting(&error)
                && let Some(ref choice_label) = choice
                && mark_click_waking(&state.pool, prompt.id, event_id).await?
                && let Err(update_error) = install
                    .provider
                    .show_progress(
                        install,
                        &click.conversation,
                        &click.message_ts,
                        &lead(&prompt.detail),
                        &prompt.detail,
                        super::slack::PromptProgress::WakingChief {
                            choice: choice_label,
                        },
                    )
                    .await
            {
                tracing::warn!(prompt = %prompt.id, error = %update_error, "chat prompt waking state not shown");
            }
            Err(error)
        }
    }
}

/// A Submit click on a multi-question Slack set card, as `slack::action()` saved it.
#[derive(Debug, PartialEq)]
pub(crate) struct SetClick {
    pub user: String,
    pub conversation: String,
    pub message_ts: String,
    /// `(prompt_id, option_id)` pairs parsed from Slack's `state.values`.
    pub answers: Vec<(Uuid, String)>,
}

impl SetClick {
    pub(crate) const KIND: &'static str = "prompt_set_action";

    pub(crate) fn of(envelope: &Value) -> Option<Self> {
        if envelope["kind"] != Self::KIND {
            return None;
        }
        if envelope["action"].as_str() != Some("submit") {
            return None;
        }
        let answers = envelope["answers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let prompt = Uuid::parse_str(entry["prompt"].as_str()?).ok()?;
                let option = entry["option"].as_str()?.to_owned();
                Some((prompt, option))
            })
            .collect();
        Some(Self {
            user: envelope["user"].as_str()?.to_owned(),
            conversation: envelope["conversation"].as_str()?.to_owned(),
            message_ts: envelope["messageTs"].as_str()?.to_owned(),
            answers,
        })
    }
}

/// Loads all rows belonging to a question-set card for `set_click`, validating install,
/// conversation, message/card ts, and Slack user.
async fn clicked_set_rows(
    pool: &sqlx::PgPool,
    install: Uuid,
    set_click: &SetClick,
) -> AppResult<Vec<(Prompt, String)>> {
    let rows = sqlx::query(&format!(
        "SELECT {PROMPT}, message_ts, {ASKS_ANYONE} AS anyone FROM chat_prompts p \
         WHERE install_id=$1 AND conversation_id=$2 \
           AND (message_ts=$3 OR detail->>'cardTs'=$3) \
           AND kind='discovery_input' AND (external_user_id=$4 OR {ASKS_ANYONE}) \
         ORDER BY created_at, id"
    ))
    .bind(install)
    .bind(&set_click.conversation)
    .bind(&set_click.message_ts)
    .bind(&set_click.user)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .map(|row| {
            (
                acting(row, &set_click.user),
                row.get::<String, _>("message_ts"),
            )
        })
        .collect())
}

/// Called when a question-set Submit event exhausts all retries: clears the in-flight lock,
/// restores the set card preserving any submitted radio selections, and notifies the member.
pub(crate) async fn fail_click_set(
    state: &AppState,
    install_id: Uuid,
    set_click: &SetClick,
    starting: bool,
) -> AppResult<()> {
    let Some(install) = install(state, install_id).await? else {
        return Ok(());
    };
    let rows = clicked_set_rows(&state.pool, install.id, set_click).await?;
    let open_rows: Vec<&Prompt> = rows
        .iter()
        .map(|(p, _)| p)
        .filter(|p| p.state == "open")
        .collect();
    if open_rows.is_empty()
        || open_rows
            .iter()
            .any(|row| held_by_another(row, &set_click.user))
    {
        return Ok(());
    }
    for row in &open_rows {
        clear_click_pending(&state.pool, row.id, None).await?;
    }
    let saved = show_saved_answers(state, &install, &open_rows, &set_click.user).await?;
    if !saved {
        restore_set_card(
            state,
            &install,
            &open_rows,
            &set_click.conversation,
            &set_click.message_ts,
            &set_click.answers,
        )
        .await;
    }
    let reply_thread = rows
        .first()
        .map(|(_, ts)| ts.as_str())
        .unwrap_or(&set_click.message_ts);
    let message = Message {
        user: set_click.user.clone(),
        conversation: set_click.conversation.clone(),
        thread: reply_thread.to_owned(),
        in_thread: true,
        text: String::new(),
        direct: install
            .provider
            .private_conversation(&set_click.conversation),
        mention: false,
        mentions_other: false,
        files: Vec::new(),
    };
    let note = if saved {
        crate::intelligence::presentation::SAVED.to_owned()
    } else if starting {
        format!("{PRODUCT_NAME} took too long to wake. Try clicking again in a moment.")
    } else {
        format!("{PRODUCT_NAME} couldn't record your answers. Try clicking again in a moment.")
    };
    worker::tell(&install, &message, &note).await
}

/// What a person hears whose submit found some of the card's questions already answered.
const SOME_ANSWERED: &str = concat!(
    "One or more questions were already answered in ",
    studio_core::product_name!(),
    " — submit the remaining answer(s) above."
);

/// Returns the subset of `request_ids` that are still pending on `conversation_id` in
/// `intelligence_native_inputs`.
async fn still_pending_requests(
    pool: &sqlx::PgPool,
    conversation_id: Uuid,
    request_ids: &[String],
) -> AppResult<std::collections::HashSet<String>> {
    if request_ids.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let open = crate::integrations::conversations::questions::open();
    let pending: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT DISTINCT i.input_request_id \
         FROM intelligence_native_inputs i \
         WHERE i.conversation_id=$1 \
           AND i.input_request_id=ANY($2) \
           AND i.state='pending' AND i.reply_operation_id IS NULL \
           AND {open}"
    ))
    .bind(conversation_id)
    .bind(request_ids)
    .fetch_all(pool)
    .await?;
    Ok(pending.into_iter().collect())
}

/// Splits `open_rows` into `(closed_rows, remaining_open)` given the `input_request_id`s that
/// are still pending in Studio.
fn partition_conflict_rows<'a>(
    open_rows: &[&'a Prompt],
    still_pending: &std::collections::HashSet<String>,
) -> (Vec<&'a Prompt>, Vec<&'a Prompt>) {
    let mut closed_rows = Vec::new();
    let mut remaining_open = Vec::new();
    for &row in open_rows {
        if still_pending.contains(&row.request) {
            remaining_open.push(row);
        } else {
            closed_rows.push(row);
        }
    }
    (closed_rows, remaining_open)
}

/// Reconciles `AppError::Conflict` / `AppError::ConflictWithRecovery` on a question-set submit:
/// closes only the rows that are no longer pending in Studio, and either renders the final outcome
/// (when 0 remain open) or restores the card with only the remaining open questions (preserving
/// the user's selections).
#[allow(clippy::too_many_arguments)]
async fn handle_set_conflict(
    state: &AppState,
    install: &Install,
    message: &Message,
    set_click: &SetClick,
    event_id: &str,
    target: Uuid,
    open_rows: &[&Prompt],
    conflict_message: Option<&str>,
) -> AppResult<()> {
    let Some(&anchor) = open_rows.first() else {
        return Ok(());
    };
    let request_ids: Vec<String> = open_rows.iter().map(|r| r.request.clone()).collect();
    let still_pending = still_pending_requests(&state.pool, target, &request_ids).await?;
    let (closed_rows, remaining_open) = partition_conflict_rows(open_rows, &still_pending);

    if !closed_rows.is_empty() {
        let mut tx = state.pool.begin().await?;
        for row in &closed_rows {
            let outcome = match conflict_message {
                Some(note) => json!({
                    "elsewhere": true,
                    "note": note,
                    "at": chrono::Utc::now().timestamp(),
                }),
                None => json!({"elsewhere": true}),
            };
            settle_tx(&mut tx, row.id, "closed", outcome).await?;
        }
        tx.commit().await?;
    }

    if remaining_open.is_empty() {
        render_set_outcome(
            state,
            install,
            anchor,
            &set_click.conversation,
            &set_click.message_ts,
        )
        .await?;
        let notice = conflict_message
            .map(str::to_owned)
            .unwrap_or_else(|| already(&anchor.detail));
        worker::tell_private(install, message, &notice).await?;
    } else {
        clear_set_pending(&state.pool, &remaining_open, Some(event_id)).await?;
        let restored = restore_set_card(
            state,
            install,
            &remaining_open,
            &set_click.conversation,
            &set_click.message_ts,
            &set_click.answers,
        )
        .await;
        if restored && !closed_rows.is_empty() {
            let closed_ids: Vec<Uuid> = closed_rows.iter().map(|r| r.id).collect();
            sqlx::query(
                "UPDATE chat_prompts SET detail=detail||'{\"shown\":true}'::jsonb WHERE id=ANY($1)",
            )
            .bind(&closed_ids)
            .execute(&state.pool)
            .await?;
        }
        let notice = conflict_message
            .map(str::to_owned)
            .unwrap_or_else(|| SOME_ANSWERED.to_owned());
        worker::tell(install, message, &notice).await?;
    }
    Ok(())
}

/// Acts on a Submit click on a multi-question Slack set card: validates every row, checks for
/// missing answers, submits all responses in one `chief.update`, and updates the card in place.
pub(crate) async fn click_set(
    state: &AppState,
    install: &Install,
    set_click: SetClick,
    event_id: &str,
) -> AppResult<bool> {
    let rows = clicked_set_rows(&state.pool, install.id, &set_click).await?;
    let reply_thread = rows
        .first()
        .map(|(_, ts)| ts.clone())
        .unwrap_or_else(|| set_click.message_ts.clone());
    let message = Message {
        user: set_click.user.clone(),
        conversation: set_click.conversation.clone(),
        thread: reply_thread,
        in_thread: true,
        text: String::new(),
        direct: install
            .provider
            .private_conversation(&set_click.conversation),
        mention: false,
        mentions_other: false,
        files: Vec::new(),
    };
    if rows.is_empty() {
        worker::tell(
            install,
            &message,
            "You cannot answer this. It asks someone else.",
        )
        .await?;
        return Ok(true);
    }
    let target = rows[0].0.target;
    if rows.iter().any(|(p, _)| p.target != target) {
        worker::tell(
            install,
            &message,
            "These questions no longer belong to the same ask. Open them in Hamster to answer.",
        )
        .await?;
        return Ok(true);
    }
    let Some(active) = worker::active_link(state, install, &message, None, false).await? else {
        return Ok(true);
    };
    let Some(project) = target_project(&state.pool, &rows[0].0).await? else {
        if message.direct {
            close_and_redact_dm_set(
                state,
                install,
                &rows,
                &set_click.conversation,
                &set_click.message_ts,
                PROJECT_ACCESS_REVOKED_NOTE,
            )
            .await?;
        }
        return Ok(true);
    };
    let Some(grant) = worker::grant_for_project(state, install, &message, &active, project).await?
    else {
        if message.direct && link_still_live(&state.pool, active.link).await? {
            close_and_redact_dm_set(
                state,
                install,
                &rows,
                &set_click.conversation,
                &set_click.message_ts,
                PROJECT_ACCESS_REVOKED_NOTE,
            )
            .await?;
        }
        return Ok(true);
    };

    let open_rows: Vec<&Prompt> = rows
        .iter()
        .map(|(p, _)| p)
        .filter(|p| p.state == "open")
        .collect();
    if open_rows.is_empty() {
        let same_event = rows
            .iter()
            .any(|(p, _)| same_click_event(&p.detail, event_id));
        if rows.iter().any(|(p, _)| p.detail.get("shown").is_none()) {
            let _ = render_set_outcome(
                state,
                install,
                &rows[0].0,
                &set_click.conversation,
                &set_click.message_ts,
            )
            .await;
        }
        if !same_event {
            worker::tell_private(install, &message, &already(&rows[0].0.detail)).await?;
        }
        return Ok(true);
    }

    let origin = state.config.origin().trim_end_matches('/');
    let link = open_rows
        .iter()
        .find_map(|r| r.detail["link"].as_str().filter(|l| !l.is_empty()))
        .unwrap_or(origin);
    let q_texts: Vec<String> = open_rows
        .iter()
        .map(|r| prompt_question_text(&r.detail))
        .collect();
    let q_refs: Vec<&str> = q_texts.iter().map(String::as_str).collect();
    let anchor = open_rows[0];

    // Validate every open question has a chosen, offered option before sending anything.
    let mut resolved: Vec<(&Prompt, String, String)> = Vec::with_capacity(open_rows.len());
    for (idx, row) in open_rows.iter().enumerate() {
        let options = row.detail["options"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let chosen_id = set_click
            .answers
            .iter()
            .find(|(id, _)| *id == row.id)
            .map(|(_, opt)| opt.as_str())
            .filter(|opt| options.iter().any(|o| o["id"].as_str() == Some(*opt)));
        let Some(opt_id) = chosen_id else {
            let q_title = cut_to(&q_texts[idx], 80);
            worker::tell(
                install,
                &message,
                &format!(
                    "Choose an option for question {} (“{q_title}”), then click Submit answers.",
                    idx + 1
                ),
            )
            .await?;
            return Ok(true);
        };
        resolved.push((row, opt_id.to_owned(), label(&options, opt_id)));
    }

    match begin_click_pending(
        &state.pool,
        anchor.id,
        event_id,
        &set_click.user,
        "Submit answers",
    )
    .await?
    {
        PendingClaim::InFlight => {
            let note = in_flight(&state.pool, anchor.id, &set_click.user, "answers").await?;
            worker::tell(install, &message, &note).await?;
            return Ok(true);
        }
        PendingClaim::Fresh => {
            stamp_set_pending(
                &state.pool,
                &open_rows[1..],
                event_id,
                &set_click.user,
                "Submit answers",
            )
            .await?;
            if let Err(error) = install
                .provider
                .show_set_progress(
                    install,
                    &set_click.conversation,
                    &set_click.message_ts,
                    &q_refs,
                    link,
                    "Recording your answers…",
                )
                .await
            {
                tracing::warn!(%error, "chat prompt set progress not shown");
            }
        }
        PendingClaim::Retry => {}
    }

    // One of these questions already has an answer that waits for the rest: it shows with its
    // person, and the card keeps the rest. An answer this same submit recorded before it failed is
    // sent again with the rest: its operation, `mcp-…`, names the question and the option.
    let (requests, options): (Vec<String>, Vec<String>) = resolved
        .iter()
        .map(|(row, option, _)| (row.request.clone(), option.clone()))
        .unzip();
    let unanswered = still_pending_requests(&state.pool, target, &requests).await?;
    let held: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM intelligence_native_inputs i \
           JOIN unnest($2::text[],$3::text[]) AS sent(request,option) ON sent.request=i.input_request_id \
         WHERE i.conversation_id=$1 AND i.state='pending' AND i.reply_operation_id IS NOT NULL \
           AND (i.replied_by=$4 AND i.reply_operation_id LIKE 'mcp-%' \
             AND i.reply_value->>'optionId'=sent.option) IS NOT TRUE)",
    )
    .bind(target)
    .bind(&requests)
    .bind(&options)
    .bind(grant.actor_id)
    .fetch_one(&state.pool)
    .await?;
    if held && !unanswered.is_empty() {
        settle_answered(state, target, true, None).await?;
        handle_set_conflict(
            state, install, &message, &set_click, event_id, target, &open_rows, None,
        )
        .await?;
        return Ok(true);
    }

    let responses: Vec<Value> = resolved
        .iter()
        .map(|(row, opt_id, _)| json!({"requestId": row.request, "optionId": opt_id}))
        .collect();
    let result = worker::run(
        state,
        &grant,
        "chief.update",
        json!({
            "invocationId": target,
            "responses": responses,
            "skipSummary": true,
        }),
    )
    .await;

    // Only this person's submit was refused: no answer has reached the agent. Say why, and
    // put the card back for the others.
    if let Err(error @ (AppError::Conflict(_) | AppError::NotFound)) = &result {
        let mut waiting = true;
        for row in &open_rows {
            waiting = waiting && undelivered(&state.pool, row).await?;
        }
        if waiting {
            clear_set_pending(&state.pool, &open_rows, Some(event_id)).await?;
            restore_set_card(
                state,
                install,
                &open_rows,
                &set_click.conversation,
                &set_click.message_ts,
                &set_click.answers,
            )
            .await;
            let note = match error {
                AppError::Conflict(reason) => refused_answer(reason.clone()),
                _ => format!("{CANNOT_ANSWER} {}", in_supabuild("Open them", link)),
            };
            worker::tell_private(install, &message, &note).await?;
            return Ok(true);
        }
    }
    match result {
        Ok(_) => {
            let now = chrono::Utc::now().timestamp();
            let mut tx = state.pool.begin().await?;
            for (row, _, opt_label) in &resolved {
                let outcome = json!({
                    "answer": opt_label,
                    "by": set_click.user,
                    "at": now,
                    "event": event_id,
                });
                settle_tx(&mut tx, row.id, "answered", outcome).await?;
            }
            tx.commit().await?;
            touch_summary(&state.pool, anchor.install, &anchor.user, false).await?;
            render_set_outcome(
                state,
                install,
                anchor,
                &set_click.conversation,
                &set_click.message_ts,
            )
            .await?;
            resume_ask(state, anchor).await?;
            worker::wake_prompts();
            Ok(true)
        }
        Err(AppError::Conflict(conflict_message)) => {
            handle_set_conflict(
                state,
                install,
                &message,
                &set_click,
                event_id,
                target,
                &open_rows,
                answered_by_someone(&conflict_message).then_some(conflict_message.as_str()),
            )
            .await?;
            Ok(true)
        }
        Err(AppError::ConflictWithRecovery {
            message: conflict_message,
            ..
        }) => {
            handle_set_conflict(
                state,
                install,
                &message,
                &set_click,
                event_id,
                target,
                &open_rows,
                Some(&conflict_message),
            )
            .await?;
            Ok(true)
        }
        Err(AppError::NotFound) => {
            let note = "These questions are no longer available.";
            let now = chrono::Utc::now().timestamp();
            let mut tx = state.pool.begin().await?;
            for row in &open_rows {
                settle_tx(
                    &mut tx,
                    row.id,
                    "closed",
                    json!({
                        "note": note,
                        "at": now,
                    }),
                )
                .await?;
            }
            tx.commit().await?;
            touch_summary(&state.pool, anchor.install, &anchor.user, false).await?;
            render_set_outcome(
                state,
                install,
                anchor,
                &set_click.conversation,
                &set_click.message_ts,
            )
            .await?;
            worker::tell(
                install,
                &message,
                &format!("{note} {}", in_supabuild("Open them", link)),
            )
            .await?;
            Ok(true)
        }
        Err(AppError::Forbidden | AppError::ForbiddenBecause(_)) if message.direct => {
            close_and_redact_dm_set(
                state,
                install,
                &rows,
                &set_click.conversation,
                &set_click.message_ts,
                PERMISSION_REVOKED_NOTE,
            )
            .await?;
            worker::tell(install, &message, PERMISSION_REVOKED_NOTE).await?;
            Ok(true)
        }
        Err(AppError::Forbidden | AppError::ForbiddenBecause(_)) => {
            clear_set_pending(&state.pool, &open_rows, Some(event_id)).await?;
            restore_set_card(
                state,
                install,
                &open_rows,
                &set_click.conversation,
                &set_click.message_ts,
                &set_click.answers,
            )
            .await;
            worker::tell(
                install,
                &message,
                &format!("{CANNOT_ANSWER} {}", in_supabuild("Open it", link)),
            )
            .await?;
            Ok(true)
        }
        Err(AppError::Invalid(reason)) => {
            clear_set_pending(&state.pool, &open_rows, Some(event_id)).await?;
            restore_set_card(
                state,
                install,
                &open_rows,
                &set_click.conversation,
                &set_click.message_ts,
                &set_click.answers,
            )
            .await;
            worker::tell(
                install,
                &message,
                &format!("I could not record those answers. {reason}"),
            )
            .await?;
            Ok(true)
        }
        Err(error) => {
            if crate::team_work::workspace::is_starting(&error)
                && mark_click_waking(&state.pool, anchor.id, event_id).await?
                && let Err(update_error) = install
                    .provider
                    .show_set_progress(
                        install,
                        &set_click.conversation,
                        &set_click.message_ts,
                        &q_refs,
                        link,
                        concat!(
                            "Waking ",
                            studio_core::product_name!(),
                            " to deliver your answers…"
                        ),
                    )
                    .await
            {
                tracing::warn!(error = %update_error, "chat prompt set waking state not shown");
            }
            Err(error)
        }
    }
}

/// Maximum character count of a preface included inline in a plain-text in-thread prompt;
/// longer prefaces (and all prefaces before Block Kit cards) are posted as their own message
/// before the prompt so options are never truncated.
const PREFACE_INLINE_MAX: usize = 500;

/// Result of attempting to ask a single open `discovery_input` request inside its chat thread.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    /// Posted as an interactive Block Kit card (or already posted with `cardTs` on retry).
    Card,
    /// Needs the caller to post this plain-text fallback (old app, freeform-only, or card post
    /// failed).
    Text(String),
    /// The invocation did not have exactly one open request; fall back to `questions()` link text.
    NotSingle,
    /// The request already exists in `chat_prompts` in a settled state; do not re-post.
    Settled,
}

/// The preface shown before an `input_required` question: what Chief wrote for the person
/// before asking (`result["preface"]`). The question's own `context` is background for agents
/// and is never shown to the person (`ask_question`'s definition). A preface that only
/// restates the question is dropped, so Slack keeps the card and does not also post the
/// same ask as a line of text.
pub(crate) fn question_preface(result: &Value) -> Option<String> {
    let preface = result["preface"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())?;
    if preface_restates_question(preface, result) {
        return None;
    }
    Some(preface.to_owned())
}

/// Whether `preface` is only the question the card already asks.
fn preface_restates_question(preface: &str, result: &Value) -> bool {
    let flat_preface = flat(preface);
    if let Some(requests) = result["inputRequests"].as_object() {
        for request in requests.values() {
            let asked = request["prompt"].as_str().unwrap_or_default();
            if !asked.is_empty() && flat_preface.eq_ignore_ascii_case(&flat(asked)) {
                return true;
            }
        }
    }
    // A lone question is the card's job. Extra facts before it stay as the preface.
    let sentences: Vec<&str> = flat_preface
        .split(['.', '!', '?'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    sentences.len() == 1 && flat_preface.ends_with('?')
}

/// Chief orders project buttons by fit. Keep its explanation, but replace an
/// open-ended question above those buttons with the first recommendation.
fn project_suggestion(asked: &str, options: &Value) -> Option<String> {
    fn name(button: &Value) -> Option<&str> {
        button["label"].as_str()?.strip_prefix("Start in ")
    }
    let buttons = options.as_array()?;
    if buttons.len() < 2 || !buttons.iter().all(|button| name(button).is_some()) {
        return None;
    }
    let first = name(buttons.first()?)?;
    if asked.contains("looks most likely") && !asked.trim_end().ends_with('?') {
        return Some(asked.to_owned());
    }
    let explanation = if asked.trim_end().ends_with('?') {
        asked.rsplit_once(". ").map_or("", |(prefix, _)| prefix)
    } else {
        asked.trim_end_matches('.')
    };
    let explanation = explanation
        .strip_prefix("This would start work")
        .unwrap_or(explanation)
        .trim_start_matches(['.', ' ']);
    let mut text = format!("This would start work. {first} looks most likely.");
    if !explanation.is_empty() {
        text.push_str(&format!(" {explanation}."));
    }
    Some(text)
}

/// Asks the question of an ask that started in a chat thread there, and records it as a prompt
/// in that thread, so the starter's button click or reply answers it. Only an ask with one open
/// request: with several, [`ask_set_in_thread`] posts an interactive set card when the app
/// supports actions, or falls back to numbered/bulleted text with a Hamster link.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn ask_in_thread(
    pool: &sqlx::PgPool,
    install: &Install,
    conversation: &str,
    thread: &str,
    starter: &str,
    invocation: Uuid,
    result: &Value,
    link: &str,
) -> AppResult<Asked> {
    let Some(requests) = result["inputRequests"].as_object() else {
        return Ok(Asked::NotSingle);
    };
    let [(id, request)] = requests.iter().collect::<Vec<_>>()[..] else {
        return Ok(Asked::NotSingle);
    };
    let asked = request["prompt"].as_str().unwrap_or_default();
    let opts = options(&request["options"]);
    let has_options = opts.as_array().is_some_and(|o| !o.is_empty());
    let freeform = discovery_freeform_allowed(request, has_options);
    let suggestion = project_suggestion(asked, &opts);
    let asked = suggestion.as_deref().unwrap_or(asked);
    let (title, body) = headline(asked);
    let card = json!({
        "context": concat!(studio_core::product_name!(), " needs your input"),
        "title": title,
        "body": body,
        "hint": hint(has_options, freeform),
    });
    let mut detail = json!({
        "text": format!("The agent has a question for you:\n{asked}"),
        "link": link,
        "options": opts,
        "freeform": freeform,
        "inThread": true,
        "card": card,
    });
    if result["teammateAsk"] == true {
        detail["teammateAsk"] = json!(true);
    }
    let mut prompt_id = Uuid::new_v4();
    let inserted = sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,conversation_id,message_ts,kind,target_id,request_id,detail) VALUES($1,$2,$3,$4,$5,'discovery_input',$6,$7,$8) ON CONFLICT DO NOTHING")
        .bind(prompt_id).bind(install.id).bind(starter).bind(conversation).bind(thread).bind(invocation).bind(id).bind(&detail)
        .execute(pool).await?.rows_affected();
    let mut preface_posted = false;
    if inserted == 0 {
        let existing = sqlx::query(&format!(
            "SELECT {PROMPT} FROM chat_prompts WHERE install_id=$1 AND external_user_id=$2 AND kind='discovery_input' AND target_id=$3 AND request_id=$4"
        ))
        .bind(install.id)
        .bind(starter)
        .bind(invocation)
        .bind(id)
        .fetch_optional(pool)
        .await?;
        let Some(row) = existing else {
            return Ok(Asked::Settled);
        };
        let existing = prompt(&row);
        if existing.state != "open" {
            return Ok(Asked::Settled);
        }
        if existing.detail["cardTs"].as_str().is_some() {
            return Ok(Asked::Card);
        }
        prompt_id = existing.id;
        preface_posted = existing.detail["prefacePosted"] == true;
    }
    let opts_slice = detail["options"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let actions = install.app_version >= super::slack::MANIFEST_VERSION_ACTIONS;
    let fits = !super::slack::prompt_blocks("", prompt_id, opts_slice).is_empty();
    let use_card = actions && fits;
    // The project choice is the entire turn. A model preface may repeat
    // the unedited question, leaving a second, open-ended request in Slack.
    let preface = if suggestion.is_some() {
        None
    } else {
        question_preface(result)
    };
    if let Some(ref preface_text) = preface
        && (use_card || preface_text.chars().count() > PREFACE_INLINE_MAX)
        && !preface_posted
    {
        install
            .provider
            .post(install, conversation, Some(thread), preface_text)
            .await?;
        sqlx::query(
            "UPDATE chat_prompts SET detail=detail||'{\"prefacePosted\":true}'::jsonb,updated_at=now() WHERE id=$1",
        )
        .bind(prompt_id)
        .execute(pool)
        .await?;
        preface_posted = true;
    }
    if use_card {
        let fallback = card_text(&card);
        let mut shown = detail.clone();
        shown["buttons"] = json!(true);
        let section = text(&shown, None);
        match install
            .provider
            .post_prompt(
                install,
                conversation,
                Some(thread),
                &fallback,
                &section,
                prompt_id,
                opts_slice,
                Some((&card, link)),
            )
            .await
        {
            Ok((_, card_ts)) => {
                sqlx::query(
                    "UPDATE chat_prompts SET detail=detail||jsonb_build_object('cardTs',$2,'buttons',true),updated_at=now() WHERE id=$1",
                )
                .bind(prompt_id)
                .bind(&card_ts)
                .execute(pool)
                .await?;
                return Ok(Asked::Card);
            }
            Err(error) => {
                tracing::warn!(prompt = %prompt_id, %error, "in-thread prompt card failed; falling back to plain text");
            }
        }
    }
    let question_body = text(&detail, None);
    let rendered = match preface {
        Some(ref preface_text) if !preface_posted => format!("{preface_text}\n\n{question_body}"),
        _ => question_body,
    };
    Ok(Asked::Text(rendered))
}

/// Whether `requests` can be asked together on one [`ask_set_in_thread`] card.
fn fits_set(install: &Install, requests: &serde_json::Map<String, Value>) -> bool {
    install.app_version >= super::slack::MANIFEST_VERSION_ACTIONS
        && (2..=super::slack::SET_MAX).contains(&requests.len())
        && requests.values().all(|request| {
            let options = options(&request["options"]);
            super::slack::can_be_radio_question(
                Uuid::nil(),
                options.as_array().map(Vec::as_slice).unwrap_or_default(),
            )
        })
}

/// Whether Chief's open questions were never shown in the chat thread that follows
/// `invocation`. A question the thread can answer has a row from when it was asked there, and
/// none before (`started_in_chat`). The others are only linked to and never count as missing.
pub(crate) async fn unasked(
    pool: &sqlx::PgPool,
    install: &Install,
    invocation: Uuid,
    result: &Value,
) -> AppResult<bool> {
    let Some(requests) = result["inputRequests"].as_object() else {
        return Ok(false);
    };
    if requests.len() != 1 && !fits_set(install, requests) {
        return Ok(false);
    }
    let shown: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chat_prompts WHERE install_id=$1 AND kind='discovery_input' AND target_id=$2 AND request_id=ANY($3))")
        .bind(install.id)
        .bind(invocation)
        .bind(requests.keys().cloned().collect::<Vec<_>>())
        .fetch_one(pool)
        .await?;
    Ok(!shown)
}

/// Posts a 2..=5 question `radio_buttons` set card in a channel thread (when the app supports
/// interactivity and every request fits Slack's `radio_buttons` limits). As for a single question,
/// each request has its one `chat_prompts` row before anything is posted, with `message_ts =
/// thread` (for thread-reply correlation), and `detail.cardTs = card_ts` once the card is there
/// (for Submit clicks and in-place card updates).
/// Returns `Ok(true)` if the thread shows the questions, `Ok(false)` if the caller should fall back
/// to `ask_in_thread` / `questions()` link text, also when Slack refused the card.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn ask_set_in_thread(
    pool: &sqlx::PgPool,
    install: &Install,
    conversation: &str,
    thread: &str,
    starter: &str,
    invocation: Uuid,
    result: &Value,
    link: &str,
) -> AppResult<bool> {
    let Some(requests) = result["inputRequests"].as_object() else {
        return Ok(false);
    };
    if !fits_set(install, requests) {
        return Ok(false);
    }
    for (request_id, request) in requests {
        let asked = request["prompt"].as_str().unwrap_or_default();
        let opts = options(&request["options"]);
        let has_options = opts.as_array().is_some_and(|o| !o.is_empty());
        let (title, body) = headline(asked);
        let mut detail = json!({
            "text": format!("{PRODUCT_NAME} needs your input:\n{asked}"),
            "link": link,
            "options": opts,
            "freeform": discovery_freeform_allowed(request, has_options),
            "inThread": true,
            "card": {"context": concat!(studio_core::product_name!(), " needs your input"), "title": title, "body": body},
        });
        if result["teammateAsk"] == true {
            detail["teammateAsk"] = json!(true);
        }
        sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,conversation_id,message_ts,kind,target_id,request_id,detail) VALUES($1,$2,$3,$4,$5,'discovery_input',$6,$7,$8) ON CONFLICT DO NOTHING")
            .bind(Uuid::new_v4())
            .bind(install.id)
            .bind(starter)
            .bind(conversation)
            .bind(thread)
            .bind(invocation)
            .bind(request_id)
            .bind(&detail)
            .execute(pool)
            .await?;
    }
    let ids: Vec<&String> = requests.keys().collect();
    let rows = sqlx::query(&format!(
        "SELECT {PROMPT} FROM chat_prompts WHERE install_id=$1 AND external_user_id=$2 AND kind='discovery_input' AND target_id=$3 AND request_id=ANY($4) \
           AND state='open' AND NOT detail ?| array['cardTs','textTs'] ORDER BY request_id"
    ))
    .bind(install.id)
    .bind(starter)
    .bind(invocation)
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let prompts: Vec<Prompt> = rows.iter().map(prompt).collect();
    // Each question is answered or shown already.
    if prompts.is_empty() {
        return Ok(true);
    }
    let prompt_ids: Vec<Uuid> = prompts.iter().map(|prompt| prompt.id).collect();
    if let Some(preface) = question_preface(result)
        && !prompts
            .iter()
            .any(|prompt| prompt.detail["prefacePosted"] == true)
    {
        install
            .provider
            .post(install, conversation, Some(thread), &preface)
            .await?;
        sqlx::query(
            "UPDATE chat_prompts SET detail=detail||'{\"prefacePosted\":true}'::jsonb,updated_at=now() WHERE id=ANY($1)",
        )
        .bind(&prompt_ids)
        .execute(pool)
        .await?;
    }
    let set_questions: Vec<super::slack::SetQuestion<'_>> = prompts
        .iter()
        .map(|prompt| super::slack::SetQuestion {
            prompt: prompt.id,
            question: requests[&prompt.request]["prompt"]
                .as_str()
                .unwrap_or_default(),
            options: prompt_options(&prompt.detail),
            selected: None,
        })
        .collect();
    let card_ts = match install
        .provider
        .post_prompt_set(install, conversation, Some(thread), &set_questions, link)
        .await
    {
        Ok((_, card_ts)) => card_ts,
        Err(error) => {
            tracing::warn!(%invocation, %error, "in-thread question set card failed; falling back to plain text");
            return Ok(false);
        }
    };
    sqlx::query(
        "UPDATE chat_prompts SET detail=detail||jsonb_build_object('setCard',true,'cardTs',$2::text),updated_at=now() WHERE id=ANY($1)",
    )
    .bind(&prompt_ids)
    .bind(&card_ts)
    .execute(pool)
    .await?;
    Ok(true)
}

/// `/hamster dm on|off`: whether prompts reach this chat user. Off stores profile `none`. On from
/// `none` stores `balanced`; any other profile stays, and prompts turn on. `None` when the chat
/// user is not linked.
pub(crate) async fn set_dm(
    pool: &sqlx::PgPool,
    install: Uuid,
    user: &str,
    on: bool,
) -> AppResult<Option<()>> {
    write_slack(pool, install, user, SlackWrite::Switch(on)).await
}

/// Settings stores an explicit Slack profile. `none` turns prompts off; `all` and `balanced`
/// turn them on. The member's chat subscription stays either way: it also redraws their Home.
pub(crate) async fn set_slack_profile(
    pool: &sqlx::PgPool,
    install: Uuid,
    user: &str,
    profile: &str,
) -> AppResult<Option<()>> {
    write_slack(pool, install, user, SlackWrite::Profile(profile)).await
}

enum SlackWrite<'a> {
    Switch(bool),
    Profile(&'a str),
}

async fn write_slack(
    pool: &sqlx::PgPool,
    install: Uuid,
    user: &str,
    write: SlackWrite<'_>,
) -> AppResult<Option<()>> {
    let mut tx = pool.begin().await?;
    let row: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT i.org_id,l.actor_id FROM chat_links l \
         JOIN chat_installs i ON i.id=l.install_id \
         WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.revoked_at IS NULL \
         FOR UPDATE OF l",
    )
    .bind(install)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((org, member)) = row else {
        return Ok(None);
    };
    let current: Option<String> = sqlx::query_scalar(
        "SELECT profile FROM member_notification_profiles WHERE org_id=$1 AND member_id=$2 AND target='slack'",
    )
    .bind(org)
    .bind(member)
    .fetch_optional(&mut *tx)
    .await?;
    let (on, store) = match write {
        SlackWrite::Profile(profile) => (profile != "none", Some(profile.to_owned())),
        SlackWrite::Switch(false) => (false, Some("none".to_owned())),
        SlackWrite::Switch(true) => {
            // On from Home only saves Balanced; a saved All or Balanced stays.
            (
                true,
                (current.as_deref() == Some("none")).then(|| "balanced".to_owned()),
            )
        }
    };
    sqlx::query("UPDATE chat_links SET dm_prompts=$2 WHERE install_id=$1 AND external_user_id=$3 AND revoked_at IS NULL")
        .bind(install)
        .bind(on)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    if let Some(profile) = store {
        sqlx::query(
            "INSERT INTO member_notification_profiles(org_id,member_id,target,profile) VALUES($1,$2,'slack',$3) \
             ON CONFLICT (org_id,member_id,target) DO UPDATE SET profile=EXCLUDED.profile,updated_at=now()",
        )
        .bind(org)
        .bind(member)
        .bind(profile)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Some(()))
}

/// The app's setting, turned by an admin. Off ends every member's subscriptions at once.
#[cfg(test)]
pub(crate) async fn set_enabled(pool: &sqlx::PgPool, install: Uuid, on: bool) -> AppResult<()> {
    sqlx::query("UPDATE chat_installs SET dm_prompts_enabled=$2,updated_at=now() WHERE id=$1")
        .bind(install)
        .bind(on)
        .execute(pool)
        .await?;
    if !on {
        let connections: Vec<Uuid> =
            sqlx::query_scalar("SELECT connection_id FROM chat_links WHERE install_id=$1")
                .bind(install)
                .fetch_all(pool)
                .await?;
        crate::system_mcp::events::chat::remove(pool, &connections).await?;
    }
    Ok(())
}

/// Deletes settled prompts after 30 days, and open ones after 30 days too: their item is old.
pub(crate) async fn prune(pool: &sqlx::PgPool) -> AppResult<()> {
    sqlx::query("DELETE FROM chat_prompts WHERE updated_at<now()-interval '30 days'")
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
