//! When an admin chooses a two-way sync channel, each open thread that the channel syncs gets
//! its card there: the most recently updated [`LIMIT`] of them, posted in the background and
//! spread out for Slack's rate limit. Later activity keeps the cards current as before.
//!
//! A thread that already has a card in the channel, from this install or an earlier install of
//! the same Slack workspace, gets no second card. Choosing the channel again, an app update and
//! a reconnect post nothing new.
use super::super::{Install, public_origin};
use super::{AppResult, AppState, PgPool, Uuid};
use std::time::Duration;

/// The most cards one channel choice posts.
pub(crate) const LIMIT: usize = 50;
/// The most threads read before the open ones are picked. A Done thread is not open, and that is
/// only known one thread at a time.
const SCAN: i64 = 500;
/// Slack allows about one `chat.postMessage` per second per channel.
const SPACING: Duration = Duration::from_millis(1_100);

/// Threads the channel syncs that are not closed or released, have no card in the channel yet
/// (a card left there when the list moved away and back counts)
/// and that `reader` (the admin who chose the channel; the feed acts as them) can read. Most
/// recently updated first, at most [`SCAN`].
pub(crate) async fn candidates(
    pool: &PgPool,
    install: Uuid,
    channel: &str,
    reader: Uuid,
) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "WITH i AS (SELECT * FROM chat_installs WHERE id=$1 AND revoked_at IS NULL), \
         candidates AS MATERIALIZED ( \
           SELECT r.id, r.org_id, r.updated_at FROM i \
           JOIN resources r ON r.org_id=i.org_id \
           JOIN workspace_threads t ON t.id=r.id \
           JOIN projects p ON p.id=r.project_id AND p.archived_at IS NULL \
           LEFT JOIN slack_thread_list_project_channels pc ON pc.install_id=i.id AND pc.project_id=p.id \
           LEFT JOIN thread_closures k ON k.thread_id=r.id \
           WHERE (CASE WHEN pc.project_id IS NULL THEN i.thread_list_channel ELSE pc.channel_id END)=$2 \
             AND t.phase NOT IN ('released','closed') AND k.state IS DISTINCT FROM 'closed' \
             AND NOT EXISTS( \
               SELECT 1 FROM slack_thread_list_rows w \
               JOIN chat_installs wi ON wi.id=w.install_id \
               WHERE w.resource_id=r.id AND (w.channel_id=$2 OR w.retired_channel=$2) AND wi.org_id=i.org_id \
                 AND wi.provider=i.provider AND wi.workspace_id IS NOT DISTINCT FROM i.workspace_id)), \
         permitted AS MATERIALIZED ( \
           SELECT p.id FROM (SELECT org_id, array_agg(id) ids FROM candidates GROUP BY org_id) o \
           CROSS JOIN LATERAL authz_permitted_resources(o.org_id,$3,o.ids,'read') p(id)) \
         SELECT c.id FROM candidates c WHERE c.id IN (SELECT id FROM permitted) \
         ORDER BY c.updated_at DESC, c.id LIMIT $4",
    )
    .bind(install)
    .bind(channel)
    .bind(reader)
    .bind(SCAN)
    .fetch_all(pool)
    .await?)
}

/// The sync channel's intro. When more threads are open than one choice posts, it says so and
/// links the thread list.
pub(crate) fn intro(public_origin: &str, more_than_limit: bool) -> String {
    let base = "This channel stays in sync both ways. Each open thread gets a message. Reply under it to comment. Mention me to ask.";
    if !more_than_limit {
        return base.to_owned();
    }
    format!(
        "{base} Up to the {LIMIT} most recently updated open threads get one now; the others get one when they next change. <{}/#threads|See all threads in Hamster>",
        public_origin.trim_end_matches('/')
    )
}

/// Introduces a newly chosen channel, then posts its cards, in the background so saving the
/// channel stays fast. The intro posts once per channel; the cards skip threads already there.
pub(crate) fn spawn(state: &AppState, install: Install, channel: String, reader: Uuid) {
    let state = state.clone();
    studio_core::db_pool::spawn("thread list backfill", async move {
        let threads = match candidates(&state.pool, install.id, &channel, reader).await {
            Ok(threads) => open(&state.pool, threads).await,
            Err(error) => {
                tracing::warn!(%error, install = %install.id, channel, "thread list backfill could not list threads");
                Vec::new()
            }
        };
        let text = intro(&public_origin(&state), threads.len() > LIMIT);
        super::post_channel_intro(&state.pool, &install, super::LIST_INTRO, &channel, &text).await;
        let tried = run(
            &state,
            &install,
            &channel,
            &threads[..threads.len().min(LIMIT)],
        )
        .await;
        tracing::info!(install = %install.id, channel, tried, "thread list backfill finished");
    });
}

