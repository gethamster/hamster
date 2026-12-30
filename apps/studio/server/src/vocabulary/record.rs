//! The team's shared record as vocabulary evidence (accepted decision "Vocabulary learning reads
//! the team's whole shared record", rule 3): thread comments, thread titles and briefs, change
//! titles and descriptions, and published documents. One sweep in the vocabulary watch loop
//! reads what is new since its watermarks, instead of a hook on every write path. Each item is
//! keyed by where it came from and a digest of its text, so a second sweep adds nothing, a
//! revised document is a new item, and text already captured (a message the hook took) is
//! not captured twice. What not every reader of the project may read is left out ([`shared`]).
//!
//! Who wrote an item decides whether it can confirm a new name (rule 4): a person's own comment
//! and a document a person accepted are their words; thread titles and briefs (Chief writes
//! them), unaccepted documents, change descriptions and delivery sandbox comments are
//! agent-written, recorded without an author.
use super::{evidence, shared, verify::phrase_in};
use crate::{
    AppState,
    error::{AppError, AppResult},
    knowledge_files::{self, okf::Status},
};
use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

/// New items one sweep records per project.
pub const SWEEP_LIMIT: i64 = 100;
/// Pending room kept free for people's messages, which the hook captures at any time: a
/// sweep never fills the pending cap past `PENDING_LIMIT - HEADROOM`.
pub const HEADROOM: i64 = 100;
/// Comments, threads and changes older than this are not read (evidence retention).
const WINDOW_DAYS: i32 = evidence::RETENTION_DAYS;
/// Watermarks overlap by this much, for rows committed late with an earlier timestamp; the
/// reference check keeps the overlap from recording anything twice.
const OVERLAP_SECONDS: i32 = 120;
/// Key in `vocabulary_settings.bootstrap` holding the record watermarks.
const MARKS: &str = "record";
/// Watermark of the knowledge revision fully swept.
const SWEPT_REVISION: &str = "revision";
/// When a swept revision is read again for the documents the database refused; empty for none.
const RETRY_AFTER: &str = "retryAfter";
/// References of current documents the database refused, separated by spaces. A reference holds a
/// digest of the text, so a revised document is not among them.
const REFUSED: &str = "refused";
/// How long a refused document waits for that while knowledge does not change. Any change reads
/// it again at once.
const RETRY_HOURS: i64 = 24;

/// What one project's sweep recorded.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub comments: usize,
    pub threads: usize,
    pub changes: usize,
    pub documents: usize,
    pub withdrawn: u64,
    pub requeued: u64,
}

impl Swept {
    fn recorded(&self) -> usize {
        self.comments + self.threads + self.changes + self.documents
    }
}

/// One installation-wide step from the vocabulary watch loop (every five minutes).
pub async fn sweep_all(state: &AppState) -> AppResult<()> {
    let projects: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT org_id,project_id FROM vocabulary_settings WHERE NOT paused AND capture ORDER BY project_id",
    )
    .fetch_all(&state.pool)
    .await?;
    for (org, project) in projects {
        if let Err(error) = Box::pin(sweep(state, org, project)).await {
            tracing::warn!(%project, %error, "Vocabulary record sweep pending");
        }
    }
    Ok(())
}

/// The first 12 hex characters of the text's SHA-256: the digest part of a reference.
fn short_digest(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))[..12].to_owned()
}

/// The same digest computed in SQL over a text expression.
fn sql_digest(expression: &str) -> String {
    format!("left(encode(sha256(convert_to({expression},'UTF8')),'hex'),12)")
}

/// The sweep's budget: never past the pending cap minus the room kept for people's messages.
pub(crate) fn budget(pending: i64) -> i64 {
    SWEEP_LIMIT
        .min(evidence::PENDING_LIMIT - HEADROOM - pending)
        .max(0)
}

/// A watermark for one kind of record item, or the start of the retention window.
async fn mark(state: &AppState, project: Uuid, kind: &str) -> AppResult<Option<String>> {
    Ok(
        sqlx::query_scalar(
            "SELECT bootstrap->$2->>$3 FROM vocabulary_settings WHERE project_id=$1",
        )
        .bind(project)
        .bind(MARKS)
        .bind(kind)
        .fetch_optional(&state.pool)
        .await?
        .flatten(),
    )
}

async fn set_mark(state: &AppState, project: Uuid, kind: &str, value: &str) -> AppResult<()> {
    sqlx::query("UPDATE vocabulary_settings SET bootstrap=jsonb_set(bootstrap,ARRAY[$2],COALESCE(bootstrap->$2,'{}'::jsonb)||jsonb_build_object($3::text,$4::text)) WHERE project_id=$1")
        .bind(project).bind(MARKS).bind(kind).bind(value).execute(&state.pool).await?;
    Ok(())
}

