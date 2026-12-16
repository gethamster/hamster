//! A Slack stream is a draft of the ordinary Chief reply. The durable ask owns its timestamp.
//! Losing the live connection may lose progress, never the final answer or its actions.
use super::*;
use crate::chat::slack::{MANIFEST_VERSION_STREAMS, api};
use crate::integrations::conversations::{
    self,
    transcripts::{Live, Read},
};
use tokio::time::Instant;

const FLUSH: Duration = Duration::from_millis(500);
const MAX_DRAFT: usize = 10_000;
// Slack can stream more text than it accepts on an edit with a fallback and
// action blocks (a 4,547-character answer returned msg_too_long in a live thread).
const EDIT_TEXT_MAX: usize = 3_000;

fn task(title: &str, status: &str) -> Value {
    json!({"type":"task_update","id":"chief","title":title,"status":status})
}

const CONTROLS: &str = "chief_live_controls";

fn stop_button(thread: &str) -> Value {
    json!({"type":"blocks","blocks":[{
        "type":"actions","block_id":CONTROLS,"elements":[{
            "type":"button","action_id":crate::chat::slack::STOP_ANSWER_ACTION_ID,
            "text":{"type":"plain_text","text":"Stop"},"value":thread
        }]
    }]})
}

// Slack's session control is missing on some channel clients. Add a native button
// once this turn has a durable owner, so even an immediate click can be honored.
async fn controls(install: &Install, ask: &Ask, ts: &str) {
    if !install.provider.private_conversation(&ask.conversation) {
        let body = json!({"channel":ask.conversation,"ts":ts,"chunks":[stop_button(&ask.thread)]});
        match api::post_stream_once(&install.token, "chat.appendStream", body).await {
            Ok(_) => return,
            Err(error) => tracing::warn!(%error, "Slack could not add the Stop button"),
        }
    }
    session(install, &ask.conversation, &ask.thread, "processing").await;
}

async fn session(install: &Install, channel: &str, thread: &str, status: &str) {
    let body = json!({"channel_id":channel,"thread_ts":thread,"status":status});
    if let Err(error) = api::call(&install.token, "agents.sessions.setStatus", body).await {
        tracing::debug!(%error, "Slack session status unavailable");
    }
}

async fn open(
    state: &AppState,
    install: &Install,
    message: &Message,
    channel: &mut crate::chat::audience::TurnChannel,
) -> AppResult<Option<String>> {
    if install.app_version < MANIFEST_VERSION_STREAMS {
        return Ok(None);
    }
    let mut body = json!({
        "channel":message.conversation, "thread_ts":message.thread,
        "task_display_mode":"plan",
        "chunks":[{"type":"plan_update","title":"Chief’s progress"},task("Reading your question","in_progress")]
    });
    if !message.direct {
        if channel.is_external(install, &message.conversation).await {
            return Ok(None);
        }
        let team: String = sqlx::query_scalar(
            "SELECT workspace_id FROM chat_installs WHERE id=$1 AND revoked_at IS NULL",
        )
        .bind(install.id)
        .fetch_one(&state.pool)
        .await?;
        body["recipient_user_id"] = json!(message.user);
        body["recipient_team_id"] = json!(team);
    }
    let response = api::call(&install.token, "chat.startStream", body).await?;
    Ok(response["ts"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned))
}

/// The request is already routed and its audience fixed. A slow model must not delay the
/// plan, and Slack must not delay sending the question to Chief.
pub(super) async fn begin(
    state: &AppState,
    install: &Install,
    message: &Message,
    grant: &Grant,
    args: Value,
    channel: &mut crate::chat::audience::TurnChannel,
) -> AppResult<(Value, Option<String>)> {
    let (started, draft) = tokio::join!(
        run(state, grant, "chief.start", args),
        open(state, install, message, channel)
    );
    let draft = draft.unwrap_or_else(|error| {
        tracing::debug!(%error, "Slack stream unavailable");
        None
    });
    // A failed start has no ask to own the draft. Leave retries and the
    // single terminal failure reply to the event worker.
    if started.is_err()
        && let Some(ts) = &draft
    {
        // Slack rejects chat.delete while a stream is active. Close it without
        // adding a failure message, even if this was the last attempt.
        let body = json!({"channel":message.conversation,"ts":ts,"session_status":"active"});
        if let Err(error) = api::call(&install.token, "chat.stopStream", body).await {
            tracing::debug!(%error, "Slack stream already closed or unavailable");
        }
        if let Err(error) = api::delete_message(&install.token, &message.conversation, ts).await {
            tracing::warn!(%error, "Could not remove the unclaimed Slack draft");
        }
    }
    Ok((started?, draft))
}

