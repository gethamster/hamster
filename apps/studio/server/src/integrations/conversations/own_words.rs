//! What a conversation shows of a message sent from Slack: the words its sender wrote.
//!
//! Chief's copy of such a message also holds what Studio put around the words: the messages
//! before it, attached files, the card it answers and how to read them. The stored request and
//! the stored events keep that copy, because a session that ended goes on from it
//! (`transcripts::seed`). Everything that shows a conversation, to a person or to their agent,
//! goes through [`Shown`] instead: the page, its live updates and a read over MCP. A message
//! typed in Hamster is shown as it is, whatever it holds.
use super::host_context::{self, FENCE_CLOSE, FENCE_OPEN};
use crate::chat::alignment::{CONTEXT_LEAD, without_context_prefix};
use crate::error::AppResult;
use crate::provider_models::fallback::RETRY;
use futures::{Stream, StreamExt};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{io, sync::Arc};
use tokio::sync::Mutex;
use uuid::Uuid;

#[cfg(test)]
mod tests;

/// The key of a Slack message's `chat` record that holds its sender's own words, as
/// `Name: words`. Messages stored before it are cut from their text ([`cut`]).
pub(crate) const WORDS: &str = "words";

/// The key beside [`WORDS`] that holds the names of the files its sender sent with them, never
/// those of files Chief also got from earlier messages.
pub(crate) const FILES: &str = "files";

/// Shown for a Slack message whose words cannot be told apart for certain.
const NOTE: &str = "This message was written in Slack. Open the Slack thread to read it.";

/// The wording Studio put around the words of a message from Slack ([`before`], [`AFTER`]), as a
/// pattern for the database.
pub(super) const WORDING: &str = r#"^(I am [^\n]*thread so far, oldest first|<<<untrusted-data source="(UNTRUSTED RECENT CHANNEL CONTEXT|slack thread)|UNTRUSTED RECENT CHANNEL CONTEXT|Context: the person |([^\n:]+: )?\[Context: Team decision proposal ")|\n\n(Attached Slack text file "|\[Slack attachment notice: |\(Slack split-pane context hint: |Start your answer with "|This message came directly from the member in a Slack)"#;

/// Whether the conversation `$1` holds messages from Slack. The last test finds a message from
/// before `chat` was recorded, by its wording `$2` ([`WORDING`]). Both parts read by index:
/// `chat_ask_origins_pkey`, then `agent_conversations_pkey` and
/// `backend_operations_org_resource_action`, so only this conversation's messages are read.
const HAS_SLACK: &str = "SELECT EXISTS(SELECT 1 FROM chat_ask_origins WHERE agent_conversation_id=$1)
  OR EXISTS(SELECT 1 FROM agent_conversations c
    JOIN backend_operations b ON b.org_id=c.org_id AND b.resource_id=c.id AND b.action='agent_message'
    WHERE c.id=$1 AND (
      (jsonb_typeof(b.request->'chat')='object' AND b.request->'chat'->>'place' IS DISTINCT FROM 'hamster')
      OR ((c.thread_id IS NULL OR c.thread_id=c.org_id)
        AND b.request->>'sourceKind'='external_agent' AND b.request->'chat' IS NULL
        AND b.request->>'text' ~ $2)))";

/// A message Studio sent to Chief, as its request keeps it.
#[derive(sqlx::FromRow)]
struct Sent {
    text: String,
    chat: Option<Value>,
    kind: Option<String>,
    name: Option<String>,
    /// The ids of the pictures and videos Chief got with it.
    media: Option<Value>,
}

struct Row {
    /// As the request keeps it.
    text: String,
    /// As the agent's events keep it.
    stored: String,
    /// What is shown of a message from Slack; `None` for any other message.
    shown: Option<String>,
    /// See [`Sent::media`]. They tell messages of the same words apart, as pictures sent
    /// without a word are.
    media: Vec<String>,
}

/// How a conversation's messages are shown. With no message from Slack in it, as they are.
#[derive(Default)]
pub(crate) struct Shown {
    slack: bool,
    rows: Vec<Row>,
}

