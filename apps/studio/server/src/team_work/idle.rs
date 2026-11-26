//! Telling a thread's creator it went Idle.
//!
//! A thread's status is worked out on read, so nothing happens when it crosses 24 quiet hours.
//! This task finds, every ten minutes, the threads that
//! crossed it since their last activity and have not been told about for this stretch, and keeps
//! one `thread_idle_notices` row for each. New activity makes the row older than the thread's last
//! activity, so the next quiet stretch is told again. The notice is stored and shown on the thread
//! (its status line says its creator was told), and is an `idle` entry on its conversation addressed
//! to the creator, delivered by the existing flow.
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
        "SELECT r.id,COALESCE(w.actor_id,r.creator_id) AS creator,r.org_id,r.project_id,{last} AS last FROM resources r LEFT JOIN team_work w ON w.thread_id=r.id LEFT JOIN thread_idle_notices n ON n.thread_id=r.id \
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
///
/// The notice is an `idle` entry on the thread's conversation, addressed to the creator, so it
/// reaches them as every other entry does (`thread.activity`, or Slack when they chose it). The
/// entry and the `thread_idle_notices` row are written together: a failure writes neither, and the
/// next run tries again.
pub(crate) async fn notify(state: &AppState) -> AppResult<usize> {
    let rows: Vec<Candidate> = sqlx::query_as(&candidates()).fetch_all(&state.pool).await?;
    if rows.is_empty() {
        return Ok(0);
    }
    let ids: Vec<Uuid> = rows.iter().map(|c| c.id).collect();
    let (attention, _) = {
        let mut conn = state.pool.acquire().await?;
        attention::projections_in_tx(&mut conn, &ids, Uuid::nil()).await?
    };
    let mut told = 0;
    for candidate in rows
        .into_iter()
        .filter(|c| idle_attention(attention.get(&c.id)))
    {
        match tell(state, &candidate).await {
            Ok(()) => told += 1,
            Err(error) => {
                tracing::warn!(%error, thread = %candidate.id, "An idle thread notice could not be recorded; it will be tried again")
            }
        }
    }
    Ok(told)
}

#[derive(sqlx::FromRow)]
pub(super) struct Candidate {
    pub(super) id: Uuid,
    pub(super) creator: Uuid,
    pub(super) org_id: Uuid,
    pub(super) project_id: Option<Uuid>,
    pub(super) last: chrono::DateTime<chrono::Utc>,
}

pub(super) async fn tell(state: &AppState, thread: &Candidate) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    crate::thread_conversation::record(
        &mut tx,
        crate::thread_conversation::Entry {
            org: thread.org_id,
            project: thread.project_id,
            thread: Some(thread.id),
            actor: None,
            kind: "idle",
            subject: None,
            addressed: vec![thread.creator],
            body: None,
            data: json!({}),
            operation: format!("idle:{}:{}", thread.id, thread.last.timestamp_micros()),
        },
    )
    .await?;
    sqlx::query(
        "INSERT INTO thread_idle_notices(thread_id,recipient_id) VALUES($1,$2) \
         ON CONFLICT (thread_id) DO UPDATE SET recipient_id=EXCLUDED.recipient_id,notified_at=now()",
    )
    .bind(thread.id)
    .bind(thread.creator)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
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
