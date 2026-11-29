//! Archiving a project stops its delivery threads through the owner's stop
//! handshake and keeps each sandbox's files. An archived thread never runs or wakes again.
use super::*;

/// Operation ID of the suspension an archive records (Studio's `backstop:` prefix).
const ARCHIVED: &str = "backstop:archived";

/// Called in the archive transaction and by desired-state reconciliation for
/// earlier archives, so an environment already stuck in an archived project
/// converges too. A serving environment goes straight to `quiesced`: the
/// archive ends its turn, so there is no quiescence left to observe. The owner
/// then acknowledges and stops it (`minion::lifecycle_action`), retaining its
/// disk. An environment that never got a sandbox has nothing to keep and is retired.
pub(crate) async fn archive_in_tx(tx: &mut sqlx::PgConnection, projects: &[Uuid]) -> AppResult<()> {
    let checkpoint = super::minion::RECORDED_CHECKPOINT;
    // Record the draft this generation holds, so the stop reports it; with none
    // recorded the stop still completes (`stopped`) and the sandbox keeps the draft.
    sqlx::query(&format!("INSERT INTO team_delivery_suspensions(thread_id,generation,binding_id,operation_id,draft_checkpoint) SELECT e.thread_id,e.generation,b.id,$2,{checkpoint} FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id JOIN projects p ON p.id=w.project_id JOIN team_delivery_bindings b ON b.thread_id=e.thread_id AND b.generation=e.generation AND b.state='active' WHERE p.id=ANY($1) AND p.archived_at IS NOT NULL AND e.phase IN ('starting','active','suspend_requested') AND e.sandbox_id IS NOT NULL AND {checkpoint} IS NOT NULL ON CONFLICT DO NOTHING"))
        .bind(projects).bind(ARCHIVED).execute(&mut *tx).await?;
    sqlx::query("UPDATE team_delivery_bindings b SET state='revoked',revoked_at=now(),revoke_reason='project_archived' FROM team_work w JOIN projects p ON p.id=w.project_id WHERE b.thread_id=w.thread_id AND p.id=ANY($1) AND p.archived_at IS NOT NULL AND b.state='active'")
        .bind(projects).execute(&mut *tx).await?;
    sqlx::query("UPDATE team_delivery_environments e SET phase=CASE WHEN e.sandbox_id IS NULL AND e.phase IN ('requested','starting','active','suspend_requested') THEN 'retired' WHEN e.phase IN ('starting','active','suspend_requested') THEN 'quiesced' ELSE e.phase END,stop_requested_at=CASE WHEN e.sandbox_id IS NOT NULL AND e.phase IN ('starting','active','suspend_requested') THEN COALESCE(e.stop_requested_at,now()) ELSE e.stop_requested_at END,wake_requested_at=NULL,preview_hold_started_at=NULL,updated_at=now() FROM team_work w JOIN projects p ON p.id=w.project_id WHERE e.thread_id=w.thread_id AND p.id=ANY($1) AND p.archived_at IS NOT NULL AND (e.wake_requested_at IS NOT NULL OR e.phase IN ('requested','starting','active','suspend_requested'))")
        .bind(projects).execute(&mut *tx).await?;
    // Stored status must not keep reporting a stopped environment as running.
    sqlx::query("UPDATE team_work w SET state='blocked',updated_at=now() FROM projects p WHERE p.id=w.project_id AND p.id=ANY($1) AND p.archived_at IS NOT NULL AND w.state='running'")
        .bind(projects).execute(&mut *tx).await?;
    Ok(())
}

/// Converges every archived project's delivery threads (`archive_in_tx`).
pub(crate) async fn reconcile(pool: &sqlx::PgPool) -> AppResult<()> {
    let mut tx = pool.begin().await?;
    let archived: Vec<Uuid> = sqlx::query_scalar("SELECT DISTINCT w.project_id FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id JOIN projects p ON p.id=w.project_id WHERE p.archived_at IS NOT NULL AND (e.wake_requested_at IS NOT NULL OR e.phase IN ('requested','starting','active','suspend_requested') OR EXISTS(SELECT 1 FROM team_delivery_bindings b WHERE b.thread_id=e.thread_id AND b.state='active'))")
        .fetch_all(&mut *tx).await?;
    if !archived.is_empty() {
        archive_in_tx(&mut tx, &archived).await?;
    }
    tx.commit().await?;
    Ok(())
}