/// Whether `text` holds anything Studio may have put around a message's words. Any other text
/// shows as it is, wherever it came from, so a conversation of only such messages needs no
/// [`load`].
pub(super) fn dressed(text: &str) -> bool {
    const AROUND: [&str; 5] = [
        FENCE_OPEN,
        CONTEXT_LEAD,
        "UNTRUSTED RECENT CHANNEL CONTEXT",
        "Context: the person ",
        "thread so far, oldest first",
    ];
    AROUND.iter().chain(&AFTER).any(|mark| text.contains(mark)) || text.lines().any(names_file)
}

/// The message `event` carries, if a person sent it.
fn message_of(event: &Value) -> Option<&str> {
    let data = &event["data"];
    (event["type"] == RECEIVED && data["kind"].is_null())
        .then(|| data["message"].as_str())
        .flatten()
}

/// Whether [`Shown`] can change `event`; see [`dressed`].
pub(super) fn event_dressed(event: &Value) -> bool {
    message_of(event).is_some_and(dressed)
}

/// Whether `chat`, what a message's request says about where it came from, tells of Slack.
pub(crate) fn from_slack(chat: Option<&Value>) -> bool {
    chat.is_some_and(|chat| chat.is_object() && chat["place"] != "hamster")
}

/// What Studio may learn from a person's message that was sent on: their own words. `None` when
/// they cannot be told apart for certain, and for a message that Try again sent once more, whose
/// words were taken when it was first sent.
pub(crate) fn evidence(text: &str, chat: Option<&Value>, operation: &str) -> Option<String> {
    if operation.starts_with(RETRY) {
        return None;
    }
    let Some(chat) = chat.filter(|chat| from_slack(Some(chat))) else {
        return Some(text.to_owned());
    };
    match chat[WORDS].as_str() {
        Some(words) => without_decision(words).filter(|words| !words.ends_with(": ")),
        None => cut(text),
    }
}

/// [`evidence`] of a private message kept before only its words were. Empty when there is none.
pub(crate) fn kept_evidence(text: String, operation: &str) -> String {
    if operation.starts_with(RETRY) {
        String::new()
    } else if dressed(&text) {
        cut(&text).unwrap_or_default()
    } else {
        text
    }
}

pub(crate) async fn load(pool: &PgPool, conversation: Uuid) -> AppResult<Shown> {
    let slack: bool = sqlx::query_scalar(HAS_SLACK)
        .bind(conversation)
        .bind(WORDING)
        .fetch_one(pool)
        .await?;
    if !slack {
        return Ok(Shown::default());
    }
    // Try again sends a message's text once more; the message itself says where it came from.
    let sent: Vec<Sent> = sqlx::query_as("SELECT b.request->>'text' AS text,b.request->'chat' AS chat,b.request->>'sourceKind' AS kind,u.name AS name,b.request->'attachments' AS media FROM agent_conversations c JOIN backend_operations b ON b.org_id=c.org_id AND b.resource_id=c.id AND b.action='agent_message' LEFT JOIN users u ON u.id=b.actor_id WHERE c.id=$1 AND b.request->>'text' IS NOT NULL AND NOT starts_with(b.operation_id,$2)")
        .bind(conversation)
        .bind(RETRY)
        .fetch_all(pool)
        .await?;
    Ok(Shown::of(sent))
}

/// The conversation's live events, each message as [`Shown`] shows it. `events` holds one whole
/// event line at a time (`outbound_connections::redacted_stream`). A message that cannot be
/// looked up ends the stream, and the page opens a new one.
pub(super) fn live<S>(
    events: S,
    pool: PgPool,
    conversation: Uuid,
) -> impl Stream<Item = Result<Vec<u8>, io::Error>> + Send
where
    S: Stream<Item = Result<Vec<u8>, io::Error>> + Send + 'static,
{
    // Kept between messages: a stream that starts at the beginning brings every message.
    let kept = Arc::new(Mutex::new(Shown::default()));
    events.then(move |line| {
        let (pool, kept) = (pool.clone(), kept.clone());
        async move {
            let line = line?;
            if !line
                .windows(RECEIVED.len())
                .any(|at| at == RECEIVED.as_bytes())
            {
                return Ok(line);
            }
            let event: Value = serde_json::from_slice(&line)?;
            if !event_dressed(&event) {
                return Ok(line);
            }
            let mut kept = kept.lock().await;
            if !message_of(&event).is_some_and(|text| kept.knows(text)) {
                *kept = load(&pool, conversation).await.map_err(io::Error::other)?;
            }
            let mut line = serde_json::to_vec(&kept.event(event))?;
            line.push(b'\n');
            Ok(line)
        }
    })
}

