//! Chat apps: people ask the team's agent from a chat app (Slack first; Teams, Discord next)
//! and get answers in the same thread (scopes/slack-direct-path-v1.md).
//!
//! Every provider goes through the same stages, which the core runs. A provider supplies only
//! its conventions for each stage, as the `Provider` arms below:
//!
//! 1. **Connect** (`setup`): an organization admin connects the organization's own app, in
//!    one of two ways. Usually Studio makes the app: the admin gives a one-time provider token,
//!    the provider makes the app (`create_app`), the admin allows it on the provider's consent
//!    page, and the provider's redirect carries a code Studio trades for the app's credential
//!    (`exchange`). By hand, the provider says what to paste into it (`setup`), reads the pasted
//!    credentials (`credentials`) and proves them (`check`). Either way the core stores the
//!    credentials in the secret store, keeps one active install per organization and provider,
//!    and on replace keeps the project, links and open asks when the workspace is the same.
//!    Studio keeps a made app current: when this Studio's manifest is newer, the admin gives a
//!    fresh provider token and Studio saves it to the app (`update_app`); permissions it adds
//!    go through the consent page again.
//! 2. **Choose the project** (`setup`): the admin picks the one project asks run in. Nothing is
//!    answered until there is one.
//! 3. **Receive** (`ingress`): a public route per provider and organization. The provider proves
//!    the request came from it (`verify`) and reads it (`inbound`); the core refuses anything
//!    unproven, answers handshakes, and saves each event once by the provider's event id before
//!    it acknowledges, so retries change nothing. The route reads and returns no Studio data.
//! 4. **Link** (`link`): a chat user is nobody in Studio until a member confirms a one-time link,
//!    sent to that chat user privately, while signed in to Studio. Confirming gives the member
//!    an agent connection for the provider on the install's project.
//! 5. **Ask** (`worker`): the provider reads its event into a `Message` (`message`). The core
//!    acts on direct messages, mentions and replies in a thread that holds an ask, and starts or
//!    continues a Discovery ask as the linked member, through the same operations and checks an
//!    MCP client gets. Only the person who started a thread's ask continues it.
//! 6. **Show working** (`worker`): while an ask runs, the thread shows that the agent is on it,
//!    with its latest progress, refreshed until the answer (`show_working`). Where a provider
//!    or conversation cannot show a status, a short text reply says it instead.
//! 7. **Answer** (`worker`): the core reads each open ask and posts its answer, failure or
//!    questions once, in the thread it came from (`post`). A question is answered in Studio,
//!    through an MCP app, or in chat by a reply under it (`prompts`), by the member it asks.
//!    An answer or failure that names threads lists their media (`media`): captions and
//!    Studio links that need sign-in, and in a private conversation with the linked member
//!    also links scoped to that member. No media bytes go to the provider.
//! 8. **Prompt in a direct message** (`prompts`): when an admin turns it on, each item that waits
//!    for a linked member and that a reply can settle goes to their direct conversation with the
//!    app, once; a reply under it or a button on it answers it as them. `/hamster dm off` stops
//!    it, and a member gets at most 20 an hour. An unlinked chat user gets nothing.
//! 9. **Disconnect** (`setup`, `link`): removing the install revokes its secrets, links and the
//!    members' connections; a member revoking their connection ends their link.
//!
//! Ambient (`ambient`): in a channel that is not off or muted, unaddressed messages are buffered
//! and a decision model judges whether a short note would help. Every decision is logged; in an
//! `on` channel the bot posts or reacts, in a `shadow` channel it does not. `channels` holds the
//! per-channel mode and mutes, and `command` the `/hamster` commands that set them.
pub mod addressee;
pub mod alignment;
pub mod ambient;
pub mod app;
pub mod audience;
pub mod card_render;
pub mod channel_context;
pub mod channels;
pub mod command;
pub mod comment_receipt;
pub mod decision_view;
pub mod feedback;
pub mod incident_notice;
pub(crate) mod incident_thread;
pub mod ingress;
pub mod link;
pub mod media;
pub mod mine;
pub mod notice;
pub mod origin_mirror;
pub mod origin_reply;
pub mod origin_switch;
pub mod project_routing;
pub mod prompts;
pub mod setup;
pub mod slack;
#[cfg(test)]
mod slack_qa_tier1;
mod status;
pub mod surface;
pub(crate) mod telemetry_guess;
pub mod thread_card;
pub mod thread_list;
pub mod unfurl;
pub(crate) mod unknown_project;
pub mod update;
pub mod worker;

use crate::{AppState, error::AppResult};
use axum::http::HeaderMap;
use serde_json::Value;
use sqlx::Row;
use studio_core::PRODUCT_NAME;
use uuid::Uuid;

/// The chat providers Studio has an adapter for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Slack,
}

/// Connect: what an admin pasted, as the core stores it.
pub struct Credentials {
    /// What the app posts with (Slack: the bot token).
    pub token: String,
    /// What proves a request came from the provider (Slack: the signing secret), when the
    /// provider uses a shared secret.
    pub verification: Option<String>,
}

/// Connect: who the credentials belong to, as the provider names them.
pub struct Connected {
    pub workspace_id: String,
    /// The workspace's name, for people to recognize it.
    pub workspace_name: String,
    pub app_user_id: String,
}

/// Connect: an app the provider made for the organization, waiting for an admin to allow it.
pub struct Created {
    pub app_id: String,
    pub client_id: String,
    pub client_secret: String,
    /// As in [`Credentials::verification`].
    pub verification: Option<String>,
}

/// Receive: what a verified request carries.
#[derive(Debug, PartialEq)]
pub enum Inbound {
    /// The provider checks the endpoint; the value is the answer it expects.
    Handshake(Value),
    /// One event to save, keyed by the provider's own id.
    Event { event_id: String, envelope: Value },
    /// Anything else; acknowledged, not saved.
    Other,
}

/// Command: one `/hamster` command a chat user ran.
#[derive(Debug, PartialEq)]
pub struct CommandCall {
    /// The provider's id of the person who ran it.
    pub user: String,
    /// The provider's id of the conversation it ran in.
    pub conversation: String,
    /// What follows the command's name.
    pub text: String,
    /// The provider's id of the workspace it ran in, when the request says.
    pub workspace: Option<String>,
    /// Where an answer that takes longer than the provider waits can be sent, when there is one.
    pub later: Option<String>,
}