pub(super) async fn stop(
    install: &Install,
    channel: &str,
    thread: &str,
    ts: &str,
    title: &str,
    status: &str,
) {
    let mut chunks = vec![task(title, status)];
    if !install.provider.private_conversation(channel) {
        // Reusing the block ID replaces the button even when the turn needs
        // input and the next card is a separate message.
        chunks.push(json!({"type":"blocks","blocks":[{
            "type":"context","block_id":CONTROLS,
            "elements":[{"type":"plain_text","text":title}]
        }]}));
    }
    let body = json!({"channel":channel,"ts":ts,"chunks":chunks,"session_status":"active"});
    if let Err(error) = api::call(&install.token, "chat.stopStream", body).await {
        // Slack itself ends the stream on Stop. Always release the session as well.
        tracing::debug!(%error, "Slack stream already closed or unavailable");
        session(install, channel, thread, "active").await;
    }
    clear_working_status(install, channel, thread).await;
}

/// The ordinary reply replaces the streaming draft. A long answer or an attachment
/// gets a small link below the actions in case Slack refuses a following message.
pub(super) struct Edit<'a> {
    pub ts: &'a str,
    pub conversation_url: Option<String>,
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

#[derive(Default)]
struct Draft {
    text: String,
    sent: String,
    full: bool,
    step: Option<&'static str>,
    shown: Option<&'static str>,
}

impl Draft {
    fn observe(&mut self, event: &Value) {
        match event["type"].as_str() {
            Some("actions.requested" | "action.input.appended") => {
                self.step = Some("Checking sources")
            }
            Some("action.result") => self.step = Some("Reviewing what I found"),
            Some("message.appended") => {
                if !self.full
                    && let Some(delta) = event["data"]["messageDelta"].as_str()
                {
                    self.full = self.text.len() + delta.len() > MAX_DRAFT;
                    if !self.full {
                        self.step = Some("Writing the answer");
                        self.text.push_str(delta);
                    }
                }
            }
            _ => {}
        }
    }

