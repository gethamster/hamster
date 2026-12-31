//! A Slack stream is a draft of the ordinary Chief reply. The durable ask owns its timestamp.
//! Losing the live connection may lose progress, never the final answer or its actions.
use super::*;
use crate::chat::slack::{MANIFEST_VERSION_STREAMS, api};
use crate::integrations::conversations::{
    self,
    transcripts::{Live, Read},
};
use crate::system_mcp::links;
use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex};
use tokio::time::Instant;

mod feed;
mod steps;

const MAX_DRAFT: usize = 10_000;
// Slack can stream more text than it accepts on an edit with a fallback and
// action blocks (a 4,547-character answer returned msg_too_long in a live thread).
const EDIT_TEXT_MAX: usize = 3_000;
/// Maximum deduplicated source chips shown across a reply's task cards.
const MAX_SOURCES: usize = 12;
/// Maximum display characters for one source chip label.
const SOURCE_TEXT_MAX: usize = 60;
/// Slack keeps the first 50 task ids of a message; one stays free for the closing task.
const MAX_TASKS: usize = 49;
/// Text Chief writes in a step that has called no tool yet is held back until it reads as the
/// answer: this long, or a paragraph after `ANSWER_PARAGRAPH`. "Let me look…" notes are shorter.
const ANSWER_LEN: usize = 400;
const ANSWER_PARAGRAPH: usize = 160;
/// One slow first step still opens the reply, as a plan, so Stop shows.
const OPEN_AFTER: Duration = Duration::from_secs(6);
/// Slack drops the working status after two minutes without a change.
const STATUS_REFRESH: Duration = Duration::from_secs(90);
/// Upper bound on cached per-stream closing state waiting for `streaming::stop`.
const STREAM_STATE_MAX_ENTRIES: usize = 1_024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct SourceChip {
    url: String,
    text: String,
}

/// How a reply's task cards show: one card each beside the answer, or together in one plan.
/// Slack fixes it when the message starts, and one message never mixes the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Timeline,
    Plan,
}

impl Mode {
    fn slack(self) -> &'static str {
        match self {
            Mode::Timeline => "timeline",
            Mode::Plan => "plan",
        }
    }
}

/// What `streaming::stop` needs to close a reply's cards: its mode and each unfinished card.
#[derive(Debug, Clone)]
struct Closing {
    mode: Mode,
    open: Vec<Step>,
}

static STREAM_STATE: LazyLock<Mutex<HashMap<String, Closing>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn remember_stream(ts: &str, closing: Closing) {
    let mut cache = STREAM_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if cache.len() >= STREAM_STATE_MAX_ENTRIES && !cache.contains_key(ts) {
        cache.clear();
    }
    cache.insert(ts.to_owned(), closing);
}

fn take_stream(ts: &str) -> Option<Closing> {
    STREAM_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(ts)
}

/// The step this app adds for the turn itself, beside the steps of its tools.
const TURN_STEP: &str = "chief";
fn task(title: &str, status: &str) -> Value {
    json!({"type":"task_update","id":TURN_STEP,"title":title,"status":status})
}

/// The block that holds this app's own Stop menu; the closing chunk reuses it to replace it.
const CONTROLS: &str = "chief_live_controls";

/// Streams that carry this app's own Stop menu, so `stop` replaces it, oldest first.
static STOP_BUTTONS: LazyLock<Mutex<VecDeque<String>>> = LazyLock::new(Default::default);

/// Records that `ts` carries a Stop menu. At the limit the oldest entry goes, so replies still
/// in progress keep theirs.
fn remember_button(ts: &str) {
    let mut buttons = STOP_BUTTONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    remember_bounded(&mut buttons, ts, STREAM_STATE_MAX_ENTRIES);
}

fn remember_bounded(buttons: &mut VecDeque<String>, ts: &str, limit: usize) {
    if buttons.iter().any(|known| known == ts) {
        return;
    }
    if buttons.len() >= limit {
        buttons.pop_front();
    }
    buttons.push_back(ts.to_owned());
}

/// Whether `ts` carried a Stop menu; forgets it.
fn take_button(ts: &str) -> bool {
    let mut buttons = STOP_BUTTONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match buttons.iter().position(|known| known == ts) {
        Some(index) => buttons.remove(index).is_some(),
        None => false,
    }
}

fn stop_menu(thread: &str) -> Value {
    use crate::chat::slack;
    use adam_channel_slack::card::{CardChild, CardElement};
    let menu = slack::stop_menu(slack::STOP_ANSWER_ACTION_ID, "Stop answer", thread);
    let card = CardElement {
        title: None,
        subtitle: None,
        children: vec![CardChild::Actions {
            children: vec![menu],
        }],
    };
    let mut blocks = slack::card_blocks(&card, slack::MANIFEST_VERSION_ACTIONS);
    blocks[0]["block_id"] = json!(CONTROLS);
    json!({"type":"blocks","blocks":blocks})
}

/// Slack shows its own Stop control while an agent session is processing, in channels and DMs
/// alike. Only an app declared as an agent has sessions: manifest 17 turned Agents & AI Apps off,
/// so Slack refuses the call there (`not_authorized`) and the reply carries a Stop menu
/// instead, which the same cancel path handles. Called once this turn has a durable owner, so
/// even an immediate click can be honored. The live reply queues it
/// (`feed::Status::Processing`).
async fn controls(install: &Install, channel: &str, thread: &str, ts: &str) {
    if session(install, channel, thread, "processing").await {
        return;
    }
    let body = json!({"channel":channel,"ts":ts,"chunks":[stop_menu(thread)]});
    match api::post_stream_once(&install.token, "chat.appendStream", body).await {
        Ok(_) => remember_button(ts),
        Err(error) => tracing::warn!(%error, "Slack could not add the Stop menu"),
    }
}

/// Sets the agent session status. Returns whether Slack accepted it.
async fn session(install: &Install, channel: &str, thread: &str, status: &str) -> bool {
    let body = json!({"channel_id":channel,"thread_ts":thread,"status":status});
    match api::call(&install.token, "agents.sessions.setStatus", body).await {
        Ok(_) => true,
        Err(error) => {
            tracing::debug!(%error, "Slack session status unavailable");
            false
        }
    }
}

/// Who a channel stream is for: Slack shows live text in a channel to one recipient.
struct Recipient {
    user: String,
    team: String,
}

/// Whether this ask may stream into its conversation, and to whom: never in an externally
/// shared channel, and only on an app that has the streaming methods.
async fn audience(
    state: &AppState,
    install: &Install,
    conversation: &str,
    link: Uuid,
) -> AppResult<Option<Option<Recipient>>> {
    if install.app_version < MANIFEST_VERSION_STREAMS {
        return Ok(None);
    }
    if install.provider.private_conversation(conversation) {
        return Ok(Some(None));
    }
    if crate::chat::audience::TurnChannel::new()
        .is_external(install, conversation)
        .await
    {
        return Ok(None);
    }
    let found: Option<(String, String)> = sqlx::query_as(
        "SELECT l.external_user_id, i.workspace_id FROM chat_links l
         JOIN chat_installs i ON i.id=$1 AND i.revoked_at IS NULL
         WHERE l.id=$2 AND l.revoked_at IS NULL",
    )
    .bind(install.id)
    .bind(link)
    .fetch_optional(&state.pool)
    .await?;
    Ok(found.map(|(user, team)| Some(Recipient { user, team })))
}

async fn open(
    install: &Install,
    ask: &Ask,
    recipient: Option<&Recipient>,
    mode: Mode,
    chunks: Vec<Value>,
) -> AppResult<Option<String>> {
    let mut body = json!({
        "channel":ask.conversation, "thread_ts":ask.thread,
        "task_display_mode":mode.slack(), "chunks":chunks,
    });
    if let Some(recipient) = recipient {
        body["recipient_user_id"] = json!(recipient.user);
        body["recipient_team_id"] = json!(recipient.team);
    }
    let response = api::call(&install.token, "chat.startStream", body).await?;
    Ok(response["ts"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned))
}

/// Closes a stream this worker opened but may not keep, without adding a message.
async fn discard(install: &Install, conversation: &str, ts: &str) {
    // Slack rejects chat.delete while a stream is active.
    let body = json!({"channel":conversation,"ts":ts,"session_status":"active"});
    if let Err(error) = api::call(&install.token, "chat.stopStream", body).await {
        tracing::debug!(%error, "Slack stream already closed or unavailable");
    }
    if let Err(error) = api::delete_message(&install.token, conversation, ts).await {
        tracing::warn!(%error, "Could not remove the unclaimed Slack draft");
    }
}

/// The request is already routed and its audience fixed. Slack's working status shows from
/// the moment the message arrives; the reply itself starts once Chief has a step or answer
/// to show (`follow`), so it can choose the timeline or the plan.
pub(super) async fn begin(
    state: &AppState,
    _install: &Install,
    _message: &Message,
    grant: &Grant,
    args: Value,
    _channel: &mut crate::chat::audience::TurnChannel,
) -> AppResult<(Value, Option<String>)> {
    Ok((run(state, grant, "chief.start", args).await?, None))
}

pub(super) async fn stop(
    install: &Install,
    channel: &str,
    thread: &str,
    ts: &str,
    title: &str,
    status: &str,
) {
    let mut chunks = Vec::new();
    let unfinished = if status == "complete" {
        "complete"
    } else {
        "error"
    };
    match take_stream(ts) {
        Some(Closing { mode, open }) => {
            for step in open {
                // A failure Slack has not heard of yet, shown as the live reply shows one.
                chunks.push(step.chunk(match (step.status, mode) {
                    ("error", Mode::Plan) => "complete",
                    ("error", Mode::Timeline) => "error",
                    _ => unfinished,
                }));
            }
            match mode {
                Mode::Plan => chunks.push(json!({"type":"plan_update","title":title})),
                // A finished answer needs no closing card beside it.
                Mode::Timeline if status != "complete" => chunks.push(task(title, status)),
                Mode::Timeline => {}
            }
        }
        // A stream from before a restart: a card shows in either mode.
        None => chunks.push(task(title, status)),
    }
    if take_button(ts) {
        // Reusing the block ID replaces the button even when the turn needs input and the next
        // card is a separate message.
        chunks.push(json!({"type":"blocks","blocks":[{
            "type":"context","block_id":CONTROLS,
            "elements":[{"type":"plain_text","text":title}]
        }]}));
    }
    let body = json!({"channel":channel,"ts":ts,"chunks":chunks,"session_status":"active"});
    if let Err(error) = api::call(&install.token, "chat.stopStream", body).await {
        // Slack itself ends the stream on Stop. Always release the session as well.
        tracing::debug!(%error, "Slack stream already closed or unavailable");
        let _ = session(install, channel, thread, "active").await;
    }
    clear_working_status(install, channel, thread).await;
}

/// The ordinary reply replaces the streaming draft. A long answer or an attachment
/// gets a small link below the actions in case Slack refuses a following message.
pub(super) struct Edit<'a> {
    pub ts: &'a str,
    /// The turn status and plain label. Only the visible card gets the mark.
    pub outcome: Option<(Status, &'a str)>,
    pub conversation_url: Option<String>,
}

/// Block types Slack builds from a stream's task and plan chunks.
const CARD_BLOCKS: [&str; 2] = ["plan", "task_card"];

/// The task cards (or plan) a stopped stream shows, so the final edit keeps Chief's steps
/// above the answer. An edit replaces every block, and Slack has no way to edit text alone.
/// A failed read keeps no cards: the answer still posts.
pub(super) async fn cards(install: &Install, channel: &str, thread: &str, ts: &str) -> Vec<Value> {
    let body =
        json!({"channel":channel,"ts":thread,"oldest":ts,"latest":ts,"inclusive":true,"limit":1});
    match api::call(&install.token, "conversations.replies", body).await {
        Ok(response) => card_blocks(&response, ts),
        Err(error) => {
            tracing::debug!(%error, "Slack stream cards not read; the answer posts without them");
            Vec::new()
        }
    }
}

/// Closes the cards of a turn that finished: a restart leaves the old heading and open steps.
/// Slack fails a plan step left open by a restart, and that mark goes. A failure this app sent
/// stays: a tool step says it didn't finish, and the turn's own step has its id.
pub(super) fn close_cards(cards: &mut [Value], title: &str) {
    let finish = |step: &mut Value| {
        if matches!(step["status"].as_str(), Some("pending" | "in_progress")) {
            step["status"] = json!("complete");
        }
    };
    for card in cards {
        if card["type"] == "plan" {
            card["title"] = json!(title);
            let tasks = card.get_mut("tasks").and_then(Value::as_array_mut);
            for step in tasks.into_iter().flatten() {
                let told = step["output"].to_string().contains(steps::UNFINISHED);
                if step["status"] == "error" && step["task_id"] != TURN_STEP && !told {
                    step["status"] = json!("complete");
                }
                finish(step);
            }
        } else {
            finish(card);
        }
    }
}

/// Keep the native plan and its step history. A timeline has no plan title of its own.
pub(super) fn summarize(cards: &mut Vec<Value>, status: Status, title: &str) {
    if matches!(status, Status::Done | Status::Waiting) {
        close_cards(cards, title);
    }
    if let Some(plan) = cards.iter_mut().find(|card| card["type"] == "plan") {
        plan["title"] = json!(title);
    } else if (!cards.is_empty() || matches!(status, Status::Ended | Status::Attention))
        && !cards.iter().any(|card| card["title"] == title)
    {
        cards.insert(
            0,
            json!({"type":"context","elements":[{"type":"plain_text","text":title}]}),
        );
    }
}