/// Whether the database refused the text itself (a data exception, or a check on the row), so
/// the same text is refused again while others are taken. Anything else is not about one text.
fn refuses_text(error: &AppError) -> bool {
    matches!(error, AppError::Database(sqlx::Error::Database(error))
        if error.code().is_some_and(|code| code.starts_with("22") || code == "23514"))
}

/// Whether the time in a `RETRY_AFTER` mark has come.
fn retry_due(mark: Option<&str>, now: DateTime<Utc>) -> bool {
    mark.and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .is_some_and(|at| at <= now)
}

/// Records one sweep item unless the same text is already evidence in the project (for
/// example a message the hook captured): one item per text, so it counts once.
async fn record_once(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    source: evidence::Source,
    reference: &str,
    author: Option<Uuid>,
    text: &str,
) -> AppResult<bool> {
    let excerpt = evidence::excerpt(text);
    let known: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM vocabulary_evidence WHERE project_id=$1 AND (digest=$2 OR reference=$3))",
    )
    .bind(project)
    .bind(crate::evidence_support::digest(&excerpt))
    .bind(reference)
    .fetch_one(&state.pool)
    .await?;
    if known {
        return Ok(false);
    }
    evidence::record(state, org, project, source, reference, author, text).await?;
    Ok(true)
}

/// Reads one project's new shared record into evidence.
pub async fn sweep(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Swept> {
    let mut swept = Swept::default();
    let mut people: Vec<String> = Vec::new();
    let closed = shared::closed(&state.pool, project).await?;
    swept.withdrawn = shared::withdraw(&state.pool, project, &closed).await?;
    let pending: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM vocabulary_evidence WHERE project_id=$1 AND {}",
        evidence::capped()
    ))
    .bind(project)
    .fetch_one(&state.pool)
    .await?;
    let mut room = budget(pending);
    if room > 0 {
        swept.comments = comments(state, org, project, &closed, room, &mut people).await?;
        room -= swept.comments as i64;
    }
    if room > 0 {
        swept.threads = threads(state, org, project, &closed, room).await?;
        room -= swept.threads as i64;
    }
    if room > 0 {
        swept.changes = changes(state, org, project, &closed, room).await?;
        room -= swept.changes as i64;
    }
    let (documents, withdrawn) = Box::pin(documents(
        state,
        org,
        project,
        &closed,
        room.max(0),
        &mut people,
    ))
    .await?;
    swept.documents = documents;
    swept.withdrawn += withdrawn;
    swept.requeued = requeue_corroborated(state, project, &people).await?;
    // A full batch waiting makes the project due now rather than at the next schedule.
    if swept.recorded() as i64 >= super::dreaming::BATCH {
        sqlx::query("UPDATE vocabulary_settings SET next_due_at=LEAST(next_due_at,now()),updated_at=now() WHERE project_id=$1")
            .bind(project).execute(&state.pool).await?;
    }
    Ok(swept)
}

/// One record item a query found: its reference, text and author.
struct Item {
    reference: String,
    text: String,
    author: Option<Uuid>,
}

/// Reads one kind of record item since its watermark (with overlap), records each once, and
/// moves the watermark to the newest item read. `query` selects `reference`, `text`, `author`
/// and `at` (RFC 3339) for project `$1`, after time `$2`, at most `$3` rows, oldest first, and
/// leaves out what is on one of the `closed` threads and documents `$6`.
#[allow(clippy::too_many_arguments)]
async fn read_since(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    kind: &str,
    source: evidence::Source,
    query: &str,
    closed: &[Uuid],
    limit: i64,
) -> AppResult<Vec<Item>> {
    let since = mark(state, project, kind).await?;
    let rows = sqlx::query(query)
        .bind(project)
        .bind(since)
        .bind(limit)
        .bind(WINDOW_DAYS)
        .bind(OVERLAP_SECONDS)
        .bind(closed)
        .fetch_all(&state.pool)
        .await?;
    let mut recorded = Vec::new();
    for row in &rows {
        let item = Item {
            reference: row.get("reference"),
            text: row.get("text"),
            author: row.get("author"),
        };
        if record_once(
            state,
            org,
            project,
            source,
            &item.reference,
            item.author,
            &item.text,
        )
        .await?
        {
            recorded.push(item);
        }
    }
    if let Some(last) = rows.last() {
        set_mark(state, project, kind, &last.get::<String, _>("at")).await?;
    }
    Ok(recorded)
}

