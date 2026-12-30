//! What vocabulary learning reads (ADR 0012, and the accepted decision "Vocabulary learning
//! reads the team's whole shared record"): people's own messages to Chief, typed or relayed by
//! their own agent over MCP, in project threads (shared) and in their own Chief sessions
//! (private to them), the code's inventory as it changes, names delivery reported, and the
//! shared record (comments, thread titles and briefs, changes and published documents, see
//! `record`). Bounded and expiring; excerpts are cleared once settled. Capture never fails
//! the send.
use super::settings;
use crate::{AppState, error::AppResult, evidence_support as support};
use sqlx::Row;
use uuid::Uuid;

/// Characters retained from one message.
pub const EXCERPT: usize = 2_000;
/// Evidence per project that waits for a run, and as much again set aside; older items beyond
/// this are dropped, counted and logged. Code that waits does not count: see [`capped`].
pub const PENDING_LIMIT: i64 = 500;
/// Unprocessed evidence expires after this many days.
pub const RETENTION_DAYS: i32 = 30;

/// Where one captured item came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// A person's message in a project thread, a thread comment, title or brief, or a
    /// change's title and description: shared with the project.
    Thread,
    /// A person's message in their own Chief session: private to them.
    Personal,
    /// A change in the project's code inventory.
    Inventory,
    /// A name delivery used that the vocabulary lacks.
    Delivery,
    /// A published document, or a glossary the team keeps as code, approved by an operator.
    Knowledge,
}

/// Who wrote an evidence item. Only a person's words or the code can confirm a new name
/// (rule 4 of the accepted decision): agent-written text waits for corroboration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Written {
    Person,
    Agent,
    Code,
}

impl Written {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Agent => "agent",
            Self::Code => "code",
        }
    }

    /// From a stored item: code inventories and operator-approved glossaries are the code's
    /// words; an item with an author is that person's; anything else an agent wrote.
    pub fn of(source: &str, reference: &str, author: Option<Uuid>) -> Self {
        if source == Source::Inventory.as_str() || reference.starts_with("research:") {
            Self::Code
        } else if author.is_some() {
            Self::Person
        } else {
            Self::Agent
        }
    }
}

/// [`Written::of`] in SQL over a `vocabulary_evidence` row.
pub const WRITTEN_SQL: &str = "CASE WHEN source='inventory' OR reference LIKE 'research:%' THEN 'code' WHEN author_id IS NOT NULL THEN 'person' ELSE 'agent' END";

/// SQL order that puts first what a limit keeps longest: people's own words, then the code's, and
/// agent-written items last.
pub fn keep_first() -> String {
    format!("CASE {WRITTEN_SQL} WHEN 'person' THEN 0 WHEN 'code' THEN 1 ELSE 2 END")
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
        "SELECT c.project_id,c.thread_id,c.thread_id IS NULL AS personal FROM agent_conversations c JOIN resources r ON r.id=c.id \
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
    if let Some(thread) = row.get::<Option<Uuid>, _>("thread_id")
        && super::shared::closed(&state.pool, project)
            .await?
            .contains(&thread)
    {
        return Ok(());
    }
    let source = if row.get::<bool, _>("personal") {
        Source::Personal
    } else {
        Source::Thread
    };
    let reference = format!("message:{conversation}/{operation}");
    record(state, org, project, source, &reference, Some(author), text).await
}

/// What is kept of a text: its first `EXCERPT` characters. A document or a heading in the code
/// can hold U+0000, which Postgres refuses in text, so it becomes a space: the words around it
/// stay apart and the rest is kept.
pub(super) fn excerpt(text: &str) -> String {
    text.chars()
        .take(EXCERPT)
        .map(|c| if c == '\0' { ' ' } else { c })
        .collect()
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
    let excerpt = excerpt(text);
    sqlx::query("INSERT INTO vocabulary_evidence(id,org_id,project_id,source,reference,private,author_id,excerpt,digest,expires_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,now()+make_interval(days=>$10)) ON CONFLICT(project_id,reference) DO NOTHING")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(source.as_str()).bind(reference)
        .bind(source.private()).bind(author).bind(&excerpt).bind(support::digest(&excerpt))
        .bind(RETENTION_DAYS).execute(&mut **tx).await?;
    // What is set aside takes no room from what waits.
    drop_over_limit(tx, project, &capped()).await
}

/// Waiting evidence that counts towards `PENDING_LIMIT`. Code does not: its items are one per
/// folder and commit, and they may wait for days for their daily runs (`code_runs`), so they
/// neither push out other text nor are dropped for it.
pub(super) fn capped() -> String {
    format!("{} AND source<>'inventory'", super::dreaming::ready())
}

/// Keeps `PENDING_LIMIT` of the project's evidence that `which` selects: agent-written items go
/// first, then the code's, and people's own words last, each oldest first. The text of what goes
/// is deleted, counted in the project's status and logged.
pub(super) async fn drop_over_limit(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project: Uuid,
    which: &str,
) -> AppResult<()> {
    let keep_first = keep_first();
    let dropped = sqlx::query(&format!("UPDATE vocabulary_evidence SET state='expired',excerpt=NULL WHERE id IN (SELECT id FROM vocabulary_evidence WHERE project_id=$1 AND {which} ORDER BY {keep_first},captured_at DESC,id OFFSET $2)"))
        .bind(project).bind(PENDING_LIMIT).execute(&mut **tx).await?.rows_affected();
    if dropped > 0 {
        sqlx::query("UPDATE vocabulary_settings SET dropped=dropped+$2,updated_at=now() WHERE project_id=$1")
            .bind(project).bind(dropped as i64).execute(&mut **tx).await?;
        tracing::warn!(%project, dropped, limit = PENDING_LIMIT, "Vocabulary evidence over the limit was dropped");
    }
    Ok(())
}

/// Expires unprocessed evidence past retention, clearing its excerpt.
pub async fn expire(state: &AppState) -> AppResult<u64> {
    let count: i64 = sqlx::query_scalar(
        "WITH expired AS ( \
             UPDATE vocabulary_evidence SET state='expired', excerpt=NULL \
             WHERE state IN ('pending','held') AND expires_at<=now() \
             RETURNING project_id \
         ), counts AS ( \
             SELECT project_id, count(*) AS n FROM expired GROUP BY project_id \
         ), updated AS ( \
             UPDATE vocabulary_settings s SET expired=s.expired+c.n \
             FROM counts c WHERE s.project_id=c.project_id \
         ) \
         SELECT COALESCE(sum(n), 0)::bigint FROM counts",
    )
    .fetch_one(&state.pool)
    .await?;
    Ok(count.max(0) as u64)
}

/// Shared material changed (new code or docs): names held for corroboration get another look.
pub async fn requeue_held(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    project: Uuid,
) -> AppResult<()> {
    sqlx::query("UPDATE vocabulary_evidence SET state='pending',run_id=NULL WHERE project_id=$1 AND state='held'")
        .bind(project)
        .execute(&mut **tx)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_excerpt_keeps_all_but_the_character_postgres_refuses() {
        assert_eq!(
            excerpt("A harbour\0master\nruns it."),
            "A harbour master\nruns it."
        );
        assert_eq!(excerpt("Größe 🚢\t\u{1}"), "Größe 🚢\t\u{1}");
        let long = "\0".repeat(EXCERPT + 1);
        assert_eq!(excerpt(&long), " ".repeat(EXCERPT));
    }
}