fn card_blocks(response: &Value, ts: &str) -> Vec<Value> {
    response["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["ts"] == ts)
        .flat_map(|message| message["blocks"].as_array().cloned().unwrap_or_default())
        .filter(|block| {
            block["type"]
                .as_str()
                .is_some_and(|kind| CARD_BLOCKS.contains(&kind))
        })
        .collect()
}

/// Chief stopped to ask something. The questions post next with their own preface, so the
/// stream keeps only its cards; with none, the stream message goes.
pub(super) async fn settle_for_questions(install: &Install, channel: &str, thread: &str, ts: &str) {
    let label = "Waiting for your reply";
    let title = Status::Waiting.label(label);
    let mut kept = cards(install, channel, thread, ts).await;
    summarize(&mut kept, Status::Waiting, &title);
    let outcome = if kept.is_empty() {
        api::delete_message(&install.token, channel, ts)
            .await
            .map(drop)
    } else {
        api::update_blocks(&install.token, channel, ts, label, kept)
            .await
            .map(drop)
    };
    if let Err(error) = outcome {
        tracing::debug!(%error, "Slack stream text stays beside the questions");
    }
}

/// Slack turns a leading marker into a quote indent. Normalize the complete prefix
/// before computing deltas so a marker split across tokens never reaches the stream.
/// Keep literal comparisons and shell redirections in fenced examples intact.
fn unindented(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('>') && !text.contains("&gt;") {
        return text.into();
    }
    let mut output = String::with_capacity(text.len());
    let mut fence = None;
    for line in text.split_inclusive('\n') {
        let mut content = line;
        if fence.is_none() {
            loop {
                let start = content.trim_start_matches([' ', '\t']);
                let Some(rest) = start
                    .strip_prefix('>')
                    .or_else(|| start.strip_prefix("&gt;"))
                else {
                    break;
                };
                content = rest.trim_start_matches([' ', '\t']);
            }
        }
        let start = content.trim_start();
        for marker in ["```", "~~~"] {
            if start.starts_with(marker) {
                if fence.is_none() {
                    fence = Some(marker);
                } else if fence == Some(marker)
                    && start.trim_end().chars().all(|c| marker.starts_with(c))
                {
                    fence = None;
                }
            }
        }
        output.push_str(content);
    }
    output.into()
}

/// Split the redacted answer at a paragraph or word where possible, preserving every
/// word even for one long line of Unicode. Slack counts UTF-16 code units.
pub(super) fn parts(text: &str, origin: &str) -> (String, Vec<String>) {
    let text = crate::system_mcp::links::linkify_settings(text, origin);
    let redacted = system_secret_redact::redact_secrets(&text);
    let safe = unindented(&redacted);
    if adam_channel_slack::limits::js_length(&safe) <= EDIT_TEXT_MAX {
        return (safe.into_owned(), Vec::new());
    }
    let mut rest = safe.as_ref();
    let mut chunks = Vec::new();
    while !rest.is_empty() {
        let mut length = 0;
        let mut end = rest.len();
        for (i, ch) in rest.char_indices() {
            length += ch.len_utf16();
            if length > EDIT_TEXT_MAX {
                let prefix = &rest[..i];
                end = prefix
                    .rfind('\n')
                    .filter(|p| *p > i / 2)
                    .or_else(|| prefix.rfind(char::is_whitespace).filter(|p| *p > i / 2))
                    .map_or(i, |p| p + rest[p..].chars().next().unwrap().len_utf8());
                break;
            }
        }
        chunks.push(rest[..end].to_owned());
        rest = &rest[end..];
    }
    (chunks.remove(0), chunks)
}

pub(super) async fn continue_reply(
    install: &Install,
    conversation: &str,
    thread: &str,
    overflow: Vec<String>,
    media: Option<&crate::chat::media::Section>,
) -> AppResult<()> {
    for part in overflow {
        post_ask(
            install,
            None,
            conversation,
            thread,
            &part,
            &[],
            None,
            None,
            None,
            &[],
        )
        .await?;
    }
    if let Some(section) = media.filter(|m| {
        !m.text.trim().is_empty() || !m.images.is_empty() || !m.share_prototypes.is_empty()
    }) {
        let text = if section.text.trim().is_empty() {
            "Attachments"
        } else {
            section.text.trim()
        };
        post_ask(
            install,
            None,
            conversation,
            thread,
            &unindented(text),
            &section.images,
            None,
            None,
            None,
            &section.share_prototypes,
        )
        .await?;
    }
    Ok(())
}

fn sanitize_source_text(raw: &str) -> Option<String> {
    let stripped: String = raw
        .chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    let collapsed = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let redacted = system_secret_redact::redact_secrets(&collapsed);
    let trimmed = redacted.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= SOURCE_TEXT_MAX {
        return Some(trimmed.to_owned());
    }
    let mut out: String = trimmed
        .chars()
        .take(SOURCE_TEXT_MAX.saturating_sub(1))
        .collect();
    out.push('…');
    Some(out)
}

fn parse_uuid(value: &Value) -> Option<Uuid> {
    value
        .as_str()
        .map(str::trim)
        .and_then(|s| Uuid::parse_str(s).ok())
}

fn valid_change_id(raw: &str) -> Option<String> {
    let (kind, rest) = raw.trim().split_once(':')?;
    match kind {
        "thread" if rest.contains(':') => {
            let (thread, repo) = rest.split_once(':')?;
            Some(format!(
                "thread:{}:{}",
                Uuid::parse_str(thread).ok()?,
                Uuid::parse_str(repo).ok()?
            ))
        }
        "thread" | "submission" => Some(format!("{kind}:{}", Uuid::parse_str(rest).ok()?)),
        "github" => {
            let (repo, num) = rest.split_once(':')?;
            let repo = repo.parse::<i64>().ok().filter(|id| *id > 0)?;
            let num = num.parse::<u64>().ok().filter(|n| *n > 0)?;
            Some(format!("github:{repo}:{num}"))
        }
        _ => None,
    }
}

fn valid_opaque_id(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
    {
        return None;
    }
    Some(trimmed)
}

fn item_label<'a>(item: &'a Value, fallback: &'a str) -> &'a str {
    for key in ["title", "name", "path", "summary", "question"] {
        if let Some(s) = item[key].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return s;
        }
    }
    fallback
}

/// One tool call, shown as one task card.
#[derive(Debug, Clone)]
struct Step {
    call: String,
    id: String,
    tool: String,
    input: Option<Value>,
    status: &'static str,
    output: Option<String>,
    sources: Vec<SourceChip>,
    dirty: bool,
}

impl Step {
    fn chunk(&self, status: &str) -> Value {
        let done = status == "complete" && self.status != "error";
        let mut card = json!({
            "type": "task_update",
            "id": self.id,
            "title": steps::title(&self.tool, self.input.as_ref(), done),
            "status": status,
        });
        let output = if status == "error" || self.status == "error" {
            Some(steps::UNFINISHED)
        } else {
            self.output.as_deref()
        };
        if let Some(output) = output {
            card["output"] = json!(output);
        }
        if !self.sources.is_empty() {
            card["sources"] = Value::Array(
                self.sources
                    .iter()
                    .map(|s| json!({"type": "url", "url": s.url, "text": s.text}))
                    .collect(),
            );
        }
        card
    }
}

/// What the live reply shows: a card for each tool call and, as text, only the answer. Text
/// Chief writes before it calls a tool ("Let me look…") is held per model step and dropped.
#[derive(Default)]
struct Draft {
    /// Answer text to stream, and the part of it Slack already has.
    text: String,
    sent: String,
    full: bool,
    /// The model step being written: its key, its held text, whether that text is the
    /// answer and whether the step called a tool.
    step: Option<(String, u64)>,
    held: String,
    answering: bool,
    tools: bool,
    steps: Vec<Step>,
    first_step: Option<Instant>,
    /// The working status: what Chief is doing, and what Slack last showed and when.
    activity: Option<String>,
    status_shown: Option<(String, Instant)>,
    mode: Option<Mode>,
    plan_sent: Option<String>,
    origin: String,
    project_id: Uuid,
    sources: Vec<SourceChip>,
    /// Chunks of a call Slack turned away with a rate limit, sent again with the next one.
    unsent: Vec<Value>,
}

impl Draft {
    fn new(origin: &str, project_id: Uuid) -> Self {
        Self {
            origin: links::validated_origin(origin)
                .map(str::to_owned)
                .unwrap_or_default(),
            project_id,
            ..Self::default()
        }
    }

    fn same_origin(&self, url: &str) -> bool {
        !self.origin.is_empty()
            && url
                .strip_prefix(&self.origin)
                .is_some_and(|rest| rest.starts_with('/'))
    }

    fn push_source(&mut self, url: String, label: &str) {
        if self.sources.len() >= MAX_SOURCES || !self.same_origin(&url) {
            return;
        }
        if self.sources.iter().any(|s| s.url == url) {
            return;
        }
        let Some(text) = sanitize_source_text(label) else {
            return;
        };
        self.sources.push(SourceChip { url, text });
    }

    fn push_doc_item(&mut self, item: &Value, default_project: Uuid, fallback: &str) {
        let Some(id) = parse_uuid(&item["id"]).or_else(|| parse_uuid(&item["documentId"])) else {
            return;
        };
        let project = parse_uuid(&item["projectId"]).unwrap_or(default_project);
        let url = links::document(&self.origin, project, &id.to_string());
        self.push_source(url, item_label(item, fallback));
    }

    fn push_thread_item(&mut self, item: &Value, fallback: &str) {
        let Some(id) = parse_uuid(&item["threadId"]).or_else(|| parse_uuid(&item["id"])) else {
            return;
        };
        let url = links::thread(&self.origin, &id.to_string());
        self.push_source(url, item_label(item, fallback));
    }

    fn push_change_item(&mut self, item: &Value, default_project: Uuid, fallback: &str) {
        let Some(cid) = item["changeId"]
            .as_str()
            .or_else(|| item["id"].as_str())
            .and_then(valid_change_id)
        else {
            return;
        };
        let project = parse_uuid(&item["projectId"]).unwrap_or(default_project);
        let url = links::change(&self.origin, project, &cid);
        self.push_source(url, item_label(item, fallback));
    }

    fn push_incident_item(&mut self, item: &Value, default_project: Uuid, fallback: &str) {
        let Some(iid) = item["incidentId"]
            .as_str()
            .or_else(|| item["id"].as_str())
            .and_then(valid_opaque_id)
        else {
            return;
        };
        let project = parse_uuid(&item["projectId"]).unwrap_or(default_project);
        let url = links::incident(&self.origin, project, iid);
        self.push_source(url, item_label(item, fallback));
    }

    fn push_signal_item(&mut self, item: &Value, default_project: Uuid, fallback: &str) {
        let Some(sid) = item["signalId"]
            .as_str()
            .or_else(|| item["issueId"].as_str())
            .or_else(|| item["id"].as_str())
            .and_then(valid_opaque_id)
        else {
            return;
        };
        let project = parse_uuid(&item["projectId"]).unwrap_or(default_project);
        let url = links::signals_issue(&self.origin, project, sid);
        self.push_source(url, item_label(item, fallback));
    }