/// A file shared on a message. The bytes stay with the provider until a later read.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SharedFile {
    /// The provider's file id.
    pub id: String,
    /// The file's name, used as a label until the file is read.
    pub name: String,
}

/// Ask: one message a chat user sent the app.
#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    /// The provider's id of the person who sent it.
    pub user: String,
    /// The provider's id of the conversation (Slack channel or DM).
    pub conversation: String,
    /// The thread it belongs to: the thread it was sent in, or itself for a new message.
    pub thread: String,
    /// Whether it was sent inside an existing thread.
    pub in_thread: bool,
    /// The text, without the mention of the app.
    pub text: String,
    /// A direct conversation between the person and the app.
    pub direct: bool,
    /// A message that mentions the app.
    pub mention: bool,
    /// A message that mentions another person.
    pub mentions_other: bool,
    /// Files shared on the message. Empty when the event named none.
    pub files: Vec<SharedFile>,
}

/// Words that only thank. A reply that is one of them, or only emoji, runs no turn. Agreement
/// words such as "ok" or "yes" are left out: they can answer the agent's last question.
const ACKS: [&str; 7] = [
    "thanks",
    "thank you",
    "thx",
    "ty",
    "ta",
    "cheers",
    "thanks so much",
];

impl Message {
    /// A whole message that is a stop word. From the starter of an ask it ends the app's turns in
    /// the thread until they mention the app again (feature note, section 3.3).
    pub(crate) fn is_stop(&self) -> bool {
        const STOP_WORDS: &[&str] = &[
            "stop",
            "cancel",
            "never mind",
            "nevermind",
            "go away",
            "shut up",
            "be quiet",
            "quiet",
        ];
        let text = self.text.trim().trim_end_matches(['.', '!']).to_lowercase();
        STOP_WORDS.contains(&text.as_str())
    }

    /// Tier 0: a reply that only acknowledges (rule 0.6), or that hands off to another person
    /// without the app (rule 0.7), is kept out of the ask. A mention of the app always runs.
    // ponytail: "no turn" only; the feature's shared history for these replies has no store yet.
    pub(crate) fn runs_no_turn(&self) -> bool {
        // A mention (rule 0.4) and a direct message (rule 0.3) always run.
        if self.mention || self.direct {
            return false;
        }
        if self.mentions_other {
            return true;
        }
        // Slack writes emoji as `:name:`; a token with no letters or digits is emoji, unless it
        // asks something ("?").
        let emoji = |t: &str| {
            (t.len() > 2 && t.starts_with(':') && t.ends_with(':'))
                || !(t.chars().any(char::is_alphanumeric) || t.contains('?'))
        };
        let words: Vec<String> = self
            .text
            .split_whitespace()
            .filter(|t| !emoji(t))
            .map(|t| {
                t.trim_matches(|c: char| !c.is_alphanumeric())
                    .to_lowercase()
            })
            .collect();
        !self.text.trim().is_empty()
            && words.len() <= 3
            && (words.is_empty() || ACKS.contains(&words.join(" ").as_str()))
    }
}

/// The name people call the app by when they do not mention it ("Hamster, …").
pub(crate) const APP_WORD: &str = "hamster";

/// How a message that does not mention the app uses its name.
#[derive(Debug, PartialEq)]
pub(crate) enum Named {
    /// It speaks to the app: the text after the name, to answer as if it were a mention.
    Clear(String),
    /// It may speak to the app. The sender gets a private question, never an answer.
    Unsure,
    No,
}

/// Whether `text` speaks to the app by name. `label` is the instance's own word in the app's
/// name ("Hamster foundry"), skipped after the name. Clear: the message starts with the name
/// (after an optional greeting) and the name is followed by punctuation or the rest is a
/// question. Unsure: it starts with the name otherwise, or names the app anywhere in a question.
// ponytail: one fixed word plus the instance label; read the app's display name from the
// provider if teams rename it.
pub(crate) fn named(text: &str, label: &str) -> Named {
    const GREETINGS: [&str; 6] = ["hey", "hi", "hello", "yo", "ok", "okay"];
    let bare = |w: &str| {
        w.trim_start_matches('@')
            .trim_end_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase()
    };
    let words: Vec<&str> = text.split_whitespace().collect();
    let start = usize::from(
        words
            .first()
            .is_some_and(|w| GREETINGS.contains(&bare(w).as_str())),
    );
    let Some(first) = words.get(start).filter(|w| bare(w) == APP_WORD) else {
        let asks = text.contains('?');
        return if asks && words.iter().any(|w| bare(w) == APP_WORD) {
            Named::Unsure
        } else {
            Named::No
        };
    };
    let mut next = start + 1;
    let mut punctuated = first.ends_with([',', ':', '!', '?', '.']);
    if !punctuated
        && words
            .get(next)
            .is_some_and(|w| bare(w) == label.to_lowercase())
    {
        punctuated = words[next].ends_with([',', ':', '!', '?', '.']);
        next += 1;
    }
    let rest = words[next..].join(" ");
    if punctuated || rest.trim_end().ends_with('?') {
        Named::Clear(rest)
    } else {
        Named::Unsure
    }
}

/// A button under a private note.
pub(crate) enum Button<'a> {
    /// Opens `url` (for a one-time link, so the link never shows as text).
    Link { label: &'a str, url: &'a str },
    /// Sends `value` back as a click from the person it was shown to.
    Action { label: &'a str, value: &'a str },
}