/// The open threads among `threads`, in order, at most one more than [`LIMIT`] so the intro
/// knows whether more are open than get a card. Done threads are not open.
async fn open(pool: &PgPool, threads: Vec<Uuid>) -> Vec<Uuid> {
    let mut open = Vec::new();
    for thread in threads {
        if open.len() > LIMIT {
            break;
        }
        match super::load_thread_snapshot(pool, thread).await {
            Ok(Some(snapshot)) if !snapshot.meta.done && !snapshot.meta.closed => open.push(thread),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, %thread, "thread list backfill could not read a thread");
            }
        }
    }
    open
}

/// Whether the install's list still sends `project` to `channel`. False once an admin chose
/// another channel, turned the project or the list Off, or the install was replaced.
pub(crate) async fn still_routed(
    pool: &PgPool,
    install: Uuid,
    project: Uuid,
    channel: &str,
) -> AppResult<bool> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_installs WHERE id=$1 AND revoked_at IS NULL)",
    )
    .bind(install)
    .fetch_one(pool)
    .await?;
    if !active {
        return Ok(false);
    }
    let default = super::channel(pool, install).await?;
    let routed =
        super::resolve_channel_for_project(pool, install, default.as_deref(), Some(project))
            .await?;
    Ok(routed.as_deref() == Some(channel))
}

