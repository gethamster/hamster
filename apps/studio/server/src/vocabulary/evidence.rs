//! What vocabulary learning reads (ADR 0012): people's own messages to Chief, typed or
//! relayed by their own agent over MCP, in project threads (shared) and in their own Chief
//! sessions (private to them), the code's
//! inventory as it changes, and names delivery had to invent. Bounded and expiring;
//! excerpts are cleared once settled. Capture never fails the send.
use super::settings;
use crate::{AppState, error::AppResult, evidence_support as support};
use sqlx::Row;
use uuid::Uuid;

/// Characters retained from one message.
pub const EXCERPT: usize = 2_000;
/// Pending evidence per project; older items beyond this are dropped and counted.
pub const PENDING_LIMIT: i64 = 500;
/// Unprocessed evidence expires after this many days.
pub const RETENTION_DAYS: i32 = 30;

/// Where one captured item came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// A person's message in a project thread: shared with the project.
    Thread,
    /// A person's message in their own Chief session: private to them.
    Personal,
    /// A change in the project's code inventory.
    Inventory,
    /// A name delivery had to invent.
    Delivery,
    /// A glossary or document the team keeps as code, approved by an operator.
    Knowledge,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Thread => "thread",
            Self::Personal => "personal",
            Self::Inventory => "inventory",
            Self::Delivery => "delivery",
            Self::Knowledge => "knowledge",
        }
    }
    pub fn private(self) -> bool {
        self == Self::Personal
    }
}

/// Called after a person's message was accepted for delivery: typed by them, or an ask their
/// own agent relayed over MCP. Delivery's own team messages are never captured.
pub async fn capture_message(
    state: &AppState,
    org: Uuid,
    author: Uuid,
    conversation: Uuid,
    operation: &str,
    text: &str,
) {
    if let Err(error) = try_capture_message(state, org, author, conversation, operation, text).await
    {
        tracing::warn!(%error, %conversation, "Vocabulary evidence capture failed");
        if let Ok(Some(project)) = sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT project_id FROM agent_conversations WHERE id=$1",
        )
        .bind(conversation)
        .fetch_optional(&state.pool)
        .await
        .map(Option::flatten)
        {
            let _ = sqlx::query("UPDATE vocabulary_settings SET capture_failures=capture_failures+1,updated_at=now() WHERE project_id=$1")
                .bind(project)
                .execute(&state.pool)
                .await;
        }
    }
}

async fn try_capture_message(
    state: &AppState,
    org: Uuid,
    author: Uuid,
    conversation: Uuid,
    operation: &str,
    text: &str,
) -> AppResult<()> {
    // A person's own Chief session (the own_session rule of ADR 0011) is private; a
    // human message in a project thread is shared, whoever in the project wrote it. Studio's
    // isolated conversations and private threads are never captured.
    let row = sqlx::query(
        "SELECT c.project_id,c.thread_id IS NULL AS personal FROM agent_conversations c JOIN resources r ON r.id=c.id \
         WHERE c.id=$1 AND c.org_id=$2 AND c.project_id IS NOT NULL \
         AND NOT c.isolated AND c.application_id='system-agent' \
         AND NOT EXISTS(SELECT 1 FROM team_work w WHERE w.conversation_id=c.id) \
         AND ((c.thread_id IS NULL AND r.private AND c.creator_id=$3) \
              OR (c.thread_id IS NOT NULL AND NOT EXISTS(SELECT 1 FROM resources t WHERE t.id=c.thread_id AND t.private)))",
    )
    .bind(conversation)
    .bind(org)
    .bind(author)
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row else { return Ok(()) };
    let project: Uuid = row.get("project_id");
    let source = if row.get::<bool, _>("personal") {
        Source::Personal
    } else {
        Source::Thread
    };
    let reference = format!("message:{conversation}/{operation}");
    record(state, org, project, source, &reference, Some(author), text).await
}

/// Records one evidence item for a project unless learning is paused or capture is off.
pub async fn record(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    source: Source,
    reference: &str,
    author: Option<Uuid>,
    text: &str,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    record_tx(&mut tx, org, project, source, reference, author, text).await?;
    tx.commit().await?;
    Ok(())
}

/// As `record`, inside the caller's transaction: a caller holding row locks must not
/// wait on a second connection that needs them.
pub async fn record_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    org: Uuid,
    project: Uuid,
    source: Source,
    reference: &str,
    author: Option<Uuid>,
    text: &str,
) -> AppResult<()> {
    let trusted = support::trusted_text(text);
    if trusted.trim().is_empty() {
        return Ok(());
    }
    if !settings::ensure(tx, org, project).await?.capture {
        return Ok(());
    }
    let excerpt: String = text.chars().take(EXCERPT).collect();
    sqlx::query("INSERT INTO vocabulary_evidence(id,org_id,project_id,source,reference,private,author_id,excerpt,digest,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,now()+make_interval(days=>$10)) ON CONFLICT(project_id,reference) DO NOTHING")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(source.as_str()).bind(reference)
        .bind(source.private()).bind(author).bind(&excerpt).bind(support::digest(&excerpt))
        .bind(RETENTION_DAYS).execute(&mut **tx).await?;
    let dropped = sqlx::query("UPDATE vocabulary_evidence SET state='expired',excerpt=NULL WHERE id IN (SELECT id FROM vocabulary_evidence WHERE project_id=$1 AND state='pending' ORDER BY captured_at DESC,id OFFSET $2)")
        .bind(project).bind(PENDING_LIMIT).execute(&mut **tx).await?.rows_affected();
    if dropped > 0 {
        sqlx::query("UPDATE vocabulary_settings SET dropped=dropped+$2,updated_at=now() WHERE project_id=$1")
            .bind(project).bind(dropped as i64).execute(&mut **tx).await?;
    }
    Ok(())
}

/// Expires unprocessed evidence past retention, clearing its excerpt.
pub async fn expire(state: &AppState) -> AppResult<u64> {
    let rows = sqlx::query("UPDATE vocabulary_evidence SET state='expired',excerpt=NULL WHERE state IN ('pending','held') AND expires_at<=now() RETURNING project_id")
        .fetch_all(&state.pool).await?;
    for row in &rows {
        sqlx::query("UPDATE vocabulary_settings SET expired=expired+1 WHERE project_id=$1")
            .bind(row.get::<Uuid, _>("project_id"))
            .execute(&state.pool)
            .await?;
    }
    Ok(rows.len() as u64)
}

/// Shared material changed (new code or docs): names held for corroboration get another look.
pub async fn requeue_held(state: &AppState, project: Uuid) -> AppResult<()> {
    sqlx::query("UPDATE vocabulary_evidence SET state='pending',run_id=NULL WHERE project_id=$1 AND state='held'")
        .bind(project)
        .execute(&state.pool)
        .await?;
    Ok(())
}

/// A person forgot something (ADR 0011): their private vocabulary evidence from that
/// conversation is withdrawn, so a term resting only on it is retired by review.
pub async fn withdraw(state: &AppState, author: Uuid, references: &[String]) -> AppResult<()> {
    sqlx::query("UPDATE vocabulary_evidence SET state='revoked',excerpt=NULL WHERE author_id=$1 AND private AND reference=ANY($2)")
        .bind(author)
        .bind(references)
        .execute(&state.pool)
        .await?;
    Ok(())
}
