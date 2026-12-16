//! A reply in the Slack conversation a thread started from becomes a comment on that thread
//! (decision "A thread started from a Slack conversation posts its review-worthy progress back
//! there", rules 4 to 7). It is an ordinary `thread.activity` entry, so followers, webhooks,
//! local sessions and delivery sandboxes receive it as they receive any comment.
//!
//! - Only a linked member whose comment Hamster accepts on the thread replies into it, as a
//!   comment by them with Slack files as media ([`super::worker::list_comment`]). Anyone else gets
//!   one private note per person to link their account; nothing of theirs reaches the thread.
//! - Only feedback comes across: acknowledgements, emoji and hand-offs to another person stay in
//!   Slack ([`Message::runs_no_turn`]), and the decision model judges the rest
//!   ([`super::addressee::is_feedback`], fail closed).
//! - A Closed thread takes no replies. A conversation shared with other organizations (Slack
//!   Connect) follows the same rules: a person from the other organization replies into the
//!   thread only through a linked member account that may comment on it.
//! - The comment is marked `via: slack`, so [`super::origin_mirror`] never posts it back.
//!
//! A reply that does not come across behaves as it did before this feature.
use uuid::Uuid;

use super::{Install, Message};
use crate::AppState;
use crate::error::AppResult;

const LINK_NOTE: &str = "Replies here reach the Hamster thread only from linked members who can comment on it. Link your account to reply into the thread.";
const CLOSED_NOTE: &str = "This Hamster thread is closed, so replies here no longer reach it.";

/// The thread a Slack thread started: the first one recorded there, while no delivery question
/// waits for an answer there (a reply then answers it, as before).
async fn thread_for(
    pool: &sqlx::PgPool,
    install: Uuid,
    message: &Message,
) -> AppResult<Option<Uuid>> {
    if !message.in_thread || message.direct || message.mention {
        return Ok(None);
    }
    Ok(sqlx::query_scalar(
        "SELECT t.resource_id FROM intelligence_channel_threads t \
         WHERE t.connection_id=$1 AND t.origin_channel=$2 AND t.origin_thread=$3 \
           AND NOT EXISTS(SELECT 1 FROM intelligence_channel_threads q \
                          WHERE q.connection_id=t.connection_id AND q.origin_channel=t.origin_channel \
                            AND q.origin_thread=t.origin_thread AND q.open_question IS NOT NULL) \
         ORDER BY t.created_at LIMIT 1",
    )
    .bind(install)
    .bind(&message.conversation)
    .bind(&message.thread)
    .fetch_optional(pool)
    .await?)
}

/// What became of a reply in a Slack thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Not an origin reply this feature takes: handle the message as before.
    Pass,
    /// Handled here; `true` when the app acted.
    Handled(bool),
}

/// Takes a reply in a thread's origin Slack conversation onto that thread, when the rules allow.
pub(super) async fn route(
    state: &AppState,
    install: &Install,
    message: &Message,
    event_id: &str,
) -> AppResult<Outcome> {
    if !super::origin_switch::enabled(&state.pool, install.id).await? {
        return Ok(Outcome::Pass);
    }
    let Some(thread) = thread_for(&state.pool, install.id, message).await? else {
        return Ok(Outcome::Pass);
    };
    if message.runs_no_turn() {
        return Ok(Outcome::Pass);
    }
    let Some((org, project, closed)): Option<(Uuid, Option<Uuid>, bool)> = sqlx::query_as(
        "SELECT r.org_id, r.project_id, \
                EXISTS(SELECT 1 FROM thread_closures k WHERE k.thread_id=r.id AND k.state='closed') \
                  OR COALESCE(t.phase='closed', false) \
         FROM resources r \
         JOIN chat_installs i ON i.id=$2 AND i.org_id=r.org_id \
         LEFT JOIN workspace_threads t ON t.id=r.id \
         WHERE r.id=$1",
    )
    .bind(thread)
    .bind(install.id)
    .fetch_optional(&state.pool)
    .await?
    else {
        return Ok(Outcome::Pass);
    };
    if closed {
        note_once(
            state,
            install,
            message,
            thread,
            "origin-closed-note",
            CLOSED_NOTE,
        )
        .await?;
        return Ok(Outcome::Handled(true));
    }
    let linked = super::audience::linked_actor(state, install.id, &message.user).await?;
    let reads = match (linked, project) {
        (Some(actor), Some(project)) => {
            state.authz.check(actor, org, project, "read").await.is_ok()
        }
        _ => false,
    };
    if !reads {
        note_once(
            state,
            install,
            message,
            Uuid::nil(),
            "origin-link-note",
            LINK_NOTE,
        )
        .await?;
        return Ok(Outcome::Pass);
    }
    let in_sync_channel = super::thread_list::is_list_channel_for_thread(
        &state.pool,
        install.id,
        thread,
        &message.conversation,
    )
    .await?;
    if !in_sync_channel && !super::addressee::is_feedback(state, install, message, event_id).await?
    {
        return Ok(Outcome::Pass);
    }
    super::worker::list_comment(state, install, message, event_id, thread)
        .await
        .map(Outcome::Handled)
}

/// One private note per person (and per thread for a `thread`-scoped note).
async fn note_once(
    state: &AppState,
    install: &Install,
    message: &Message,
    thread: Uuid,
    kind: &str,
    text: &str,
) -> AppResult<()> {
    let key: String = format!("{kind}:{}", message.user)
        .chars()
        .take(256)
        .collect();
    if super::thread_list::remember_event(&state.pool, install.id, thread, &key).await? {
        super::worker::tell(install, message, text).await?;
    }
    Ok(())
}
