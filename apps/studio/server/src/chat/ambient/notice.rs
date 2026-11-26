//! The one-time channel notice (features/slack-and-teams-team-bots.md, section 10): a channel
//! is on for ambient engagement once the bot is in it, so the first kept message posts one
//! notice there that the bot reads the channel. A row in `chat_channel_notices` is the proof it
//! was posted; it is written only after the post succeeds, so a failed post is tried again on a
//! later message.

use super::super::channels::{self, Mode};
use crate::{AppState, error::AppResult};
use std::future::Future;
use uuid::Uuid;

pub(super) const NOTICE: &str = "I read this channel and may add a short note when something here relates to your team's work. I add unasked notes about English messages only. Mention me or send me a direct message and I still answer. Remove me from this channel to stop it.";

/// Posts the notice in the background, so the provider's acknowledgement does not wait.
pub(super) fn spawn(state: &AppState, install: Uuid, conversation: &str) {
    let (state, conversation) = (state.clone(), conversation.to_owned());
    tokio::spawn(async move {
        if let Err(error) = post_once(&state, install, &conversation).await {
            tracing::warn!(%install, %error, "channel notice not posted; a later message tries again");
        }
    });
}

/// Whether the conversation still needs its notice: never a direct message (Slack ids start
/// with `D`), never an off channel. Shadow gets it: the bot reads there.
fn owed(conversation: &str, mode: Mode, posted: bool) -> bool {
    !posted && !conversation.starts_with('D') && mode != Mode::Off
}

/// Runs `post`, then `record` only when the post succeeded.
async fn once(
    owed: bool,
    post: impl Future<Output = AppResult<()>>,
    record: impl Future<Output = AppResult<()>>,
) -> AppResult<bool> {
    if !owed {
        return Ok(false);
    }
    post.await?;
    record.await?;
    Ok(true)
}

async fn post_once(state: &AppState, install: Uuid, conversation: &str) -> AppResult<()> {
    if conversation.starts_with('D') {
        return Ok(());
    }
    let mut tx = state.pool.begin().await?;
    // One check-post-record per channel at a time, across replicas: a second message that
    // arrives during the post skips, and tries again later only if no row was written.
    let locked: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_xact_lock(hashtextextended('chat_channel_notice:'||$1::text||':'||$2,0))",
    )
    .bind(install)
    .bind(conversation)
    .fetch_one(&mut *tx)
    .await?;
    if !locked {
        return Ok(());
    }
    let posted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_channel_notices WHERE install_id=$1 AND conversation_id=$2)",
    )
    .bind(install)
    .bind(conversation)
    .fetch_one(&mut *tx)
    .await?;
    let mode = channels::mode(&state.pool, install, conversation).await?;
    if !owed(conversation, mode, posted) {
        return Ok(());
    }
    let Some(app) = super::super::install(state, install).await? else {
        return Ok(());
    };
    let post = app.provider.post(&app, conversation, None, NOTICE);
    let record = async {
        sqlx::query(
            "INSERT INTO chat_channel_notices(install_id,conversation_id) VALUES($1,$2) ON CONFLICT DO NOTHING",
        )
        .bind(install)
        .bind(conversation)
        .execute(&mut *tx)
        .await?;
        Ok(())
    };
    if once(true, post, record).await? {
        tx.commit().await?;
        tracing::info!(%install, conversation, "channel notice posted");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::AppError;
    use std::cell::RefCell;
    use std::collections::HashSet;

    #[tokio::test]
    async fn channel_notice_posts_once() {
        let rows = RefCell::new(HashSet::<String>::new());
        let posts = RefCell::new(Vec::<String>::new());
        // One kept message in `conversation`, the post failing when `fail` is set.
        let message = |conversation: &'static str, mode: Mode, fail: bool| {
            let (rows, posts) = (&rows, &posts);
            async move {
                let owe = owed(conversation, mode, rows.borrow().contains(conversation));
                let post = async move {
                    if fail {
                        return Err(AppError::Unavailable("slack down".into()));
                    }
                    posts.borrow_mut().push(conversation.to_owned());
                    Ok(())
                };
                let record = async move {
                    rows.borrow_mut().insert(conversation.to_owned());
                    Ok(())
                };
                once(owe, post, record).await
            }
        };
        assert!(message("C1", Mode::On, false).await.unwrap());
        assert!(!message("C1", Mode::On, false).await.unwrap());
        // A failed post leaves no row, so the next message tries again.
        assert!(message("C2", Mode::On, true).await.is_err());
        assert!(!rows.borrow().contains("C2"));
        assert!(message("C2", Mode::On, false).await.unwrap());
        // Shadow reads, so it is told; off and direct messages never are.
        assert!(message("C3", Mode::Shadow, false).await.unwrap());
        assert!(!message("C4", Mode::Off, false).await.unwrap());
        assert!(!message("D1", Mode::On, false).await.unwrap());
        assert_eq!(*posts.borrow(), ["C1", "C2", "C3"]);
        assert!(
            NOTICE.contains("Mention me")
                && NOTICE.contains("direct message")
                && NOTICE.contains("Remove me")
        );
    }
}
