//! Durable, bounded evidence for dreaming. Only a person's own human-sourced messages
//! in a conversation private to them are captured, and only while they have dreaming
//! enabled. Excerpts are cleared once settled or expired; overflow, expiry and capture
//! failures are counted where `memory.dreaming` status reports them.
use super::store::Scope;
use crate::{AppState, error::AppResult};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

/// Characters retained from one message.
pub const EXCERPT: usize = 2_000;
/// Evidence per owner that waits for a run, and as much again set aside; older items beyond this
/// are dropped, counted and logged.
pub const PENDING_LIMIT: i64 = 200;
/// Unprocessed evidence expires after this many days.
pub const RETENTION_DAYS: i64 = 14;

/// Called after a human message was accepted for delivery. Never fails the send: a
/// capture error is logged and counted so status shows that learning missed input.
pub async fn capture_message(
    state: &AppState,
    org: Uuid,
    owner: Uuid,
    conversation: Uuid,
    operation: &str,
    text: &str,
) {
    if let Err(error) = try_capture(state, org, owner, conversation, operation, text).await {
        tracing::warn!(%error, %conversation, "Memory evidence capture failed");
        let counted = sqlx::query("UPDATE memory_dream_owners SET capture_failures=capture_failures+1,updated_at=now() WHERE org_id=$1 AND owner_id=$2")
            .bind(org).bind(owner).execute(&state.pool).await;
        if let Err(error) = counted {
            tracing::error!(%error, "Memory evidence capture failure could not be recorded");
        }
    }
}

async fn try_capture(
    state: &AppState,
    org: Uuid,
    owner: Uuid,
    conversation: Uuid,
    operation: &str,
    text: &str,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    // Dreaming is on for every member unless they turned it off in Studio. The first
    // capture enrols them; their first run is one cadence later, not immediately.
    sqlx::query("INSERT INTO memory_dream_owners(org_id,owner_id,next_due_at) VALUES($1,$2,now()+make_interval(hours=>$3)) ON CONFLICT(org_id,owner_id) DO NOTHING")
        .bind(org).bind(owner).bind(super::dreaming::CADENCE_HOURS).execute(&mut *tx).await?;
    // Only the person's own Chief sessions (`super::own_session`): private, threadless, in
    // one of their projects, not one of Studio's isolated conversations.
    let eligible: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_conversations c JOIN resources r ON r.id=c.id JOIN memory_dream_owners d ON d.org_id=c.org_id AND d.owner_id=c.creator_id AND d.enabled WHERE c.id=$1 AND c.org_id=$2 AND c.creator_id=$3 AND c.thread_id IS NULL AND c.project_id IS NOT NULL AND NOT c.isolated AND c.application_id='system-agent' AND r.private)")
        .bind(conversation).bind(org).bind(owner).fetch_one(&mut *tx).await?;
    if !eligible {
        return Ok(());
    }
    let excerpt: String = text.chars().take(EXCERPT).collect();
    sqlx::query("INSERT INTO memory_evidence(id,org_id,owner_id,conversation_id,source_operation_id,excerpt,digest,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,now()+make_interval(days=>$8)) ON CONFLICT(org_id,owner_id,conversation_id,source_operation_id) DO NOTHING")
        .bind(Uuid::new_v4()).bind(org).bind(owner).bind(conversation).bind(operation)
        .bind(&excerpt).bind(super::document::digest(&excerpt)).bind(RETENTION_DAYS as i32)
        .execute(&mut *tx).await?;
    // What is set aside takes no room from what waits.
    drop_over_limit(&mut tx, org, owner, &super::dreaming::ready()).await?;
    tx.commit().await?;
    Ok(())
}

/// Keeps the newest `PENDING_LIMIT` of the owner's evidence that `which` selects. The text of the
/// rest is deleted, counted in the owner's status and logged.
pub(super) async fn drop_over_limit(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    owner: Uuid,
    which: &str,
) -> AppResult<()> {
    let dropped = sqlx::query(&format!("UPDATE memory_evidence SET state='dropped',excerpt=NULL WHERE id IN (SELECT id FROM memory_evidence WHERE org_id=$1 AND owner_id=$2 AND {which} ORDER BY captured_at DESC,id OFFSET $3)"))
        .bind(org).bind(owner).bind(PENDING_LIMIT).execute(&mut **tx).await?.rows_affected();
    if dropped > 0 {
        sqlx::query("UPDATE memory_dream_owners SET dropped=dropped+$3,updated_at=now() WHERE org_id=$1 AND owner_id=$2")
            .bind(org).bind(owner).bind(dropped as i64).execute(&mut **tx).await?;
        tracing::warn!(%owner, dropped, limit = PENDING_LIMIT, "The oldest memory evidence over the limit was dropped");
    }
    Ok(())
}

/// Expires unprocessed evidence past retention, clearing its excerpt.
///
/// Evidence set aside is in no run that would check whose it is, so it is withdrawn here once
/// its author left the organization or its conversation is gone.
pub async fn expire(state: &AppState) -> AppResult<u64> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("UPDATE memory_evidence e SET state='revoked',excerpt=NULL WHERE e.state='pending' AND e.attempts+e.unanswered>=$1 AND (NOT EXISTS(SELECT 1 FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=e.org_id AND m.user_id=e.owner_id AND m.active AND u.active AND authz_member_valid(e.org_id,e.owner_id)) OR NOT EXISTS(SELECT 1 FROM agent_conversations c WHERE c.id=e.conversation_id AND c.creator_id=e.owner_id AND c.org_id=e.org_id))")
        .bind(super::dreaming::MAX_ATTEMPTS).execute(&mut *tx).await?;
    let rows = sqlx::query("UPDATE memory_evidence SET state='expired',excerpt=NULL WHERE state='pending' AND expires_at<=now() RETURNING org_id,owner_id")
        .fetch_all(&mut *tx).await?;
    for row in &rows {
        use sqlx::Row;
        sqlx::query("UPDATE memory_dream_owners SET expired=expired+1,updated_at=now() WHERE org_id=$1 AND owner_id=$2")
            .bind(row.get::<Uuid, _>("org_id")).bind(row.get::<Uuid, _>("owner_id")).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(rows.len() as u64)
}

/// Forgetting a fact clears any retained excerpt it cited and withdraws unprocessed ones.
pub async fn forget_cited(
    tx: &mut Transaction<'_, Postgres>,
    scope: Scope,
    refs: &[String],
) -> AppResult<()> {
    let ids: Vec<Uuid> = refs
        .iter()
        .filter_map(|r| r.strip_prefix("evidence:"))
        .filter_map(|id| id.parse().ok())
        .collect();
    if !ids.is_empty() {
        sqlx::query("UPDATE memory_evidence SET excerpt=NULL,state=CASE WHEN state='pending' THEN 'revoked' ELSE state END WHERE org_id=$1 AND owner_id=$2 AND id=ANY($3)")
            .bind(scope.org).bind(scope.owner).bind(&ids).execute(&mut **tx).await?;
    }
    Ok(())
}