impl Provider {
    pub const ALL: [Provider; 1] = [Provider::Slack];

    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Slack => "slack",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == name)
    }

    /// The name people see, in messages and on the member's agent connection.
    pub fn label(self) -> &'static str {
        match self {
            Provider::Slack => "Slack",
        }
    }

    fn setup(self, app: &AppAddress) -> Value {
        match self {
            Provider::Slack => slack::setup(app),
        }
    }

    async fn create_app(self, config_token: &str, app: &AppAddress) -> AppResult<Created> {
        match self {
            Provider::Slack => slack::create_app(config_token, app).await,
        }
    }

    /// Removes an app `create_app` made, when the rest of the setup failed. Best effort.
    async fn delete_app(self, config_token: &str, app_id: &str) {
        match self {
            Provider::Slack => slack::delete_app(config_token, app_id).await,
        }
    }

    /// The version of the app manifest this Studio makes; an older made app is offered the update.
    pub fn app_version(self) -> i64 {
        match self {
            Provider::Slack => slack::MANIFEST_VERSION,
        }
    }

    /// Saves the current manifest to a made app. Returns whether it added permissions.
    async fn update_app(
        self,
        config_token: &str,
        app_id: &str,
        app: &AppAddress,
    ) -> AppResult<bool> {
        match self {
            Provider::Slack => slack::update_app(config_token, app_id, app).await,
        }
    }

    /// The consent page for a made app's current permissions.
    fn authorize_url(self, client_id: &str) -> String {
        match self {
            Provider::Slack => slack::authorize_url(client_id),
        }
    }

    async fn exchange(
        self,
        client_id: &str,
        client_secret: &str,
        code: &str,
        redirect_url: &str,
    ) -> AppResult<(Credentials, Connected)> {
        match self {
            Provider::Slack => slack::exchange(client_id, client_secret, code, redirect_url).await,
        }
    }

    /// Where the admin confirms the app's request URL, when the provider needs that by hand.
    fn verify_url(self, workspace_id: &str, app_id: &str) -> Option<String> {
        match self {
            Provider::Slack => Some(slack::verify_url(workspace_id, app_id)),
        }
    }

    /// Where an admin installs the app in the provider again, to get a new token. An app the
    /// admin made by hand (no `app_id`) gets the provider's list of apps.
    fn reinstall_url(self, app_id: Option<&str>) -> String {
        match self {
            Provider::Slack => slack::reinstall_url(app_id),
        }
    }

    fn credentials(self, input: &Value) -> AppResult<Credentials> {
        match self {
            Provider::Slack => slack::credentials(input),
        }
    }

    async fn check(self, credentials: &Credentials) -> AppResult<Connected> {
        match self {
            Provider::Slack => slack::check(credentials).await,
        }
    }

    fn verify(self, verification: Option<&str>, headers: &HeaderMap, body: &[u8]) -> bool {
        match self {
            Provider::Slack => slack::verify(verification, headers, body),
        }
    }

    fn inbound(self, body: &[u8]) -> Option<Inbound> {
        match self {
            Provider::Slack => slack::inbound(body),
        }
    }

    /// Prompt: a button click in a verified request, as (its own id, the saved envelope).
    fn action(self, body: &[u8]) -> Option<(String, Value)> {
        match self {
            Provider::Slack => slack::action(body),
        }
    }

    /// Prompt: posts to `user` in their direct conversation with the app (under `thread` when
    /// given): `section` above a button for each of `options` when given, and `text` (the full
    /// prompt, options numbered) where buttons do not show. Returns the conversation and the
    /// message's id there.
    #[allow(clippy::too_many_arguments)]
    async fn post_prompt(
        self,
        install: &Install,
        user: &str,
        thread: Option<&str>,
        text: &str,
        section: &str,
        prompt: Uuid,
        options: &[Value],
        card: Option<(&Value, &str)>,
    ) -> AppResult<(String, String)> {
        match self {
            Provider::Slack => {
                // A card (with its link) when there is one and Slack can show it.
                let blocks = card
                    .map(|(card, link)| slack::prompt_card_blocks(card, prompt, options, link))
                    .filter(|blocks| !blocks.is_empty())
                    .unwrap_or_else(|| slack::prompt_blocks(section, prompt, options));
                slack::api::post_blocks(&install.token, user, thread, text, blocks).await
            }
        }
    }

    /// Summary: posts `text` in `channel` (a user id opens the app's DM with them), under `thread`
    /// when given, with a link `button` (label, URL) and a "Show them here" `show` value when given. Returns the conversation and the message's id there.
    async fn post_note(
        self,
        install: &Install,
        channel: &str,
        thread: Option<&str>,
        text: &str,
        button: Option<(&str, &str)>,
        show: Option<&str>,
    ) -> AppResult<(String, String)> {
        match self {
            Provider::Slack => {
                let blocks = slack::note_blocks(text, button, show);
                let notice = note_notice(text);
                slack::api::post_blocks(&install.token, channel, thread, &notice, blocks).await
            }
        }
    }

    /// Summary: replaces the note at `ts`. `false` when it can no longer be edited.
    async fn update_note(
        self,
        install: &Install,
        conversation: &str,
        ts: &str,
        text: &str,
        button: Option<(&str, &str)>,
        show: Option<&str>,
    ) -> AppResult<bool> {
        match self {
            Provider::Slack => {
                let blocks = slack::note_blocks(text, button, show);
                let notice = note_notice(text);
                slack::api::update_blocks(&install.token, conversation, ts, &notice, blocks).await
            }
        }
    }

    /// Summary: removes the app's own message at `ts`.
    async fn delete_message(
        self,
        install: &Install,
        conversation: &str,
        ts: &str,
    ) -> AppResult<()> {
        match self {
            Provider::Slack => slack::api::call(
                &install.token,
                "chat.delete",
                serde_json::json!({"channel": conversation, "ts": ts}),
            )
            .await
            .map(drop),
        }
    }

    /// Prompt: replaces the prompt's message at `ts` with a transient progress state (buttons
    /// removed) while Hamster records the answer or wakes Chief's workspace.
    async fn show_progress(
        self,
        install: &Install,
        conversation: &str,
        ts: &str,
        question: &str,
        detail: &Value,
        progress: slack::PromptProgress<'_>,
    ) -> AppResult<()> {
        match self {
            Provider::Slack => {
                let (text, blocks) = slack::progress_blocks(question, detail, progress);
                slack::api::update_blocks(&install.token, conversation, ts, &text, blocks)
                    .await
                    .map(drop)
            }
        }
    }

    /// Prompt: restores a prompt's interactive buttons after a click did not settle it (e.g.
    /// refusal or exhausted retries).
    #[allow(clippy::too_many_arguments)]
    async fn restore_prompt(
        self,
        install: &Install,
        conversation: &str,
        ts: &str,
        text: &str,
        section: &str,
        prompt: Uuid,
        options: &[Value],
        card: Option<(&Value, &str)>,
    ) -> AppResult<bool> {
        match self {
            Provider::Slack => {
                let blocks = card
                    .map(|(card, link)| slack::prompt_card_blocks(card, prompt, options, link))
                    .filter(|blocks| !blocks.is_empty())
                    .unwrap_or_else(|| slack::prompt_blocks(section, prompt, options));
                slack::api::update_blocks(&install.token, conversation, ts, text, blocks).await
            }
        }
    }

    /// Note: replaces a note's action button with a transient progress line (e.g. "Asking
    /// Hamster…").
    async fn show_note_progress(
        self,
        install: &Install,
        conversation: &str,
        ts: &str,
        text: &str,
        status: &str,
    ) -> AppResult<()> {
        match self {
            Provider::Slack => {
                let blocks = slack::note_progress_blocks(text, status);
                slack::api::update_blocks(&install.token, conversation, ts, text, blocks)
                    .await
                    .map(drop)
            }
        }
    }

    /// Prompt: replaces the prompt's message at `ts` with its question and its outcome
    /// (`detail.outcome`), with no buttons left.
    async fn show_outcome(
        self,
        install: &Install,
        conversation: &str,
        ts: &str,
        question: &str,
        detail: &Value,
    ) -> AppResult<()> {
        match self {
            Provider::Slack => {
                let (text, blocks) = slack::outcome_blocks(question, detail);
                // A message that can no longer be edited keeps its old look; the answer is
                // already recorded, so nothing is posted in its place.
                slack::api::update_blocks(&install.token, conversation, ts, &text, blocks)
                    .await
                    .map(drop)
            }
        }
    }

    /// Prompt set: posts a multi-question `radio_buttons` card to `channel_or_user` (either a DM
    /// user id or a channel id with `thread`). Returns `(conversation, card_ts)`.
    async fn post_prompt_set(
        self,
        install: &Install,
        channel_or_user: &str,
        thread: Option<&str>,
        questions: &[slack::SetQuestion<'_>],
        link: &str,
    ) -> AppResult<(String, String)> {
        match self {
            Provider::Slack => {
                let fallback = slack::prompt_set_fallback_text(questions);
                let blocks = slack::prompt_set_blocks(questions, link);
                slack::api::post_blocks(&install.token, channel_or_user, thread, &fallback, blocks)
                    .await
            }
        }
    }

    /// Prompt set: restores a multi-question card's radios and buttons after a failed submit or
    /// partial external settlement, preserving any `selected` option ids.
    async fn restore_prompt_set(
        self,
        install: &Install,
        conversation: &str,
        ts: &str,
        questions: &[slack::SetQuestion<'_>],
        link: &str,
    ) -> AppResult<()> {
        match self {
            Provider::Slack => {
                let fallback = slack::prompt_set_fallback_text(questions);
                let blocks = slack::prompt_set_blocks(questions, link);
                slack::api::update_blocks(&install.token, conversation, ts, &fallback, blocks)
                    .await
                    .map(drop)
            }
        }
    }

    /// Prompt set: replaces a multi-question card with a transient progress state while recording
    /// answers or waking Chief's workspace.
    async fn show_set_progress(
        self,
        install: &Install,
        conversation: &str,
        ts: &str,
        questions: &[&str],
        link: &str,
        status_line: &str,
    ) -> AppResult<()> {
        match self {
            Provider::Slack => {
                let (text, blocks) =
                    slack::prompt_set_progress_blocks(questions, link, status_line);
                slack::api::update_blocks(&install.token, conversation, ts, &text, blocks)
                    .await
                    .map(drop)
            }
        }
    }

    /// Prompt set: replaces a multi-question card with the settled answers summary.
    #[allow(clippy::too_many_arguments)]
    async fn show_set_outcome(
        self,
        install: &Install,
        conversation: &str,
        ts: &str,
        questions: &[slack::SetQuestionOutcome<'_>],
        at: Option<i64>,
        link: &str,
    ) -> AppResult<()> {
        match self {
            Provider::Slack => {
                let (text, blocks) = slack::prompt_set_outcome_blocks(questions, at, link);
                slack::api::update_blocks(&install.token, conversation, ts, &text, blocks)
                    .await
                    .map(drop)
            }
        }
    }

    /// Command: the command in a verified request, or `None` when it is not one.
    fn command(self, body: &[u8]) -> Option<CommandCall> {
        match self {
            Provider::Slack => slack::command(body),
        }
    }

    fn message(self, envelope: &Value, app_user: &str) -> Option<Message> {
        match self {
            Provider::Slack => slack::message(envelope, app_user),
        }
    }

    /// Ambient: a channel message that does not address the app, with the message's own id.
    fn ambient_message(self, envelope: &Value, app_user: &str) -> Option<(Message, String)> {
        match self {
            Provider::Slack => slack::ambient_message(envelope, app_user),
        }
    }

    /// Markdown as the provider's own markup, for a reply that is sent as plain text.
    fn markup(self, text: &str) -> String {
        match self {
            Provider::Slack => slack::markdown::gfm_to_slack_mrkdwn(text),
        }
    }

    /// The answer to a command, as the provider reads it: shown only to the person who ran it.
    fn private_reply(self, text: &str) -> Value {
        match self {
            Provider::Slack => serde_json::json!({"response_type": "ephemeral", "text": text}),
        }
    }

    /// Sends a command's answer after the provider stopped waiting for it, or the new text of a
    /// private note whose button was pressed, to the address the command or press gave. It replaces
    /// what is shown there.
    async fn late_reply(self, later: &str, text: &str) -> AppResult<()> {
        match self {
            Provider::Slack => slack::api::respond(later, &self.private_reply(text)).await,
        }
    }

    /// Fallback for [`Provider::late_reply`]: opens a 1:1 direct message with `user` and posts
    /// `text` when the command's `response_url` permanently fails.
    async fn late_reply_dm(self, install: &Install, user: &str, text: &str) -> AppResult<()> {
        match self {
            Provider::Slack => slack::api::send_dm_mrkdwn(&install.token, user, text).await,
        }
    }

    /// Posts `text` where everyone in the conversation sees it, in `thread` when given.
    async fn post(
        self,
        install: &Install,
        conversation: &str,
        thread: Option<&str>,
        text: &str,
    ) -> AppResult<()> {
        match self {
            Provider::Slack => slack::api::post(&install.token, conversation, thread, text).await,
        }
    }

    /// Live sharing and closed-audience flags for `conversation` from one `conversations.info`
    /// call. Never cached across turns.
    async fn channel_info(
        self,
        install: &Install,
        conversation: &str,
    ) -> AppResult<slack::ChannelInfo> {
        match self {
            Provider::Slack => slack::channel_info(&install.token, conversation).await,
        }
    }

    /// The members of a conversation already verified in this turn to have a closed private
    /// audience, at most `max` of them, or `None` when it has more than `max` members.
    async fn closed_private_members(
        self,
        install: &Install,
        conversation: &str,
        max: usize,
    ) -> AppResult<Option<Vec<String>>> {
        match self {
            Provider::Slack => {
                slack::conversation_members_only(&install.token, conversation, max).await
            }
        }
    }

    /// The members of `conversation` when only they can read it, at most `max` of them, or
    /// `None` when others can read it too or it is larger.
    async fn private_members(
        self,
        install: &Install,
        conversation: &str,
        max: usize,
    ) -> AppResult<Option<Vec<String>>> {
        match self {
            Provider::Slack => slack::private_members(&install.token, conversation, max).await,
        }
    }

    /// Whether `user` is an app or bot rather than a person.
    async fn is_bot(self, install: &Install, user: &str) -> AppResult<bool> {
        match self {
            Provider::Slack => slack::is_bot_cached(install.id, &install.token, user).await,
        }
    }

    /// The thread's last `limit` messages, oldest first, the app's own posts included and
    /// marked. Other bots' messages are left out.
    pub(crate) async fn thread(
        self,
        install: &Install,
        conversation: &str,
        thread: &str,
        limit: u32,
    ) -> AppResult<Vec<addressee::Turn>> {
        let lines = match self {
            Provider::Slack => {
                slack::api::replies(&install.token, conversation, thread, limit).await?
            }
        };
        Ok(lines
            .into_iter()
            .filter(|reply| !reply.bot || reply.user == install.app_user_id)
            .map(|reply| {
                let bot = reply.user == install.app_user_id;
                addressee::Turn {
                    bot,
                    user: reply.user,
                    text: reply.text,
                    files: if bot { Vec::new() } else { reply.files },
                }
            })
            .collect())
    }

    /// Adds one reaction, `emoji` (a name without colons), to the message `message_id` in
    /// `conversation`. A provider without reactions returns an error.
    async fn react(
        self,
        install: &Install,
        conversation: &str,
        message_id: &str,
        emoji: &str,
    ) -> AppResult<()> {
        match self {
            Provider::Slack => {
                slack::api::react(&install.token, conversation, message_id, emoji).await
            }
        }
    }

    /// Posts `text` that only `user` sees, in `conversation` and `thread`.
    async fn post_private(
        self,
        install: &Install,
        conversation: &str,
        user: &str,
        thread: Option<&str>,
        text: &str,
    ) -> AppResult<()> {
        match self {
            Provider::Slack => {
                slack::api::post_private(&install.token, conversation, user, thread, text).await
            }
        }
    }

    /// Posts `text` with one `button` that only `user` sees, in `conversation` and `thread`.
    async fn post_private_button(
        self,
        install: &Install,
        conversation: &str,
        user: &str,
        thread: Option<&str>,
        text: &str,
        button: Button<'_>,
    ) -> AppResult<()> {
        match self {
            Provider::Slack => {
                let blocks = slack::button_blocks(text, &button);
                slack::api::post_private_blocks(
                    &install.token,
                    conversation,
                    user,
                    thread,
                    text,
                    blocks,
                )
                .await
            }
        }
    }

    /// Shows in `thread` that the app is working, as `status` (for example "is thinking…").
    /// The provider clears it when the app next posts there.
    async fn show_working(
        self,
        install: &Install,
        conversation: &str,
        thread: &str,
        status: &str,
    ) -> AppResult<()> {
        match self {
            Provider::Slack => {
                slack::show_working(&install.token, conversation, thread, status).await
            }
        }
    }

    /// Whether only the app and one person are in `conversation` (Slack: a direct message).
    /// Only there may a post carry links that act as that person.
    fn private_conversation(self, conversation: &str) -> bool {
        match self {
            Provider::Slack => slack::private_conversation(conversation),
        }
    }

    /// Posts `text` to `user` in their direct conversation with the app.
    async fn post_direct(self, install: &Install, user: &str, text: &str) -> AppResult<()> {
        match self {
            Provider::Slack => slack::post_direct(&install.token, user, text).await,
        }
    }

    /// The chat user's display name, for the person who confirms a link to see whose it is.
    async fn user_name(self, install: &Install, user: &str) -> AppResult<Option<String>> {
        match self {
            Provider::Slack => slack::user_name(&install.token, user).await,
        }
    }

    /// How a message names a chat user so the provider shows and notifies them.
    pub fn mention(self, user: &str) -> String {
        match self {
            Provider::Slack => format!("<@{user}>"),
        }
    }

    /// Card text from people or agents, made inert: it cannot mention, link or format.
    pub fn escape(self, text: &str) -> String {
        match self {
            Provider::Slack => text
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;"),
        }
    }

    /// [`Self::escape`], except that a Markdown link to a page of this Studio (`origin`, from a
    /// Studio URL) stays a link, such as the Source settings link Studio adds to a delivery
    /// question. Any other link stays inert text.
    pub fn escape_keeping_studio_links(self, text: &str, origin: Option<&str>) -> String {
        static LINK: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"\[([^\[\]\n]{1,200})\]\((https?://[^\s()<>|]+)\)")
                .expect("valid regex")
        });
        let origin = origin.and_then(crate::system_mcp::links::validated_origin);
        let ours = |url: &str| {
            origin.is_some_and(|origin| {
                url.strip_prefix(origin)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '#', '?']))
            })
        };
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for link in LINK.captures_iter(text) {
            let (whole, label, url) = (&link[0], &link[1], &link[2]);
            if !ours(url) {
                continue;
            }
            let at = link.get(0).map_or(0, |m| m.start());
            out.push_str(&self.escape(&text[last..at]));
            match self {
                Provider::Slack => out.push_str(&format!(
                    "<{url}|{}>",
                    self.escape(&label.replace('|', "/"))
                )),
            }
            last = at + whole.len();
        }
        out.push_str(&self.escape(&text[last..]));
        out
    }

    /// The origin (`scheme://host[:port]`) of a Studio URL, for [`Self::escape_keeping_studio_links`].
    pub fn studio_origin(url: &str) -> Option<String> {
        url::Url::parse(url)
            .ok()
            .map(|url| url.origin().ascii_serialization())
            .filter(|origin| origin != "null")
    }

    /// A time of day (unix seconds) that each reader sees in their own time zone.
    pub fn time(self, unix: i64) -> String {
        match self {
            Provider::Slack => {
                let fallback = chrono::DateTime::from_timestamp(unix, 0)
                    .map(|at| at.format("%H:%M UTC").to_string())
                    .unwrap_or_default();
                format!("<!date^{unix}^{{time}}|{fallback}>")
            }
        }
    }

    /// Posts `card` in `thread`, with `text` where cards do not show (and in the notification).
    /// Returns the message's id, to edit it later.
    pub(crate) async fn post_card(
        self,
        install: &Install,
        conversation: &str,
        thread: Option<&str>,
        blocks: Vec<Value>,
        text: &str,
    ) -> AppResult<String> {
        match self {
            Provider::Slack => {
                slack::api::post_blocks(&install.token, conversation, thread, text, blocks)
                    .await
                    .map(|(_, ts)| ts)
            }
        }
    }

    /// Replaces the card `message_id` posted. `Ok(false)` when it can no longer be edited.
    pub(crate) async fn update_card(
        self,
        install: &Install,
        conversation: &str,
        message_id: &str,
        blocks: Vec<Value>,
        text: &str,
    ) -> AppResult<bool> {
        match self {
            Provider::Slack => {
                slack::api::update_blocks(&install.token, conversation, message_id, text, blocks)
                    .await
            }
        }
    }

    /// How a person starts an ask in this provider, to finish a sentence ("mention me").
    pub fn how_to_ask(self) -> &'static str {
        match self {
            Provider::Slack => "message me, or mention me in a channel",
        }
    }
}