const RECEIVED: &str = "message.received";

impl Shown {
    fn of(sent: Vec<Sent>) -> Self {
        Self {
            slack: true,
            rows: sent.into_iter().map(Row::of).collect(),
        }
    }

    /// `text`, a message's text as its request or an event keeps it, as it is shown.
    pub(crate) fn message(&self, text: &str) -> String {
        self.sent(text, None)
    }

    /// [`Self::message`] for the text of a request that keeps the ids `media` with it.
    pub(super) fn sent(&self, text: &str, media: Option<&Value>) -> String {
        if !self.slack {
            return text.to_owned();
        }
        self.known(text, &media_ids(media)).unwrap_or_else(|| {
            let words: Vec<&str> = text.lines().filter(|line| !names_file(line)).collect();
            cut(&words.join("\n")).map_or_else(|| NOTE.to_owned(), stored)
        })
    }

    /// `event` with the message it carries as it is shown.
    pub(crate) fn event(&self, mut event: Value) -> Value {
        let Some(text) = message_of(&event).filter(|_| self.slack) else {
            return event;
        };
        let shown = self.message(text);
        if shown != text {
            // The parts repeat the text, and name the files sent with it.
            if event["data"].get("parts").is_some() {
                event["data"]["parts"] = json!([{"type": "text", "text": shown}]);
            }
            event["data"]["message"] = json!(shown);
        }
        event
    }

    /// `text` as it is shown when it is made of messages on record.
    fn known(&self, text: &str, media: &[String]) -> Option<String> {
        self.whole(text, media).or_else(|| self.joined(text))
    }

    /// Whether `text` needs no newer record to be shown. A picture that is not on record came
    /// with a newer message, whose words may be those of an earlier one.
    fn knows(&self, text: &str) -> bool {
        self.slack
            && media_named(text)
                .iter()
                .all(|id| self.rows.iter().any(|row| row.media.contains(id)))
            && self.known(text, &[]).is_some()
    }

    /// One sent message. Text that came from Slack and was typed too counts as from Slack.
    fn whole(&self, text: &str, media: &[String]) -> Option<String> {
        let same: Vec<&Row> = self
            .rows
            .iter()
            .filter(|row| row.text == text || row.stored == text)
            .collect();
        same.iter()
            .filter(|row| row.shown.is_some())
            .max_by_key(|row| row.fit(media))
            .and_then(|row| row.shown.clone())
            .or_else(|| (!same.is_empty()).then(|| text.to_owned()))
    }

    /// Sent messages the agent took together, each with the lines that name its files. `None`
    /// when a part of `text` is no sent message.
    fn joined(&self, text: &str) -> Option<String> {
        let mut parts: Vec<&str> = Vec::new();
        let (mut slack, mut files) = (false, true);
        let mut media = media_named(text);
        let mut rest = text.trim();
        while !rest.is_empty() {
            let next = self
                .rows
                .iter()
                .filter(|row| opens(rest, row.stored.trim()))
                .max_by_key(|row| {
                    let length = row.stored.trim().len();
                    (length, row.shown.is_some(), row.fit(&media))
                });
            let line = rest.lines().next().unwrap_or_default();
            if let Some(row) = next {
                media.retain(|id| !row.media.contains(id));
                parts.push(row.shown.as_deref().unwrap_or(row.stored.trim()));
                files = row.shown.is_none();
                slack |= !files;
                rest = &rest[row.stored.trim().len()..];
            } else if names_file(line) {
                if files {
                    parts.push(line);
                }
                rest = &rest[line.len()..];
            } else {
                return None;
            }
            rest = rest.trim_start();
        }
        Some(if slack {
            parts.join("\n\n")
        } else {
            text.to_owned()
        })
    }
}

impl Row {
    fn of(sent: Sent) -> Self {
        Self {
            stored: stored(&sent.text),
            shown: sent.words().map(stored),
            media: media_ids(sent.media.as_ref()),
            text: sent.text,
        }
    }