    fn chunks(&mut self) -> Vec<Value> {
        let mut chunks = Vec::new();
        if self.shown != self.step
            && let Some(step) = self.step
        {
            chunks.push(task(step, "in_progress"));
            self.shown = self.step;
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
    let Some(mut live) = Live::open(&scoped, &conversation, grant.actor_id).await? else {
        // Still starting. Dispatch or the next transcript copy wakes the durable ask.
        return Ok(());
    };
    let mut draft = Draft::default();
    if ts.is_some() {
        // A restarted worker must never replay text into an append-only stream. Keep its
        // timestamp for the final edit, but resume live delivery only on first attachment.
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
                controls(install, ask, stream).await;
            }
            draft.text = live.unfinished_text().await?;
            if draft.text.len() > MAX_DRAFT {
                draft.text.clear();
                draft.full = true;
            }
        } else {
            ts = None;
        }
    }
    let mut flush = Instant::now();
    let started = Instant::now();
    let mut renew = Instant::now() + Duration::from_secs(10);
    let mut pending = !draft.text.is_empty();
    loop {
        let deadline = if pending { renew.min(flush) } else { renew };
        match live.next(deadline).await? {
            Read::Events(events) => {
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
                        // Transcript storage wakes terminal reads, including ones copied by a
                        // different reader. The complete answer always uses chief.get.
                        notify_invocation_updated(&state.pool, invocation).await;
                        return Ok(());
                    }
                    if ts.is_some() {
                        draft.observe(&evt);
                        pending = true;
                    }
                }
            }
            Read::Quiet => {}
            Read::Lost => {
                notify_invocation_updated(&state.pool, invocation).await;
                return Ok(());
            }
        }
        let now = Instant::now();
        // Periodically run the ordinary Chief read for liveness and workspace replacement,
        // even if a harness keeps sending heartbeats but no new events.
        if now.duration_since(started) >= Duration::from_secs(if ts.is_some() { 600 } else { 20 }) {
            notify_invocation_updated(&state.pool, invocation).await;
            return Ok(());
        }
        if now >= renew || (pending && now >= flush) {
            // Guard each visible batch with a single lightweight PK-indexed query for ask state,
            // install revocation, and link revocation. Full connection/conversation authz
            // re-verification runs on the 10s renew cadence to avoid heavy DB/authz churn every
            // 500ms flush tick while preserving mid-stream revocation safety.
            let link_active: Option<bool> = sqlx::query_scalar(
                "SELECT l.revoked_at IS NULL
                 FROM chat_asks a
                 JOIN chat_installs i ON i.id=a.install_id
                 JOIN chat_links l ON l.id=a.link_id
                 WHERE a.install_id=$1 AND a.invocation_id=$2 AND a.last_event_id=$3 AND a.link_id=$4
                   AND a.state='working' AND a.next_check_at>now() AND i.revoked_at IS NULL",
            )
            .bind(install.id)
            .bind(invocation)
            .bind(&event)
            .bind(link)
            .fetch_optional(&state.pool)
            .await?;
            match link_active {
                None => return Ok(()),
                Some(false) => {
                    notify_invocation_updated(&state.pool, invocation).await;
                    return Ok(());
                }
                Some(true) => {}
            }
            if now >= renew {
                let Some((connection, org)) = answer_link(state, install.id, link).await? else {
                    notify_invocation_updated(&state.pool, invocation).await;
                    return Ok(());
                };
                if connection != grant.id
                    || agent_access::conversation_grant(state, connection, org, invocation)
                        .await
                        .is_err()
                {
                    notify_invocation_updated(&state.pool, invocation).await;
                    return Ok(());
                }
                let renewed = sqlx::query("UPDATE chat_asks SET next_check_at=now()+interval '30 seconds'
                    WHERE install_id=$1 AND invocation_id=$2 AND last_event_id=$3 AND state='working'
                    AND started_at>now()-interval '24 hours' AND next_check_at>now()")
                    .bind(install.id).bind(invocation).bind(&event).execute(&state.pool).await?;
                if renewed.rows_affected() == 0 {
                    return Ok(());
                }
                renew = now + Duration::from_secs(10);
            }
            if pending
                && now >= flush
                && let Some(stream) = ts.as_deref()
            {
                pending = false;
                flush = now + FLUSH;
                let chunks = draft.chunks();
                if !chunks.is_empty() {
                    let body = json!({"channel":ask.conversation,"ts":stream,"chunks":chunks});
                    if let Err(error) =
                        api::post_stream_once(&install.token, "chat.appendStream", body).await
                    {
                        tracing::debug!(%error, "Slack draft paused until final reply");
                        ts = None;
                    }
                }
            }
        }
    }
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
                && let Some((connection, org)) = answer_link(state, install.id, link).await?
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

    #[test]
    fn channel_stop_uses_slacks_clicker_and_stream_timestamp() {
        let mut button = stop_button("1700.1")["blocks"][0]["elements"][0].clone();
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

    #[test]
    fn draft_only_streams_visible_words_and_redacts_across_deltas() {
        let mut draft = Draft::default();
        draft.observe(&json!({"type":"action.input.appended","data":{"toolName":"private","input":"private"}}));
        draft.observe(&json!({"type":"reasoning.appended","data":{"messageDelta":"private"}}));
        draft.observe(
            &json!({"type":"message.appended","data":{"messageDelta":"Found it. sk-test"}}),
        );
        let first = draft.chunks();
        assert_eq!(first[1]["text"], "Found it.");
        assert!(!json!(first).to_string().contains("private"));
        draft.observe(
            &json!({"type":"message.appended","data":{"messageDelta":"only012345678910 end "}}),
        );
        assert_eq!(draft.chunks()[0]["text"], " [redacted] end");
        assert!(draft.chunks().is_empty());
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
        assert_eq!(first.clone() + &overflow.concat(), answer);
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
            let calls = Arc::new(Mutex::new(Vec::new()));
            let log = calls.clone();
            let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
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
                    log.lock().unwrap().push((uri.path().to_owned(), fields));
                    Json(json!({"ok":true,"channel":"D_TEST","ts":"1700.2","messages":[],"message":{"thread_ts":thread}}))
                }
            });
            with_linked_member("slack_live_answer", router, move |member| {
                exercise(member, calls)
            })
            .await
        })
    }

    type Calls = Arc<Mutex<Vec<(String, std::collections::HashMap<String, String>)>>>;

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
        let session: String = sqlx::query_scalar("SELECT c.harness_session_id FROM agent_conversations c JOIN chat_asks a ON a.invocation_id=c.id WHERE a.last_event_id='a' AND a.slack_stream_ts='1700.2'")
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
            harness.emit(
                &session,
                json!({"type":"message.appended","data":{"messageDelta":"Two changes "}}),
            );
            while !calls.lock().unwrap().iter().any(|(method, fields)| {
                method == "/chat.appendStream" && fields["chunks"].contains("Two changes")
            }) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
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
            assert!(calls.iter().any(|(method, fields)| method == "/chat.update"
                && fields["ts"] == "1700.2"
                && fields.values().any(|v| v.contains("Two changes shipped."))));
        }
        harness.run_until_cancelled.store(true, Ordering::SeqCst);
        process_event(&state, c).await?;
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
                    && fields.values().any(|v| v.contains("cancelled")))
        );
        assert_eq!(
            event(&state, &install, &stop).await?,
            Some(EventOutcome::Ignored)
        );
        {
            let mut log = calls.lock().unwrap();
            assert!(log.iter().any(|(m, f)| m == "/chat.stopStream"
                && f["session_status"] == "active"
                && f["chunks"].contains("error")));
            log.clear();
        }
        check_terminal_edits(&state, &install, &calls).await?;
        check_older_app(&state, install, &old_message, &calls).await?;
        harness.run_until_cancelled.store(false, Ordering::SeqCst);
        check_warmup(&state, member.project, member.install).await?;
        check_startup_retries(&state, member.project, &calls).await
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
        let log = calls.lock().unwrap();
        let mut replies = log
            .iter()
            .filter(|(method, _)| method.starts_with("/chat."));
        for _ in 0..2 {
            assert_eq!(replies.next().unwrap().0, "/chat.startStream");
            for expected in ["/chat.stopStream", "/chat.delete"] {
                let (method, fields) = replies.next().unwrap();
                assert_eq!(method, expected);
                assert_eq!(fields["channel"], "D_TEST");
                assert_eq!(fields["ts"], "1700.2");
                assert!(!fields.contains_key("chunks"));
            }
        }
        assert_eq!(replies.next().unwrap().0, "/chat.startStream");
        assert!(replies.next().is_none());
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
                    &failed_ask(&json!({"message":"The connection ended."}), true),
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
                && !f["blocks"].contains("Reply in this thread")));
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
            }],
            share_prototypes: Vec::new(),
        };
        let long = format!("First part {} last part", "x".repeat(4526));
        assert_eq!(long.len(), 4547);
        ask.post_once_with(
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
            text: "\n\n**Interactive prototypes** (sign in to Hamster to open):\n• [Thread page layout](https://example.org/api/v1/media/11111111-1111-1111-1111-111111111111)".into(),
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
        let message = read_message(&older, old_message).unwrap();
        let mut channel = crate::chat::audience::TurnChannel::new();
        assert!(open(state, &older, &message, &mut channel).await?.is_none());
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