/// An active install and its posting credential.
#[derive(Clone)]
pub(crate) struct Install {
    pub id: Uuid,
    pub provider: Provider,
    pub app_user_id: String,
    pub token: String,
    /// The manifest version of an app Studio made; 0 for one made by hand.
    pub app_version: i64,
    /// Whether Hamster created and manages this app (`app_id IS NOT NULL`).
    pub managed: bool,
}

/// Whether `conversation` is a direct message with the app: only its one person reads it.
pub(crate) fn is_direct_conversation(install: &Install, conversation: &str) -> bool {
    install.provider.private_conversation(conversation)
}

/// Whether `user` is a member of `conversation` now, or `None` when it has more than `max`
/// members and was not listed.
pub(crate) async fn is_conversation_member(
    install: &Install,
    conversation: &str,
    user: &str,
    max: usize,
) -> AppResult<Option<bool>> {
    Ok(install
        .provider
        .closed_private_members(install, conversation, max)
        .await?
        .map(|members| members.iter().any(|member| member == user)))
}

pub(crate) async fn install(state: &AppState, id: Uuid) -> AppResult<Option<Install>> {
    let Some(row) = sqlx::query("SELECT provider,app_user_id,token_reference,coalesce(app_version,0)::bigint AS app_version,app_id IS NOT NULL AS managed FROM chat_installs WHERE id=$1 AND revoked_at IS NULL")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
    else {
        return Ok(None);
    };
    let Some(provider) = Provider::parse(row.get("provider")) else {
        return Ok(None);
    };
    let reference: String = row.get("token_reference");
    Ok(Some(Install {
        id,
        provider,
        app_user_id: row
            .get::<Option<String>, _>("app_user_id")
            .unwrap_or_default(),
        token: crate::variables::secret_store::read(id, &reference).await?,
        app_version: row.get("app_version"),
        managed: row.get("managed"),
    }))
}