    fn push_pinned_studio_url(&mut self, item: &Value, fallback: &str) {
        if self.origin.is_empty() {
            return;
        }
        let Some(candidate) = item["studioUrl"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        if !self.same_origin(candidate) {
            return;
        }
        if links::pin_origin(candidate, &self.origin) != candidate {
            return;
        }
        let link = crate::cards::CardLink {
            url: candidate.to_owned(),
            label: "Open".to_owned(),
        };
        if !link.is_safe_http() {
            return;
        }
        self.push_source(link.url, item_label(item, fallback));
    }

    fn extract_sources(&mut self, tool_name: &str, output: &Value) {
        if self.origin.is_empty() || self.sources.len() >= MAX_SOURCES {
            return;
        }
        let project = parse_uuid(&output["projectId"]).unwrap_or(self.project_id);
        let before = self.sources.len();
        match tool_name {
            "create_thread" | "threads.join" => {
                self.push_thread_item(output, "Thread");
            }
            "knowledge_files" => {
                if let Some(items) = output
                    .pointer("/publication/changed")
                    .and_then(Value::as_array)
                {
                    for item in items {
                        self.push_doc_item(item, project, "Document");
                    }
                }
                for key in ["changed", "documents", "results"] {
                    if let Some(items) = output[key].as_array() {
                        for item in items {
                            self.push_doc_item(item, project, "Document");
                        }
                    }
                }
                if let Some(doc) = output.get("document").filter(|v| v.is_object()) {
                    self.push_doc_item(doc, project, "Document");
                }
                self.push_doc_item(output, project, "Document");
            }
            "knowledge.get" | "knowledge.search" | "knowledge.list" => {
                if let Some(doc) = output.get("document").filter(|v| v.is_object()) {
                    self.push_doc_item(doc, project, "Document");
                }
                for key in ["results", "documents"] {
                    if let Some(items) = output[key].as_array() {
                        for item in items {
                            self.push_doc_item(item, project, "Document");
                        }
                    }
                }
                self.push_doc_item(output, project, "Document");
            }
            "decisions_list" | "collaboration.decisions" => {
                for group in ["mine", "waitingOnOthers", "recent"] {
                    if let Some(items) = output[group]["items"].as_array() {
                        for item in items {
                            self.push_doc_item(item, project, "Decision");
                        }
                    }
                }
                for key in ["items", "decisions"] {
                    if let Some(items) = output[key].as_array() {
                        for item in items {
                            self.push_doc_item(item, project, "Decision");
                        }
                    }
                }
            }
            "knowledge_context" => {
                let containers = [
                    Some(output),
                    output.get("context").filter(|v| v.is_object()),
                ];
                for container in containers.into_iter().flatten() {
                    for key in [
                        "decisions",
                        "methods",
                        "lessons",
                        "openProposals",
                        "proposals",
                        "documents",
                        "results",
                    ] {
                        if let Some(items) = container[key].as_array() {
                            for item in items {
                                self.push_doc_item(item, project, "Knowledge");
                            }
                        }
                    }
                }
            }
            "team_status" | "team.get" => {
                self.push_thread_item(output, "Thread");
                if let Some(threads) = output["threads"].as_array() {
                    for item in threads {
                        self.push_thread_item(item, "Thread");
                    }
                }
                if let Some(knowledge) = output["knowledge"].as_array() {
                    for item in knowledge {
                        self.push_doc_item(item, project, "Document");
                    }
                }
                if let Some(sc) = output.get("sourceChange").filter(|v| v.is_object()) {
                    self.push_change_item(sc, project, "Change");
                }
                if let Some(changes) = output["sourceChanges"].as_array() {
                    for item in changes {
                        self.push_change_item(item, project, "Change");
                    }
                }
            }
            "list_threads" | "threads.list" => {
                for key in ["threads", "items"] {
                    if let Some(items) = output[key].as_array() {
                        for item in items {
                            self.push_thread_item(item, "Thread");
                        }
                    }
                }
            }
            "source_changes_list" | "source_change_get" | "source_changes_get" => {
                for key in ["changes", "items"] {
                    if let Some(items) = output[key].as_array() {
                        for item in items {
                            self.push_change_item(item, project, "Change");
                        }
                    }
                }
                if let Some(sc) = output.get("change").filter(|v| v.is_object()) {
                    self.push_change_item(sc, project, "Change");
                }
                self.push_change_item(output, project, "Change");
            }
            "signals_inspect" | "signals_investigate" => {
                if let Some(incidents) = output["incidents"].as_array() {
                    for item in incidents {
                        self.push_incident_item(item, project, "Incident");
                    }
                }
                if let Some(incident) = output.get("incident").filter(|v| v.is_object()) {
                    self.push_incident_item(incident, project, "Incident");
                }
                for key in ["issues", "signals"] {
                    if let Some(items) = output[key].as_array() {
                        for item in items {
                            self.push_signal_item(item, project, "Signal");
                        }
                    }
                }
                for key in ["issue", "signal"] {
                    if let Some(item) = output.get(key).filter(|v| v.is_object()) {
                        self.push_signal_item(item, project, "Signal");
                    }
                }
            }
            "incidents" | "incidents_list" | "incident_get" => {
                for key in ["incidents", "items"] {
                    if let Some(items) = output[key].as_array() {
                        for item in items {
                            self.push_incident_item(item, project, "Incident");
                        }
                    }
                }
                if let Some(incident) = output.get("incident").filter(|v| v.is_object()) {
                    self.push_incident_item(incident, project, "Incident");
                }
                self.push_incident_item(output, project, "Incident");
            }
            _ => {}
        }
        if self.sources.len() == before {
            self.push_pinned_studio_url(output, "Studio");
        }
    }

    fn observe(&mut self, event: &Value) {
        let data = &event["data"];
        match event["type"].as_str() {
            Some("message.appended") => {
                if let Some(delta) = data["messageDelta"].as_str() {
                    self.enter(data);
                    self.append(delta);
                }
            }
            Some("message.completed") => {
                self.enter(data);
                if matches!(data["finishReason"].as_str(), Some("stop" | "length")) && !self.tools {
                    self.release();
                }
            }
            Some("action.input.appended") => {
                self.enter(data);
                self.called();
                if let Some(tool) = data["toolName"].as_str() {
                    self.start(data["callId"].as_str().unwrap_or_default(), tool, None);
                }
            }
            Some("actions.requested") => {
                self.enter(data);
                self.called();
                for action in data["actions"].as_array().into_iter().flatten() {
                    let tool = if action["kind"] == "load-skill" {
                        Some("load_skill")
                    } else {
                        action["toolName"].as_str().or(action["name"].as_str())
                    };
                    if let Some(tool) = tool {
                        let call = action["callId"].as_str().unwrap_or_default();
                        self.start(call, tool, action.get("input"));
                    }
                }
            }
            // A background task's receipt: the step is still running.
            Some("action.result") if data["task"]["phase"] != "receipt" => self.finish(data),
            _ => {}
        }
    }

    /// A new model step starts with a new index, or with text after the step called a tool.
    fn enter(&mut self, data: &Value) {
        let key = data["stepIndex"].as_u64().map(|index| {
            (
                data["turnId"].as_str().unwrap_or_default().to_owned(),
                index,
            )
        });
        let next = match (&key, &self.step) {
            (Some(key), Some(current)) => key != current,
            (Some(_), None) => !self.held.is_empty() || self.tools,
            (None, _) => false,
        };
        if next {
            self.next_step();
        }
        if key.is_some() {
            self.step = key;
        }
    }

    fn next_step(&mut self) {
        self.held.clear();
        self.answering = false;
        self.tools = false;
    }

    fn append(&mut self, delta: &str) {
        if self.tools {
            // Text after a tool call without a step index belongs to the next step.
            self.next_step();
        }
        if self.answering {
            self.held.push_str(delta);
            self.release();
            return;
        }
        self.held.push_str(delta);
        let paragraph = self
            .held
            .find("\n\n")
            .is_some_and(|at| at >= ANSWER_PARAGRAPH);
        if self.held.len() >= ANSWER_LEN || paragraph {
            self.release();
        }
    }

    /// The held text is the answer: it streams, a paragraph apart from any earlier answer text.
    fn release(&mut self) {
        if self.full {
            self.held.clear();
            return;
        }
        let first = !self.answering;
        self.answering = true;
        if self.held.is_empty() {
            return;
        }
        let gap = if !first || self.text.is_empty() || self.text.ends_with("\n\n") {
            ""
        } else if self.text.ends_with('\n') {
            "\n"
        } else {
            "\n\n"
        };
        if self.text.len() + gap.len() + self.held.len() > MAX_DRAFT {
            self.full = true;
            self.held.clear();
            return;
        }
        self.text.push_str(gap);
        self.text.push_str(&self.held);
        self.held.clear();
    }

    /// The step called a tool: what it wrote so far was a note on the way, not the answer.
    fn called(&mut self) {
        self.tools = true;
        if !self.answering {
            self.held.clear();
        }
    }

    /// The card for a call: by its id, or a running call of that tool when it has none.
    fn find(&self, call: &str, tool: &str) -> Option<usize> {
        if call.is_empty() {
            self.steps.iter().rposition(|step| {
                step.call.is_empty() && step.tool == tool && step.status == "in_progress"
            })
        } else {
            self.steps.iter().position(|step| step.call == call)
        }
    }

    fn start(&mut self, call: &str, tool: &str, input: Option<&Value>) {
        self.activity = Some(steps::status(tool, input));
        if !steps::shown(tool) {
            return;
        }
        // The same call, announced again with its input.
        if let Some(index) = self.find(call, tool)
            && (!call.is_empty() || (self.steps[index].input.is_none() && input.is_some()))
        {
            let step = &mut self.steps[index];
            if step.input.is_none() && input.is_some() {
                step.input = input.cloned();
                step.dirty = true;
            }
            return;
        }
        if self.steps.len() >= MAX_TASKS {
            return;
        }
        self.first_step.get_or_insert_with(Instant::now);
        let id = steps::task_id(call, self.steps.len() + 1);
        self.steps.push(Step {
            call: call.to_owned(),
            id,
            tool: tool.to_owned(),
            input: input.cloned(),
            status: "in_progress",
            output: None,
            sources: Vec::new(),
            dirty: true,
        });
    }

    fn finish(&mut self, data: &Value) {
        let result = &data["result"];
        let tool = result["toolName"].as_str().unwrap_or_default();
        let call = result["callId"].as_str().unwrap_or_default();
        if self.find(call, tool).is_none() {
            self.start(call, tool, None);
        }
        let output = &result["output"];
        let failed = result["isError"] == true
            || !data["error"].is_null()
            || data["status"] == "failed"
            || output.get("error").is_some();
        let before = self.sources.len();
        if !failed && output.is_object() {
            self.extract_sources(tool, output);
        }
        let found = self.sources[before..].to_vec();
        let Some(index) = self.find(call, tool) else {
            return;
        };
        let step = &mut self.steps[index];
        if failed && step.status == "error" {
            return;
        }
        step.status = if failed { "error" } else { "complete" };
        step.output = if failed { None } else { steps::outcome(output) };
        step.sources.extend(found);
        step.dirty = true;
    }

    /// Whether the reply should start now, and as what: the answer after at most one step
    /// shows in the timeline; a second step, or one slow first step, makes it a plan.
    fn wanted_mode(&self, now: Instant) -> Option<Mode> {
        if self.mode.is_some() {
            return None;
        }
        if self.answering && !self.text.is_empty() {
            return Some(if self.steps.len() <= 1 {
                Mode::Timeline
            } else {
                Mode::Plan
            });
        }
        let slow = self
            .first_step
            .is_some_and(|at| now.saturating_duration_since(at) >= OPEN_AFTER);
        (self.steps.len() >= 2 || slow).then_some(Mode::Plan)
    }

    /// The working status to show now, if it changed or Slack is about to drop it. None once
    /// the answer streams.
    fn status_due(&mut self, now: Instant) -> Option<String> {
        if self.answering {
            return None;
        }
        let wanted = self
            .activity
            .clone()
            .unwrap_or_else(|| "is thinking…".to_owned());
        if let Some((shown, at)) = &self.status_shown
            && *shown == wanted
            && now.saturating_duration_since(*at) < STATUS_REFRESH
        {
            return None;
        }
        self.status_shown = Some((wanted.clone(), now));
        Some(wanted)
    }

    fn plan_title(&self) -> String {
        // A failed step is shown as complete in Slack's grouped plan, but did not succeed.
        let done = self
            .steps
            .iter()
            .filter(|step| step.status == "complete")
            .count();
        let (title, suffix) = if self.answering {
            ("Writing the answer", "")
        } else {
            ("Chief is working", " done")
        };
        if done == 0 {
            return Status::InProgress.label(title);
        }
        let unit = if done == 1 { "step" } else { "steps" };
        let mark = Status::InProgress.icon();
        format!("{mark} {title} · {done} {unit}{suffix}")
    }

    fn closing(&self) -> Option<Closing> {
        Some(Closing {
            mode: self.mode?,
            open: self
                .steps
                .iter()
                .filter(|s| s.status == "in_progress" || (s.status == "error" && s.dirty))
                .cloned()
                .collect(),
        })
    }

    fn chunks(&mut self) -> Vec<Value> {
        let mut chunks = Vec::new();
        if self.mode == Some(Mode::Plan) {
            let title = self.plan_title();
            if self.plan_sent.as_ref() != Some(&title) {
                chunks.push(json!({"type":"plan_update","title":title}));
                self.plan_sent = Some(title);
            }
        }
        for step in self.steps.iter_mut().filter(|step| step.dirty) {
            step.dirty = false;
            let shown = match (step.status, self.mode) {
                ("error", Some(Mode::Plan)) => "complete",
                (status, _) => status,
            };
            chunks.push(step.chunk(shown));
        }
        // Redact the whole prefix, never individual tokens. Hold the unfinished word so a
        // credential spanning multiple model deltas cannot leak before it matches.
        let safe = system_secret_redact::redact_secrets(&self.text);
        let redacted = unindented(&safe);
        if let Some(end) = redacted.rfind(char::is_whitespace)
            && let Some(delta) = redacted[..end].strip_prefix(&self.sent)
            && !delta.is_empty()
        {
            chunks.push(json!({"type":"markdown_text","text":delta}));
            self.sent.push_str(delta);
        }
        chunks
    }
}

pub(super) async fn follow(
    state: &AppState,
    install: &Install,
    ask: &Ask,
    grant: &Grant,
    row: &sqlx::postgres::PgRow,
) -> AppResult<()> {
    let invocation: Uuid = row.get("invocation_id");
    let link: Uuid = row.get("link_id");
    let event: String = row.get("last_event_id");
    let mut ts: Option<String> = row.get("slack_stream_ts");
    let scoped = external_agents::scoped_state(state, grant);
    let conversation = conversations::load(&scoped, grant.actor_id, invocation, "read").await?;
    let Some(live) = Live::open(&scoped, &conversation, grant.actor_id).await? else {
        // Still starting. Dispatch or the next transcript copy wakes the durable ask.
        return Ok(());
    };
    let mut draft = Draft::new(state.config.origin(), grant.project_id);
    // Studio's guide replaces what the model writes here, so only its steps show meanwhile.
    draft.full =
        crate::chat::telemetry_guess::answered_by_guide(state, grant.org_id, invocation, &event)
            .await?;
    let started = Instant::now();
    draft.status_shown = Some(("is thinking…".to_owned(), started));
    // The reply starts here, once Chief has a step or answer to show. A restarted worker
    // never starts a second one, and never replays text into an append-only stream.
    let mut may_open = ts.is_none() && install.app_version >= MANIFEST_VERSION_STREAMS;
    let statuses = feed::Statuses::new(install, ask);
    if ts.is_some() {
        // A reply started before this version: keep its timestamp for the final edit, and
        // resume live delivery only on first attachment.
        let attached = sqlx::query(
            "UPDATE chat_asks SET slack_stream_attached=true
            WHERE install_id=$1 AND invocation_id=$2 AND last_event_id=$3 AND state='working'
              AND slack_stream_ts=$4 AND NOT slack_stream_attached",
        )
        .bind(install.id)
        .bind(invocation)
        .bind(&event)
        .bind(&ts)
        .execute(&state.pool)
        .await?;
        if attached.rows_affected() == 1 {
            if let Some(stream) = ts.as_deref() {
                statuses.send(feed::Status::Processing(stream.to_owned()));
            }
            draft.mode = Some(Mode::Plan);
        } else {
            ts = None;
        }
    }
    // Model text reaches Slack with nothing awaited in between: the session is read on its own
    // task, the ask is checked on another, and one Slack call is in flight at a time. What
    // arrives while a call is out goes in the next one.
    let mut reads = feed::read(live);
    let (_guard, mut halt) = feed::guard(
        state,
        feed::Watched {
            install: install.id,
            invocation,
            event: event.clone(),
            link,
            connection: grant.id,
        },
    );
    let mut sending: Option<Sending> = None;
    let mut status_cleared = false;
    let outcome = async {
        loop {
            let now = Instant::now();
            // Periodically run the ordinary Chief read for liveness and workspace replacement,
            // even if a harness keeps sending heartbeats but no new events.
            let live_reply = ts.is_some() || may_open;
            let life = started + Duration::from_secs(if live_reply { 600 } else { 20 });
            if now >= life {
                settle(sending.take()).await;
                notify_invocation_updated(&state.pool, invocation).await;
                return Ok(());
            }
            if sending.is_none() {
                if live_reply {
                    show_progress(&statuses, &mut draft, now, &mut status_cleared);
                }
                if may_open && let Some(mode) = draft.wanted_mode(now) {
                    may_open = false;
                    ts = start(
                        state, install, ask, &event, invocation, link, &mut draft, mode, &statuses,
                    )
                    .await?;
                } else if let Some(stream) = ts.as_deref()
                    && feed::wait(install.id, now).is_none()
                {
                    let mut chunks = std::mem::take(&mut draft.unsent);
                    chunks.extend(draft.chunks());
                    if let Some(closing) = draft.closing() {
                        remember_stream(stream, closing);
                    }
                    if !chunks.is_empty() {
                        feed::spend(install.id, now);
                        sending = Some(Sending::new(install, ask, stream, chunks));
                    }
                }
            }
            let mut wake = life;
            if sending.is_none() {
                if ts.is_some()
                    && let Some(at) = feed::wait(install.id, now)
                {
                    wake = wake.min(at);
                }
                if may_open && let Some(at) = draft.first_step {
                    wake = wake.min(at + OPEN_AFTER);
                }
                if !draft.answering
                    && let Some((_, at)) = &draft.status_shown
                {
                    wake = wake.min(*at + STATUS_REFRESH);
                }
            }
            tokio::select! {
                read = reads.recv() => match read {
                    Some(Ok(Read::Events(events))) => {
                        for evt in events {
                            if matches!(
                                evt["type"].as_str(),
                                Some(
                                    "turn.completed"
                                        | "turn.cancelled"
                                        | "turn.failed"
                                        | "input.requested"
                                        | "session.waiting"
                                        | "session.failed"
                                        | "session.completed"
                                )
                            ) {
                                // Transcript storage wakes terminal reads, including ones copied
                                // by a different reader. The complete answer always uses chief.get.
                                settle(sending.take()).await;
                                if let Some(stream) = ts.as_deref()
                                    && let Some(closing) = draft.closing()
                                {
                                    remember_stream(stream, closing);
                                }
                                notify_invocation_updated(&state.pool, invocation).await;
                                return Ok(());
                            }
                            if ts.is_some() || may_open {
                                draft.observe(&evt);
                            }
                        }
                    }
                    Some(Ok(Read::Quiet)) => {}
                    Some(Ok(Read::Lost)) | None => {
                        settle(sending.take()).await;
                        notify_invocation_updated(&state.pool, invocation).await;
                        return Ok(());
                    }
                    Some(Err(error)) => {
                        settle(sending.take()).await;
                        return Err(error);
                    }
                },
                sent = async { sending.as_mut().expect("guarded by the branch").result().await },
                    if sending.is_some() =>
                {
                    let chunks = sending.take().map(|s| s.chunks).unwrap_or_default();
                    match sent {
                        Ok(()) => {}
                        Err(AppError::SlackRateLimited { seconds, .. }) => {
                            // Slack kept nothing from this call: send it again with what follows.
                            feed::hold(install.id, Instant::now(), seconds);
                            draft.unsent = chunks;
                        }
                        Err(error) => {
                            tracing::debug!(%error, "Slack draft paused until final reply");
                            ts = None;
                        }
                    }
                }
                stop = &mut halt => {
                    // Dropping the call in flight cancels it.
                    drop(sending.take());
                    return match stop {
                        Ok(feed::Halt::Quiet) => Ok(()),
                        Ok(feed::Halt::Notify) | Err(_) => {
                            notify_invocation_updated(&state.pool, invocation).await;
                            Ok(())
                        }
                        Ok(feed::Halt::Failed(error)) => Err(error),
                    };
                }
                () = tokio::time::sleep_until(wake) => {}
            }
        }
    }
    .await;
    // A status still queued lands before the final reply, never after it.
    statuses.finish().await;
    outcome
}

/// One `chat.appendStream` call in flight, and the chunks it carries.
struct Sending {
    task: feed::Owned<AppResult<Value>>,
    chunks: Vec<Value>,
}

impl Sending {
    fn new(install: &Install, ask: &Ask, stream: &str, chunks: Vec<Value>) -> Self {
        let body = json!({"channel":ask.conversation,"ts":stream,"chunks":chunks});
        let token = install.token.clone();
        let task =
            tokio::spawn(
                async move { api::post_stream_once(&token, "chat.appendStream", body).await },
            );
        Self {
            task: feed::Owned(task),
            chunks,
        }
    }

