//! Telling a thread's creator it went Idle.
//!
//! A thread's status is worked out on read, so nothing happens when it crosses 24 quiet hours.
//! This task finds, every ten minutes and in two statements for the whole batch, the threads that
//! crossed it since their last activity and have not been told about for this stretch, and keeps
//! one `thread_idle_notices` row for each. New activity makes the row older than the thread's last
//! activity, so the next quiet stretch is told again. The notice is stored and shown on the thread
//! (its status line says its creator was told), and goes as a Slack DM when the creator's Slack is
//! linked (`chat::direct_message`). Studio has no in-app inbox yet.
use super::*;

const EVERY: std::time::Duration = std::time::Duration::from_secs(600);
/// Threads quiet for longer than this are old news, not newly idle.
const NEWLY_IDLE_WITHIN: &str = "14 days";
const BATCH: i64 = 200;

/// Threads quiet for 24 hours, not finished, closed out or set by hand since, with some sign of
/// work, and not yet told about for this stretch.
fn candidates() -> String {
    let last = format!(
        "GREATEST(r.updated_at,COALESCE(w.updated_at,r.updated_at),COALESCE((SELECT max(e.created_at) FROM thread_activity e WHERE e.thread_id=r.id AND e.kind IN ({})),r.updated_at))",
        super::attention::WORK_KINDS
    );
    format!(
        "SELECT r.id,COALESCE(w.actor_id,r.creator_id) AS creator FROM resources r LEFT JOIN team_work w ON w.thread_id=r.id LEFT JOIN thread_idle_notices n ON n.thread_id=r.id \
         WHERE r.kind='thread' AND COALESCE(w.actor_id,r.creator_id) IS NOT NULL AND {last}<now()-interval '24 hours' AND {last}>now()-interval '{NEWLY_IDLE_WITHIN}' \
         AND (n.thread_id IS NULL OR n.notified_at<{last}) AND COALESCE(w.state,'') NOT IN ('completed','stopped','failed') \
         AND (w.thread_id IS NOT NULL OR EXISTS(SELECT 1 FROM thread_activity e WHERE e.thread_id=r.id AND e.kind IN ({kinds})) OR EXISTS(SELECT 1 FROM workspace_artifacts a WHERE a.thread_id=r.id)) \
         AND NOT EXISTS(SELECT 1 FROM thread_closeouts c WHERE c.thread_id=r.id) \
         AND NOT EXISTS(SELECT 1 FROM thread_status_overrides o WHERE o.thread_id=r.id AND o.set_at>={last}) \
         ORDER BY {last} DESC LIMIT {BATCH}",
        kinds = super::attention::WORK_KINDS
    )
}

/// Whether a thread's attention is waiting on nobody and not finished: with 24 quiet hours, Idle.
/// No attention is a record thread with nothing open.
fn idle_attention(attention: Option<&Value>) -> bool {
    attention.is_none_or(|a| a["state"] == "Working" && a["waitingFor"].is_null())
}

/// Tells the creators of the newly idle threads, once for each. Returns how many.
pub(crate) async fn notify(state: &AppState) -> AppResult<usize> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(&candidates()).fetch_all(&state.pool).await?;
    if rows.is_empty() {
        return Ok(0);
    }
    let ids: Vec<Uuid> = rows.iter().map(|(id, _)| *id).collect();
    let (attention, _) = {
        let mut conn = state.pool.acquire().await?;
        attention::projections_in_tx(&mut conn, &ids, Uuid::nil()).await?
    };
    let (threads, recipients): (Vec<Uuid>, Vec<Uuid>) = rows
        .into_iter()
        .filter(|(id, _)| idle_attention(attention.get(id)))
        .unzip();
    if threads.is_empty() {
        return Ok(0);
    }
    sqlx::query(
        "INSERT INTO thread_idle_notices(thread_id,recipient_id) SELECT * FROM unnest($1::uuid[],$2::uuid[]) \
         ON CONFLICT (thread_id) DO UPDATE SET recipient_id=EXCLUDED.recipient_id,notified_at=now()",
    )
    .bind(&threads)
    .bind(&recipients)
    .execute(&state.pool)
    .await?;
    // The notice is stored; a Slack DM goes too when the creator's Slack is linked.
    for (thread, creator) in threads.iter().zip(&recipients) {
        let text = format!(
            "Your thread \"{}\" went idle: it has had no activity for 24 hours. {}",
            super::actions::thread_title(state, *thread).await,
            super::actions::thread_link(state, *thread)
        );
        if let Err(error) = crate::chat::direct_message(state, *creator, &text).await {
            tracing::warn!(%error, "An idle thread notice could not be sent by Slack");
        }
    }
    Ok(threads.len())
}

/// Runs `notify` every ten minutes while Studio runs.
pub(crate) async fn keep_idle_notices(state: AppState) {
    loop {
        match notify(&state).await {
            Ok(0) => {}
            Ok(count) => tracing::info!(count, "Told thread creators their threads went idle"),
            Err(error) => tracing::warn!(%error, "Idle thread notices could not be kept"),
        }
        tokio::time::sleep(EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_threads_waiting_on_nobody_and_unfinished_go_idle() {
        assert!(idle_attention(None));
        assert!(idle_attention(Some(
            &json!({"state":"Working","waitingFor":null})
        )));
        assert!(!idle_attention(Some(
            &json!({"state":"Working","waitingFor":{"kind":"question","actionRequired":true}})
        )));
        assert!(!idle_attention(Some(
            &json!({"state":"Needs you","waitingFor":null})
        )));
        assert!(!idle_attention(Some(
            &json!({"state":"Done","waitingFor":null})
        )));
    }
}