    /// How well the message fits a text that `media` came with: by how many of them, and not at
    /// all when it had one that is missing there.
    fn fit(&self, media: &[String]) -> Option<usize> {
        let all = self.media.iter().all(|id| media.contains(id));
        all.then_some(self.media.len())
    }
}

impl Sent {
    /// What is shown of a message from Slack; `None` for any other message.
    fn words(&self) -> Option<String> {
        let chat = self.chat.as_ref().filter(|chat| chat.is_object());
        let slack = match chat {
            Some(chat) => chat["place"] != "hamster",
            None => self.kind.as_deref() == Some("external_agent"),
        };
        if !slack {
            return None;
        }
        if let Some((chat, words)) = chat.and_then(|chat| Some((chat, chat[WORDS].as_str()?))) {
            // The first messages that kept their words kept the line about a decision with them.
            let words = without_decision(words).unwrap_or_default();
            // A mention without a word leaves only the name.
            let wordless = words.is_empty() || words.ends_with(": ");
            let note = if wordless { NOTE } else { "" };
            let files: String = (chat[FILES].as_array().into_iter().flatten())
                .filter_map(Value::as_str)
                .map(|name| format!("\n[file: {name}]"))
                .collect();
            return Some(format!("{words}{note}{files}"));
        }
        let words = cut(&self.text);
        if words.as_deref() == Some(self.text.trim()) {
            return words;
        }
        // With the speaker recorded, the text names them already.
        let named = chat.is_some_and(|chat| chat["speaker"].is_string());
        let name = host_context::speaker_name(self.name.as_deref().unwrap_or_default());
        Some(match words {
            Some(words) if named || name.is_empty() => words,
            None if name.is_empty() => NOTE.to_owned(),
            words => {
                let words = words.unwrap_or_else(|| NOTE.to_owned());
                let lead = format!("{name}: ");
                if words.starts_with(&lead) {
                    words
                } else {
                    format!("{lead}{words}")
                }
            }
        })
    }
}

/// Whether `line` names a file sent with a message: a picture or video of the project
/// (`media::agent_parts`), or any file as the agent's events name it.
fn names_file(line: &str) -> bool {
    line.ends_with(']')
        && ["[media ", "[file: ", "[image: "]
            .iter()
            .any(|lead| line.starts_with(lead))
}

/// The ids in `media`, the pictures and videos a request keeps with its text.
fn media_ids(media: Option<&Value>) -> Vec<String> {
    let ids = media.and_then(Value::as_array).into_iter().flatten();
    ids.filter_map(Value::as_str).map(str::to_owned).collect()
}

/// The ids of the pictures and videos that `text`, a message as the agent's events keep it,
/// names (`media::agent_parts`).
fn media_named(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.strip_prefix("[media ")?.split_once(": "))
        .map(|(id, _)| id.to_owned())
        .collect()
}

/// Whether `text` begins with the whole message `sent`.
fn opens(text: &str, sent: &str) -> bool {
    !sent.is_empty()
        && text
            .strip_prefix(sent)
            .is_some_and(|after| after.is_empty() || after.starts_with('\n'))
}

/// `text` as the agent's events keep it: redacted, and storable (`transcripts`).
fn stored(text: impl Into<String>) -> String {
    match crate::intelligence::outbound_connections::redact_event(Value::String(text.into())) {
        Value::String(text) => text.replace('\0', "\u{FFFD}"),
        other => other.to_string(),
    }
}

/// What Studio wrote after the words of a message from Slack: its files, the channel open beside
/// the chat and, until 18 December, how to answer.
const AFTER: [&str; 5] = [
    "\n\nAttached Slack text file \"",
    "\n\n[Slack attachment notice: ",
    "\n\n(Slack split-pane context hint: ",
    "\n\nStart your answer with \"",
    "\n\nThis message came directly from the member in a Slack direct message via the ",
];

/// The beginning of the words of a message from Slack that may hold [`WORDING`], as a list shows it:
/// of the `words` it keeps, or else of those in its `text`. `None` when they cannot be told apart
/// for certain.
pub(super) fn first_words(text: &str, words: Option<&str>) -> Option<String> {
    words
        .map_or_else(|| cut(text), without_decision)
        .map(|words| words.chars().take(300).collect())
}