/// The origin providers reach: the instance's own, or `STUDIO_CHAT_PUBLIC_ORIGIN` where the
/// instance is not public (a local stack behind a tunnel).
/// What an organization's app is called and where the provider reaches it.
pub(crate) struct AppAddress {
    /// "Supabuild <instance>", so a workspace with apps from several instances tells them apart.
    pub name: String,
    pub request_url: String,
    /// Where the provider sends the app's slash commands.
    pub command_url: String,
    /// Where the provider sends button clicks.
    pub actions_url: String,
    pub redirect_url: String,
    /// Public HTTPS hostname for Slack `unfurl_domains`, omitted on local/non-HTTPS stacks.
    pub public_host: Option<String>,
}

impl AppAddress {
    pub(crate) fn of(state: &AppState, provider: Provider, org: uuid::Uuid) -> Self {
        let origin = public_origin(state);
        let public_host = thread_card::is_public_asset_origin(&origin)
            .then(|| {
                url::Url::parse(&origin)
                    .ok()
                    .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
            })
            .flatten();
        Self {
            name: app_name(state.config.origin()),
            request_url: ingress::request_url(&origin, provider, org),
            command_url: ingress::command_url(&origin, provider, org),
            actions_url: ingress::actions_url(&origin, provider, org),
            redirect_url: app::redirect_url(&origin, provider),
            public_host,
        }
    }
}