/// The time filter every record query shares: after the watermark less the overlap, and
/// within the retention window. `$2` is the watermark, `$4` the window, `$5` the overlap.
fn after(column: &str) -> String {
    format!(
        "{column}>GREATEST(now()-make_interval(days=>$4),COALESCE($2::timestamptz,'-infinity')-make_interval(secs=>$5))"
    )
}

/// Thread and document comments. A person's comment (typed in Studio or sent by their own
/// agent) is theirs; a delivery sandbox's or Chief's comment is agent-written.
async fn comments(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    closed: &[Uuid],
    limit: i64,
    people: &mut Vec<String>,
) -> AppResult<usize> {
    let query = format!(
        "SELECT 'comment:'||a.id AS reference,a.body AS text,CASE WHEN a.data ? 'agent' THEN NULL ELSE a.actor_id END AS author,\
         to_char(a.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS at FROM thread_activity a \
         LEFT JOIN resources t ON t.id=a.thread_id \
         WHERE a.project_id=$1 AND a.kind='comment' AND a.body IS NOT NULL AND {} AND (a.thread_id IS NULL OR NOT (t.private OR a.thread_id=ANY($6))) \
         AND (a.subject_kind IS DISTINCT FROM 'document' OR NOT a.subject_id IN (SELECT id::text FROM unnest($6::uuid[]) id)) \
         AND NOT EXISTS(SELECT 1 FROM vocabulary_evidence e WHERE e.project_id=$1 AND e.reference='comment:'||a.id) \
         ORDER BY a.created_at,a.id LIMIT $3",
        after("a.created_at")
    );
    let items = read_since(
        state,
        org,
        project,
        "comments",
        evidence::Source::Thread,
        &query,
        closed,
        limit,
    )
    .await?;
    people.extend(
        items
            .iter()
            .filter(|i| i.author.is_some())
            .map(|i| i.text.clone()),
    );
    Ok(items.len())
}

/// Thread titles and briefs, which Chief writes: agent-written.
async fn threads(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    closed: &[Uuid],
    limit: i64,
) -> AppResult<usize> {
    let digest = sql_digest("w.title||chr(10)||w.brief");
    let query = format!(
        "SELECT 'thread:'||r.id||'@'||{digest} AS reference,'Thread: '||w.title||chr(10)||w.brief AS text,NULL::uuid AS author,\
         to_char(r.updated_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS at FROM workspace_threads w JOIN resources r ON r.id=w.id \
         WHERE r.project_id=$1 AND NOT r.private AND NOT r.id=ANY($6) AND {} \
         AND NOT EXISTS(SELECT 1 FROM vocabulary_evidence e WHERE e.project_id=$1 AND e.reference='thread:'||r.id||'@'||{digest}) \
         ORDER BY r.updated_at,r.id LIMIT $3",
        after("r.updated_at")
    );
    Ok(read_since(
        state,
        org,
        project,
        "threads",
        evidence::Source::Thread,
        &query,
        closed,
        limit,
    )
    .await?
    .len())
}

/// Change titles and descriptions, written by the session that raised the change: agent-written.
async fn changes(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    closed: &[Uuid],
    limit: i64,
) -> AppResult<usize> {
    let text = "concat_ws(chr(10),s.file_stats->>'subject',s.description)";
    let digest = sql_digest(text);
    let query = format!(
        "SELECT 'change:'||s.id||'@'||{digest} AS reference,'Change: '||{text} AS text,NULL::uuid AS author,\
         to_char(s.updated_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS at FROM source_submissions s JOIN resources r ON r.id=s.thread_id \
         WHERE s.project_id=$1 AND NOT r.private AND NOT r.id=ANY($6) AND {} AND (s.description IS NOT NULL OR s.file_stats ? 'subject') \
         AND NOT EXISTS(SELECT 1 FROM vocabulary_evidence e WHERE e.project_id=$1 AND e.reference='change:'||s.id||'@'||{digest}) \
         ORDER BY s.updated_at,s.id LIMIT $3",
        after("s.updated_at")
    );
    Ok(read_since(
        state,
        org,
        project,
        "changes",
        evidence::Source::Thread,
        &query,
        closed,
        limit,
    )
    .await?
    .len())
}

/// One published document as evidence: its reference and text.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Document {
    pub id: Uuid,
    pub reference: String,
    pub text: String,
}

