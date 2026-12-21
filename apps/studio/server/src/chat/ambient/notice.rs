//! The one-time channel notice (features/slack-and-teams-team-bots.md, section 10): when the
//! bot first joins a channel, it posts one notice there that it reads the channel. A row in
//! `chat_channel_notices` is the proof it was posted; it is written only after the post
//! succeeds, so a failed post is tried again on a later join or the next kept event. The notice is never posted as
//! the reply to an @mention, and never when the channel already has an intro, including the
//! decisions-channel or thread-sync channel intro.

use super::super::channels::{self, Mode};
use crate::{AppState, error::AppResult};
use std::future::Future;
use uuid::Uuid;

pub(super) const NOTICE: &str = concat!(
    "Hi! I'm ",
    studio_core::product_name!(),
    " — I'll quietly follow along here and chime in with a short note when something connects to your team's work. You can also @mention or DM me anytime. Remove me from this channel if you'd rather I stay out."
);

/// Posts the notice in the background, so the provider's acknowledgement does not wait.
pub(super) fn spawn(state: &AppState, install: Uuid, conversation: &str) {
    let (state, conversation) = (state.clone(), conversation.to_owned());
    tokio::spawn(async move {
        if let Err(error) = post_once(&state, install, &conversation).await {
            tracing::warn!(%install, %error, "channel notice not posted; a later join or kept event tries again");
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

/// Whether this channel already received the general notice, or already has a decisions-channel
/// or thread-sync channel intro, on this install or an earlier install for the same
/// organization, provider and workspace (such as before a disconnect and fresh reinstall).
async fn already_posted(
    conn: &mut sqlx::PgConnection,
    install: Uuid,
    conversation: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS( \
            SELECT 1 \
            FROM chat_channel_notices n \
            JOIN chat_installs prev ON prev.id = n.install_id \
            JOIN chat_installs cur ON cur.id = $1 \
            WHERE n.conversation_id = $2 \
              AND prev.org_id = cur.org_id \
              AND prev.provider = cur.provider \
              AND prev.workspace_id = cur.workspace_id \
        ) OR EXISTS( \
            SELECT 1 \
            FROM chat_installs cur \
            JOIN chat_installs prev ON prev.org_id = cur.org_id \
              AND prev.provider = cur.provider \
              AND prev.workspace_id = cur.workspace_id \
            WHERE cur.id = $1 \
              AND ( \
                ('alignment:' || $2) = ANY(COALESCE(prev.channel_intros, '{}')) \
                OR ('list:' || $2) = ANY(COALESCE(prev.channel_intros, '{}')) \
                OR prev.alignment_channel = $2 \
                OR prev.thread_list_channel = $2 \
                OR EXISTS( \
                    SELECT 1 FROM slack_thread_list_project_channels pc \
                    WHERE pc.install_id = prev.id AND pc.channel_id = $2 \
                ) \
                OR EXISTS( \
                    SELECT 1 FROM slack_alignment_project_channels ac \
                    WHERE ac.install_id = prev.id AND ac.channel_id = $2 \
                ) \
              ) \
        )",
    )
    .bind(install)
    .bind(conversation)
    .fetch_one(conn)
    .await?)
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
    let posted = already_posted(&mut tx, install, conversation).await?;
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
        assert!(NOTICE.contains(studio_core::PRODUCT_NAME));
        assert!(!NOTICE.contains("English"));
        assert!(NOTICE.contains("@mention"));
        assert!(NOTICE.contains("DM"));
        assert!(NOTICE.contains("Remove me from this channel"));
        assert!(!NOTICE.contains("Studio") && !NOTICE.contains("Supabuild"));
        // An @mention is never the occasion for this notice: it is owed only for a channel
        // that has not already been introduced.
        assert!(!owed("C1", Mode::On, true));
        assert!(!owed("D1", Mode::On, false));
        // A later kept event retries only while no notice row exists.
        assert!(owed("C2", Mode::On, false));
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_channel_notice_deduplicates_across_reinstall_and_disconnect()
    -> anyhow::Result<()> {
        use super::super::super::{
            Connected, Provider,
            setup::{Swap, swap},
        };

        studio_db::test_util::isolated("chat_channel_notice_reinstall", |pool| async move {
            let org_a = Uuid::new_v4();
            let org_b = Uuid::new_v4();
            for (org, slug) in [(org_a, "org-a"), (org_b, "org-b")] {
                sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,$2,$3)")
                    .bind(org)
                    .bind(slug)
                    .bind(format!("{slug}-{org}"))
                    .execute(&pool)
                    .await?;
            }

            let install_1 = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference) VALUES($1,$2,'slack','T1','UBOT1','tok-1')")
                .bind(install_1)
                .bind(org_a)
                .execute(&pool)
                .await?;

            // Before posting, channel C1 has no notice.
            let mut conn = pool.acquire().await?;
            assert!(!already_posted(&mut conn, install_1, "C1").await?);
            sqlx::query("INSERT INTO chat_channel_notices(install_id,conversation_id) VALUES($1,'C1')")
                .bind(install_1)
                .execute(&mut *conn)
                .await?;
            assert!(already_posted(&mut conn, install_1, "C1").await?);
            assert!(!already_posted(&mut conn, install_1, "C2").await?);
            // A decisions-channel intro already on C3 means the general notice is not owed.
            sqlx::query(
                "UPDATE chat_installs SET channel_intros=array_append(COALESCE(channel_intros,'{}'),'alignment:C3') WHERE id=$1",
            )
            .bind(install_1)
            .execute(&mut *conn)
            .await?;
            assert!(already_posted(&mut conn, install_1, "C3").await?);
            // A thread-list intro already on C4, or C4 configured as the list channel, skips
            // the general notice.
            sqlx::query(
                "UPDATE chat_installs SET channel_intros=array_append(COALESCE(channel_intros,'{}'),'list:C4'), thread_list_channel='C5' WHERE id=$1",
            )
            .bind(install_1)
            .execute(&mut *conn)
            .await?;
            assert!(already_posted(&mut conn, install_1, "C4").await?);
            assert!(already_posted(&mut conn, install_1, "C5").await?);
            drop(conn);

            // 1. In-place app update (same workspace) migrates chat_channel_notices to the new install.
            let install_2 = Uuid::new_v4();
            let same_ws = Connected {
                workspace_id: "T1".into(),
                workspace_name: "Acme".into(),
                app_user_id: "UBOT2".into(),
            };
            let mut tx = pool.begin().await?;
            swap(
                &mut tx,
                Swap {
                    org: org_a,
                    provider: Provider::Slack,
                    install: install_2,
                    token_ref: "tok-2".into(),
                    verification_ref: None,
                    connected: &same_ws,
                    app: None,
                },
            )
            .await?;
            tx.commit().await?;

            let migrated: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM chat_channel_notices WHERE install_id=$1 AND conversation_id='C1'",
            )
            .bind(install_2)
            .fetch_one(&pool)
            .await?;
            assert_eq!(migrated, 1);

            let mut conn = pool.acquire().await?;
            assert!(already_posted(&mut conn, install_2, "C1").await?);
            drop(conn);

            // 2. Disconnect (revokes active install) + fresh install in the same org & workspace
            //    must still treat C1 as already notified.
            sqlx::query("UPDATE chat_installs SET revoked_at=now() WHERE id=$1")
                .bind(install_2)
                .execute(&pool)
                .await?;
            let install_3 = Uuid::new_v4();
            let mut tx = pool.begin().await?;
            swap(
                &mut tx,
                Swap {
                    org: org_a,
                    provider: Provider::Slack,
                    install: install_3,
                    token_ref: "tok-3".into(),
                    verification_ref: None,
                    connected: &same_ws,
                    app: None,
                },
            )
            .await?;
            tx.commit().await?;

            let mut conn = pool.acquire().await?;
            assert!(already_posted(&mut conn, install_3, "C1").await?);
            assert!(!already_posted(&mut conn, install_3, "C2").await?);
            drop(conn);

            // 3. Reconnecting to a DIFFERENT workspace (T2) must NOT suppress the notice.
            let install_4 = Uuid::new_v4();
            let other_ws = Connected {
                workspace_id: "T2".into(),
                workspace_name: "Other".into(),
                app_user_id: "UBOT4".into(),
            };
            let mut tx = pool.begin().await?;
            swap(
                &mut tx,
                Swap {
                    org: org_a,
                    provider: Provider::Slack,
                    install: install_4,
                    token_ref: "tok-4".into(),
                    verification_ref: None,
                    connected: &other_ws,
                    app: None,
                },
            )
            .await?;
            tx.commit().await?;

            let mut conn = pool.acquire().await?;
            assert!(!already_posted(&mut conn, install_4, "C1").await?);
            drop(conn);

            // 4. A different org with the same workspace id (T1) must NOT suppress the notice.
            let install_other_org = Uuid::new_v4();
            sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference) VALUES($1,$2,'slack','T1','UBOTB','tok-b')")
                .bind(install_other_org)
                .bind(org_b)
                .execute(&pool)
                .await?;
            let mut conn = pool.acquire().await?;
            assert!(!already_posted(&mut conn, install_other_org, "C1").await?);
            Ok(())
        })
        .await
    }
}