/// The app's name from the instance's own address, as the GitHub App's is.
pub(crate) fn app_name(origin: &str) -> String {
    let label = app_label(origin);
    let mut chars = label.chars();
    // Capitalized for display only; the label itself (the host's word) is not changed.
    let shown: String = chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default();
    format!("{PRODUCT_NAME} {shown}")
}

/// The instance's own word in the app's name: the first label of its host.
pub(crate) fn app_label(origin: &str) -> String {
    let host = url::Url::parse(origin)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned));
    host.as_deref()
        .and_then(|host| host.split('.').next())
        .unwrap_or("studio")
        .chars()
        .take(20)
        .collect()
}

pub(crate) fn public_origin(state: &AppState) -> String {
    studio_core::env::var("STUDIO_CHAT_PUBLIC_ORIGIN")
        .ok()
        .filter(|origin| !origin.trim().is_empty())
        .unwrap_or_else(|| state.config.origin().to_owned())
        .trim_end_matches('/')
        .to_owned()
}

pub fn router() -> axum::Router<AppState> {
    ingress::router()
        .merge(setup::router())
        .merge(channels::router())
        .merge(thread_card::router())
        .merge(thread_list::router())
        .merge(alignment::router())
        .merge(origin_switch::router())
        .merge(ambient::router())
        .merge(app::router())
        .merge(update::router())
        .merge(link::router())
        .merge(mine::router())
}