    async fn result(&mut self) -> AppResult<()> {
        match (&mut self.task.0).await {
            Ok(sent) => sent.map(drop),
            Err(_) => Err(AppError::Unavailable(
                "Hamster could not reach Slack. Try again in a moment.".into(),
            )),
        }
    }
}

/// Lets the call in flight finish before the reply ends, so it reaches Slack ahead of the
/// final edit.
async fn settle(sending: Option<Sending>) {
    if let Some(mut sending) = sending
        && let Err(error) = sending.result().await
    {
        tracing::debug!(%error, "Slack draft ended before its last piece");
    }
}

/// Slack's working status names the current step until the answer starts, then clears. The
/// change is queued, so it never holds up the reply's text.
fn show_progress(statuses: &feed::Statuses, draft: &mut Draft, now: Instant, cleared: &mut bool) {
    if let Some(status) = draft.status_due(now) {
        statuses.send(feed::Status::Working(status));
    } else if draft.answering && !*cleared {
        *cleared = true;
        statuses.send(feed::Status::Clear);
    }
}

/// Starts the live reply with everything Chief has shown so far, and keeps it with the ask.
/// Another worker that already started one keeps its own; this one is removed.
#[allow(clippy::too_many_arguments)]
async fn start(
    state: &AppState,
    install: &Install,
    ask: &Ask,
    event: &str,
    invocation: Uuid,
    link: Uuid,
    draft: &mut Draft,
    mode: Mode,
    statuses: &feed::Statuses,
) -> AppResult<Option<String>> {
    let Some(recipient) = audience(state, install, &ask.conversation, link).await? else {
        return Ok(None);
    };
    draft.mode = Some(mode);
    let chunks = draft.chunks();
    let stream = match open(install, ask, recipient.as_ref(), mode, chunks).await {
        Ok(Some(stream)) => stream,
        Ok(None) => return Ok(None),
        Err(error) => {
            tracing::info!(%error, "Slack stream unavailable; the answer comes as a reply");
            return Ok(None);
        }
    };
    let claimed = sqlx::query(
        "UPDATE chat_asks SET slack_stream_ts=$4,slack_stream_attached=true
         WHERE install_id=$1 AND invocation_id=$2 AND last_event_id=$3 AND state='working'
           AND slack_stream_ts IS NULL",
    )
    .bind(install.id)
    .bind(invocation)
    .bind(event)
    .bind(&stream)
    .execute(&state.pool)
    .await?;
    if claimed.rows_affected() != 1 {
        discard(install, &ask.conversation, &stream).await;
        return Ok(None);
    }
    statuses.send(feed::Status::Processing(stream.clone()));
    if let Some(closing) = draft.closing() {
        remember_stream(&stream, closing);
    }
    Ok(Some(stream))
}

/// App Home and the assistant pane both use the linked member's current home grant.
/// Drop excess hints instead of delaying Slack's acknowledgement or queuing private views.
pub(in crate::chat) fn prewarm(state: &AppState, install: Uuid, user: &str) {
    static SLOTS: Semaphore = Semaphore::const_new(4);
    let Ok(permit) = SLOTS.try_acquire() else {
        return;
    };
    let state = state.clone();
    let user = user.to_owned();
    tokio::spawn(async move {
        let _permit = permit;
        let warm = warm_member(&state, install, &user);
        if let Ok(Err(error)) = tokio::time::timeout(Duration::from_secs(5), warm).await {
            tracing::debug!(%error, "Chief workspace warm-up skipped");
        }
    });
}

async fn warm_member(state: &AppState, install: Uuid, user: &str) -> AppResult<()> {
    let connection: Option<Uuid> = sqlx::query_scalar(
                "SELECT c.id FROM chat_links l JOIN agent_connections c ON c.id=l.connection_id AND c.actor_id=l.actor_id
                 JOIN chat_installs i ON i.id=l.install_id AND i.org_id=c.org_id
                 WHERE l.install_id=$1 AND l.external_user_id=$2 AND l.revoked_at IS NULL AND i.revoked_at IS NULL
                   AND c.revoked_at IS NULL AND c.expires_at>now() AND c.token_hash IS NOT NULL"
            ).bind(install).bind(user).fetch_optional(&state.pool).await?;
    if let Some(id) = connection {
        let grant = agent_access::home_grant(state, id).await?;
        crate::team_work::workspace::prewarm(state, grant.project_id).await?;
    }
    Ok(())
}

pub(super) async fn event(
    state: &AppState,
    install: &Install,
    envelope: &Value,
) -> AppResult<Option<EventOutcome>> {
    let event = &envelope["event"];
    match event["type"].as_str() {
        Some("agent_session_stopped") => {
            let (Some(channel), Some(thread), Some(user), Some(stopped)) = (
                event["channel"].as_str(),
                event["thread_ts"].as_str(),
                event["user"].as_str(),
                event["streaming_message_ts"].as_array(),
            ) else {
                return Ok(Some(EventOutcome::Ignored));
            };
            let timestamps = stopped.iter().filter_map(Value::as_str).collect::<Vec<_>>();
            let active: Option<(Uuid,Uuid)> = sqlx::query_as(
                "SELECT a.invocation_id,a.link_id FROM chat_asks a JOIN chat_links l ON l.id=a.link_id
                 WHERE a.install_id=$1 AND a.conversation_id=$2 AND a.thread_id=$3 AND l.external_user_id=$4
                 AND a.slack_stream_ts=ANY($5) AND a.state='working' AND l.revoked_at IS NULL"
            ).bind(install.id).bind(channel).bind(thread).bind(user).bind(&timestamps).fetch_optional(&state.pool).await?;
            if let Some((invocation, link)) = active
                && let Some((connection, org, _)) = answer_link(state, install.id, link).await?
            {
                let grant =
                    agent_access::conversation_grant(state, connection, org, invocation).await?;
                run(
                    state,
                    &grant,
                    "chief.cancel",
                    json!({"invocationId":invocation}),
                )
                .await?;
                notify_invocation_updated(&state.pool, invocation).await;
                return Ok(Some(EventOutcome::Done));
            }
            Ok(Some(EventOutcome::Ignored))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::super::slack_fixture::{Member, on_large_stack, with_linked_member};
    use super::*;
    use axum::{Json, Router};
    use std::sync::{Mutex, atomic::Ordering};

    // Replies carry this menu when Slack has no agent session for the app (manifest 17).
    #[test]
    fn channel_stop_uses_slacks_clicker_and_stream_timestamp() {
        let mut button = stop_menu("1700.1")["blocks"][0]["elements"][0].clone();
        assert_eq!(button["type"], "static_select");
        assert_eq!(button["placeholder"]["text"], "More actions");
        assert_eq!(button["options"][0]["text"]["text"], "Stop answer");
        button["selected_option"] = button["options"][0].clone();
        button["action_ts"] = json!("1700.3");
        let click = json!({
            "type":"block_actions","user":{"id":"U_MEMBER"},"team":{"id":"T_TEST"},
            "channel":{"id":"C_TEST"},"message":{"ts":"1700.2"},"actions":[button]
        });
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("payload", &click.to_string())
            .finish();
        let (_, envelope) = crate::chat::slack::action(body.as_bytes()).unwrap();
        assert!(is_fast_event(&envelope));
        assert_eq!(envelope["team"], "T_TEST");
        assert_eq!(
            envelope["event"],
            json!({
                "type":"agent_session_stopped","channel":"C_TEST","thread_ts":"1700.1",
                "user":"U_MEMBER","streaming_message_ts":["1700.2"]
            })
        );
    }

    /// Slack draws its own Stop for a processing session, so a channel stream adds no button.
    #[tokio::test]
    async fn channels_and_dms_only_mark_the_session_processing() {
        use super::super::working_reply_tests::{test_slack_install, with_mock_slack_api};
        let calls: Calls = Arc::default();
        let log = calls.clone();
        let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let log = log.clone();
            async move {
                let fields = url::form_urlencoded::parse(body.as_bytes())
                    .into_owned()
                    .collect();
                log.lock().unwrap().push((uri.path().to_owned(), fields));
                Json(json!({"ok":true}))
            }
        });
        with_mock_slack_api(router, || async {
            let install = test_slack_install();
            for conversation in ["C_TEST", "D_TEST"] {
                controls(&install, conversation, "1700.1", "1700.2").await;
            }
        })
        .await;
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2, "{calls:?}");
        for ((method, fields), conversation) in calls.iter().zip(["C_TEST", "D_TEST"]) {
            assert_eq!(method, "/agents.sessions.setStatus");
            assert_eq!(fields["channel_id"], conversation);
            assert_eq!(fields["thread_ts"], "1700.1");
            assert_eq!(fields["status"], "processing");
        }
    }

    /// Manifest 17 turned Agents & AI Apps off, so Slack refuses agent sessions and draws no
    /// Stop. The reply carries the app's own Stop menu, and closing replaces it.
    #[test]
    fn a_full_stop_button_list_drops_only_the_oldest() {
        let mut buttons = VecDeque::new();
        for ts in ["1.1", "1.2", "1.3", "1.2"] {
            remember_bounded(&mut buttons, ts, 3);
        }
        assert_eq!(buttons, ["1.1", "1.2", "1.3"]);
        remember_bounded(&mut buttons, "1.4", 3);
        assert_eq!(buttons, ["1.2", "1.3", "1.4"]);
    }