/// Posts a card for each thread in `threads`. Returns how many it tried. A failed card is
/// logged and skipped; the thread's next activity tries again. The run stops when the channel
/// no longer syncs the thread's project, so a channel change mid-run posts nothing more here.
async fn run(state: &AppState, install: &Install, channel: &str, threads: &[Uuid]) -> usize {
    let origin = public_origin(state);
    // One Slack channel check for the whole run, not one per card.
    let mut cache = super::SweepCache {
        // A run may wait a little for another Studio writing the same card, unlike the sweep.
        card_lock_wait: Some(super::CARD_LOCK_WAIT),
        ..Default::default()
    };
    let mut tried = 0;
    for &thread in threads {
        let snapshot = match super::load_thread_snapshot(&state.pool, thread).await {
            Ok(Some(snapshot)) if !snapshot.meta.done && !snapshot.meta.closed => snapshot,
            Ok(_) => continue,
            Err(error) => {
                tracing::warn!(%error, %thread, "thread list backfill could not read a thread");
                continue;
            }
        };
        if tried > 0 {
            tokio::time::sleep(SPACING).await;
        }
        match still_routed(&state.pool, install.id, snapshot.project_id, channel).await {
            Ok(true) => {}
            Ok(false) => break,
            Err(error) => {
                tracing::warn!(%error, install = %install.id, "thread list backfill could not read the channel");
                break;
            }
        }
        tried += 1;
        let url = super::thread_url_for_origin(&origin, thread);
        let card = super::channel_parent_card(
            &snapshot.title,
            &snapshot.effective_phase,
            &url,
            &snapshot.meta,
        );
        // A bare `thread.updated` names no change, so only the card is posted, no reply.
        let event = serde_json::json!({"name": "thread.updated", "data": {"threadId": thread}});
        if let Err(error) = super::show_in_list_with_cache(
            state,
            install,
            channel,
            thread,
            Some(snapshot.project_id),
            &snapshot.title,
            &snapshot.effective_phase,
            &url,
            &card,
            &event,
            &mut cache,
        )
        .await
        {
            tracing::warn!(%error, %thread, install = %install.id, "thread list backfill skipped a card");
            // A channel that stops mid-run (archived, app removed) fails here.
            if super::is_permanent_list_error(&error) {
                break;
            }
        }
        // The channel was already stopped when the run began (the first card checked it and
        // told its admins): the rest would post nothing, so do not wait through them.
        if matches!(
            cache.channel_stops.get(&(install.id, channel.to_owned())),
            Some(Some(_))
        ) {
            break;
        }
    }
    tried
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intro_names_the_limit_and_links_the_thread_list_only_when_more_are_open() {
        let short = intro("https://h.example/", false);
        assert!(short.contains("Each open thread gets a message."));
        assert!(!short.contains("#threads"));
        let long = intro("https://h.example/", true);
        assert!(long.contains("Up to the 50 most recently updated open threads"));
        assert!(long.contains("<https://h.example/#threads|See all threads in Hamster>"));
    }

    async fn thread(
        pool: &PgPool,
        org: Uuid,
        project: Uuid,
        owner: Uuid,
        phase: &str,
        age_minutes: i32,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id,updated_at) VALUES($1,$2,$3,$3,'thread','{}',$4,now()-make_interval(mins=>$5))")
            .bind(id)
            .bind(org)
            .bind(project)
            .bind(owner)
            .bind(age_minutes)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'T','B',$2)")
            .bind(id)
            .bind(phase)
            .execute(pool)
            .await?;
        Ok(id)
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_backfill_lists_open_readable_threads_without_a_card_newest_first()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("slack_thread_list_backfill", |pool| async move {
            let state = super::super::tests::test_state(pool.clone()).await;
            let owner = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Ada')")
                .bind(owner)
                .execute(&pool)
                .await?;
            let org = state.authz.bootstrap_org(owner).await?;
            let mut projects = Vec::new();
            for name in ["Synced", "Off", "Elsewhere"] {
                let project = Uuid::new_v4();
                sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
                    .bind(project)
                    .bind(org)
                    .bind(name)
                    .bind(format!("p-{project}"))
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
                    .bind(project)
                    .bind(org)
                    .bind(owner)
                    .execute(&pool)
                    .await?;
                projects.push(project);
            }
            let (synced, off, elsewhere) = (projects[0], projects[1], projects[2]);
            let (earlier, install) = (Uuid::new_v4(), Uuid::new_v4());
            for (id, revoked) in [(earlier, true), (install, false)] {
                sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,thread_list_channel,revoked_at) VALUES($1,$2,'slack','T1','UBOT',$3,9,'C9',CASE WHEN $4 THEN now() END)")
                    .bind(id)
                    .bind(org)
                    .bind(format!("ref-{id}"))
                    .bind(revoked)
                    .execute(&pool)
                    .await?;
            }
            sqlx::query("INSERT INTO slack_thread_list_project_channels(install_id,project_id,channel_id) VALUES($1,$2,NULL),($1,$3,'C7')")
                .bind(install)
                .bind(off)
                .bind(elsewhere)
                .execute(&pool)
                .await?;

            // 53 open threads in the synced project, newest first by index.
            let mut open = Vec::new();
            for age in 0..53 {
                open.push(thread(&pool, org, synced, owner, "discovery", age).await?);
            }
            // Released, closed and Off-routed threads are never listed.
            thread(&pool, org, synced, owner, "released", 1).await?;
            let closed = thread(&pool, org, synced, owner, "building", 1).await?;
            sqlx::query("INSERT INTO thread_closures(thread_id,state,reason) VALUES($1,'closed','finished')")
                .bind(closed)
                .execute(&pool)
                .await?;
            thread(&pool, org, off, owner, "discovery", 1).await?;
            let routed = thread(&pool, org, elsewhere, owner, "discovery", 1).await?;
            // A card this install posted, and one an earlier install of the workspace posted.
            for (by, resource) in [(install, open[0]), (earlier, open[1])] {
                sqlx::query("INSERT INTO slack_thread_list_rows(install_id,resource_id,channel_id,parent_ts,parent_body_hash) VALUES($1,$2,'C9','1.1','h')")
                    .bind(by)
                    .bind(resource)
                    .execute(&pool)
                    .await?;
            }

            let listed = candidates(&pool, install, "C9", owner).await?;
            assert_eq!(listed, open[2..].to_vec());
            assert!(listed.len() > LIMIT);
            assert_eq!(candidates(&pool, install, "C7", owner).await?, vec![routed]);

            // A card posted since then is not listed again.
            sqlx::query("INSERT INTO slack_thread_list_rows(install_id,resource_id,channel_id,parent_ts,parent_body_hash) VALUES($1,$2,'C9','1.2','h')")
                .bind(install)
                .bind(open[2])
                .execute(&pool)
                .await?;
            assert_eq!(candidates(&pool, install, "C9", owner).await?, open[3..].to_vec());

            // A card in another channel does not count: a channel change posts it again.
            sqlx::query("UPDATE slack_thread_list_rows SET channel_id='C1' WHERE resource_id=$1")
                .bind(open[2])
                .execute(&pool)
                .await?;
            assert_eq!(candidates(&pool, install, "C9", owner).await?, open[2..].to_vec());

            // A card the list left in C9 when it moved to C1 still counts: moving back to C9
            // posts no second card there.
            sqlx::query("UPDATE slack_thread_list_rows SET retired_channel='C9', retired_parent_ts='1.2' WHERE resource_id=$1")
                .bind(open[2])
                .execute(&pool)
                .await?;
            assert_eq!(candidates(&pool, install, "C9", owner).await?, open[3..].to_vec());

            // A run keeps posting only while the channel still syncs the project.
            assert!(still_routed(&pool, install, synced, "C9").await?);
            assert!(!still_routed(&pool, install, off, "C9").await?);
            assert!(still_routed(&pool, install, elsewhere, "C7").await?);
            assert!(!still_routed(&pool, install, elsewhere, "C9").await?);
            sqlx::query("UPDATE chat_installs SET thread_list_channel='C5' WHERE id=$1")
                .bind(install)
                .execute(&pool)
                .await?;
            assert!(!still_routed(&pool, install, synced, "C9").await?);
            assert!(still_routed(&pool, install, synced, "C5").await?);
            sqlx::query("UPDATE chat_installs SET revoked_at=now() WHERE id=$1")
                .bind(install)
                .execute(&pool)
                .await?;
            assert!(!still_routed(&pool, install, synced, "C5").await?);
            assert!(!still_routed(&pool, install, elsewhere, "C7").await?);
            sqlx::query("UPDATE chat_installs SET revoked_at=NULL, thread_list_channel='C9' WHERE id=$1")
                .bind(install)
                .execute(&pool)
                .await?;

            // A person who cannot read the threads lists none.
            let stranger = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Eve')")
                .bind(stranger)
                .execute(&pool)
                .await?;
            assert!(candidates(&pool, install, "C9", stranger).await?.is_empty());
            Ok(())
        })
        .await
    }
}