/// What a phone or a screen reader says for a summary of what waits (`prompts::waiting`): its
/// text without the marks Studio itself writes around the count on the first line and the "Stop
/// these" line. Every other line, and any other note, stays as written.
fn note_notice(text: &str) -> String {
    if text == prompts::caught_up() {
        return prompts::CAUGHT_UP.to_owned();
    }
    let count = |line: &str| {
        let bare = line.strip_prefix("**")?.strip_suffix("**")?;
        (bare.ends_with(" waits for you") || bare.ends_with(" wait for you"))
            .then(|| bare.to_owned())
    };
    let stop = |line: &str| {
        let bare = line.strip_prefix('_')?.strip_suffix('_')?;
        let rest = bare.strip_prefix("Stop these: `/hamster dm off`, or turn off ")?;
        Some(format!("Stop these: /hamster dm off, or turn off {rest}"))
    };
    let mut lines = text.split('\n');
    let Some(first) = lines.next().and_then(count) else {
        return text.to_owned();
    };
    std::iter::once(first)
        .chain(lines.map(|line| stop(line).unwrap_or_else(|| line.to_owned())))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::{Message, Named, Provider, app_label, app_name, named};

    #[tokio::test]
    async fn a_waiting_summary_notifies_in_clean_words_and_its_card_keeps_the_formatting() {
        use std::{
            collections::HashMap,
            sync::{Arc, Mutex},
        };
        let _env_guard = super::slack::api::SLACK_API_URL_LOCK.lock().await;
        let calls: Arc<Mutex<Vec<HashMap<String, String>>>> = Arc::default();
        let seen = calls.clone();
        let app = axum::Router::new().fallback(move |body: axum::body::Bytes| {
            let call = serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(&body)
                .map(|fields| {
                    let text = |v: &serde_json::Value| {
                        v.as_str().map_or_else(|| v.to_string(), str::to_owned)
                    };
                    fields.iter().map(|(k, v)| (k.clone(), text(v))).collect()
                })
                .unwrap_or_else(|_| url::form_urlencoded::parse(&body).into_owned().collect());
            seen.lock().unwrap().push(call);
            async { r#"{"ok":true,"channel":"D1","ts":"1.1"}"# }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
        // SAFETY: serialized by SLACK_API_URL_LOCK across chat tests.
        unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &origin) };
        let install = super::Install {
            id: uuid::Uuid::nil(),
            provider: Provider::Slack,
            app_user_id: "UBOT".into(),
            token: "fixture".into(),
            app_version: 17,
            managed: true,
        };
        let middle = "• Ana · 2 messages: “keep snake_case and 2 * 3”\n• [Decision](https://h.example/k/1): “Use **one** queue”";
        let summary = format!(
            "**2 messages · 1 decision wait for you**\n{middle}\n_Stop these: `/hamster dm off`, or turn off Slack direct messages in [Hamster](https://h.example)._"
        );
        // Not a summary: nothing in it is taken for the marks of one.
        let other = "**All** caught up _today_";
        for text in [&summary, other] {
            Provider::Slack
                .post_note(&install, "U1", None, text, None, None)
                .await
                .unwrap();
            Provider::Slack
                .update_note(&install, "D1", "1.1", text, None, None)
                .await
                .unwrap();
        }
        // SAFETY: serialized by SLACK_API_URL_LOCK across chat tests.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
                None => std::env::remove_var("STUDIO_SLACK_API_URL"),
            }
        }
        server.abort();
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 4, "{calls:?}");
        for call in &calls[..2] {
            assert_eq!(
                call["text"],
                "2 messages · 1 decision wait for you\n• Ana · 2 messages: “keep snake_case and 2 * 3”\n• Decision: “Use **one** queue”\nStop these: /hamster dm off, or turn off Slack direct messages in Hamster."
            );
            assert!(
                call["blocks"].contains("*2 messages · 1 decision wait for you*"),
                "{call:?}"
            );
            assert!(
                call["blocks"].contains("_Stop these: `/hamster dm off`"),
                "{call:?}"
            );
        }
        for call in &calls[2..] {
            assert_eq!(call["text"], other);
        }
        assert!(super::note_notice("**1 question waits for you**").starts_with("1 question"));
        assert_eq!(
            super::note_notice(&super::prompts::caught_up()),
            "All caught up"
        );
    }

    /// The summary comes from `prompts` itself, so a change to its copy that `note_notice` does
    /// not follow fails here instead of bringing the marks back.
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_the_summary_prompts_builds_notifies_in_clean_words() -> anyhow::Result<()> {
        use crate::system_mcp::events::tests as events;
        use uuid::Uuid;
        studio_db::test_util::isolated("chat_summary_notice", |pool| async move {
            let state = events::state_for(pool.clone()).await?;
            let bob = events::member(&state, "Bob").await?;
            let install = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) VALUES($1,$2,'slack','T1','UBOT','token-ref',5,$3)")
                .bind(install).bind(bob.org_id).bind(bob.project_id).execute(&pool).await?;
            for count in ["1 question waits for you", "2 questions wait for you"] {
                sqlx::query("INSERT INTO chat_prompts(id,install_id,external_user_id,kind,target_id,detail) VALUES($1,$2,'UBOB','thread_question',$3,$4)")
                    .bind(Uuid::new_v4()).bind(install).bind(Uuid::new_v4())
                    .bind(serde_json::json!({"text": "Which file?"})).execute(&pool).await?;
                let text = super::prompts::manual_waiting(&state, install, "UBOB", Uuid::nil(), &bob)
                    .await?
                    .text;
                assert!(text.starts_with("**") && text.ends_with("._"), "{text}");
                let notice = super::slack::api::plain(&super::note_notice(&text));
                assert_eq!(notice.lines().next(), Some(count), "{text}");
                assert_eq!(
                    notice.lines().last().unwrap(),
                    format!("Stop these: /hamster dm off, or turn off Slack direct messages in {}.", studio_core::PRODUCT_NAME)
                );
                assert!(!notice.contains(['*', '_', '`']), "{notice}");
            }
            anyhow::Ok(())
        })
        .await
    }

    #[test]
    fn a_studio_link_in_card_text_stays_a_slack_link_and_others_stay_inert() {
        let origin = Provider::studio_origin("https://acme.example/threads/1").unwrap();
        assert_eq!(origin, "https://acme.example");
        let text = "Push a commit, or fix it in [the project's Source settings](https://acme.example/#settings/projects/p/source). See [this](https://evil.example/x) & <@U1>.";
        assert_eq!(
            Provider::Slack.escape_keeping_studio_links(text, Some(&origin)),
            "Push a commit, or fix it in <https://acme.example/#settings/projects/p/source|the project's Source settings>. See [this](https://evil.example/x) &amp; &lt;@U1&gt;."
        );
        // A look-alike host is not this Studio, and no origin links nothing.
        let lookalike = "[x](https://acme.example.evil/a)";
        assert_eq!(
            Provider::Slack.escape_keeping_studio_links(lookalike, Some(&origin)),
            lookalike
        );
        assert_eq!(
            Provider::Slack.escape_keeping_studio_links(text, None),
            Provider::Slack.escape(text)
        );
    }

    #[test]
    fn the_app_name_capitalizes_the_instance_word_only_for_display() {
        assert_eq!(
            app_name("https://staging.example.dev"),
            concat!(studio_core::product_name!(), " Staging")
        );
        assert_eq!(
            app_name("https://Team-b.tryhamster.dev"),
            concat!(studio_core::product_name!(), " Team-b")
        );
        assert_eq!(
            app_name("not a url"),
            concat!(studio_core::product_name!(), " Studio")
        );
        // Slack allows 35 characters; the label is cut at 20, so the name is at most 30.
        let long = app_name("https://abcdefghijklmnopqrstuvwxyz0123.example.dev");
        assert_eq!(
            long,
            concat!(studio_core::product_name!(), " Abcdefghijklmnopqrst")
        );
        assert!(long.chars().count() <= 35);
        // The stored label, used to recognize mentions, stays as the host wrote it.
        assert_eq!(app_label("https://staging.example.dev"), "staging");
    }

    #[test]
    fn a_message_that_calls_the_app_by_name_is_answered_like_a_mention() {
        let clear = |text: &str, rest: &str| {
            assert_eq!(named(text, "foundry"), Named::Clear(rest.into()), "{text}")
        };
        clear(
            "Hamster what do I need to focus on next?",
            "what do I need to focus on next?",
        );
        clear("hamster foundry what is open?", "what is open?");
        clear("Hamster, summarize the release", "summarize the release");
        clear("hey Hamster: what changed today", "what changed today");
        clear(
            "@hamster which threads are mine?",
            "which threads are mine?",
        );
        clear("Hamster?", "");
        for unsure in [
            "Hamster summarize the release",
            "can hamster tell me what changed?",
        ] {
            assert_eq!(named(unsure, "foundry"), Named::Unsure, "{unsure}");
        }
        for no in [
            "I pushed it to hamster yesterday",
            "what is next?",
            "hamsters are fun?",
        ] {
            assert_eq!(named(no, "foundry"), Named::No, "{no}");
        }
    }

    #[test]
    fn acks_and_handoffs_run_no_turn() {
        let message = |text: &str, mention: bool, mentions_other: bool, direct: bool| Message {
            user: "U1".into(),
            conversation: "C1".into(),
            thread: "1.1".into(),
            in_thread: true,
            text: text.into(),
            direct,
            mention,
            mentions_other,
            files: Vec::new(),
        };
        let reply = |text: &str, mention: bool, mentions_other: bool| {
            message(text, mention, mentions_other, false)
        };
        for ack in [
            "thanks!",
            "Thank you",
            "thanks so much",
            ":+1:",
            "👍",
            "🙏 🙏",
            "thx :pray:",
        ] {
            assert!(reply(ack, false, false).runs_no_turn(), "{ack}");
        }
        for ask in [
            "ok",
            "yes",
            "sounds good",
            "?",
            "thanks, but why?",
            "what is X?",
            "",
        ] {
            assert!(!reply(ask, false, false).runs_no_turn(), "{ask}");
        }
        // A hand-off to another person runs no turn; a mention of the app always runs.
        assert!(reply("<@U2> can you check this?", false, true).runs_no_turn());
        assert!(!reply("thanks", true, false).runs_no_turn());
        assert!(!reply("ask <@U2> too", true, true).runs_no_turn());
        // In a direct message every reply runs, including a thank-you or another person's name.
        assert!(!message("thanks", false, false, true).runs_no_turn());
        assert!(!message("and what about <@U2>?", false, true, true).runs_no_turn());
    }

    #[test]
    fn only_a_whole_stop_word_message_stops() {
        let message = |text: &str, mention: bool, mentions_other: bool, direct: bool| Message {
            user: "U1".into(),
            conversation: "C1".into(),
            thread: "1.1".into(),
            in_thread: true,
            text: text.into(),
            direct,
            mention,
            mentions_other,
            files: Vec::new(),
        };
        for stop in [
            "stop",
            "Stop.",
            "  never mind! ",
            "nevermind",
            "go away",
            "Shut up",
            "be quiet",
            "quiet",
            "cancel",
        ] {
            assert!(message(stop, false, false, false).is_stop(), "{stop}");
        }
        for not in [
            "stop the deploy",
            "please stop",
            "quiet hours are 10pm",
            "don't cancel it",
            "",
            "stopping",
        ] {
            assert!(!message(not, false, false, false).is_stop(), "{not}");
        }
    }

    #[test]
    fn provider_names_round_trip() {
        for provider in Provider::ALL {
            assert_eq!(Provider::parse(provider.as_str()), Some(provider));
        }
        assert_eq!(Provider::parse("irc"), None);
    }
}