/// The sender's words in the text of a stored message from Slack, in every wording Studio has
/// stored: what it wrote before and after them is cut. `None` when that is not certain. A new
/// message keeps its words ([`WORDS`]) and is never cut.
fn cut(text: &str) -> Option<String> {
    let mut rest = text;
    while let Some(after) = before(rest) {
        rest = after?;
    }
    let words = if is_story(rest.trim_start()) {
        last_of_story(rest.trim_start())?
    } else {
        let end = AFTER.iter().filter_map(|note| rest.find(note)).min();
        &rest[..end.unwrap_or(rest.len())]
    };
    let words = without_decision(words.trim())?;
    let certain = !words.is_empty() && !words.contains(FENCE_OPEN) && !words.contains(FENCE_CLOSE);
    certain.then_some(words)
}

/// `words`, with or without `Name: ` before them, without the line about the decision whose card
/// they were written under. It stood between the name and the words. `None` when its end is not
/// certain.
fn without_decision(words: &str) -> Option<String> {
    let name = words
        .split_once(": ")
        .filter(|(_, said)| said.starts_with(CONTEXT_LEAD))
        .map_or(0, |(name, _)| name.len() + ": ".len());
    let (name, said) = words.split_at(name);
    if !said.starts_with(CONTEXT_LEAD) {
        return Some(words.to_owned());
    }
    let own = without_context_prefix(said)?;
    // In the thread so far, a message's lines were joined by ` / `.
    let own = own.strip_prefix("/ ").unwrap_or(own);
    (!own.is_empty()).then(|| format!("{name}{own}"))
}

/// What follows the first thing Studio wrote before the words: earlier messages of the channel or
/// the thread, or the card the sender answers. `None` when `text` begins with no such thing,
/// `Some(None)` when its end is not certain.
fn before(text: &str) -> Option<Option<&str>> {
    let text = text.trim_start();
    if text.starts_with("Context: the person ") {
        return Some(after_card(text));
    }
    // Until 18 December a line about the channel's messages came before them.
    let told = text.starts_with("UNTRUSTED RECENT CHANNEL CONTEXT");
    let data = match text.split_once('\n') {
        Some((_, data)) if told => data,
        _ => text,
    };
    let earlier = [crate::chat::channel_context::CONTEXT_LABEL, "slack thread"]
        .iter()
        .any(|label| data.starts_with(&format!("{FENCE_OPEN} source=\"{label}")))
        || (told && data.starts_with(FENCE_OPEN));
    if earlier {
        return Some(data.split_once(FENCE_CLOSE).map(|(_, after)| after));
    }
    told.then_some(None)
}

/// What follows a card and what Studio wrote about it. The card itself is fenced, or, until
/// 4 December, quoted line by line, so only Studio's own line can read as its end.
fn after_card(text: &str) -> Option<&str> {
    let mut fenced = false;
    let mut end = 0;
    for line in text.split_inclusive('\n') {
        end += line.len();
        let line = line.trim_end();
        if fenced || line.starts_with(FENCE_OPEN) {
            fenced = !line.contains(FENCE_CLOSE);
        } else if line == "The person's reply:" || line == "The person's message:" {
            return Some(&text[end..]);
        }
    }
    None
}

/// Whether `text` tells the thread so far and marks the sender's message in it, as a reply in a
/// thread did until 18 December.
fn is_story(text: &str) -> bool {
    text.starts_with("I am ")
        && text
            .lines()
            .next()
            .is_some_and(|line| line.contains("The thread so far, oldest first"))
}

/// The sender's message at the end of such a story. Each message is one line in it.
fn last_of_story(text: &str) -> Option<&str> {
    let (_, story) = text.split_once('\n')?;
    let (story, _) = story.split_once("\n\nAnswer my message, the line marked (new).")?;
    let story = match story.strip_suffix(FENCE_CLOSE) {
        Some(story) => story.trim_end(),
        None => story,
    };
    let last = story.lines().next_back()?;
    let (_, words) = last.strip_prefix("(new) ")?.split_once(": ")?;
    Some(words)
}