    #[tokio::test]
    async fn without_agent_sessions_the_reply_carries_its_own_stop() {
        use super::super::working_reply_tests::{test_slack_install, with_mock_slack_api};
        let calls: Calls = Arc::default();
        let log = calls.clone();
        let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let log = log.clone();
            async move {
                let path = uri.path().to_owned();
                // Streams post JSON; other calls post a form.
                let fields: HashMap<String, String> = match serde_json::from_str::<Value>(&body) {
                    Ok(Value::Object(object)) => object
                        .into_iter()
                        .map(|(k, v)| (k, v.as_str().map_or_else(|| v.to_string(), str::to_owned)))
                        .collect(),
                    _ => url::form_urlencoded::parse(body.as_bytes())
                        .into_owned()
                        .collect(),
                };
                log.lock().unwrap().push((path.clone(), fields));
                if path == "/agents.sessions.setStatus" {
                    Json(json!({"ok":false,"error":"not_authorized"}))
                } else {
                    Json(json!({"ok":true}))
                }
            }
        });
        with_mock_slack_api(router, || async {
            let install = test_slack_install();
            for conversation in ["C_TEST", "D_TEST"] {
                controls(&install, conversation, "1700.1", "1700.9").await;
            }
            let draft = Draft {
                mode: Some(Mode::Plan),
                ..Draft::default()
            };
            remember_stream("1700.9", draft.closing().unwrap());
            stop(
                &install,
                "D_TEST",
                "1700.1",
                "1700.9",
                "Answer ready",
                "complete",
            )
            .await;
        })
        .await;
        let calls = calls.lock().unwrap();
        let methods = calls.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>();
        assert_eq!(
            methods,
            [
                "/agents.sessions.setStatus",
                "/chat.appendStream",
                "/agents.sessions.setStatus",
                "/chat.appendStream",
                "/chat.stopStream",
                "/assistant.threads.setStatus",
            ],
        );
        for (append, conversation) in [(&calls[1].1, "C_TEST"), (&calls[3].1, "D_TEST")] {
            assert_eq!(append["channel"], conversation);
            assert_eq!(append["ts"], "1700.9");
            assert!(append["chunks"].contains(crate::chat::slack::STOP_ANSWER_ACTION_ID));
            assert!(append["chunks"].contains(CONTROLS));
        }
        let closed = &calls[4].1["chunks"];
        assert!(
            closed.contains(CONTROLS) && closed.contains("context"),
            "{closed}"
        );
        assert!(!closed.contains(crate::chat::slack::STOP_ANSWER_ACTION_ID));
    }

    #[test]
    fn draft_only_streams_the_answer_and_redacts_across_deltas() {
        let mut draft = Draft {
            mode: Some(Mode::Timeline),
            ..Draft::default()
        };
        draft.observe(&json!({"type":"reasoning.appended","data":{"messageDelta":"private"}}));
        let answer = "Found it. ".repeat(40);
        draft.observe(
            &json!({"type":"message.appended","data":{"messageDelta":format!("{answer}sk-test")}}),
        );
        let first = draft.chunks();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["text"], answer.trim_end());
        assert!(!json!(first).to_string().contains("private"));
        draft.observe(
            &json!({"type":"message.appended","data":{"messageDelta":"only012345678910 end "}}),
        );
        assert_eq!(draft.chunks()[0]["text"], " [redacted] end");
        assert!(draft.chunks().is_empty());
    }

    #[test]
    fn draft_extracts_allowlisted_sources_dedupes_redacts_and_caps_at_12() {
        let project = Uuid::new_v4();
        let mut draft = Draft::new("https://studio.example/", project);
        let d1 = Uuid::new_v4();
        let d2 = Uuid::new_v4();
        let t1 = Uuid::new_v4();
        let t2 = Uuid::new_v4();
        let c1 = Uuid::new_v4();

        // Ignored events: action.input.appended, reasoning, isError, output.error, cross-origin, bad UUID.
        draft.observe(&json!({
            "type": "action.input.appended",
            "data": {"toolName": "knowledge.get", "input": {"id": d1}}
        }));
        draft.observe(&json!({
            "type": "reasoning.appended",
            "data": {"messageDelta": "secret reasoning"}
        }));
        draft.observe(&json!({
            "type": "action.result",
            "data": {"result": {"toolName": "knowledge.get", "isError": true, "output": {"document": {"id": d1, "title": "Should Ignore"}}}}
        }));
        draft.observe(&json!({
            "type": "action.result",
            "data": {"result": {"toolName": "knowledge.get", "output": {"error": "forbidden", "document": {"id": d1, "title": "Should Ignore"}}}}
        }));
        draft.observe(&json!({
            "type": "action.result",
            "data": {"result": {"toolName": "custom_tool", "output": {"studioUrl": "https://studio.example.evil.com/threads/11111111-1111-1111-1111-111111111111", "title": "Phish"}}}
        }));
        draft.observe(&json!({
            "type": "action.result",
            "data": {"result": {"toolName": "create_thread", "output": {"threadId": "../evil", "title": "Bad"}}}
        }));
        assert!(draft.sources.is_empty());

        // Valid allowlisted tool results: doc + secret redaction + whitespace/control collapse + 60-char cap.
        let long_title = format!(
            "  Decision\nwith\tskr sk-testonly012345678910 {}",
            "x".repeat(80)
        );
        draft.observe(&json!({
            "type": "action.result",
            "data": {"result": {"toolName": "knowledge.get", "output": {"document": {"id": d1, "title": long_title}}}}
        }));
        // Duplicate URL must be deduplicated.
        draft.observe(&json!({
            "type": "action.result",
            "data": {"result": {"toolName": "decisions_list", "output": {"mine": {"items": [
                {"id": d1, "title": "Duplicate"},
                {"id": d2, "title": "Second Decision"}
            ]}}}}
        }));
        draft.observe(&json!({
            "type": "action.result",
            "data": {"result": {"toolName": "create_thread", "output": {"threadId": t1, "title": "Checkout Thread"}}}
        }));
        draft.observe(&json!({
            "type": "action.result",
            "data": {"result": {"toolName": "team.get", "output": {
                "threadId": t2,
                "title": "Team Thread",
                "sourceChange": {"id": format!("submission:{c1}"), "title": "Ship fix"}
            }}}
        }));
        draft.observe(&json!({
            "type": "action.result",
            "data": {"result": {"toolName": "signals_inspect", "output": {
                "issues": [{"id": "sig-42", "title": "Latency spike"}],
                "incidents": [{"incidentId": "inc-9", "title": "API 503"}]
            }}}
        }));
        // Origin-pinned studioUrl fallback on same origin works.
        draft.observe(&json!({
            "type": "action.result",
            "data": {"result": {"toolName": "other_tool", "output": {
                "studioUrl": format!("https://studio.example/#knowledge&project={project}"),
                "title": "Project Knowledge"
            }}}
        }));

        let chips = |chunks: &[Value]| -> Vec<Value> {
            chunks
                .iter()
                .flat_map(|chunk| chunk["sources"].as_array().cloned().unwrap_or_default())
                .collect()
        };
        let mid = draft.chunks();
        assert!(mid.iter().all(|chunk| chunk["type"] == "task_update"));
        // Failed calls are cards that say so, with no sources and no error text.
        let failed: Vec<_> = mid.iter().filter(|c| c["status"] == "error").collect();
        assert_eq!(failed.len(), 2);
        assert!(
            failed
                .iter()
                .all(|c| c["output"] == steps::UNFINISHED && c.get("sources").is_none())
        );
        assert!(!json!(mid).to_string().contains("forbidden"));
        let mid_sources = chips(&mid);
        assert_eq!(mid_sources.len(), 8);
        assert_eq!(mid_sources[0]["type"], "url");
        assert_eq!(
            mid_sources[0]["url"],
            format!("https://studio.example/projects/{project}/knowledge/{d1}")
        );
        let first_text = mid_sources[0]["text"].as_str().unwrap();
        assert!(!first_text.contains("sk-testonly"));
        assert!(first_text.contains("[redacted]"));
        assert!(first_text.chars().count() <= SOURCE_TEXT_MAX);
        assert_eq!(
            mid_sources[5]["url"],
            format!("https://studio.example/projects/{project}/incidents/inc-9")
        );
        assert_eq!(
            mid_sources[6]["url"],
            format!("https://studio.example/#signals&view=issues&signal=sig-42&project={project}")
        );

        // Cap at 12 deduplicated chips across the reply's cards.
        for i in 0..10 {
            let tid = Uuid::new_v4();
            draft.observe(&json!({
                "type": "action.result",
                "data": {"result": {"toolName": "list_threads", "output": {"threads": [{"id": tid, "title": format!("Extra {i}")}]}}}
            }));
        }
        assert_eq!(draft.sources.len(), MAX_SOURCES);
        let later = draft.chunks();
        assert_eq!(chips(&later).len(), MAX_SOURCES - 8);
        assert!(
            later
                .iter()
                .all(|c| c["status"] == "complete" && c["output"] == "Found 1 thread")
        );
    }

    /// Chief's progress in a Foundry DM (17 Dec) read "...wired in the\nrepos.Let me look ...
    /// design.Let me inspect ...": its notes between steps ran together with the answer. Now
    /// each tool call is a card and only the answer is text.
    #[test]
    fn notes_between_steps_never_stream_and_each_tool_call_is_a_card() {
        let appended = |step: u64, delta: &str| json!({"type":"message.appended","data":{"turnId":"t1","stepIndex":step,"messageDelta":delta}});
        let requested = |step: u64, call: &str, tool: &str, input: Value| {
            json!({"type":"actions.requested","data":{"turnId":"t1","stepIndex":step,
                "actions":[{"kind":"tool-call","callId":call,"toolName":tool,"input":input}]}})
        };
        let result = |call: &str, tool: &str, output: Value| json!({"type":"action.result","data":{"turnId":"t1","result":{"callId":call,"toolName":tool,"output":output}}});
        let mut draft = Draft::default();
        let now = Instant::now();
        for event in [
            appended(0, "I'll ground this in what the delivery layer does. "),
            appended(0, "Let me look at how threads are wired in the"),
            appended(0, " repos."),
            requested(0, "call_1", "search", json!({"query":"delivery agent"})),
        ] {
            draft.observe(&event);
        }
        // One running step: only the status shows, until a second step or a slow first one.
        assert_eq!(draft.wanted_mode(now), None);
        assert_eq!(
            draft.status_due(now).as_deref(),
            Some("is searching your team's records…")
        );
        assert_eq!(
            draft.wanted_mode(now + OPEN_AFTER + Duration::from_secs(1)),
            Some(Mode::Plan)
        );
        for event in [
            result("call_1", "search", json!({"results":[{},{},{},{},{},{}]})),
            appended(1, "Let me look at the delivery agent design."),
            requested(
                1,
                "call_2",
                "research_read",
                json!({"path":"apps/agent/src/minion.rs"}),
            ),
        ] {
            draft.observe(&event);
        }
        assert_eq!(draft.wanted_mode(now), Some(Mode::Plan));
        draft.mode = Some(Mode::Plan);
        let opened = draft.chunks();
        assert_eq!(
            opened[0],
            json!({"type":"plan_update","title":"● Chief is working · 1 step done"})
        );
        assert_eq!(
            opened[1],
            json!({"type":"task_update","id":"call_1","status":"complete",
                "title":"Searched your team's records: delivery agent","output":"Found 6 results"})
        );
        assert_eq!(
            opened[2],
            json!({"type":"task_update","id":"call_2","status":"in_progress",
                "title":"Reading your project's code"})
        );
        assert_eq!(opened.len(), 3, "no note text streams");
        let answer = format!(
            "The delivery harness runs each thread in its own sandbox.\n\n{} ",
            "It starts the coding session there. ".repeat(10)
        );
        for event in [
            result(
                "call_2",
                "research_read",
                json!({"content":"private file text"}),
            ),
            appended(2, &answer),
        ] {
            draft.observe(&event);
        }
        assert_eq!(
            draft.status_due(now),
            None,
            "the status clears once the answer streams"
        );
        let answered = draft.chunks();
        assert_eq!(answered[0]["title"], "● Writing the answer · 2 steps");
        assert_eq!(answered[1]["title"], "Read your project's code");
        assert!(answered[1].get("output").is_none());
        let text: String = answered.iter().filter_map(|c| c["text"].as_str()).collect();
        assert_eq!(text.trim_end(), answer.trim_end());
        assert!(!json!(answered).to_string().contains("private file text"));
        assert!(!json!(answered).to_string().contains("minion.rs"));
    }

    fn asked(call: &str, words: &str) -> Value {
        json!({"type":"actions.requested","data":{"actions":[
            {"callId":call,"toolName":"search","input":{"query":words}}]}})
    }

    fn found(call: &str) -> Value {
        json!({"type":"action.result","data":{"result":
            {"callId":call,"toolName":"search","output":{"results":[{}]}}}})
    }

    fn refused(call: &str) -> Value {
        json!({"type":"action.result","data":{"status":"failed","result":{
            "callId":call,"toolName":"search","isError":true,
            "output":{"error":"HTTP 400","results":[{"title":"Hidden","url":"https://hidden.example"}]}}}})
    }

    /// One failed search, asked again with success, left a warning on Slack's progress line from
    /// that step to "Answer ready" (Foundry, 22 Dec). Slack draws it when any step in a plan is
    /// an `error`; a step on its own keeps its own warning.
    #[test]
    fn a_failed_step_is_no_error_in_a_plan_and_still_says_it_did_not_finish() {
        let run = |mode: Mode| {
            let mut draft = Draft {
                mode: Some(mode),
                ..Draft::default()
            };
            draft.observe(&asked("c1", "recent"));
            draft.observe(&refused("c1"));
            let failed = draft.chunks();
            draft.observe(&asked("c2", "recent"));
            draft.observe(&found("c2"));
            let retried = draft.chunks();
            draft.observe(
                &json!({"type":"message.appended","data":{"turnId":"t","stepIndex":1,"messageDelta":"Two changes shipped. ".repeat(30)}}),
            );
            (failed, retried, draft.chunks())
        };
        let step = |status: &str| {
            json!({"type":"task_update","id":"c1","status":status,
                "title":"Searching your team's records: recent","output":"Didn't finish this step"})
        };
        let retry = json!({"type":"task_update","id":"c2","status":"complete",
            "title":"Searched your team's records: recent","output":"Found 1 result"});
        let (failed, retried, writing) = run(Mode::Plan);
        assert_eq!(failed[0]["type"], "plan_update");
        assert_eq!(failed[0]["title"], "● Chief is working");
        assert_eq!(failed[1..], [step("complete")]);
        assert_eq!(retried[0]["title"], "● Chief is working · 1 step done");
        assert_eq!(&retried[1..], std::slice::from_ref(&retry));
        assert_eq!(writing[0]["title"], "● Writing the answer · 1 step");
        assert!(writing.iter().all(|c| c["type"] != "task_update"));
        let (failed, retried, _) = run(Mode::Timeline);
        assert_eq!(failed, [step("error")]);
        assert_eq!(retried, [retry]);
    }

    /// The closing call changes only what is still running, and says a step failed when Slack has
    /// not heard so yet. A step Slack already shows as ended is never sent again: Slack would add
    /// its line to the one it has.
    #[tokio::test]
    async fn closing_a_plan_leaves_its_finished_steps_alone() {
        use super::super::working_reply_tests::{test_slack_install, with_mock_slack_api};
        let closings: Arc<Mutex<Vec<Value>>> = Arc::default();
        let log = closings.clone();
        let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            if uri.path() == "/chat.stopStream" {
                let sent: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
                    .into_owned()
                    .collect();
                let chunks = serde_json::from_str(&sent["chunks"]).unwrap();
                log.lock().unwrap().push(chunks);
            }
            async { Json(json!({"ok":true})) }
        });
        let unfinished = |status: &str| {
            json!({"type":"task_update","id":"c3","status":status,
                "title":"Searching your team's records: shipped","output":"Didn't finish this step"})
        };
        let failure = [asked("c3", "shipped"), refused("c3")];
        let title = |title: &str| json!({"type":"plan_update","title":title});
        with_mock_slack_api(router, || async {
            // (the closing title and status, what happens after Slack has both results)
            for (at, status, late, expected) in [
                ("Answer ready", "complete", vec![], vec![]),
                ("Waiting for your reply", "complete", vec![], vec![]),
                ("Hamster stopped", "error", vec![], vec![]),
                (
                    "Hamster stopped",
                    "error",
                    vec![asked("c3", "shipped")],
                    vec![unfinished("error")],
                ),
                // A first failure in the last read, then the same with an old one repeated.
                (
                    "Answer ready",
                    "complete",
                    failure.to_vec(),
                    vec![unfinished("complete")],
                ),
                (
                    "Hamster stopped",
                    "error",
                    [failure.to_vec(), vec![refused("c1"), refused("c3")]].concat(),
                    vec![unfinished("complete")],
                ),
                // The same results again, not yet sent when the turn ends.
                ("Answer ready", "complete", vec![found("c2")], vec![]),
                ("Answer ready", "complete", vec![refused("c1")], vec![]),
                ("Hamster stopped", "error", vec![refused("c1")], vec![]),
            ] {
                let mut draft = Draft {
                    mode: Some(Mode::Plan),
                    ..Draft::default()
                };
                for event in [
                    asked("c1", "recent"),
                    refused("c1"),
                    asked("c2", "recent"),
                    found("c2"),
                ] {
                    draft.observe(&event);
                }
                assert!(!json!(draft.chunks()).to_string().contains(r#""error""#));
                for event in late {
                    draft.observe(&event);
                }
                remember_stream("1800.1", draft.closing().unwrap());
                stop(
                    &test_slack_install(),
                    "D_TEST",
                    "1800.0",
                    "1800.1",
                    at,
                    status,
                )
                .await;
                let mut expected: Vec<Value> = expected;
                expected.push(title(at));
                assert_eq!(closings.lock().unwrap().pop().unwrap(), json!(expected));
            }
            // A clean line means the answer is ready, even when a failed step had no retry: the
            // last step alone, then every step.
            let unfinished = "Didn't finish this step";
            for (first, output) in [(found("c1"), "Found 1 result"), (refused("c1"), unfinished)] {
                let mut draft = Draft {
                    mode: Some(Mode::Plan),
                    ..Draft::default()
                };
                for event in [
                    asked("c1", "recent"),
                    first,
                    asked("c2", "shipped"),
                    refused("c2"),
                ] {
                    draft.observe(&event);
                }
                let shown: Vec<_> = draft.chunks()[1..]
                    .iter()
                    .map(|c| json!([c["id"], c["status"], c["output"]]))
                    .collect();
                assert_eq!(
                    shown,
                    [
                        json!(["c1", "complete", output]),
                        json!(["c2", "complete", unfinished])
                    ]
                );
                remember_stream("1800.1", draft.closing().unwrap());
                stop(
                    &test_slack_install(),
                    "D_TEST",
                    "1800.0",
                    "1800.1",
                    "Answer ready",
                    "complete",
                )
                .await;
                assert_eq!(
                    closings.lock().unwrap().pop().unwrap(),
                    json!([title("Answer ready")])
                );
            }
        })
        .await;
    }

    /// A step on its own keeps its warning, also when it fails in the turn's last read.
    #[tokio::test]
    async fn a_step_that_fails_in_the_last_read_keeps_its_warning_in_the_timeline() {
        use super::super::working_reply_tests::{test_slack_install, with_mock_slack_api};
        let closings: Arc<Mutex<Vec<Value>>> = Arc::default();
        let log = closings.clone();
        let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            if uri.path() == "/chat.stopStream" {
                let sent: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
                    .into_owned()
                    .collect();
                let chunks = serde_json::from_str(&sent["chunks"]).unwrap();
                log.lock().unwrap().push(chunks);
            }
            async { Json(json!({"ok":true})) }
        });
        with_mock_slack_api(router, || async {
            let mut draft = Draft {
                mode: Some(Mode::Timeline),
                ..Draft::default()
            };
            draft.observe(&asked("c1", "recent"));
            draft.chunks();
            draft.observe(&refused("c1"));
            remember_stream("1810.1", draft.closing().unwrap());
            let install = test_slack_install();
            stop(
                &install,
                "D_TEST",
                "1810.0",
                "1810.1",
                "Answer ready",
                "complete",
            )
            .await;
        })
        .await;
        assert_eq!(
            closings.lock().unwrap().pop().unwrap(),
            json!([{"type":"task_update","id":"c1","status":"error",
                "title":"Searching your team's records: recent","output":"Didn't finish this step"}])
        );
    }

    /// Slack closes the stream itself when a person presses Stop, then refuses the closing call.
    /// The last edit keeps the steps as Slack returns them, and the reply still says what happened.
    #[tokio::test]
    async fn a_refused_close_keeps_the_steps_and_posts_the_reply() {
        use super::super::working_reply_tests::{test_slack_install, with_mock_slack_api};
        let plan = json!({"type":"plan","title":"Chief is working · 1 step done","tasks":[
            {"task_id":"c1","title":"Searching","status":"complete","output":{"type":"rich_text",
                "elements":[{"type":"rich_text_section","elements":[
                    {"type":"text","text":"Didn't finish this step"}]}]}}]});
        let calls: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let log = calls.clone();
        let returned = plan.clone();
        let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            log.lock().unwrap().push((uri.path().to_owned(), body));
            let answer = match uri.path() {
                "/chat.stopStream" => json!({"ok":false,"error":"message_not_in_streaming_state"}),
                "/conversations.replies" => {
                    json!({"ok":true,"messages":[{"ts":"1820.1","blocks":[returned.clone()]}]})
                }
                _ => json!({"ok":true}),
            };
            async move { Json(answer) }
        });
        with_mock_slack_api(router, || async {
            let mut draft = Draft {
                mode: Some(Mode::Plan),
                ..Draft::default()
            };
            draft.observe(&asked("c1", "recent"));
            draft.observe(&refused("c1"));
            draft.chunks();
            remember_stream("1820.1", draft.closing().unwrap());
            let install = test_slack_install();
            stop(
                &install,
                "D_TEST",
                "1820.0",
                "1820.1",
                "Hamster stopped",
                "error",
            )
            .await;
            let edit = Edit {
                ts: "1820.1",
                outcome: None,
                conversation_url: None,
            };
            let text = "**Answer cancelled**";
            post_ask(
                &install,
                Some(edit),
                "D_TEST",
                "1820.0",
                text,
                &[],
                None,
                None,
                None,
                &[],
            )
            .await
            .unwrap();
        })
        .await;
        let calls = calls.lock().unwrap();
        assert!(calls.iter().any(|(path, _)| path == "/chat.stopStream"));
        let (_, body) = calls
            .iter()
            .find(|(path, _)| path == "/chat.update")
            .unwrap();
        let sent: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        let blocks: Value = serde_json::from_str(&sent["blocks"]).unwrap();
        assert_eq!(blocks[0], plan);
        assert!(blocks[1].to_string().contains("Answer cancelled"));
    }

    #[test]
    fn closing_cards_ends_open_steps_and_leaves_every_other_state() {
        let steps = |kind: &str, statuses: [Value; 6]| {
            let mut steps: Vec<_> = statuses
                .into_iter()
                .map(|status| json!({"type":kind,"title":"Searching","status":status}))
                .collect();
            steps.push(json!({"type":kind,"title":"No state"}));
            steps.push(json!("not a step"));
            steps
        };
        let cards = |title: &str, statuses: [Value; 6], planned: [Value; 6]| {
            let mut cards = steps("task_card", statuses);
            cards.push(json!({"type":"plan","title":title,"tasks":steps("task", planned)}));
            cards.push(json!({"type":"plan","title":title}));
            cards
        };
        let [open, waiting, done, failed, unknown, odd] = [
            json!("in_progress"),
            json!("pending"),
            json!("complete"),
            json!("error"),
            json!("skipped"),
            json!(7),
        ];
        let left = [
            open,
            waiting,
            done.clone(),
            failed.clone(),
            unknown.clone(),
            odd.clone(),
        ];
        let mut closed = cards("Writing the answer", left.clone(), left);
        close_cards(&mut closed, "Answer ready");
        let ended = |failed: Value| {
            let [first, second, third] = [done.clone(), done.clone(), done.clone()];
            [first, second, third, failed, unknown.clone(), odd.clone()]
        };
        let expected = cards("Answer ready", ended(failed), ended(done.clone()));
        assert_eq!(closed, expected);
    }

    /// Only Slack's own mark on a plan step goes. A tool step this app failed says so, in a plan
    /// or in the timeline, and a timeline step can fail without a restart.
    #[test]
    fn closing_a_plan_clears_a_failure_only_slack_marked() {
        let step = |kind: &str, status: &str, output: &str| {
            json!({"type":kind,"title":"Searching","status":status,"output":{"type":"rich_text",
                "elements":[{"type":"rich_text_section","elements":[{"type":"text","text":output}]}]}})
        };
        let plan =
            |title: &str, tasks: [Value; 2]| json!({"type":"plan","title":title,"tasks":tasks});
        let ours = step("task", "error", steps::UNFINISHED);
        let timeline = [
            step("task_card", "error", steps::UNFINISHED),
            step("task_card", "error", "Found 1 result"),
        ];
        let marked = step("task", "error", "Found 1 result");
        let mut cards = [
            plan("Writing the answer · 2 steps", [marked, ours.clone()]),
            timeline[0].clone(),
            timeline[1].clone(),
        ];
        close_cards(&mut cards, "Answer ready");
        let cleared = step("task", "complete", "Found 1 result");
        let [first, second] = timeline;
        assert_eq!(
            cards,
            [plan("Answer ready", [cleared, ours]), first, second]
        );
    }

    /// After a restart nothing here remembers the stream, so only the last edit can close it.
    #[tokio::test]
    async fn a_question_after_a_restart_leaves_no_step_running() {
        use super::super::working_reply_tests::{test_slack_install, with_mock_slack_api};
        let calls: Calls = Arc::default();
        let log = calls.clone();
        let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let fields = url::form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect();
            log.lock().unwrap().push((uri.path().to_owned(), fields));
            async {
                Json(json!({"ok":true,"messages":[{"ts":"1830.1","blocks":[
                    {"type":"plan","title":"Chief is working · 1 step done","tasks":[
                        {"task_id":"c1","title":"Searched","status":"complete"},
                        {"task_id":"c2","title":"Searching","status":"in_progress"}]},
                    {"type":"markdown","text":"Let me check."}]}]}))
            }
        });
        with_mock_slack_api(router, || async {
            let install = test_slack_install();
            let title = "Waiting for your reply";
            stop(&install, "D_TEST", "1830.0", "1830.1", title, "complete").await;
            settle_for_questions(&install, "D_TEST", "1830.0", "1830.1").await;
        })
        .await;
        let calls = calls.lock().unwrap();
        let sent = |path: &str, field: &str| -> Value {
            let (_, fields) = calls.iter().find(|(called, _)| called == path).unwrap();
            serde_json::from_str(&fields[field]).unwrap()
        };
        assert_eq!(
            sent("/chat.stopStream", "chunks"),
            json!([task("Waiting for your reply", "complete")])
        );
        let update = &calls
            .iter()
            .find(|(path, _)| path == "/chat.update")
            .unwrap()
            .1;
        assert_eq!(update["text"], "Waiting for your reply");
        assert_eq!(
            sent("/chat.update", "blocks"),
            json!([{"type":"plan","title":"💬 Waiting for your reply","tasks":[
                {"task_id":"c1","title":"Searched","status":"complete"},
                {"task_id":"c2","title":"Searching","status":"complete"}]}])
        );
    }

    /// The turn's own "Hamster stopped" step is a failure this app sent: when Chief then asks
    /// something it stays one, and only the mark Slack left on a tool step goes.
    #[tokio::test]
    async fn a_question_after_a_refused_failure_keeps_the_stopped_step() {
        use super::super::working_reply_tests::{test_slack_install, with_mock_slack_api};
        let plan = |title: &str, step: &str| {
            json!([{"type":"plan","title":title,"tasks":[
                {"task_id":"c1","title":"Searching","status":step},
                {"task_id":"chief","title":"Hamster stopped","status":"error"}]}])
        };
        let edits: Arc<Mutex<Vec<Value>>> = Arc::default();
        let log = edits.clone();
        let left = plan("Chief is working", "error");
        let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            if uri.path() == "/chat.update" {
                let sent: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
                    .into_owned()
                    .collect();
                let blocks = serde_json::from_str(&sent["blocks"]).unwrap();
                log.lock().unwrap().push(blocks);
            }
            let reply = json!({"ok":true,"messages":[{"ts":"1860.1","blocks":left.clone()}]});
            async move { Json(reply) }
        });
        with_mock_slack_api(router, || async {
            settle_for_questions(&test_slack_install(), "D_TEST", "1860.0", "1860.1").await;
        })
        .await;
        assert_eq!(
            *edits.lock().unwrap(),
            [plan("💬 Waiting for your reply", "complete")]
        );
    }

    #[test]
    fn the_final_edit_keeps_only_the_streamed_cards() {
        let response = json!({"ok":true,"messages":[
            {"ts":"1.0","blocks":[{"type":"task_card","task_id":"other"}]},
            {"ts":"2.0","blocks":[
                {"type":"plan","title":"Chief is working"},
                {"type":"task_card","task_id":"c1"},
                {"type":"markdown","text":"Let me check."},
                {"type":"context_actions"}
            ]}
        ]});
        let kept = card_blocks(&response, "2.0");
        assert_eq!(
            kept,
            [
                json!({"type":"plan","title":"Chief is working"}),
                json!({"type":"task_card","task_id":"c1"})
            ]
        );
        assert!(card_blocks(&json!({"ok":false}), "2.0").is_empty());
    }

    #[test]
    fn a_short_answer_after_one_step_shows_in_the_timeline() {
        let mut draft = Draft::default();
        draft.observe(&json!({"type":"actions.requested","data":{"turnId":"t","stepIndex":0,
            "actions":[{"callId":"c1","toolName":"knowledge_context","input":{"query":"pricing"}}]}}));
        draft.observe(&json!({"type":"action.result","data":{"result":{"callId":"c1","toolName":"knowledge_context","output":{"documents":[{}]}}}}));
        draft.observe(&json!({"type":"message.appended","data":{"turnId":"t","stepIndex":1,"messageDelta":"Pricing is per seat. "}}));
        assert_eq!(
            draft.wanted_mode(Instant::now()),
            None,
            "short text waits for its step to end"
        );
        draft.observe(&json!({"type":"message.completed","data":{"turnId":"t","stepIndex":1,"finishReason":"stop"}}));
        assert_eq!(draft.wanted_mode(Instant::now()), Some(Mode::Timeline));
        draft.mode = Some(Mode::Timeline);
        let chunks = draft.chunks();
        assert_eq!(chunks[0]["title"], "Searched project knowledge: pricing");
        assert_eq!(chunks[1]["text"], "Pricing is per seat.");
        let closing = draft.closing().unwrap();
        assert_eq!(closing.mode, Mode::Timeline);
        assert!(closing.open.is_empty());
    }

    #[test]
    fn no_quote_indent_in_the_draft_or_final_answer() {
        let mut draft = Draft::default();
        let mut visible = String::new();
        for delta in [
            "Mia said\n >",
            " > Ready.\n&gt;",
            " Next step ",
            "is 5 > 2. ",
        ] {
            draft.observe(&json!({"type":"message.appended","data":{"messageDelta":delta}}));
            if delta.ends_with("2. ") {
                draft.observe(&json!({"type":"message.completed","data":{"finishReason":"stop"}}));
            }
            for chunk in draft.chunks() {
                if let Some(text) = chunk["text"].as_str() {
                    visible.push_str(text);
                }
            }
        }
        assert_eq!(visible, "Mia said\nReady.\nNext step is 5 > 2.");
        let (finished, _) = parts(&draft.text, "https://example.org");
        assert_eq!(visible, finished.trim_end());
        let example = "```sh\n> output.txt\n```\n> Saved.";
        assert_eq!(unindented(example), "```sh\n> output.txt\n```\nSaved.");
    }

    #[test]
    fn long_unicode_reply_retains_every_word_and_fits_slack() {
        let answer = "🚀 ready ".repeat(api::MARKDOWN_TEXT_MAX / 3);
        let (first, overflow) = parts(&answer, "https://example.org");
        assert_eq!(format!("{first}{}", overflow.concat()), answer);
        assert!(
            std::iter::once(&first)
                .chain(&overflow)
                .all(|part| adam_channel_slack::limits::js_length(part) <= EDIT_TEXT_MAX)
        );
    }

    #[test]
    #[ignore = "requires TEST_DATABASE_URL; local Slack and harness HTTP fixtures"]
    fn postgres_slack_live_answer() -> anyhow::Result<()> {
        on_large_stack(|| async {
            let calls = Calls::default();
            let router = recorder(&calls);
            with_linked_member("slack_live_answer", router, move |member| {
                exercise(member, calls)
            })
            .await
        })
    }

    type Calls = Arc<Mutex<Vec<(String, std::collections::HashMap<String, String>)>>>;

    /// A local Slack that accepts every call and records it.
    fn recorder(calls: &Calls) -> Router {
        let log = calls.clone();
        Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let log = log.clone();
            async move {
                let fields: std::collections::HashMap<String, String> =
                    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&body) {
                        map.into_iter()
                            .map(|(k, v)| {
                                let s = match v {
                                    Value::String(s) => s,
                                    other => other.to_string(),
                                };
                                (k, s)
                            })
                            .collect()
                    } else {
                        url::form_urlencoded::parse(body.as_bytes())
                            .into_owned()
                            .collect()
                    };
                let thread = fields.get("thread_ts").cloned();
                if uri.path() == "/conversations.info" {
                    return Json(json!({"ok":true,"channel":{"id":"C_TEST","is_channel":true}}));
                }
                log.lock().unwrap().push((uri.path().to_owned(), fields));
                Json(json!({"ok":true,"channel":"D_TEST","ts":"1700.2","messages":[],"message":{"thread_ts":thread}}))
            }
        })
    }

    /// The model's last read can hold both a step's failure and the end of the turn. Slack hears of
    /// the failure once, in the closing call.
    #[test]
    #[ignore = "requires TEST_DATABASE_URL; local Slack and harness HTTP fixtures"]
    fn postgres_a_step_that_fails_as_the_turn_ends_says_so() -> anyhow::Result<()> {
        on_large_stack(|| async {
            let calls = Calls::default();
            let router = recorder(&calls);
            with_linked_member("slack_last_read_failure", router, move |member| {
                fail_in_the_last_read(member, calls)
            })
            .await
        })
    }

    async fn fail_in_the_last_read(member: Member, calls: Calls) -> anyhow::Result<()> {
        let (state, pool, harness) = (member.state, &member.pool, member.harness);
        harness.scripted.store(true, Ordering::SeqCst);
        sqlx::query("UPDATE chat_installs SET app_version=$2 WHERE id=$1")
            .bind(member.install)
            .bind(MANIFEST_VERSION_STREAMS)
            .execute(pool)
            .await?;
        let envelope = json!({"type":"event_callback","event_id":"a","team_id":"T_TEST","event":{
            "type":"message","channel_type":"im","channel":"D_TEST","user":"U_MEMBER",
            "text":"What changed?","ts":"1700.1","thread_ts":"1700.1"}});
        sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,'a',$2)")
            .bind(member.install)
            .bind(envelope)
            .execute(pool)
            .await?;
        first_time(pool, member.install, "U_MEMBER").await?;
        process_event(&state, claim_event(pool).await?.unwrap()).await?;
        let session: String =
            sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations")
                .fetch_one(pool)
                .await?;
        let sent = |method: &str, words: &str| {
            let calls = calls.lock().unwrap();
            calls
                .iter()
                .any(|(called, fields)| called == method && fields["chunks"].contains(words))
        };
        let emit = async {
            while harness.live_reads.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            harness.emit_together(&session, [asked("c1", "recent"), asked("c2", "shipped")]);
            while !sent("/chat.startStream", "shipped") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            harness.emit(&session, found("c1"));
            while !sent("/chat.appendStream", "Found 1 result") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            harness.emit_together(
                &session,
                [
                    refused("c2"),
                    json!({"type":"message.completed","data":{"message":"One change shipped."}}),
                    json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
                ],
            );
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            let (followed, ()) = tokio::join!(next_answer(&state), emit);
            assert!(followed.unwrap());
        })
        .await?;
        assert!(next_answer(&state).await?);
        let calls = calls.lock().unwrap();
        let heard: Vec<Value> = calls
            .iter()
            .filter(|(method, _)| method.ends_with("Stream"))
            .flat_map(|(method, fields)| {
                let chunks: Vec<Value> = serde_json::from_str(&fields["chunks"]).unwrap();
                chunks.into_iter().map(move |chunk| (method, chunk))
            })
            .filter(|(_, chunk)| chunk["id"] == "c2")
            .map(|(method, chunk)| json!([method, chunk["status"], chunk["output"]]))
            .collect();
        assert_eq!(
            heard,
            [
                json!(["/chat.startStream", "in_progress", null]),
                json!(["/chat.stopStream", "complete", "Didn't finish this step"]),
            ]
        );
        Ok(())
    }

    async fn exercise(member: Member, calls: Calls) -> anyhow::Result<()> {
        let state = member.state;
        let pool = &state.pool;
        let harness = member.harness;
        harness.scripted.store(true, Ordering::SeqCst);
        sqlx::query("UPDATE chat_installs SET app_version=$2 WHERE id=$1")
            .bind(member.install)
            .bind(MANIFEST_VERSION_STREAMS)
            .execute(pool)
            .await?;
        for (id, thread) in [("a", "1700.1"), ("b", "1700.1"), ("c", "1701.1")] {
            let envelope = json!({"type":"event_callback","event_id":id,"team_id":"T_TEST","event":{
                "type":"message","channel_type":"im","channel":"D_TEST","user":"U_MEMBER","text":"What changed?", "ts":thread,"thread_ts":thread
            }});
            sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,$2,$3)")
                .bind(member.install)
                .bind(id)
                .bind(envelope)
                .execute(pool)
                .await?;
        }
        let a = claim_event(pool).await?.unwrap();
        assert_eq!(a.get::<String, _>("event_id"), "a");
        let c = claim_event(pool).await?.unwrap();
        assert_eq!(c.get::<String, _>("event_id"), "c");
        assert!(claim_event(pool).await?.is_none());
        // This member has seen the one-time welcome, which is independent of answers.
        assert!(first_time(pool, member.install, "U_MEMBER").await?);
        let old_message = a.get::<Value, _>("envelope");
        process_event(&state, a).await?;
        let session: String = sqlx::query_scalar("SELECT c.harness_session_id FROM agent_conversations c JOIN chat_asks a ON a.invocation_id=c.id WHERE a.last_event_id='a' AND a.slack_stream_ts IS NULL")
                    .fetch_one(pool).await?;
        let install = install(&state, member.install).await?.unwrap();
        for (actor, ts) in [("U_MEMBER", "1700.0"), ("U_OTHER", "1700.2")] {
            let stop = json!({"event":{"type":"agent_session_stopped","channel":"D_TEST","thread_ts":"1700.1","user":actor,"streaming_message_ts":[ts]}});
            assert_eq!(
                event(&state, &install, &stop).await?,
                Some(EventOutcome::Ignored)
            );
        }
        let emit = async {
            while harness.live_reads.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            // A short note before a tool call never streams; the answer does.
            for event in [
                json!({"type":"message.appended","data":{"turnId":"t","stepIndex":0,"messageDelta":"Let me check. "}}),
                json!({"type":"actions.requested","data":{"turnId":"t","stepIndex":0,
                    "actions":[{"callId":"c1","toolName":"search","input":{"query":"changes"}}]}}),
            ] {
                harness.emit(&session, event);
            }
            // The thinking status names the running step before any answer streams.
            while !calls.lock().unwrap().iter().any(|(method, fields)| {
                method == "/assistant.threads.setStatus"
                    && fields["status"] == "is searching your team's records…"
            }) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            for event in [
                json!({"type":"action.result","data":{"turnId":"t","stepIndex":0,
                    "result":{"callId":"c1","toolName":"search","output":{"results":[{},{}]}}}}),
                json!({"type":"message.appended","data":{"turnId":"t","stepIndex":1,
                    "messageDelta":format!("Two changes {}", "shipped this week. ".repeat(30))}}),
            ] {
                harness.emit(&session, event);
            }
            while !calls.lock().unwrap().iter().any(|(method, fields)| {
                method == "/chat.startStream" && fields["chunks"].contains("Two changes")
            }) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            // Each later piece goes to Slack as it arrives, not on a timer.
            let emitted = Instant::now();
            harness.emit(
                &session,
                json!({"type":"message.appended","data":{"turnId":"t","stepIndex":1,"messageDelta":"Both are live. "}}),
            );
            while !calls.lock().unwrap().iter().any(|(method, fields)| {
                method == "/chat.appendStream" && fields["chunks"].contains("Both are live.")
            }) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(
                emitted.elapsed() < Duration::from_millis(250),
                "a piece reaches Slack as it arrives: {:?}",
                emitted.elapsed()
            );
            harness.emit(
                &session,
                json!({"type":"message.completed","data":{"message":"Two changes shipped."}}),
            );
            harness.emit(
                &session,
                json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
            );
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            let (followed, ()) = tokio::join!(next_answer(&state), emit);
            assert!(followed.unwrap());
        })
        .await?;
        assert!(next_answer(&state).await?);
        {
            let calls = calls.lock().unwrap();
            let methods = calls
                .iter()
                .filter_map(|(method, _)| method.starts_with("/chat.").then_some(method.as_str()))
                .collect::<Vec<_>>();
            assert_eq!(
                methods,
                [
                    "/chat.startStream",
                    "/chat.appendStream",
                    "/chat.stopStream",
                    "/chat.update"
                ]
            );
            let started = &calls
                .iter()
                .find(|(method, _)| method == "/chat.startStream")
                .unwrap()
                .1;
            assert_eq!(started["task_display_mode"], "timeline");
            assert!(started["chunks"].contains("Searched your team's records: changes"));
            assert!(started["chunks"].contains("Found 2 results"));
            assert!(!started["chunks"].contains("Let me check"));
            assert!(
                calls
                    .iter()
                    .any(|(method, fields)| method == "/assistant.threads.setStatus"
                        && fields["status"] == "is searching your team's records…")
            );
            assert!(calls.iter().any(|(method, fields)| method == "/chat.update"
                && fields["ts"] == "1700.2"
                && fields.values().any(|v| v.contains("Two changes shipped."))));
        }
        harness.run_until_cancelled.store(true, Ordering::SeqCst);
        process_event(&state, c).await?;
        // The reply starts once Chief shows a step; this turn's has.
        sqlx::query("UPDATE chat_asks SET slack_stream_ts='1700.2',slack_stream_attached=true WHERE last_event_id='c'")
            .execute(pool)
            .await?;
        let stop = json!({"event":{"type":"agent_session_stopped","channel":"D_TEST","thread_ts":"1701.1","user":"U_MEMBER","streaming_message_ts":["1700.2"]}});
        assert_eq!(
            event(&state, &install, &stop).await?,
            Some(EventOutcome::Done)
        );
        assert!(next_answer(&state).await?);
        assert!(
            calls
                .lock()
                .unwrap()
                .iter()
                .any(|(method, fields)| method == "/chat.update"
                    && fields["text"].starts_with("Stopped by you\n")
                    && fields["blocks"].contains("■ Stopped by you")
                    && !fields["blocks"].contains("Answer incomplete"))
        );
        assert_eq!(
            event(&state, &install, &stop).await?,
            Some(EventOutcome::Ignored)
        );
        {
            let mut log = calls.lock().unwrap();
            assert!(log.iter().any(|(m, f)| m == "/chat.stopStream"
                && f["session_status"] == "active"
                && f["chunks"].contains("■ Stopped by you")
                && !f["chunks"].contains("error")));
            log.clear();
        }
        check_stale_stop_after_restart(&state, &install, &calls).await?;
        check_terminal_edits(&state, &install, &calls).await?;
        check_channel_stream(&state, &install, member.link, &calls).await?;
        check_older_app(&state, install, &old_message, &calls).await?;
        harness.run_until_cancelled.store(false, Ordering::SeqCst);
        check_warmup(&state, member.project, member.install).await?;
        check_startup_retries(&state, member.project, &calls).await
    }

    /// A Stop left on a finished reply, clicked after Studio restarted, is ignored without a word
    /// to Slack: the click reads only the stored turn, which is no longer working.
    async fn check_stale_stop_after_restart(
        state: &AppState,
        install: &Install,
        calls: &Calls,
    ) -> anyhow::Result<()> {
        STOP_BUTTONS.lock().unwrap().clear();
        STREAM_STATE.lock().unwrap().clear();
        let click = json!({
            "type":"block_actions","user":{"id":"U_MEMBER"},"team":{"id":"T_TEST"},
            "channel":{"id":"D_TEST"},"message":{"ts":"1700.2"},"actions":[{
                "type":"button","action_id":crate::chat::slack::STOP_ANSWER_ACTION_ID,
                "text":{"type":"plain_text","text":"Stop"},"value":"1701.1","action_ts":"1702.1"
            }]
        });
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("payload", &click.to_string())
            .finish();
        let (_, envelope) = crate::chat::slack::action(body.as_bytes()).unwrap();
        assert_eq!(
            event(state, install, &envelope).await?,
            Some(EventOutcome::Ignored)
        );
        assert!(calls.lock().unwrap().is_empty());
        Ok(())
    }

    // The workspace is still waking after check_warmup. Each failed start
    // must remove its own draft and leave the recovered answer in place.
    async fn check_startup_retries(
        state: &AppState,
        project: Uuid,
        calls: &Calls,
    ) -> anyhow::Result<()> {
        calls.lock().unwrap().clear();
        for attempt in 1..=2 {
            let event = claim_event(&state.pool).await?.unwrap();
            assert_eq!(event.get::<String, _>("event_id"), "b");
            assert_eq!(event.get::<i64, _>("attempts"), attempt);
            process_event(state, event).await?;
            let queued = sqlx::query(
                "UPDATE chat_events SET next_attempt_at=now() WHERE event_id='b' AND state='queued'",
            )
            .execute(&state.pool)
            .await?;
            assert_eq!(queued.rows_affected(), 1);
        }
        sqlx::query(
            "UPDATE team_workspaces SET phase='active',wake_requested_at=NULL WHERE project_id=$1",
        )
        .bind(project)
        .execute(&state.pool)
        .await?;
        process_event(state, claim_event(&state.pool).await?.unwrap()).await?;
        // A failed start leaves nothing to remove: the reply starts with Chief's first step.
        let log = calls.lock().unwrap();
        assert!(!log.iter().any(|(method, _)| method.starts_with("/chat.")));
        Ok(())
    }

    async fn check_terminal_edits(
        state: &AppState,
        install: &Install,
        calls: &Calls,
    ) -> anyhow::Result<()> {
        let pool = &state.pool;
        // Exercise the terminal writer on a draft that has already displayed words.
        let ask = Ask {
            event_id: "a".into(),
            install: install.id,
            conversation: "D_TEST".into(),
            thread: "1700.1".into(),
            state: "working",
        };
        for timeout in [true, false] {
            sqlx::query("UPDATE chat_asks SET state='working',slack_stream_ts='1700.2',started_at=now()-interval '3 days',next_check_at=now() WHERE last_event_id='a'")
                        .execute(pool).await?;
            if timeout {
                assert!(next_answer(state).await?);
            } else {
                ask.post_once(
                    state,
                    install,
                    "working",
                    "failed",
                    &failed_ask(&json!({"message":"The connection ended."}), false),
                )
                .await?;
            }
            let mut log = calls.lock().unwrap();
            let expected = if timeout {
                "stopped following"
            } else {
                "could not finish"
            };
            assert!(log.iter().any(|(m, f)| m == "/chat.stopStream"
                && f["session_status"] == "active"
                && f["chunks"].contains("error")));
            assert!(log.iter().any(|(m, f)| m == "/chat.update"
                && f["ts"] == "1700.2"
                && f["blocks"].contains(expected)
                && f["text"].starts_with("Answer incomplete\n")
                && f["blocks"].contains("⚠️ Answer incomplete")
                && f["blocks"].contains("Reply in this thread")));
            log.clear();
        }
        sqlx::query(
            "UPDATE chat_asks SET state='working',slack_stream_ts='1700.2' WHERE last_event_id='a'",
        )
        .execute(pool)
        .await?;
        let action = crate::chat::slack::AskActionButton {
            action_id: "open_source",
            label: "Open Source".into(),
            url: "https://example.org/source".into(),
        };
        let media = crate::chat::media::Section {
            text: "View screenshot".into(),
            images: vec![crate::chat::media::Image {
                media_id: None,
                url: "https://example.org/screenshot.png".into(),
                caption: "Checkout".into(),
                slack_file: None,
            }],
            share_prototypes: Vec::new(),
        };
        let long = format!("First part {} last part", "x".repeat(4526));
        assert_eq!(long.len(), 4547);
        let posted_in = ask
            .post_once_with(
                state,
                install,
                "working",
                "answered",
                &long,
                Some(&media),
                Some(&action),
                None,
                None,
            )
            .await?;
        assert_eq!(posted_in.as_deref(), Some("1700.1"));
        // A second claim of the same completed answer (a wake-up re-armed the ask while the
        // first claim worked) posts nothing, and says so, so its reply card stays unposted.
        let calls_before = calls.lock().unwrap().len();
        let again = ask
            .post_once_with(
                state,
                install,
                "working",
                "answered",
                &long,
                Some(&media),
                Some(&action),
                None,
                None,
            )
            .await?;
        assert_eq!(again, None);
        assert_eq!(calls.lock().unwrap().len(), calls_before);
        {
            let mut log = calls.lock().unwrap();
            let first = &log.iter().find(|(m, _)| m == "/chat.update").unwrap().1;
            assert_eq!(first["ts"], "1700.2");
            assert!(
                first["blocks"].contains("First part") && first["blocks"].contains("open_source")
            );
            let blocks: Value = serde_json::from_str(&first["blocks"])?;
            assert_eq!(
                blocks.as_array().unwrap().last().unwrap()["type"],
                "context"
            );
            assert!(
                !blocks[0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("#system&conversation")
            );
            let posts = log
                .iter()
                .filter(|(m, _)| m == "/chat.postMessage")
                .collect::<Vec<_>>();
            assert_eq!(posts.len(), 2);
            assert!(posts.iter().all(|(_, f)| f["thread_ts"] == "1700.1"));
            assert!(posts[0].1.values().any(|v| v.contains("last part")));
            assert!(posts[1].1["blocks"].contains("screenshot.png"));
            log.clear();
        }
        // Short streamed reply with a shared-channel prototype link folds media directly
        // into the single chat.update edit and posts ZERO duplicate follow-up messages.
        sqlx::query(
            "UPDATE chat_asks SET state='working',slack_stream_ts='1700.2' WHERE last_event_id='a'",
        )
        .execute(pool)
        .await?;
        let proto_media = crate::chat::media::Section {
            text: "\n\n**Interactive prototypes**:\n• [Thread page layout](https://example.org/api/v1/media/11111111-1111-1111-1111-111111111111)".into(),
            images: Vec::new(),
            share_prototypes: Vec::new(),
        };
        ask.post_once_with(
            state,
            install,
            "working",
            "answered",
            "Built the thread page layout prototype.",
            Some(&proto_media),
            None,
            None,
            None,
        )
        .await?;
        {
            let mut log = calls.lock().unwrap();
            let update = &log.iter().find(|(m, _)| m == "/chat.update").unwrap().1;
            assert_eq!(update["ts"], "1700.2");
            assert!(
                update["blocks"].contains("Built the thread page layout prototype.")
                    && update["blocks"].contains(
                        "[Thread page layout](https://example.org/api/v1/media/11111111-1111-1111-1111-111111111111)"
                    ),
                "single edited reply must carry both prose and clickable prototype link: {}",
                update["blocks"]
            );
            assert!(
                !log.iter().any(|(m, _)| m == "/chat.postMessage"),
                "must not post a duplicate follow-up message when reply + prototype link fit in one edit"
            );
            log.clear();
        }
        Ok(())
    }

    // A channel reply opens, marks the session processing and closes without its own Stop block.
    async fn check_channel_stream(
        state: &AppState,
        install: &Install,
        link: Uuid,
        calls: &Calls,
    ) -> anyhow::Result<()> {
        calls.lock().unwrap().clear();
        let invocation: Uuid = sqlx::query_scalar(
            "UPDATE chat_asks SET state='working',slack_stream_ts=NULL,slack_stream_attached=false
             WHERE last_event_id='a' RETURNING invocation_id",
        )
        .fetch_one(&state.pool)
        .await?;
        let ask = Ask {
            event_id: "a".into(),
            install: install.id,
            conversation: "C_TEST".into(),
            thread: "1700.1".into(),
            state: "working",
        };
        let mut draft = Draft::new(state.config.origin(), Uuid::nil());
        let statuses = feed::Statuses::new(install, &ask);
        let ts = start(
            state,
            install,
            &ask,
            "a",
            invocation,
            link,
            &mut draft,
            Mode::Plan,
            &statuses,
        )
        .await?
        .expect("channel stream opens");
        statuses.finish().await;
        stop(install, "C_TEST", "1700.1", &ts, "Answer ready", "complete").await;
        sqlx::query("UPDATE chat_asks SET state='answered' WHERE last_event_id='a'")
            .execute(&state.pool)
            .await?;
        let mut log = calls.lock().unwrap();
        let methods = log.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>();
        assert_eq!(
            methods,
            [
                "/chat.startStream",
                "/agents.sessions.setStatus",
                "/chat.stopStream",
                "/assistant.threads.setStatus",
            ]
        );
        assert_eq!(log[0].1["recipient_user_id"], "U_MEMBER");
        assert_eq!(log[1].1["status"], "processing");
        assert_eq!(log[2].1["session_status"], "active");
        assert!(!log[2].1["chunks"].contains("blocks"));
        log.clear();
        Ok(())
    }

    async fn check_warmup(state: &AppState, project: Uuid, install: Uuid) -> anyhow::Result<()> {
        let pool = &state.pool;
        sqlx::query("UPDATE team_workspaces SET phase='suspended',wake_requested_at=NULL WHERE project_id=$1")
                    .bind(project).execute(pool).await?;
        warm_member(state, install, "U_OTHER").await?;
        let wake = || {
            sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
                "SELECT wake_requested_at FROM team_workspaces WHERE project_id=$1",
            )
            .bind(project)
            .fetch_one(pool)
        };
        assert!(wake().await?.is_none());
        warm_member(state, install, "U_MEMBER").await?;
        let requested = wake().await?.expect("resume a sleeping Chief workspace");
        warm_member(state, install, "U_MEMBER").await?;
        assert_eq!(wake().await?, Some(requested));
        Ok(())
    }

    async fn check_older_app(
        state: &AppState,
        install: Install,
        old_message: &Value,
        calls: &Calls,
    ) -> anyhow::Result<()> {
        let mut older = install;
        older.app_version = MANIFEST_VERSION_STREAMS - 1;
        assert!(read_message(&older, old_message).is_some());
        assert!(
            audience(state, &older, "D_TEST", Uuid::nil())
                .await?
                .is_none()
        );
        post_ask(
            &older,
            None,
            "D_TEST",
            "1700.1",
            "Ordinary reply",
            &[],
            None,
            None,
            None,
            &[],
        )
        .await?;
        let log = calls.lock().unwrap();
        assert!(
            log.iter()
                .all(|(m, _)| !m.contains("Stream") && !m.contains("setStatus"))
        );
        assert!(
            log.iter().any(|(m, f)| m == "/chat.postMessage"
                && f.values().any(|v| v.contains("Ordinary reply")))
        );
        Ok(())
    }
}