/// The documents the record reads from a knowledge graph: current (not historical) and not
/// vocabulary terms, keyed by id and a digest of their content.
pub(crate) fn current_documents(graph: &knowledge_files::graph::Graph) -> Vec<Document> {
    let mut out: Vec<Document> = graph
        .nodes
        .values()
        .filter_map(|node| {
            let concept = node.concept.as_ref()?;
            if knowledge_files::okf::is_term(&concept.kind)
                || matches!(
                    concept.status,
                    Some(Status::Rejected | Status::Superseded | Status::Retired)
                )
            {
                return None;
            }
            Some(Document {
                id: node.id,
                reference: format!("document:{}@{}", node.id, short_digest(&node.content)),
                text: format!("{}\n{}", concept.title, body(&node.content)),
            })
        })
        .collect();
    out.sort_by(|a, b| a.reference.cmp(&b.reference));
    out
}

/// A document's text without its frontmatter.
fn body(content: &str) -> &str {
    content
        .strip_prefix("---")
        .and_then(|rest| rest.split_once("\n---"))
        .map_or(content, |(_, body)| body.trim_start_matches(['-', '\n']))
}

/// Accepted documents and who accepted each: a person's own acceptance (in Studio or on a card
/// in their agent host) makes the text theirs. Acceptance by System, or one a person's agent
/// recorded on request over MCP, is an automation and does not.
async fn acceptors(state: &AppState, project: Uuid) -> AppResult<BTreeMap<Uuid, Uuid>> {
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(&format!(
        "SELECT DISTINCT ON (a.file_id) a.file_id,a.actor_id FROM knowledge_file_acceptances a \
         WHERE a.project_id=$1 AND a.action='accept' AND a.channel IS DISTINCT FROM 'system' \
         AND NOT EXISTS(SELECT 1 FROM audit_events e WHERE e.resource_id=a.project_id AND e.action='agent.operation' \
             AND e.data->>'operation'='{}' AND e.data->>'operationId'=a.operation_id) \
         ORDER BY a.file_id,a.accepted_at DESC",
        crate::system_mcp::DECIDE_ON_REQUEST_AUDIT
    ))
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Published documents, read only when knowledge moved since the last full sweep. A document
/// that left the current knowledge (retired, rejected, removed) has its evidence withdrawn.
/// One whose text the database refuses is logged and left out, and the others are read: it is
/// tried again when knowledge moves, and once every `RETRY_HOURS` while it does not. When nothing
/// is read and more than one is refused for the first time, the fault is hardly in their texts:
/// the round fails and the revision stays unread. Texts refused before never fail a round, so
/// bad ones fail it once and not every five minutes.
async fn documents(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    closed: &[Uuid],
    limit: i64,
    people: &mut Vec<String>,
) -> AppResult<(usize, u64)> {
    let head = knowledge_files::head(state, project).await?;
    let swept = mark(state, project, SWEPT_REVISION).await?;
    let Some(head) = head else {
        return Ok((0, 0));
    };
    if swept.as_deref() == Some(head.to_string().as_str())
        && !retry_due(
            mark(state, project, RETRY_AFTER).await?.as_deref(),
            Utc::now(),
        )
    {
        return Ok((0, 0));
    }
    let graph = knowledge_files::system_graph(state, project).await?;
    let mut current = current_documents(&graph);
    current.retain(|document| !closed.contains(&document.id));
    let accepted = acceptors(state, project).await?;
    let references: Vec<String> = current.iter().map(|d| d.reference.clone()).collect();
    let known: BTreeSet<String> = sqlx::query_scalar(
        "SELECT reference FROM vocabulary_evidence WHERE project_id=$1 AND reference=ANY($2)",
    )
    .bind(project)
    .bind(&references)
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .collect();
    let fresh: Vec<&Document> = current
        .iter()
        .filter(|d| !known.contains(&d.reference))
        .collect();
    let limit = usize::try_from(limit).unwrap_or(0);
    let before = mark(state, project, REFUSED).await?.unwrap_or_default();
    let before: BTreeSet<&str> = before.split(' ').collect();
    // Those this round does not reach stay known as refused.
    let mut bad: BTreeSet<&str> = fresh
        .iter()
        .map(|d| d.reference.as_str())
        .filter(|reference| before.contains(reference))
        .collect();
    let (mut recorded, mut refused, mut refused_first) = (0, 0, 0);
    let mut refusal = None;
    for document in &fresh {
        if recorded == limit {
            break;
        }
        let author = graph
            .status(document.id)
            .filter(|s| *s == Status::Accepted)
            .and_then(|_| accepted.get(&document.id).copied());
        // The same text already captured counts as read, so the revision can be marked done.
        let read = record_once(
            state,
            org,
            project,
            evidence::Source::Knowledge,
            &document.reference,
            author,
            &document.text,
        )
        .await;
        match read {
            Ok(_) => {
                recorded += 1;
                bad.remove(document.reference.as_str());
            }
            Err(error) if refuses_text(&error) => {
                tracing::warn!(%project, document = %document.id, %error, "Vocabulary cannot read a document; the others are read");
                refused += 1;
                if bad.insert(&document.reference) {
                    refused_first += 1;
                }
                refusal = Some(error);
                continue;
            }
            Err(error) => return Err(error),
        }
        if author.is_some() {
            people.push(document.text.clone());
        }
    }
    let live: Vec<String> = current
        .iter()
        .map(|d| format!("document:{}@%", d.id))
        .collect();
    let withdrawn = sqlx::query(
        "UPDATE vocabulary_evidence SET state='revoked',excerpt=NULL WHERE project_id=$1 AND reference LIKE 'document:%' \
         AND state<>'revoked' AND NOT (reference LIKE ANY($2))",
    )
    .bind(project)
    .bind(&live)
    .execute(&state.pool)
    .await?
    .rows_affected();
    let bad: Vec<&str> = bad.into_iter().collect();
    set_mark(state, project, REFUSED, &bad.join(" ")).await?;
    if let Some(error) = refusal
        && recorded == 0
        && refused_first > 1
    {
        return Err(error);
    }
    if recorded + refused == fresh.len() {
        let retry = match refused {
            0 => String::new(),
            _ => (Utc::now() + Duration::hours(RETRY_HOURS)).to_rfc3339(),
        };
        set_mark(state, project, RETRY_AFTER, &retry).await?;
        set_mark(state, project, SWEPT_REVISION, &head.to_string()).await?;
    }
    Ok((recorded, withdrawn))
}

/// Held names a person's new words now use: their held evidence is read again.
async fn requeue_corroborated(
    state: &AppState,
    project: Uuid,
    people: &[String],
) -> AppResult<u64> {
    if people.is_empty() {
        return Ok(0);
    }
    let held: Vec<(String, serde_json::Value)> = sqlx::query_as(
        "SELECT h->>'name',COALESCE(h->'evidence','[]'::jsonb) FROM vocabulary_runs, jsonb_array_elements(outcome->'held') AS h \
         WHERE project_id=$1 AND outcome ? 'held' AND created_at>now()-make_interval(days=>$2)",
    )
    .bind(project)
    .bind(WINDOW_DAYS)
    .fetch_all(&state.pool)
    .await?;
    let ids: Vec<Uuid> = held
        .iter()
        .filter(|(name, _)| people.iter().any(|text| phrase_in(text, name)))
        .flat_map(|(_, ids)| {
            ids.as_array()
                .into_iter()
                .flatten()
                .filter_map(|id| id.as_str().and_then(|id| Uuid::parse_str(id).ok()))
                .collect::<Vec<_>>()
        })
        .collect();
    if ids.is_empty() {
        return Ok(0);
    }
    Ok(sqlx::query("UPDATE vocabulary_evidence SET state='pending',run_id=NULL WHERE project_id=$1 AND state='held' AND id=ANY($2)")
        .bind(project)
        .bind(&ids)
        .execute(&state.pool)
        .await?
        .rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sweep_leaves_room_for_peoples_messages_under_the_cap() {
        assert_eq!(budget(0), SWEEP_LIMIT);
        assert_eq!(budget(350), evidence::PENDING_LIMIT - HEADROOM - 350);
        assert_eq!(budget(evidence::PENDING_LIMIT - HEADROOM), 0);
        assert_eq!(budget(evidence::PENDING_LIMIT), 0);
    }

    #[test]
    fn a_refused_document_is_read_again_only_when_its_time_has_come() {
        let now = Utc::now();
        let at = |hours: i64| (now + Duration::hours(hours)).to_rfc3339();
        assert!(retry_due(Some(&at(-1)), now));
        assert!(!retry_due(Some(&at(1)), now));
        assert!(!retry_due(Some(""), now) && !retry_due(None, now));
        assert!(!refuses_text(&AppError::Database(
            sqlx::Error::PoolTimedOut
        )));
    }

    #[test]
    fn a_document_reads_without_its_frontmatter_and_its_digest_follows_its_text() {
        let content =
            "---\ntype: lesson\ntitle: Folder names\n---\n\n# Folder names\n\nBody text.\n";
        assert_eq!(body(content), "# Folder names\n\nBody text.\n");
        assert_eq!(body("No frontmatter."), "No frontmatter.");
        assert_eq!(short_digest("a").len(), 12);
        assert_ne!(short_digest("a"), short_digest("b"));
    }
}
