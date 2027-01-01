//! A thread carries its conversation (decision "A thread carries its conversation", v2): one
//! attributed record of what happened around a thread, who follows it, and what each follower
//! hears through the `thread.activity` event.
//!
//! An entry says who did what, about what, and for whom: a member joined, was added or
//! removed; a teammate message named the thread; a comment on a proposal or a change; a
//! proposal's revision; a review request; a document shared with someone; a proposal brought to the thread; a decision; a
//! change raised, merged or rejected; the delivery's outcome. An entry about a document has no
//! thread of its own: it is on the thread the document is on (a document is on at most one).
//!
//! A member follows a thread by acting on it. An explicit unsubscribe, or being removed, is
//! kept: acting again does not undo it; joining again or subscribing does. A follower hears of
//! every entry but their own; a member an entry addresses hears of it without following.
//! Hearing never grants anything: each event is read again under the member's own access.
use crate::error::{AppError, AppResult};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

pub(crate) mod help;
pub(crate) mod local_handoff;
pub(crate) mod operations;
pub(crate) mod pickups;
pub(crate) mod quiet;
pub(crate) mod readers;
pub(crate) mod remaining;
pub(crate) mod runs;

/// The event a member's connection subscribes to for the threads they follow.
pub const EVENT: &str = "thread.activity";
/// The most entries one read of a thread's conversation returns.
pub const PAGE: i64 = 50;
/// The longest comment or note, in characters.
pub const BODY_MAX: usize = 4000;
/// Explicit milestone tags a comment can carry in `thread_activity.data["milestone"]`.
pub const MILESTONES: [&str; 4] = ["proposed_ux", "as_built_ux", "review", "decision"];

/// Validates an optional explicit milestone tag on a comment.
/// Unknown values are refused with `AppError::Invalid` naming the allowed values.
pub fn parse_milestone(raw: Option<&str>) -> AppResult<Option<&'static str>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "proposed_ux" => Ok(Some("proposed_ux")),
        "as_built_ux" => Ok(Some("as_built_ux")),
        "review" => Ok(Some("review")),
        "decision" => Ok(Some("decision")),
        _ => Err(AppError::Invalid(format!(
            "milestone must be one of: {}. Nothing was posted.",
            MILESTONES.join(", ")
        ))),
    }
}

/// What an entry is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subject<'a> {
    Document(Uuid),
    Change(&'a str),
    Message(Uuid),
    Member(Uuid),
    /// Another conversation entry: the comment or message a pickup is about.
    Entry(Uuid),
}

impl Subject<'_> {
    fn kind(self) -> &'static str {
        match self {
            Self::Document(_) => "document",
            Self::Change(_) => "change",
            Self::Message(_) => "message",
            Self::Member(_) => "member",
            Self::Entry(_) => "entry",
        }
    }
    fn id(self) -> String {
        match self {
            Self::Document(id) | Self::Message(id) | Self::Member(id) | Self::Entry(id) => {
                id.to_string()
            }
            Self::Change(id) => id.to_owned(),
        }
    }
}

/// One entry to record.
pub struct Entry<'a> {
    pub org: Uuid,
    pub project: Option<Uuid>,
    /// The thread; `None` only for an entry about a document, which is on the document's thread.
    pub thread: Option<Uuid>,
    /// Who did it; `None` for what Supabuild records itself.
    pub actor: Option<Uuid>,
    pub kind: &'static str,
    pub subject: Option<Subject<'a>>,
    /// Members the entry is for: they hear of it without following the thread.
    pub addressed: Vec<Uuid>,
    pub body: Option<&'a str>,
    pub data: Value,
    /// Makes the write apply once in the organization.
    pub operation: String,
}

/// Records an entry once per operation; returns its id, or the first one's on a retry.
pub async fn record(conn: &mut PgConnection, entry: Entry<'_>) -> AppResult<Uuid> {
    if let Some(body) = entry.body
        && (body.trim().is_empty() || body.chars().count() > BODY_MAX)
    {
        return Err(AppError::Invalid(format!(
            "Write it in body, 1 to {BODY_MAX} characters."
        )));
    }
    let mut addressed = entry.addressed;
    addressed.sort_unstable();
    addressed.dedup();
    if let Some(actor) = entry.actor {
        addressed.retain(|id| *id != actor);
    }
    let inserted: Option<Uuid> = sqlx::query_scalar("INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,subject_kind,subject_id,addressed,body,data,operation_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT(org_id,operation_id) DO NOTHING RETURNING id")
        .bind(entry.org).bind(entry.project).bind(entry.thread).bind(entry.actor).bind(entry.kind)
        .bind(entry.subject.map(Subject::kind)).bind(entry.subject.map(Subject::id))
        .bind(&addressed).bind(entry.body.map(str::trim)).bind(&entry.data).bind(&entry.operation)
        .fetch_optional(&mut *conn).await?;
    match inserted {
        Some(id) => {
            // A lesson the thread was served that this entry names counts as cited
            // (`knowledge_files::lesson_uses`).
            if let Some(thread) = entry.thread
                && matches!(entry.kind, "comment" | "message" | "change")
            {
                let text = format!(
                    "{}\n{}",
                    entry.body.unwrap_or_default(),
                    entry.data["description"].as_str().unwrap_or_default()
                );
                crate::knowledge_files::lesson_uses::cite(conn, thread, &text).await?;
            }
            Ok(id)
        }
        None => Ok(sqlx::query_scalar(
            "SELECT id FROM thread_activity WHERE org_id=$1 AND operation_id=$2",
        )
        .bind(entry.org)
        .bind(&entry.operation)
        .fetch_one(&mut *conn)
        .await?),
    }
}

/// "passed", "failed at “<step>”" or "held at “<step>”": a release check's verdict in words, from
/// a `checked` change entry's data or one of a change line's `checks`.
pub fn check_verdict(check: &Value) -> String {
    let status = check["check"].as_str().unwrap_or("checked");
    match check["step"].as_str().filter(|step| !step.is_empty()) {
        Some(step) if status != "passed" => format!("{status} at “{step}”"),
        _ => status.to_owned(),
    }
}

/// Why a member follows a thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    Started,
    Joined,
    Added,
    Posted,
    Commented,
    Raised,
    Decided,
    Decider,
    Reviewer,
    Addressed,
    Subscribed,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Joined => "joined",
            Self::Added => "added",
            Self::Posted => "posted",
            Self::Commented => "commented",
            Self::Raised => "raised",
            Self::Decided => "decided",
            Self::Decider => "decider",
            Self::Reviewer => "reviewer",
            Self::Addressed => "addressed",
            Self::Subscribed => "subscribed",
        }
    }
    /// Whether the member chose to follow: that undoes an earlier unsubscribe or removal.
    fn explicit(self) -> bool {
        matches!(self, Self::Joined | Self::Added | Self::Subscribed)
    }
}

/// Subscribes `members` to `thread`. Acting on a thread never undoes an unsubscribe; joining,
/// being added or subscribing does.
pub async fn subscribe(
    conn: &mut PgConnection,
    org: Uuid,
    thread: Uuid,
    members: &[Uuid],
    reason: Reason,
) -> AppResult<()> {
    if members.is_empty() {
        return Ok(());
    }
    let update = if reason.explicit() {
        "DO UPDATE SET subscribed=true,reason=EXCLUDED.reason,updated_at=now() WHERE NOT thread_subscriptions.subscribed"
    } else {
        "DO NOTHING"
    };
    sqlx::query(&format!("INSERT INTO thread_subscriptions(thread_id,member_id,org_id,reason) SELECT $1,m,$2,$3 FROM unnest($4::uuid[]) AS m JOIN users u ON u.id=m WHERE EXISTS(SELECT 1 FROM resources r WHERE r.id=$1 AND r.org_id=$2 AND r.kind='thread') ON CONFLICT(thread_id,member_id) {update}"))
        .bind(thread).bind(org).bind(reason.as_str()).bind(members)
        .execute(&mut *conn).await?;
    Ok(())
}

/// `member` took part in `thread`: commented on it or on its proposal or change, or decided
/// one of its proposals. They are listed among its people with role `member` (a role they
/// hold keeps) and follow it. A member removed from the thread stays removed, and a thread with
/// no thread record has no people list, so it is only followed.
pub async fn take_part(
    conn: &mut PgConnection,
    org: Uuid,
    thread: Uuid,
    member: Uuid,
    reason: Reason,
) -> AppResult<()> {
    sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) SELECT $1,$2,'member' WHERE EXISTS(SELECT 1 FROM workspace_threads WHERE id=$1) AND NOT EXISTS(SELECT 1 FROM thread_subscriptions s WHERE s.thread_id=$1 AND s.member_id=$2 AND NOT s.subscribed AND s.reason='removed') ON CONFLICT(thread_id,user_id) DO NOTHING")
        .bind(thread)
        .bind(member)
        .execute(&mut *conn)
        .await?;
    subscribe(conn, org, thread, &[member], reason).await
}

/// Stops `member` following `thread`, and keeps that against automatic subscription.
pub async fn unsubscribe(
    conn: &mut PgConnection,
    org: Uuid,
    thread: Uuid,
    member: Uuid,
    reason: &str,
) -> AppResult<()> {
    sqlx::query("INSERT INTO thread_subscriptions(thread_id,member_id,org_id,subscribed,reason) VALUES($1,$2,$3,false,$4) ON CONFLICT(thread_id,member_id) DO UPDATE SET subscribed=false,reason=EXCLUDED.reason,updated_at=now()")
        .bind(thread).bind(member).bind(org).bind(reason)
        .execute(&mut *conn).await?;
    Ok(())
}

/// Whether `member` follows `thread`, and why.
pub async fn subscription(conn: &mut PgConnection, thread: Uuid, member: Uuid) -> AppResult<Value> {
    let row: Option<(bool, String, DateTime<Utc>)> = sqlx::query_as(
        "SELECT subscribed,reason,updated_at FROM thread_subscriptions WHERE thread_id=$1 AND member_id=$2",
    )
    .bind(thread)
    .bind(member)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(match row {
        Some((subscribed, reason, at)) => {
            json!({"subscribed": subscribed, "reason": reason, "since": at})
        }
        None => json!({"subscribed": false, "reason": null, "since": null}),
    })
}

/// The members following `thread`.
pub async fn followers(conn: &mut PgConnection, thread: Uuid) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT member_id FROM thread_subscriptions WHERE thread_id=$1 AND subscribed ORDER BY member_id",
    )
    .bind(thread)
    .fetch_all(&mut *conn)
    .await?)
}

/// The thread a document is on, if any.
pub async fn document_thread(conn: &mut PgConnection, document: Uuid) -> AppResult<Option<Uuid>> {
    Ok(
        sqlx::query_scalar("SELECT thread_id FROM workspace_artifacts WHERE document_id=$1")
            .bind(document)
            .fetch_optional(&mut *conn)
            .await?,
    )
}

/// The thread a document belongs to — its ID and title — when a thread the `actor` can read
/// contributed it: the first of its threads in role order (proposed, revised, brought), from the
/// same reader-filtered list the document read gives (`knowledge_files::origin_threads`). A
/// decision recorded on a thread keeps that thread after the proposal is decided.
pub async fn document_thread_summary(
    state: &crate::AppState,
    actor: Uuid,
    org: Uuid,
    document: Uuid,
) -> AppResult<Option<(Uuid, String)>> {
    let threads =
        crate::knowledge_files::origin_threads::contributing(state, actor, org, document, &[])
            .await?;
    Ok(threads.into_iter().next().map(|link| {
        let title = link.title.trim().to_owned();
        let title = if title.is_empty() {
            "Untitled thread".to_owned()
        } else {
            title
        };
        (link.thread, title)
    }))
}

/// Records that a change of a thread was raised, merged or rejected by `actor`, once per
/// submission, state and head. Its raiser and its merger follow the thread.
pub async fn record_change(
    conn: &mut PgConnection,
    submission: Uuid,
    state: &'static str,
    actor: Option<Uuid>,
) -> AppResult<()> {
    record_change_with(conn, submission, state, actor, Value::Null).await
}

/// [`record_change`] with more facts in the entry's data, such as where a release went.
pub async fn record_change_with(
    conn: &mut PgConnection,
    submission: Uuid,
    state: &'static str,
    actor: Option<Uuid>,
    extra: Value,
) -> AppResult<()> {
    record_change_keyed(conn, submission, state, actor, extra, None).await
}

/// [`record_change_with`] for a state a change can reach more than once at one head, such as a
/// release check on each build that contains it: `key` names the occurrence, and each key is
/// recorded once.
pub async fn record_change_keyed(
    conn: &mut PgConnection,
    submission: Uuid,
    state: &'static str,
    actor: Option<Uuid>,
    extra: Value,
    key: Option<&str>,
) -> AppResult<()> {
    record_change_to(conn, submission, state, actor, Vec::new(), extra, key).await
}

/// [`record_change_keyed`] for an entry that is for `addressed`.
async fn record_change_to(
    conn: &mut PgConnection,
    submission: Uuid,
    state: &'static str,
    actor: Option<Uuid>,
    addressed: Vec<Uuid>,
    extra: Value,
    key: Option<&str>,
) -> AppResult<()> {
    type Row = (
        Uuid,
        Uuid,
        Uuid,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let row: Option<Row> = sqlx::query_as(&format!("SELECT p.org_id,s.project_id,s.thread_id,s.head_sha,s.description,{} FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.id=$1", crate::source::change_title::PARTS))
        .bind(submission)
        .fetch_optional(&mut *conn)
        .await?;
    let Some((org, project, thread, head, description, subject, from, delivered)) = row else {
        return Ok(());
    };
    let title = crate::source::change_title::own_title(
        subject.as_deref(),
        from.as_deref(),
        delivered.as_deref(),
    );
    let change = format!("submission:{submission}");
    record(
        conn,
        Entry {
            org,
            project: Some(project),
            thread: Some(thread),
            actor,
            kind: "change",
            subject: Some(Subject::Change(&change)),
            addressed,
            body: None,
            data: {
                let mut data = json!({"state": state, "title": title, "description": description, "headSha": head});
                if let (Some(data), Value::Object(extra)) = (data.as_object_mut(), extra) {
                    data.extend(extra);
                }
                data
            },
            operation: match key {
                Some(key) => format!("change:{state}:{submission}:{key}"),
                None => format!("change:{state}:{submission}:{head}"),
            },
        },
    )
    .await?;
    // Its raiser follows the thread, and so does whoever merged it: in one transaction with the
    // entry, so they hear this merge and then its release.
    match (actor, state) {
        (Some(actor), "raised") => subscribe(conn, org, thread, &[actor], Reason::Raised).await?,
        (Some(actor), "merged") => subscribe(conn, org, thread, &[actor], Reason::Decided).await?,
        _ => {}
    }
    Ok(())
}

/// Records that a raised change followed its branch from `previous` to the head it has now,
/// once per head. Its reviewers are named on the entry, so they hear of it as theirs; the
/// thread's followers hear of it as of any entry. Nobody did this, so no one is named.
pub async fn record_change_moved(
    conn: &mut PgConnection,
    submission: Uuid,
    previous: &str,
    rewritten: bool,
) -> AppResult<()> {
    type SubmissionRow = (
        Uuid,
        Uuid,
        Uuid,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let row: Option<SubmissionRow> = sqlx::query_as(&format!("SELECT p.org_id,s.project_id,s.thread_id,s.head_sha,s.description,{} FROM source_submissions s JOIN projects p ON p.id=s.project_id WHERE s.id=$1", crate::source::change_title::PARTS))
        .bind(submission)
        .fetch_optional(&mut *conn)
        .await?;
    let Some((org, project, thread, head, description, subject, from, delivered)) = row else {
        return Ok(());
    };
    let title = crate::source::change_title::own_title(
        subject.as_deref(),
        from.as_deref(),
        delivered.as_deref(),
    );
    let change = format!("submission:{submission}");
    let reviewers: Vec<Uuid> = operations::reviewers(conn, org, &change)
        .await?
        .iter()
        .filter_map(|reviewer| reviewer["memberId"].as_str()?.parse().ok())
        .collect();
    record(
        conn,
        Entry {
            org,
            project: Some(project),
            thread: Some(thread),
            actor: None,
            kind: "change",
            subject: Some(Subject::Change(&change)),
            addressed: reviewers,
            body: None,
            data: json!({"state": "updated", "title": title, "description": description,
                "headSha": head, "previousHeadSha": previous, "rewritten": rewritten}),
            operation: format!("change:updated:{submission}:{head}"),
        },
    )
    .await?;
    Ok(())
}

/// Records that the thread's delivery updated its change after `approver` approved it, so the
/// approval no longer counts: once per head, addressed to the approver.
pub async fn record_approval_dropped(
    conn: &mut PgConnection,
    submission: Uuid,
    approver: Uuid,
    previous: &str,
) -> AppResult<()> {
    let name: Option<String> = sqlx::query_scalar("SELECT name FROM users WHERE id=$1")
        .bind(approver)
        .fetch_optional(&mut *conn)
        .await?;
    record_change_to(
        conn,
        submission,
        "updated",
        None,
        vec![approver],
        json!({"approvalDropped": true, "approvedBy": name, "previousHeadSha": previous}),
        None,
    )
    .await
}

/// A thread's organization, project, the time now and its work's last progress.
type Ending = (Uuid, Option<Uuid>, DateTime<Utc>, Option<String>);

/// The longest reason a thread's ending records, in characters.
pub const REASON_MAX: usize = 500;

/// Records how the thread's delivery ended: `completed`, `failed` or `stopped`, by `actor`
/// when a member stopped it, with `reason` in plain words. A failure without a reason gives the
/// work's last progress, which says what failed. One entry per ending.
pub async fn record_outcome(
    conn: &mut PgConnection,
    thread: Uuid,
    state: &'static str,
    actor: Option<Uuid>,
    reason: Option<&str>,
) -> AppResult<()> {
    record_outcome_with_key(conn, thread, state, actor, reason, None).await
}

/// Like [`record_outcome`], keyed deterministically by `operation_key` (for example the
/// delivery Result document id) so retries or replays cannot emit duplicate outcome entries.
pub async fn record_outcome_once(
    conn: &mut PgConnection,
    thread: Uuid,
    state: &'static str,
    actor: Option<Uuid>,
    reason: Option<&str>,
    operation_key: &str,
) -> AppResult<()> {
    record_outcome_with_key(conn, thread, state, actor, reason, Some(operation_key)).await
}

async fn record_outcome_with_key(
    conn: &mut PgConnection,
    thread: Uuid,
    state: &'static str,
    actor: Option<Uuid>,
    reason: Option<&str>,
    operation_key: Option<&str>,
) -> AppResult<()> {
    let row: Option<Ending> = sqlx::query_as(
        "SELECT r.org_id,r.project_id,now(),w.progress FROM resources r LEFT JOIN team_work w ON w.thread_id=r.id WHERE r.id=$1 AND r.kind='thread'",
    )
    .bind(thread)
    .fetch_optional(&mut *conn)
    .await?;
    let Some((org, project, at, progress)) = row else {
        return Ok(());
    };
    let reason = reason
        .map(str::to_owned)
        .or_else(|| {
            (state == "failed")
                .then(|| progress.as_deref().map(failure_reason))
                .flatten()
                .flatten()
        })
        .map(|r| r.trim().chars().take(REASON_MAX).collect::<String>())
        .filter(|r| !r.is_empty());
    let mut data = json!({"state": state});
    if let Some(reason) = reason {
        data["reason"] = json!(reason);
    }
    let operation = match operation_key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(key) => format!("outcome:{thread}:{state}:{key}"),
        None => format!("outcome:{thread}:{state}:{}", at.timestamp_micros()),
    };
    record(
        conn,
        Entry {
            org,
            project,
            thread: Some(thread),
            actor,
            kind: "outcome",
            subject: None,
            addressed: Vec::new(),
            body: None,
            data,
            operation,
        },
    )
    .await?;
    Ok(())
}

/// What failed, from the progress a failed delivery recorded: its sentence without the
/// "Delivery execution failed" lead the timeline line already says.
fn failure_reason(progress: &str) -> Option<String> {
    let progress = progress.trim();
    let reason = progress
        .strip_prefix("Delivery execution failed")
        .map(|rest| rest.trim_start_matches([':', '.']).trim())
        .unwrap_or(progress);
    (!reason.is_empty()).then(|| reason.to_owned())
}

/// The key a proposal's revision entry is recorded under, so the revising call can add the
/// exchange it answers.
pub fn revision_operation(revision: Uuid, document: Uuid) -> String {
    format!("revision:{revision}:{document}")
}

/// What a revision changed, as a reader scans it: how many lines it added and removed, and
/// the sections (Markdown headings) whose text changed.
pub fn what_changed(old: &str, new: &str) -> Value {
    fn sections(text: &str) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = vec![(String::new(), String::new())];
        for line in text.lines() {
            // A level-one heading is the document's title, not a section.
            if line.starts_with("##") {
                out.push((
                    line.trim_start_matches('#').trim().to_owned(),
                    String::new(),
                ));
            } else if let Some(last) = out.last_mut() {
                last.1.push_str(line.trim_end());
                last.1.push('\n');
            }
        }
        out
    }
    fn count(text: &str) -> std::collections::HashMap<&str, i64> {
        let mut counts = std::collections::HashMap::<&str, i64>::new();
        for line in text.lines().map(str::trim_end).filter(|l| !l.is_empty()) {
            *counts.entry(line).or_default() += 1;
        }
        counts
    }
    // Lines and sections of the body: the frontmatter changes with every decision and note.
    let body = |text: &str| {
        crate::knowledge_files::okf::split(text)
            .map(|(_, body)| body)
            .unwrap_or_else(|_| text.to_owned())
    };
    let (old_body, new_body) = (body(old), body(new));
    let (before, after) = (count(&old_body), count(&new_body));
    let added: i64 = after
        .iter()
        .map(|(line, n)| (n - before.get(line).copied().unwrap_or(0)).max(0))
        .sum();
    let removed: i64 = before
        .iter()
        .map(|(line, n)| (n - after.get(line).copied().unwrap_or(0)).max(0))
        .sum();
    let (old_sections, new_sections) = (sections(&old_body), sections(&new_body));
    let mut changed: Vec<String> = Vec::new();
    for (heading, text) in &new_sections {
        let was = old_sections
            .iter()
            .find(|(h, _)| h == heading)
            .map(|(_, t)| t.trim());
        // Blank lines around a section are not a change to it.
        if heading.is_empty() || was == Some(text.trim()) {
            continue;
        }
        changed.push(heading.clone());
    }
    for (heading, _) in &old_sections {
        if !heading.is_empty() && !new_sections.iter().any(|(h, _)| h == heading) {
            changed.push(heading.clone());
        }
    }
    changed.truncate(12);
    // The title the frontmatter names, else the level-one heading.
    let title = |text: &str| {
        crate::knowledge_files::okf::parse(text)
            .ok()
            .map(|c| c.title)
            .filter(|t| !t.is_empty())
            .or_else(|| {
                text.lines()
                    .find(|l| l.starts_with("# "))
                    .map(|l| l[2..].trim().to_owned())
            })
    };
    let (title_before, title_after) = (title(old), title(new));
    let retitled = title_before != title_after;
    if retitled {
        changed.insert(0, "title".to_owned());
    }
    let said = changed_line(added, removed, &changed);
    let mut out =
        json!({"linesAdded": added, "linesRemoved": removed, "sections": changed, "changed": said});
    if retitled {
        out["titleBefore"] = json!(title_before);
        out["titleAfter"] = json!(title_after);
    }
    out
}

/// "3 lines added, 1 removed; changed: Payload", or "title changed" when only the title did.
pub fn changed_line<S: AsRef<str>>(added: i64, removed: i64, sections: &[S]) -> String {
    let sections: Vec<&str> = sections.iter().map(AsRef::as_ref).collect();
    if added + removed == 0 && sections == ["title"] {
        return "title changed".to_owned();
    }
    let noun = if added == 1 { "line" } else { "lines" };
    let mut said = format!("{added} {noun} added, {removed} removed");
    if !sections.is_empty() {
        said.push_str(&format!("; changed: {}", sections.join(", ")));
    }
    said
}

/// The exchange a revision answers, as `actor` may cite it: a teammate message they sent or
/// received, or a conversation entry on a thread they can read.
pub async fn exchange(
    state: &crate::AppState,
    org: Uuid,
    actor: Uuid,
    reference: Uuid,
) -> AppResult<Value> {
    let message: Option<(String, DateTime<Utc>, Option<Uuid>)> = sqlx::query_as("SELECT u.name,t.created_at,t.thread_id FROM team_messages t JOIN users u ON u.id=t.sender_id WHERE t.id=$1 AND t.org_id=$2 AND (t.sender_id=$3 OR EXISTS(SELECT 1 FROM team_message_recipients r WHERE r.message_id=t.id AND r.recipient_id=$3))")
        .bind(reference).bind(org).bind(actor)
        .fetch_optional(&state.pool).await?;
    if let Some((by, at, thread)) = message {
        return Ok(
            json!({"kind": "message", "id": reference, "by": by, "at": at, "threadId": thread}),
        );
    }
    let mut conn = state.pool.acquire().await?;
    if let Some((entry, Some(thread), project)) = entry(&mut conn, org, reference).await?
        && state.authz.check(actor, org, thread, "read").await.is_ok()
        && let ids = readers::documents(std::slice::from_ref(&entry))
        && readers::readable(&state.authz, &mut conn, actor, org, project, &ids)
            .await
            .len()
            == ids.len()
    {
        return Ok(
            json!({"kind": "entry", "id": reference, "by": entry["by"]["name"], "at": entry["at"], "threadId": thread}),
        );
    }
    Err(AppError::Invalid(
        "respondsTo is not a message or conversation entry you can read. Nothing changed. Use a messageId from read messages or an entryId from read threads/<threadId>/conversation.".into(),
    ))
}

/// Notes on a recorded entry the exchange it answers. Whether an entry was recorded.
pub async fn answering(
    pool: &sqlx::PgPool,
    org: Uuid,
    operation: String,
    answers: &Value,
) -> AppResult<bool> {
    let updated = sqlx::query("UPDATE thread_activity SET data=data||jsonb_build_object('respondsTo',$3::jsonb) WHERE org_id=$1 AND operation_id=$2")
        .bind(org)
        .bind(operation)
        .bind(answers)
        .execute(pool)
        .await?;
    Ok(updated.rows_affected() > 0)
}

/// How a stored message or comment refers to an image: by id, never by a link, since a link
/// acts as the member it was issued to and expires within a day.
const MEDIA_MARK: &str = "[media:";

/// A body with each Supabuild media link (`…/m/<mediaId>/<rendition>/<expires>/<signature>`)
/// replaced by `[media:<mediaId>]`, and the ids it referred to, in order, once each.
pub fn media_references(body: &str) -> (String, Vec<Uuid>) {
    static LINK: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?:https?://[^\s<>()\[\]]+)?/m/([0-9a-fA-F-]{36})/[A-Za-z]+/\d+/[A-Za-z0-9_\-]+",
        )
        .expect("media link pattern")
    });
    let mut ids = Vec::new();
    let rewritten = LINK.replace_all(body, |found: &regex::Captures<'_>| {
        match Uuid::parse_str(&found[1]) {
            Ok(id) => {
                if !ids.contains(&id) {
                    ids.push(id);
                }
                format!("{MEDIA_MARK}{id}]")
            }
            Err(_) => found[0].to_owned(),
        }
    });
    (rewritten.into_owned(), ids)
}

/// A stored body as one reader sees it: each `[media:<id>]` becomes the image's preview, with
/// links issued to them, or a note that they cannot open it.
pub fn inline_media(body: &str, shown: &[Value]) -> String {
    let mut out = body.to_owned();
    for item in shown {
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        let mark = format!("{MEDIA_MARK}{id}]");
        if !out.contains(&mark) {
            continue;
        }
        let caption = item["caption"].as_str().unwrap_or("image");
        let with = match item["previewUrl"].as_str().or(item["url"].as_str()) {
            Some(link) => format!("![{caption}]({link})"),
            None => format!("[{caption}: you don't have access to this image]"),
        };
        out = out.replace(&mark, &with);
    }
    out
}

/// The ids a stored body refers to with `[media:<id>]`.
pub fn marked_media(body: &str) -> Vec<Uuid> {
    body.match_indices(MEDIA_MARK)
        .filter_map(|(at, _)| {
            Uuid::parse_str(body.get(at + MEDIA_MARK.len()..at + MEDIA_MARK.len() + 36)?).ok()
        })
        .collect()
}

/// Media items as one reader sees them: each item they can open now, with its kind and caption
/// and links issued to them through `grant`'s connection, so their agent can show it inline;
/// an item they cannot open shows only its caption and how to get access.
pub async fn media_links(
    state: &crate::AppState,
    grant: &crate::agent_access::Grant,
    ids: &[Uuid],
) -> AppResult<Value> {
    if ids.is_empty() {
        return Ok(json!([]));
    }
    let links = crate::media::issue_member_links(state, grant.id, ids).await?;
    let described: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        "SELECT id,kind,media_type,caption FROM media WHERE id=ANY($1) AND state='ready'",
    )
    .bind(ids)
    .fetch_all(&state.pool)
    .await?;
    Ok(json!(
        ids.iter()
            .filter_map(|id| {
                let (_, kind, media_type, caption) =
                    described.iter().find(|(d, _, _, _)| d == id)?;
                Some(match links.iter().find(|link| link.media_id == *id) {
                    Some(link) => json!({"id": id, "kind": kind, "mediaType": media_type, "caption": caption, "access": true,
                        "url": link.url, "previewUrl": link.preview_url, "linksExpireAt": link.expires_at}),
                    None => json!({"id": id, "kind": kind, "mediaType": media_type, "caption": caption, "access": false,
                        "note": "You don't have access to this image. Ask the sender to add you to the thread it is on, or ask an admin of this instance for access to that project."}),
                })
            })
            .collect::<Vec<_>>()
    ))
}

/// Records that `uploader` added a finished image or video to each thread it is on, once per
/// item and thread; the thread's followers hear of it with a preview.
pub async fn record_media(conn: &mut PgConnection, media: Uuid) -> AppResult<()> {
    let rows: Vec<(Uuid, Option<Uuid>, Uuid, Uuid, String, String)> = sqlx::query_as("SELECT r.org_id,r.project_id,r.id,m.uploader_id,m.kind,m.caption FROM media m JOIN media_attachments a ON a.media_id=m.id AND a.target_kind='thread' AND a.removed_at IS NULL JOIN resources r ON r.id::text=a.target_id AND r.kind='thread' WHERE m.id=$1 AND m.state='ready'")
        .bind(media)
        .fetch_all(&mut *conn)
        .await?;
    for (org, project, thread, uploader, kind, caption) in rows {
        record(
            conn,
            Entry {
                org,
                project,
                thread: Some(thread),
                actor: Some(uploader),
                kind: "media",
                subject: None,
                addressed: Vec::new(),
                body: None,
                data: json!({"mediaIds": [media], "kind": kind, "caption": caption}),
                operation: format!("media:{media}:{thread}"),
            },
        )
        .await?;
    }
    Ok(())
}

/// Entries about `thread`: its own, and those about the documents on it.
const ABOUT_THREAD: &str = "(e.thread_id=$1 OR (e.thread_id IS NULL AND e.subject_kind='document' AND e.subject_id IN (SELECT a.document_id::text FROM workspace_artifacts a WHERE a.thread_id=$1)))";

const COLUMNS: &str = "e.id,e.thread_id,e.actor_id,u.name AS actor,e.kind,e.subject_kind,e.subject_id,e.addressed,e.body,e.data,e.created_at";

/// The newest `limit` entries about `thread`, before `before` when given, oldest first, as they
/// are stored. What a reader gets of them goes through [`readers`].
pub async fn thread_entries(
    conn: &mut PgConnection,
    thread: Uuid,
    before: Option<DateTime<Utc>>,
    limit: i64,
) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(&format!("SELECT * FROM (SELECT {COLUMNS} FROM thread_activity e LEFT JOIN users u ON u.id=e.actor_id WHERE {ABOUT_THREAD} AND e.kind<>'picked_up' AND ($2::timestamptz IS NULL OR e.created_at<$2) ORDER BY e.created_at DESC,e.id DESC LIMIT $3) s ORDER BY created_at,id"))
        .bind(thread).bind(before).bind(limit)
        .fetch_all(&mut *conn).await?;
    let mut entries = render(conn, &rows).await?;
    // What agents did with each bubble, under the bubble (`pickups`).
    pickups::attach(conn, &mut entries).await?;
    Ok(entries)
}

/// The entries about one subject (a document's or a change's discussion), oldest first.
pub async fn subject_entries(
    conn: &mut PgConnection,
    org: Uuid,
    subject: Subject<'_>,
) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(&format!("SELECT {COLUMNS} FROM thread_activity e LEFT JOIN users u ON u.id=e.actor_id WHERE e.org_id=$1 AND e.subject_kind=$2 AND e.subject_id=$3 ORDER BY e.created_at,e.id LIMIT 200"))
        .bind(org).bind(subject.kind()).bind(subject.id())
        .fetch_all(&mut *conn).await?;
    let mut entries = render(conn, &rows).await?;
    pickups::attach(conn, &mut entries).await?;
    Ok(entries)
}

/// Who is a named reviewer of each change on a thread now. The newest request or withdrawal
/// for a member decides, and a withdrawal takes them off.
pub async fn reviewer_ids(
    pool: &sqlx::PgPool,
    org: Uuid,
    thread: Uuid,
) -> AppResult<std::collections::HashMap<String, Vec<Uuid>>> {
    let rows: Vec<(String, String, Vec<Uuid>)> = sqlx::query_as("SELECT subject_id, kind, addressed FROM thread_activity WHERE org_id=$1 AND thread_id=$2 AND subject_kind='change' AND kind IN ('review_requested','review_withdrawn') AND subject_id IS NOT NULL ORDER BY created_at DESC, id DESC")
        .bind(org).bind(thread).fetch_all(pool).await?;
    let mut named: std::collections::HashMap<String, Vec<Uuid>> = std::collections::HashMap::new();
    let mut seen = std::collections::HashSet::new();
    for (subject, kind, addressed) in rows {
        for member in addressed {
            if !seen.insert((subject.clone(), member)) {
                continue;
            }
            if kind == "review_requested" {
                named.entry(subject.clone()).or_default().push(member);
            }
        }
    }
    Ok(named)
}

/// One entry, with the thread it is on (its own, or its document's).
pub async fn entry(
    conn: &mut PgConnection,
    org: Uuid,
    id: Uuid,
) -> AppResult<Option<(Value, Option<Uuid>, Option<Uuid>)>> {
    let row = sqlx::query(&format!("SELECT {COLUMNS},e.project_id,coalesce(e.thread_id,(SELECT a.thread_id FROM workspace_artifacts a WHERE e.subject_kind='document' AND a.document_id::text=e.subject_id)) AS on_thread FROM thread_activity e LEFT JOIN users u ON u.id=e.actor_id WHERE e.org_id=$1 AND e.id=$2"))
        .bind(org).bind(id)
        .fetch_optional(&mut *conn).await?;
    let Some(row) = row else { return Ok(None) };
    let thread: Option<Uuid> = row.get("on_thread");
    let project: Option<Uuid> = row.get("project_id");
    let mut rendered = render(conn, std::slice::from_ref(&row)).await?;
    pickups::attach(conn, &mut rendered).await?;
    let mut value = rendered.pop().unwrap_or(Value::Null);
    value["threadId"] = json!(thread);
    Ok(Some((value, thread, project)))
}

/// How long a raised change waits before its followers hear of it, so a change merged or
/// rejected soon after is one notice ("X merged <change>"). A join is told at once (decision
/// 144ffc24, rule 7).
pub const SETTLE_SECONDS: i64 = 300;

/// A change's outcomes. They are news about the change, not an echo of what someone wrote, so
/// they reach every follower, the member who merged it included.
pub const OUTCOMES: [&str; 4] = ["merged", "published", "deployed", "checked"];

/// Entries newer than `since` that `member` hears of, in `projects`: about a thread they follow,
/// recorded since they started following it, or addressed to them; never their own, except a
/// change's [`OUTCOMES`], what their delivery sandbox wrote (a comment it posts carries their
/// name, and they follow the work through it) and, on `connection`, their own comments meant
/// for their agent ([`own_comment_sql`], decision "A member's own comments reach the agent
/// working that thread"). A teammate
/// message reaches its recipients as `message.updated`, which names the thread, so they do not
/// hear of it twice; the thread's other followers hear of it here. Oldest first, at most `limit`, as (project, entry,
/// when). `only` keeps one thread's.
///
/// Like the thread's timeline (`quiet`), a change is one notice: a raised change is heard of
/// once it has waited [`SETTLE_SECONDS`] without being merged or rejected, and never again when
/// it is raised again; a merge or rejection is heard of at once. A join is heard of at once, so
/// people see right away that a session started on the thread.
pub async fn changed(
    pool: &sqlx::PgPool,
    org: Uuid,
    member: Uuid,
    projects: &[Uuid],
    only: Option<Uuid>,
    since: DateTime<Utc>,
    limit: i64,
    connection: Option<(Uuid, &str)>,
) -> AppResult<Vec<(Uuid, Uuid, DateTime<Utc>)>> {
    // A local build, prototype handoff or Chief's handoff is addressed to one receiver, even when
    // the member has several listening sessions or does not follow this thread.
    let build = "(e.actor_id=$4 AND e.kind='comment' AND e.data->>'via' IN ('decision','prototype_handoff','local_handoff') AND e.data->>'buildReceiver'=$10)";
    Ok(sqlx::query_as(&format!("SELECT e.project_id,e.id,e.created_at FROM thread_activity e \
        CROSS JOIN LATERAL (SELECT coalesce(e.thread_id,(SELECT a.thread_id FROM workspace_artifacts a WHERE e.subject_kind='document' AND a.document_id::text=e.subject_id)) AS thread) t \
        WHERE e.org_id=$1 AND e.project_id=ANY($3) AND (e.actor_id IS DISTINCT FROM $4 OR (e.kind='change' AND e.data->>'state' = ANY($8)) OR (e.kind='comment' AND e.data->>'agent'='delivery-sandbox') OR {own} OR {build}) \
        AND (CASE WHEN e.kind='change' AND e.data->>'state'='raised' \
            THEN e.created_at>$2-make_interval(secs=>$7*2) AND e.created_at<=now()-make_interval(secs=>$7) \
            ELSE e.created_at>$2 END) \
        AND NOT (e.kind='change' AND e.data->>'state'='raised' AND EXISTS(SELECT 1 FROM thread_activity o WHERE o.org_id=e.org_id AND o.kind='change' AND o.subject_id=e.subject_id \
            AND ((o.data->>'state' IN ('merged','rejected') AND o.created_at>e.created_at) OR (o.data->>'state'='raised' AND (o.created_at,o.id)<(e.created_at,e.id))))) \
        AND NOT (e.kind='message' AND $4=ANY(e.addressed)) \
        AND (e.kind<>'picked_up' OR $4=ANY(e.addressed)) \
        AND ($5::uuid IS NULL OR t.thread=$5) \
        AND ({build} OR $4=ANY(e.addressed) OR EXISTS(SELECT 1 FROM thread_subscriptions s WHERE s.thread_id=t.thread AND s.member_id=$4 AND s.subscribed AND s.updated_at<=e.created_at)) \
        ORDER BY e.created_at,e.id LIMIT $6", own = own_comment_sql()))
        .bind(org).bind(since).bind(projects).bind(member).bind(only).bind(limit).bind(SETTLE_SECONDS as f64).bind(&OUTCOMES[..]).bind(connection.map(|c| c.0)).bind(connection.map(|c| c.1))
        .fetch_all(pool).await?)
}

/// The data `via` of a comment a member wrote by hand in Studio's composer (or a card that
/// sends the composer's command). A Slack reply is `via: "slack"`.
pub const VIA_STUDIO: &str = "studio";

/// When the member's own comment `e` (actor `$4`) reaches their connection `$9`: it is
/// meant for their agent, and `$9` is the agent working the thread for them.
///
/// - **Their own words.** Written by hand in Studio, or as a Slack reply whose sender Slack
///   proved is a full member of the install's workspace (`chatProven`: no guest, Connect or
///   deactivated user). The subject of a comment never proves who wrote it. Help,
///   claims, media-only comments and comments addressed to someone else (unless they call the
///   agent) are not instructions. Only a hand-written comment can call
///   their agent (`forAgent`, `@agent` or naming themselves): an agent connection's comment that
///   names the member ("Ready for @Max") is never their instruction, and its progress is not
///   their words, so agents are not flooded with their own work. A delivery sandbox's comment (`agent`) is told by the clause
///   above, and Chief's (written as the member, with no connection) is not their words.
/// - **Meant for the agent.** An @-mention always; otherwise the member's agent is actively
///   working the thread: a local session of theirs joined it, or the comment is on a change they
///   raised (the worker that owns the change).
/// - **Which connection.** The local session that
///   joined the thread (its newest join) while it is live: not revoked, not expired, its home
///   project not archived, and listening for `thread.activity` with its last delivery accepted (a closed terminal's
///   receiver that fails is not live). Otherwise every other live connection of the member (their
///   coordinator), which routes it to the right worker. Once one of their agents picked it up,
///   it goes nowhere else.
pub fn own_comment_sql() -> &'static str {
    "(e.kind='comment' AND e.actor_id=$4 AND $9::uuid IS NOT NULL AND e.data->>'agent' IS NULL \
        AND NOT (e.data ? 'connection') \
        AND NOT EXISTS(SELECT 1 FROM thread_activity p WHERE p.org_id=e.org_id AND p.kind='picked_up' AND p.subject_kind='entry' AND p.subject_id=e.id::text AND p.actor_id=$4) \
        AND (e.data->>'via'='studio' OR (e.data->>'via'='slack' AND e.data->'chatProven'='true'::jsonb)) \
        AND coalesce(e.data->>'kind','') NOT IN ('help','claim') AND btrim(coalesce(e.body,''))<>'' \
        AND (e.data->>'forAgent'='true' OR NOT EXISTS(SELECT 1 FROM unnest(e.addressed) a WHERE a<>$4)) \
        AND (e.data->>'forAgent'='true' \
            OR EXISTS(SELECT 1 FROM audit_events j WHERE j.org_id=e.org_id AND j.resource_id=t.thread AND j.action='local_session' AND j.actor_id=$4) \
            OR (e.subject_kind='change' AND EXISTS(SELECT 1 FROM source_submissions r WHERE 'submission:'||r.id::text=e.subject_id AND r.requested_by=$4))) \
        AND (SELECT CASE WHEN live.id IS NULL THEN true ELSE live.id=$9 END FROM (SELECT (SELECT c.id FROM agent_connections c \
                WHERE c.id::text=(SELECT j.data->>'connection' FROM audit_events j WHERE j.org_id=e.org_id AND j.resource_id=t.thread AND j.action='local_session' AND j.actor_id=$4 ORDER BY j.id DESC LIMIT 1) \
                AND c.actor_id=$4 AND c.revoked_at IS NULL AND c.expires_at>now() AND EXISTS(SELECT 1 FROM projects home WHERE home.id=c.project_id AND home.archived_at IS NULL) \
                AND EXISTS(SELECT 1 FROM mcp_event_subscriptions s WHERE s.grant_id=c.id AND s.event='thread.activity' AND (s.expires_at IS NULL OR s.expires_at>now()) AND s.last_delivery_error IS NULL)) AS id) live))"
}

/// A hold's line: who held what and why, and that its expiry is only a backstop.
fn hold_summary(by: &str, data: &Value, body: Option<&str>) -> String {
    let what = data["holds"].as_str().unwrap_or("a release");
    let until = data["expiresAt"]
        .as_str()
        .and_then(|at| at.parse::<DateTime<Utc>>().ok())
        .map(|at| at.format("%-d %b %H:%M UTC").to_string())
        .unwrap_or_default();
    let why = body.map(|why| format!(": {why}")).unwrap_or_default();
    match data["action"].as_str() {
        Some("placed") => {
            format!("{by} held {what}{why} (ends with its cause; backstop {until})")
        }
        Some("renewed") => format!("{by} renewed the hold on {what} to {until}{why}"),
        Some("lifted") => format!("{by} lifted the hold on {what}{why}"),
        _ => match data["endReason"].as_str() {
            Some("expired") => format!("The hold on {what} reached its backstop and ended"),
            _ => format!("The hold on {what} ended{why}"),
        },
    }
}

/// Every `thread_activity.kind` recorded in the database and emitted on `thread.activity`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActivityKind {
    Joined,
    ParticipantAdded,
    ParticipantRemoved,
    Message,
    Comment,
    Revision,
    ReviewRequested,
    ReviewWithdrawn,
    Shared,
    Proposal,
    Decision,
    Change,
    Outcome,
    Media,
    PickedUp,
    Nudge,
    Idle,
    Overlap,
    /// A hold placed, renewed, lifted or ended on a release, track or rollout (`thread_holds`).
    Hold,
}

/// All known `thread_activity` kinds, in canonical order.
pub const KINDS: [&str; 19] = [
    "joined",
    "participant_added",
    "participant_removed",
    "message",
    "comment",
    "revision",
    "review_requested",
    "review_withdrawn",
    "shared",
    "proposal",
    "decision",
    "change",
    "outcome",
    "media",
    "picked_up",
    "nudge",
    "idle",
    "overlap",
    "hold",
];

/// User-facing `outcome` states that are primary timeline items and mirrored to Slack two-way sync.
pub const MIRROR_OUTCOME_STATES: [&str; 7] = [
    "closed",
    "reopened",
    "finished",
    "more_coming",
    "completed",
    "failed",
    "stopped",
];

/// Visibility tier of a conversation entry across the web thread timeline and Slack two-way sync.
///
/// - `Primary`: full timeline item on the web and mirrored to Slack two-way sync (`comment`,
///   `media`, `change`, `proposal`, and `decision` keep their dedicated web rendering).
/// - `Quiet`: foldable system line on the web; not mirrored to Slack two-way sync.
/// - `Hidden`: not mirrored to Slack two-way sync and not shown as a generic timeline line on the
///   web (`message` keeps its dedicated web bubble rendering).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    Primary,
    Quiet,
    Hidden,
}

impl Visibility {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Quiet => "quiet",
            Self::Hidden => "hidden",
        }
    }

    pub const fn mirrored_to_slack(self) -> bool {
        matches!(self, Self::Primary)
    }
}

impl ActivityKind {
    pub const ALL: [Self; 19] = [
        Self::Joined,
        Self::ParticipantAdded,
        Self::ParticipantRemoved,
        Self::Message,
        Self::Comment,
        Self::Revision,
        Self::ReviewRequested,
        Self::ReviewWithdrawn,
        Self::Shared,
        Self::Proposal,
        Self::Decision,
        Self::Change,
        Self::Outcome,
        Self::Media,
        Self::PickedUp,
        Self::Nudge,
        Self::Idle,
        Self::Overlap,
        Self::Hold,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Joined => "joined",
            Self::ParticipantAdded => "participant_added",
            Self::ParticipantRemoved => "participant_removed",
            Self::Message => "message",
            Self::Comment => "comment",
            Self::Revision => "revision",
            Self::ReviewRequested => "review_requested",
            Self::ReviewWithdrawn => "review_withdrawn",
            Self::Shared => "shared",
            Self::Proposal => "proposal",
            Self::Decision => "decision",
            Self::Change => "change",
            Self::Outcome => "outcome",
            Self::Media => "media",
            Self::PickedUp => "picked_up",
            Self::Nudge => "nudge",
            Self::Idle => "idle",
            Self::Overlap => "overlap",
            Self::Hold => "hold",
        }
    }

    pub fn parse(kind: &str) -> Option<Self> {
        match kind {
            "joined" => Some(Self::Joined),
            "participant_added" => Some(Self::ParticipantAdded),
            "participant_removed" => Some(Self::ParticipantRemoved),
            "message" => Some(Self::Message),
            "comment" => Some(Self::Comment),
            "revision" => Some(Self::Revision),
            "review_requested" => Some(Self::ReviewRequested),
            "review_withdrawn" => Some(Self::ReviewWithdrawn),
            "shared" => Some(Self::Shared),
            "proposal" => Some(Self::Proposal),
            "decision" => Some(Self::Decision),
            "change" => Some(Self::Change),
            "outcome" => Some(Self::Outcome),
            "media" => Some(Self::Media),
            "picked_up" => Some(Self::PickedUp),
            "nudge" => Some(Self::Nudge),
            "idle" => Some(Self::Idle),
            "overlap" => Some(Self::Overlap),
            "hold" => Some(Self::Hold),
            _ => None,
        }
    }

    /// Classifies this kind (and its payload, for `outcome`) into one visibility tier.
    pub fn visibility(self, data: &Value) -> Visibility {
        match self {
            Self::Comment
            | Self::Media
            | Self::Change
            | Self::Revision
            | Self::ReviewRequested
            | Self::Shared
            | Self::Proposal
            | Self::Decision
            | Self::Overlap
            | Self::Hold => Visibility::Primary,
            Self::Outcome => match data["state"].as_str() {
                Some(state) if MIRROR_OUTCOME_STATES.contains(&state) => Visibility::Primary,
                _ => Visibility::Hidden,
            },
            Self::Joined | Self::ParticipantAdded | Self::ParticipantRemoved | Self::Nudge => {
                Visibility::Quiet
            }
            Self::Idle | Self::ReviewWithdrawn | Self::PickedUp | Self::Message => {
                Visibility::Hidden
            }
        }
    }

    /// Whether entries of this kind can ever be mirrored to Slack two-way sync.
    pub const fn can_mirror(self) -> bool {
        match self {
            Self::Comment
            | Self::Media
            | Self::Change
            | Self::Revision
            | Self::ReviewRequested
            | Self::Shared
            | Self::Proposal
            | Self::Decision
            | Self::Overlap
            | Self::Hold
            | Self::Outcome => true,
            Self::Joined
            | Self::ParticipantAdded
            | Self::ParticipantRemoved
            | Self::Nudge
            | Self::Idle
            | Self::ReviewWithdrawn
            | Self::PickedUp
            | Self::Message => false,
        }
    }
}

/// Visibility tier for an arbitrary `kind` + `data`. Unknown kinds default to [`Visibility::Hidden`].
pub fn entry_visibility(kind: &str, data: &Value) -> Visibility {
    ActivityKind::parse(kind)
        .map(|kind| kind.visibility(data))
        .unwrap_or(Visibility::Hidden)
}

/// Allowlist of `thread_activity` kinds that Slack two-way sync may mirror, derived from
/// [`ActivityKind`]. New kinds default to not mirrored unless explicitly classified as primary.
pub fn mirror_kinds() -> Vec<&'static str> {
    ActivityKind::ALL
        .into_iter()
        .filter(|kind| kind.can_mirror())
        .map(ActivityKind::as_str)
        .collect()
}

/// Whether `kind` is in the Slack two-way sync allowlist.
pub fn mirrors_kind(kind: &str) -> bool {
    ActivityKind::parse(kind).is_some_and(ActivityKind::can_mirror)
}

/// Whether a `thread_activity` entry (`kind` + `data`) is mirrored to Slack two-way sync.
pub fn mirrors_entry(kind: &str, data: &Value) -> bool {
    entry_visibility(kind, data).mirrored_to_slack()
}

/// Org timeline activity for the thread-list channel: only allowlisted primary kinds (and
/// user-facing outcome states), with the same change settle rules as [`changed`] and without
/// follower or DM filters.
pub async fn changed_for_mirror(
    pool: &sqlx::PgPool,
    org: Uuid,
    projects: &[Uuid],
    only: Option<Uuid>,
    since: DateTime<Utc>,
    limit: i64,
) -> AppResult<Vec<(Uuid, Uuid, DateTime<Utc>)>> {
    let allowed: Vec<String> = mirror_kinds().into_iter().map(str::to_owned).collect();
    let outcome_states: Vec<String> = MIRROR_OUTCOME_STATES
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    Ok(sqlx::query_as("SELECT e.project_id,e.id,e.created_at FROM thread_activity e \
        CROSS JOIN LATERAL (SELECT coalesce(e.thread_id,(SELECT a.thread_id FROM workspace_artifacts a WHERE e.subject_kind='document' AND a.document_id::text=e.subject_id)) AS thread) t \
        WHERE e.org_id=$1 AND e.project_id=ANY($2) \
        AND e.kind = ANY($5) \
        AND (e.kind <> 'outcome' OR e.data->>'state' = ANY($6)) \
        AND (CASE WHEN e.kind='change' AND e.data->>'state'='raised' \
            THEN e.created_at>$3-make_interval(secs=>$7*2) AND e.created_at<=now()-make_interval(secs=>$7) \
            ELSE e.created_at>$3 END) \
        AND NOT (e.kind='change' AND e.data->>'state'='raised' AND EXISTS(SELECT 1 FROM thread_activity o WHERE o.org_id=e.org_id AND o.kind='change' AND o.subject_id=e.subject_id \
            AND ((o.data->>'state' IN ('merged','rejected') AND o.created_at>e.created_at) OR (o.data->>'state'='raised' AND (o.created_at,o.id)<(e.created_at,e.id))))) \
        AND ($4::uuid IS NULL OR t.thread=$4) \
        ORDER BY e.created_at,e.id LIMIT $8")
        .bind(org)
        .bind(projects)
        .bind(since)
        .bind(only)
        .bind(&allowed)
        .bind(&outcome_states)
        .bind(SETTLE_SECONDS as f64)
        .bind(limit)
        .fetch_all(pool)
        .await?)
}

/// Entries as their readers see them: who, what, about what, for whom, and in plain words.
async fn render(conn: &mut PgConnection, rows: &[sqlx::postgres::PgRow]) -> AppResult<Vec<Value>> {
    let mut ids: Vec<Uuid> = rows
        .iter()
        .flat_map(|row| row.get::<Vec<Uuid>, _>("addressed"))
        .collect();
    ids.extend(rows.iter().filter_map(|row| {
        (row.get::<Option<String>, _>("subject_kind").as_deref() == Some("member"))
            .then(|| row.get::<Option<String>, _>("subject_id"))
            .flatten()
            .and_then(|id| Uuid::parse_str(&id).ok())
    }));
    ids.sort_unstable();
    ids.dedup();
    let names: std::collections::HashMap<Uuid, String> =
        sqlx::query_as::<_, (Uuid, String)>("SELECT id,name FROM users WHERE id=ANY($1)")
            .bind(&ids)
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .collect();
    let mut media_ids: Vec<Uuid> = rows
        .iter()
        .filter(|row| matches!(row.get::<String, _>("kind").as_str(), "comment" | "message"))
        .flat_map(|row| {
            let data: Value = row.get("data");
            data["mediaIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()))
                .collect::<Vec<_>>()
        })
        .collect();
    media_ids.sort_unstable();
    media_ids.dedup();
    let media_kinds: std::collections::HashMap<Uuid, String> = if media_ids.is_empty() {
        std::collections::HashMap::new()
    } else {
        sqlx::query_as::<_, (Uuid, String)>("SELECT id,kind FROM media WHERE id=ANY($1)")
            .bind(&media_ids)
            .fetch_all(&mut *conn)
            .await?
            .into_iter()
            .collect()
    };
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let id: Uuid = row.get("id");
        let kind: String = row.get("kind");
        let subject_kind: Option<String> = row.get("subject_kind");
        let subject_id: Option<String> = row.get("subject_id");
        let mut data: Value = row.get("data");
        // Keep internal routing and Slack rendering metadata out of public activity.
        if let Some(fields) = data.as_object_mut() {
            if matches!(kind.as_str(), "proposal" | "revision") {
                fields.remove("deciders");
            }
            fields.remove("connection");
            fields.remove("buildReceiver");
        }
        let mut body: Option<String> = row.get("body");
        if kind == "message"
            && let Some(message) = subject_id.as_deref().and_then(|s| Uuid::parse_str(s).ok())
        {
            body = crate::team_messages::thread_message_body(conn, message).await?;
        }
        let by = row
            .get::<Option<Uuid>, _>("actor_id")
            .map(|id| json!({"memberId": id, "name": row.get::<Option<String>, _>("actor")}));
        let to: Vec<Value> = row
            .get::<Vec<Uuid>, _>("addressed")
            .into_iter()
            .map(|id| json!({"memberId": id, "name": names.get(&id)}))
            .collect();
        let mut about = subject_kind
            .as_ref()
            .map(|kind| json!({"kind": kind, "id": subject_id}));
        if subject_kind.as_deref() == Some("member")
            && let Some(name) = subject_id
                .as_deref()
                .and_then(|s| Uuid::parse_str(s).ok())
                .and_then(|id| names.get(&id))
            && let Some(about) = about.as_mut()
        {
            about["name"] = json!(name);
        }
        if let (Some(about), Some(title)) = (about.as_mut(), data["title"].as_str()) {
            about["title"] = json!(title);
        }
        let visibility = entry_visibility(&kind, &data);
        let mut entry = json!({
            "entryId": id,
            "kind": kind,
            "visibility": visibility.as_str(),
            "at": row.get::<DateTime<Utc>, _>("created_at"),
            "by": by,
            "to": to,
            "about": about,
            "body": body,
            "data": data,
            "threadId": row.get::<Option<Uuid>, _>("thread_id"),
        });
        entry["summary"] = json!(summary_with_media_kinds(&entry, &media_kinds));
        out.push(entry);
    }
    Ok(out)
}

/// Formats the media noun phrase for a `comment` or `message` entry's `data.mediaIds`, using
/// `media_kinds` (from the `media` table) or `entry.media` when present.
///
/// - `html` -> `"a page"` / `"{n} pages"`
/// - `video` -> `"a video"` / `"{n} videos"`
/// - `image` (or unknown) -> `"an image"` / `"{n} images"`
/// - mixed kinds -> `"{n} items"`
fn media_attachment_phrase(
    entry: &Value,
    media_kinds: &std::collections::HashMap<Uuid, String>,
) -> Option<String> {
    let ids = entry["data"]["mediaIds"].as_array()?;
    let count = ids.len();
    if count == 0 {
        return None;
    }
    let mut images = 0usize;
    let mut videos = 0usize;
    let mut pages = 0usize;
    let media_items = entry["media"].as_array();
    for id_val in ids {
        let id_str = id_val.as_str().unwrap_or_default();
        let kind = Uuid::parse_str(id_str)
            .ok()
            .and_then(|uuid| media_kinds.get(&uuid).map(String::as_str))
            .or_else(|| {
                media_items.and_then(|items| {
                    items
                        .iter()
                        .find(|item| item["id"].as_str() == Some(id_str))
                        .and_then(|item| item["kind"].as_str())
                })
            });
        match kind {
            Some("html") => pages += 1,
            Some("video") => videos += 1,
            _ => images += 1,
        }
    }
    let distinct_kinds = usize::from(images > 0) + usize::from(videos > 0) + usize::from(pages > 0);
    let phrase = if distinct_kinds > 1 {
        format!("{count} items")
    } else if pages > 0 {
        if count == 1 {
            "a page".to_owned()
        } else {
            format!("{count} pages")
        }
    } else if videos > 0 {
        if count == 1 {
            "a video".to_owned()
        } else {
            format!("{count} videos")
        }
    } else if count == 1 {
        "an image".to_owned()
    } else {
        format!("{count} images")
    };
    Some(phrase)
}

/// An entry in plain words, as a timeline line or an event's summary says it.
pub fn summary(entry: &Value) -> String {
    summary_with_media_kinds(entry, &std::collections::HashMap::new())
}

fn summary_with_media_kinds(
    entry: &Value,
    media_kinds: &std::collections::HashMap<Uuid, String>,
) -> String {
    // What a delivery sandbox wrote carries its member's name, and says whose sandbox it is.
    let sandbox = (entry["data"]["agent"] == crate::team_work::SANDBOX_AGENT
        && entry["kind"] == "comment")
        .then(|| {
            let name = entry["by"]["name"].as_str().unwrap_or("A teammate");
            let owner = if name.ends_with('s') { "'" } else { "'s" };
            format!("{name}{owner} delivery sandbox")
        });
    let by = sandbox
        .as_deref()
        .unwrap_or_else(|| entry["by"]["name"].as_str().unwrap_or("Someone"));
    let names = |list: &Value| {
        let names: Vec<&str> = list
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["name"].as_str())
            .collect();
        match names.as_slice() {
            [] => "a teammate".to_owned(),
            [one] => (*one).to_owned(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        }
    };
    let data = &entry["data"];
    let title = entry["about"]["title"]
        .as_str()
        .map(|t| format!(" “{t}”"))
        .unwrap_or_default();
    let what = match entry["about"]["kind"].as_str() {
        Some("change") => "the change",
        _ => "the proposal",
    };
    match entry["kind"].as_str().unwrap_or_default() {
        "joined" => {
            let place = [data["repository"].as_str(), data["branch"].as_str()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            if place.is_empty() {
                format!("{by} joined the thread")
            } else {
                format!("{by} joined from a local session on {place}")
            }
        }
        "participant_added" => format!(
            "{by} added {} as {}",
            entry["about"]["name"].as_str().unwrap_or("a teammate"),
            match data["role"].as_str() {
                Some("reviewer") => "a reviewer",
                _ => "a member",
            }
        ),
        "participant_removed" => format!(
            "{by} removed {} from the thread",
            entry["about"]["name"].as_str().unwrap_or("a teammate")
        ),
        "message" => {
            let verb = if data["replyTo"].is_string() {
                "replied to"
            } else {
                "messaged"
            };
            let with = media_attachment_phrase(entry, media_kinds)
                .map(|phrase| format!(" with {phrase}"))
                .unwrap_or_default();
            format!("{by} {verb} {}{with}", names(&entry["to"]))
        }
        "comment" if data["kind"] == help::KIND && entry["about"].is_null() => {
            format!("{by} added help to the thread")
        }
        "comment" if data["kind"] == help::KIND => format!("{by} added help to {what}{title}"),
        // A claim on an item of the thread's remaining work (`remaining`).
        "comment" if data["kind"] == remaining::KIND => {
            match data["item"]["text"].as_str().filter(|text| !text.is_empty()) {
                Some(item) => format!("{by} claimed “{item}” from what is still coming"),
                None => format!("{by} claimed an item of what is still coming"),
            }
        }
        "comment" if entry["about"].is_null() => {
            match (
                entry["body"].is_string(),
                media_attachment_phrase(entry, media_kinds),
            ) {
                (_, None) => format!("{by} commented on the thread"),
                (false, Some(phrase)) => format!("{by} added {phrase} to the thread"),
                (true, Some(phrase)) => format!("{by} commented on the thread with {phrase}"),
            }
        }
        "comment" => format!("{by} commented on {what}{title}"),
        "revision" => {
            let from = data["from"].as_i64().unwrap_or(1);
            let to = data["to"].as_i64().unwrap_or(from + 1);
            let asked = data["respondsTo"]["by"]
                .as_str()
                .map(|who| format!(", answering {who}"))
                .unwrap_or_default();
            // A run of revisions told as one line (`runs`) says how many it covers.
            let times = match entry["revisions"].as_array().map_or(1, Vec::len) {
                1 => String::new(),
                n => format!(" {n} times"),
            };
            if data["pending"] == true {
                format!("{by} proposed changes to{title}{times}{asked}")
            } else if data["amended"] == true {
                format!("{by} fixed the wording of{title}{times}{asked}")
            } else {
                format!("{by} revised the proposal{title}{times}: v{from} → v{to}{asked}")
            }
        }
        "review_requested" => format!("{by} asked {} to review {what}{title}", names(&entry["to"])),
        "review_withdrawn" => {
            format!(
                "{by} took {} off the review of {what}{title}",
                names(&entry["to"])
            )
        }
        "shared" => {
            let title = entry["about"]["title"]
                .as_str()
                .map(|t| format!("“{t}”"))
                .unwrap_or_else(|| "a document".to_owned());
            format!("{by} shared {title} with {}", names(&entry["to"]))
        }
        "proposal" => {
            let waiting = if entry["to"].as_array().is_some_and(|to| !to.is_empty()) {
                format!(", waiting on {}", names(&entry["to"]))
            } else {
                String::new()
            };
            format!("{by} brought the proposal{title} to the thread{waiting}")
        }
        "decision" => {
            let verb = match data["action"].as_str() {
                Some("accept") => "accepted",
                Some("reject") => "rejected",
                _ => "retired",
            };
            format!("{by} {verb} the proposal{title}")
        }
        "change" => match data["state"].as_str() {
            // Releases shipped it: no one did this, so no one is named.
            Some("published") => format!("The change{title} is published"),
            // Its branch moved, and the change followed: no one did this here either.
            Some("updated") if data["rewritten"] == true => {
                format!(
                    "The change{title} was updated to a new head; its branch's history was rewritten"
                )
            }
            // Studio refused to merge it, and its approval was dropped.
            Some("updated") if data["returned"] == true => format!(
                "The change{title} needs approval again: it can't merge until the contract passes"
            ),
            Some("updated") if data["approvalDropped"] == true => {
                approval_dropped(&title, data)
            }
            Some("updated") => format!("The change{title} was updated to a new head"),
            Some("deployed") => match data["environment"].as_str().filter(|e| !e.is_empty()) {
                Some(environment) => format!("The change{title} is live in {environment}"),
                None => format!("The change{title} is live"),
            },
            // A release check ran on a build that contains it: no one is named for that either.
            Some("checked") => {
                let again = match (data["rerun"] == true, data["runs"].as_u64()) {
                    (true, Some(runs)) => format!(" again (run {runs})"),
                    (true, None) => " again".to_owned(),
                    _ => String::new(),
                };
                let target = data["deploymentTarget"]
                    .as_str()
                    .filter(|target| !target.is_empty())
                    .map(|target| format!(" on {target}"))
                    .unwrap_or_default();
                format!(
                    "The change{title} was checked{again}{target}: {}",
                    check_verdict(data)
                )
            }
            state => {
                let verb = match state {
                    Some("merged") => "merged",
                    Some("rejected") => "rejected",
                    _ => "raised",
                };
                // A change raised for an item of the thread's remaining work names it.
                let item = data["item"]["text"]
                    .as_str()
                    .filter(|item| !item.is_empty() && verb == "raised")
                    .map(|item| format!(" for “{item}”"))
                    .unwrap_or_default();
                format!("{by} {verb} the change{title}{item}")
            }
        },
        // A burst told as one entry (`runs`) counts its images, videos and pages.
        "media" if data["images"].is_number() => {
            let count = |n: u64, one: &str, many: &str| match n {
                0 => None,
                1 => Some(one.to_owned()),
                n => Some(format!("{n} {many}")),
            };
            let parts: Vec<String> = [
                count(data["images"].as_u64().unwrap_or(0), "an image", "images"),
                count(data["videos"].as_u64().unwrap_or(0), "a video", "videos"),
                count(data["pages"].as_u64().unwrap_or(0), "a page", "pages"),
            ]
            .into_iter()
            .flatten()
            .collect();
            let what = match parts.as_slice() {
                [] => "an item".to_owned(),
                [one] => one.clone(),
                [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
            };
            format!("{by} added {what} to the thread")
        }
        "media" => {
            let what = match data["kind"].as_str() {
                Some("video") => "a video",
                Some("html") => "a page",
                _ => "an image",
            };
            let caption = data["caption"]
                .as_str()
                .map(|c| format!(": “{c}”"))
                .unwrap_or_default();
            format!("{by} added {what} to the thread{caption}")
        }
        "nudge" => format!("{by} nudged {}", names(&entry["to"])),
        "idle" => "The thread went idle: it has had no activity for 24 hours".to_owned(),
        "hold" => hold_summary(by, data, entry["body"].as_str()),
        "overlap" if data["conflictingFiles"].is_array() => format!(
            "The trial merge with “{}” found conflicts in {}. Coordinate the edits on the two threads.",
            data["title"].as_str().unwrap_or_default(),
            data["conflictingFiles"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
        ),
        // Linked by what the two threads' changes and sessions touch (`workspace/scope.rs`).
        "overlap" if data["matchedBy"] == "scope" => match data["title"].as_str() {
            Some(title) => format!(
                "This thread and “{title}” work in the same code ({}): the people on both threads were told, so each can see the other's progress",
                data["why"]
                    .as_str()
                    .and_then(|why| why.strip_prefix("Both threads work in "))
                    .map(|place| place.trim_end_matches('.'))
                    .unwrap_or("the same repository")
            ),
            None => "This thread and a private thread work in the same code: the people on both threads were told"
                .to_owned(),
        },
        "overlap" => match data["title"].as_str() {
            Some(title) => format!(
                "This thread overlaps “{title}”: the people on both threads were told, so they can work together or drop one"
            ),
            None => "This thread overlaps a private thread: the people on both threads were told"
                .to_owned(),
        },
        "picked_up" => {
            let member = entry["by"]["name"].as_str();
            let agent = data["agent"].as_str().unwrap_or("agent");
            // "The delivery sandbox picked up Andrew's comment for Max"
            let (who, acting_for) = match agent {
                "delivery-sandbox" => ("The delivery sandbox".to_owned(), member),
                "chief" => ("Chief".to_owned(), member),
                _ => (capitalized(&pickups::acted_as(agent, member)), None),
            };
            let whose = match entry["to"][0]["name"].as_str() {
                Some(name) => format!("{name}'s"),
                None => "a".to_owned(),
            };
            let words = data["excerpt"]
                .as_str()
                .map(|words| format!(" “{words}”"))
                .unwrap_or_default();
            let acting_for = acting_for
                .map(|member| format!(" for {member}"))
                .unwrap_or_default();
            // The answer to a help entry says what came of it: "Max's local session declined
            // Andrew's help “…”: Already fixed on main".
            if let Some(outcome) = data["outcome"].as_str() {
                let did = match outcome {
                    "used" => "used",
                    "handed-on" => "handed on",
                    _ => "declined",
                };
                let note = data["note"]
                    .as_str()
                    .map(|note| format!(": {note}"))
                    .unwrap_or_default();
                return format!("{who} {did} {whose} help{words}{acting_for}{note}");
            }
            let what = match data["on"].as_str() {
                Some("message") => "message",
                _ => "comment",
            };
            format!("{who} picked up {whose} {what}{words}{acting_for}")
        }
        "outcome" => {
            let line = match (data["state"].as_str(), entry["by"].is_object()) {
                (Some("finished"), true) => format!("{by} marked the thread finished"),
                (Some("finished"), false) => "Thread marked finished".to_owned(),
                (Some("closed"), _) => match data["closedAs"].as_str() {
                    Some("replaced") => format!("{by} closed the thread as replaced"),
                    Some("finished") => format!("{by} closed the thread as finished"),
                    _ => format!("{by} closed the thread as dropped"),
                },
                (Some("reopened"), _) => format!("{by} reopened the thread"),
                // "More coming, because ...": the work goes on, nobody stopped it.
                (Some("more_coming"), true) => format!("{by} said more is coming"),
                (Some("more_coming"), false) => "More is coming".to_owned(),
                (Some("completed"), _) => "Delivery finished".to_owned(),
                (Some("failed"), _) => "Delivery failed".to_owned(),
                (_, true) => format!("{by} stopped the delivery"),
                (_, false) => "Delivery stopped".to_owned(),
            };
            match data["reason"].as_str().map(str::trim) {
                Some(reason) if !reason.is_empty() => {
                    format!("{line}: {}", reason.trim_end_matches('.'))
                }
                _ => line,
            }
        }
        other => format!("{by}: {other}"),
    }
}

/// "The change “T” was updated after Ana approved it, so that approval no longer counts and the
/// new version needs a review".
fn approval_dropped(title: &str, data: &Value) -> String {
    let after = match data["approvedBy"].as_str() {
        Some(name) => format!("{name} approved it"),
        None => "it was approved".to_owned(),
    };
    format!(
        "The change{title} was updated after {after}, so that approval no longer counts and the new version needs a review"
    )
}

/// `text` with its first letter in capitals: "the delivery sandbox" starts a line as "The".
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::summary;

    #[test]
    fn a_release_check_is_told_with_its_verdict_step_and_target_and_a_rerun_as_a_rerun() {
        let told = |data: serde_json::Value| {
            summary(&json!({
                "kind": "change",
                "about": {"kind": "change", "id": "submission:1", "title": "Stronger keys"},
                "data": data,
            }))
        };
        assert_eq!(
            told(
                json!({"state": "checked", "check": "failed", "step": "native install: first start", "deploymentTarget": "standalone-linux-x86_64", "runs": 1, "rerun": false})
            ),
            "The change “Stronger keys” was checked on standalone-linux-x86_64: failed at “native install: first start”"
        );
        assert_eq!(
            told(
                json!({"state": "checked", "check": "passed", "step": null, "deploymentTarget": "standalone-linux-x86_64", "runs": 2, "rerun": true})
            ),
            "The change “Stronger keys” was checked again (run 2) on standalone-linux-x86_64: passed"
        );
        assert_eq!(
            told(
                json!({"state": "checked", "check": "held", "step": "waits for the Standalone result", "deploymentTarget": "kubernetes-hosted", "runs": 1, "rerun": false})
            ),
            "The change “Stronger keys” was checked on kubernetes-hosted: held at “waits for the Standalone result”"
        );
        // The other outcomes read as they did.
        assert_eq!(
            told(json!({"state": "published"})),
            "The change “Stronger keys” is published"
        );
    }

    #[test]
    fn a_pickup_says_who_acted_on_whose_comment() {
        let line = summary(&json!({
            "kind": "picked_up",
            "by": {"memberId": "m", "name": "Max"},
            "to": [{"name": "Andrew"}],
            "data": {"agent": "local-session", "excerpt": "Retry three times"},
        }));
        assert_eq!(
            line,
            "Max's local session picked up Andrew's comment “Retry three times”"
        );
        let line = summary(&json!({
            "kind": "picked_up", "by": {"name": "Max"}, "to": [{"name": "Edwin"}],
            "data": {"agent": "delivery-sandbox", "on": "message"},
        }));
        assert_eq!(
            line,
            "The delivery sandbox picked up Edwin's message for Max"
        );
    }
    use serde_json::json;

    #[test]
    fn a_body_stores_media_by_id_and_shows_each_reader_their_own() {
        let id = uuid::Uuid::new_v4();
        let body = format!(
            "Look: https://foundry.example/m/{id}/preview/1764000000/abc_DEF-123 and again /m/{id}/original/1764000000/x"
        );
        let (stored, ids) = super::media_references(&body);
        assert_eq!(ids, [id]);
        assert_eq!(stored, format!("Look: [media:{id}] and again [media:{id}]"));
        assert!(!stored.contains("/m/"), "no link is stored: {stored}");
        assert_eq!(super::marked_media(&stored), [id, id]);
        let mine =
            json!([{"id": id.to_string(), "caption": "Panel", "previewUrl": "https://s/m/mine"}]);
        assert_eq!(
            super::inline_media(&stored, mine.as_array().unwrap()),
            "Look: ![Panel](https://s/m/mine) and again ![Panel](https://s/m/mine)"
        );
        let none = json!([{"id": id.to_string(), "caption": "Panel", "access": false}]);
        assert!(
            super::inline_media(&stored, none.as_array().unwrap())
                .contains("[Panel: you don't have access to this image]")
        );
    }

    #[test]
    fn an_ending_says_who_and_why() {
        let line = |by: serde_json::Value, data: serde_json::Value| {
            summary(&json!({"kind": "outcome", "by": by, "data": data}))
        };
        let max = json!({"memberId": "m", "name": "Max"});
        assert_eq!(
            line(
                max.clone(),
                json!({"state": "stopped", "reason": "Superseded by the retry thread."})
            ),
            "Max stopped the delivery: Superseded by the retry thread"
        );
        assert_eq!(
            line(max, json!({"state": "stopped"})),
            "Max stopped the delivery"
        );
        assert_eq!(
            line(
                json!(null),
                json!({"state": "failed", "reason": "the model budget is used up."})
            ),
            "Delivery failed: the model budget is used up"
        );
        assert_eq!(
            line(json!(null), json!({"state": "failed"})),
            "Delivery failed"
        );
        assert_eq!(
            line(
                json!(null),
                json!({"state": "completed", "reason": "Fix duplicate Delivery finished notifications."})
            ),
            "Delivery finished: Fix duplicate Delivery finished notifications"
        );
        assert_eq!(
            line(json!(null), json!({"state": "completed"})),
            "Delivery finished"
        );
        assert_eq!(
            super::failure_reason("Delivery execution failed: the model budget is used up."),
            Some("the model budget is used up.".to_owned())
        );
        assert_eq!(super::failure_reason("Delivery execution failed."), None);
        assert_eq!(
            super::failure_reason("The sandbox was lost."),
            Some("The sandbox was lost.".to_owned())
        );
    }

    #[test]
    fn a_revision_says_what_changed() {
        let old = "# Twice\n\n## Decision\n1. Retry twice.\n\n## Options\nA\n";
        let new = "# Thrice\n\n## Decision\n1. Retry three times.\n\n## Options\nA\n";
        let changed = super::what_changed(old, new);
        assert_eq!(changed["linesAdded"], 2);
        assert_eq!(changed["linesRemoved"], 2);
        assert_eq!(
            changed["sections"],
            serde_json::json!(["title", "Decision"])
        );
        assert_eq!(
            changed["changed"],
            "2 lines added, 2 removed; changed: title, Decision"
        );
        // A title the frontmatter names, changed alone, says so.
        let doc = |title: &str| {
            format!("---\ntype: decision\ntitle: {title}\n---\n## Decision\nWait 8 s.\n")
        };
        let retitled = super::what_changed(&doc("5 s"), &doc("8 s"));
        assert_eq!(retitled["changed"], "title changed");
        // A section added after another does not change the one before it.
        let before = "## Payload\nOne batch.\n";
        let after = "## Payload\nOne batch.\n\n## Opt out\nTurn it off.\n";
        assert_eq!(
            super::what_changed(before, after)["sections"],
            serde_json::json!(["Opt out"])
        );
        assert_eq!(
            (
                retitled["titleBefore"].as_str(),
                retitled["titleAfter"].as_str()
            ),
            (Some("5 s"), Some("8 s"))
        );
    }

    #[test]
    fn changed_line_uses_singular_for_one_line_added() {
        assert_eq!(
            super::changed_line::<&str>(1, 0, &[]),
            "1 line added, 0 removed"
        );
        assert_eq!(
            super::changed_line(1, 1, &["Decision"]),
            "1 line added, 1 removed; changed: Decision"
        );
        assert_eq!(
            super::changed_line::<&str>(0, 1, &[]),
            "0 lines added, 1 removed"
        );
        assert_eq!(
            super::changed_line(2, 1, &["Payload"]),
            "2 lines added, 1 removed; changed: Payload"
        );
    }

    #[test]
    fn entries_read_as_plain_attributed_lines() {
        let by = json!({"memberId": "a", "name": "Edwin"});
        let line = |kind: &str,
                    about: serde_json::Value,
                    to: serde_json::Value,
                    data: serde_json::Value| {
            summary(&json!({"kind": kind, "by": by, "about": about, "to": to, "data": data}))
        };
        assert_eq!(
            line("message", json!(null), json!([{"name": "Max"}]), json!({})),
            "Edwin messaged Max"
        );
        assert_eq!(
            line(
                "outcome",
                json!(null),
                json!([]),
                json!({"state": "more_coming", "reason": "The mobile check is left to the team."})
            ),
            "Edwin said more is coming: The mobile check is left to the team"
        );
        assert_eq!(
            line(
                "comment",
                json!(null),
                json!([]),
                json!({"agent": "delivery-sandbox"})
            ),
            "Edwin's delivery sandbox commented on the thread"
        );
        assert_eq!(
            line(
                "revision",
                json!({"kind": "document", "title": "Retry policy"}),
                json!([]),
                json!({"from": 1, "to": 2, "respondsTo": {"by": "Max"}})
            ),
            "Edwin revised the proposal “Retry policy”: v1 → v2, answering Max"
        );
        assert_eq!(
            line(
                "review_requested",
                json!({"kind": "change", "title": "Fix retries"}),
                json!([{"name": "Ana"}, {"name": "Max"}]),
                json!({})
            ),
            "Edwin asked Ana and Max to review the change “Fix retries”"
        );
        assert_eq!(
            line(
                "review_withdrawn",
                json!({"kind": "change", "title": "Fix retries"}),
                json!([{"name": "Ana"}]),
                json!({})
            ),
            "Edwin took Ana off the review of the change “Fix retries”"
        );
        assert_eq!(
            line(
                "review_requested",
                json!({"kind": "document", "title": "Retry policy"}),
                json!([{"name": "Ana"}]),
                json!({})
            ),
            "Edwin asked Ana to review the proposal “Retry policy”"
        );
        assert_eq!(
            line("nudge", json!(null), json!([{"name": "Ana"}]), json!({})),
            "Edwin nudged Ana"
        );
        assert_eq!(
            line("idle", json!(null), json!([]), json!({})),
            "The thread went idle: it has had no activity for 24 hours"
        );
        assert_eq!(
            line(
                "overlap",
                json!(null),
                json!([]),
                json!({"title": "Slack decision cards show the thread"})
            ),
            "This thread overlaps “Slack decision cards show the thread”: the people on both threads were told, so they can work together or drop one"
        );
        assert_eq!(
            line("overlap", json!(null), json!([]), json!({"private": true})),
            "This thread overlaps a private thread: the people on both threads were told"
        );
        assert_eq!(
            line(
                "shared",
                json!({"kind": "document", "title": "Retry notes"}),
                json!([{"name": "Ana"}]),
                json!({})
            ),
            "Edwin shared “Retry notes” with Ana"
        );
        assert_eq!(
            line(
                "change",
                json!({"kind": "change", "title": "Fix"}),
                json!([]),
                json!({"state": "rejected"})
            ),
            "Edwin rejected the change “Fix”"
        );
        assert_eq!(
            line(
                "proposal",
                json!({"kind": "document", "title": "T"}),
                json!([{"name": "Ana"}]),
                json!({})
            ),
            "Edwin brought the proposal “T” to the thread, waiting on Ana"
        );
    }

    #[test]
    fn media_summaries_match_attachment_kinds_for_pages_videos_images_and_mixed() {
        let by = json!({"memberId": "a", "name": "Edwin"});
        let id1 = uuid::Uuid::new_v4();
        let id2 = uuid::Uuid::new_v4();
        let id1_s = id1.to_string();
        let id2_s = id2.to_string();

        // Single media entries (`kind == "media"`).
        assert_eq!(
            summary(&json!({
                "kind": "media",
                "by": by,
                "data": {"kind": "html", "caption": "Validation report", "mediaIds": [id1_s]}
            })),
            "Edwin added a page to the thread: “Validation report”"
        );
        assert_eq!(
            summary(&json!({
                "kind": "media",
                "by": by,
                "data": {"kind": "video", "caption": "Demo", "mediaIds": [id1_s]}
            })),
            "Edwin added a video to the thread: “Demo”"
        );
        assert_eq!(
            summary(&json!({
                "kind": "media",
                "by": by,
                "data": {"kind": "image", "caption": "Shot", "mediaIds": [id1_s]}
            })),
            "Edwin added an image to the thread: “Shot”"
        );

        // Comments without and with body, using `entry["media"]` kinds.
        let comment =
            |body: serde_json::Value, media: serde_json::Value, ids: serde_json::Value| {
                summary(&json!({
                    "kind": "comment",
                    "by": by,
                    "about": null,
                    "body": body,
                    "data": {"mediaIds": ids},
                    "media": media,
                }))
            };
        assert_eq!(
            comment(
                json!(null),
                json!([{"id": id1_s, "kind": "html"}]),
                json!([id1_s])
            ),
            "Edwin added a page to the thread"
        );
        assert_eq!(
            comment(
                json!(null),
                json!([{"id": id1_s, "kind": "html"}, {"id": id2_s, "kind": "html"}]),
                json!([id1_s, id2_s]),
            ),
            "Edwin added 2 pages to the thread"
        );
        assert_eq!(
            comment(
                json!("Report attached"),
                json!([{"id": id1_s, "kind": "html"}]),
                json!([id1_s]),
            ),
            "Edwin commented on the thread with a page"
        );
        assert_eq!(
            comment(
                json!("Both reports"),
                json!([{"id": id1_s, "kind": "html"}, {"id": id2_s, "kind": "html"}]),
                json!([id1_s, id2_s]),
            ),
            "Edwin commented on the thread with 2 pages"
        );
        assert_eq!(
            comment(
                json!(null),
                json!([{"id": id1_s, "kind": "video"}]),
                json!([id1_s])
            ),
            "Edwin added a video to the thread"
        );
        assert_eq!(
            comment(
                json!("See clip"),
                json!([{"id": id1_s, "kind": "video"}, {"id": id2_s, "kind": "video"}]),
                json!([id1_s, id2_s]),
            ),
            "Edwin commented on the thread with 2 videos"
        );
        assert_eq!(
            comment(
                json!(null),
                json!([{"id": id1_s, "kind": "image"}]),
                json!([id1_s])
            ),
            "Edwin added an image to the thread"
        );
        assert_eq!(
            comment(
                json!(null),
                json!([{"id": id1_s, "kind": "image"}, {"id": id2_s, "kind": "html"}]),
                json!([id1_s, id2_s]),
            ),
            "Edwin added 2 items to the thread"
        );
        assert_eq!(
            comment(
                json!("Shot and report"),
                json!([{"id": id1_s, "kind": "image"}, {"id": id2_s, "kind": "html"}]),
                json!([id1_s, id2_s]),
            ),
            "Edwin commented on the thread with 2 items"
        );

        // Database-looked-up `media_kinds` map (used by `render` before `with_reader_media`).
        let mut kinds = std::collections::HashMap::new();
        kinds.insert(id1, "html".to_owned());
        kinds.insert(id2, "video".to_owned());
        assert_eq!(
            super::summary_with_media_kinds(
                &json!({
                    "kind": "comment",
                    "by": by,
                    "about": null,
                    "body": null,
                    "data": {"mediaIds": [id1_s]},
                }),
                &kinds,
            ),
            "Edwin added a page to the thread"
        );
        assert_eq!(
            super::summary_with_media_kinds(
                &json!({
                    "kind": "message",
                    "by": by,
                    "to": [{"name": "Max"}],
                    "data": {"mediaIds": [id1_s, id2_s]},
                }),
                &kinds,
            ),
            "Edwin messaged Max with 2 items"
        );
        assert_eq!(
            super::summary_with_media_kinds(
                &json!({
                    "kind": "message",
                    "by": by,
                    "to": [{"name": "Max"}],
                    "data": {"replyTo": "m1", "mediaIds": [id1_s]},
                }),
                &kinds,
            ),
            "Edwin replied to Max with a page"
        );
    }

    #[test]
    fn every_activity_kind_is_explicitly_classified_and_allowlisted() {
        use super::{ActivityKind, KINDS, MIRROR_OUTCOME_STATES, Visibility};

        // `KINDS` and `ActivityKind::ALL` stay in 1:1 lockstep.
        let from_enum: Vec<&str> = ActivityKind::ALL
            .into_iter()
            .map(ActivityKind::as_str)
            .collect();
        assert_eq!(from_enum, KINDS);
        for kind in KINDS {
            let parsed = ActivityKind::parse(kind)
                .unwrap_or_else(|| panic!("unrecognized kind in KINDS: {kind}"));
            assert_eq!(parsed.as_str(), kind);
        }

        // Primary kinds (non-outcome).
        for kind in [
            "comment",
            "media",
            "change",
            "revision",
            "review_requested",
            "shared",
            "proposal",
            "decision",
            "overlap",
        ] {
            assert_eq!(
                super::entry_visibility(kind, &json!({})),
                Visibility::Primary,
                "{kind} must be primary"
            );
            assert!(super::mirrors_kind(kind));
            assert!(super::mirrors_entry(kind, &json!({})));
        }

        // Outcome: only user-facing states are primary and mirrored; unknown/missing states are hidden.
        assert!(super::mirrors_kind("outcome"));
        for state in MIRROR_OUTCOME_STATES {
            let data = json!({"state": state});
            assert_eq!(
                super::entry_visibility("outcome", &data),
                Visibility::Primary,
                "outcome state {state} must be primary"
            );
            assert!(super::mirrors_entry("outcome", &data));
        }
        for hidden_state in [json!({}), json!({"state": "unknown_future_state"})] {
            assert_eq!(
                super::entry_visibility("outcome", &hidden_state),
                Visibility::Hidden
            );
            assert!(!super::mirrors_entry("outcome", &hidden_state));
        }

        // Quiet kinds: foldable on web, never mirrored to Slack.
        for kind in [
            "joined",
            "participant_added",
            "participant_removed",
            "nudge",
        ] {
            assert_eq!(
                super::entry_visibility(kind, &json!({})),
                Visibility::Quiet,
                "{kind} must be quiet"
            );
            assert!(!super::mirrors_kind(kind));
            assert!(!super::mirrors_entry(kind, &json!({})));
        }

        // Hidden kinds: never mirrored to Slack.
        for kind in ["idle", "review_withdrawn", "picked_up", "message"] {
            assert_eq!(
                super::entry_visibility(kind, &json!({})),
                Visibility::Hidden,
                "{kind} must be hidden"
            );
            assert!(!super::mirrors_kind(kind));
            assert!(!super::mirrors_entry(kind, &json!({})));
        }

        // Unknown future kinds default to hidden and are never mirrored.
        assert_eq!(
            super::entry_visibility("brand_new_internal_kind", &json!({})),
            Visibility::Hidden
        );
        assert!(!super::mirrors_kind("brand_new_internal_kind"));
        assert!(!super::mirrors_entry("brand_new_internal_kind", &json!({})));

        // Allowlist contains only the 10 primary kinds.
        assert_eq!(
            super::mirror_kinds(),
            vec![
                "comment",
                "revision",
                "review_requested",
                "shared",
                "proposal",
                "decision",
                "change",
                "outcome",
                "media",
                "overlap",
                "hold",
            ]
        );
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_media_links_emits_media_type_for_gif_and_other_media() -> anyhow::Result<()> {
        use uuid::Uuid;

        let _env_guard = crate::chat::slack::api::SLACK_API_URL_LOCK.lock().await;
        let prev_secret = std::env::var("STUDIO_HARNESS_SERVICE_SECRET").ok();
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "test-media-links-signing-secret-0123456789",
            );
        }

        let result = studio_db::test_util::isolated("thread_conversation_media_links_media_type", |pool| async move {
            let mut state = crate::chat::thread_list::tests::test_state(pool.clone()).await;
            let mut config = (*state.config).clone();
            config.harness_service_secret = Some("test-media-links-signing-secret-0123456789".into());
            state.config = std::sync::Arc::new(config);
            let owner = Uuid::new_v4();
            let outsider = Uuid::new_v4();
            for (uid, name) in [(owner, "Owner"), (outsider, "Outsider")] {
                sqlx::query("INSERT INTO users(id,email,name) VALUES($1,$2,$3)")
                    .bind(uid)
                    .bind(format!("{uid}@example.test"))
                    .bind(name)
                    .execute(&pool)
                    .await?;
            }
            let org = state.authz.bootstrap_org(owner).await?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Media',$3)")
                .bind(project)
                .bind(org)
                .bind(format!("media-{project}"))
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{}',$3)")
                .bind(project)
                .bind(org)
                .bind(owner)
                .execute(&pool)
                .await?;
            let thread_id = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$3,$3,'thread','{}',$4)")
                .bind(thread_id)
                .bind(org)
                .bind(project)
                .bind(owner)
                .execute(&pool)
                .await?;

            let gif_id = Uuid::new_v4();
            let sha = "a".repeat(64);
            sqlx::query(
                "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at) \
                 VALUES($1,$2,$3,$4,'image','image/gif',42,$5,'Animated demo',$6,'ready',now())",
            )
            .bind(gif_id)
            .bind(org)
            .bind(project)
            .bind(owner)
            .bind(&sha)
            .bind(json!({"store": "s3", "key": format!("media/{org}/{project}/{gif_id}"), "version": "v1", "sha256": sha}))
            .execute(&pool)
            .await?;
            sqlx::query(
                "INSERT INTO media_attachments(id,media_id,target_kind,target_id,source,attached_by) \
                 VALUES($1,$2,'thread',$3,'upload',$4)",
            )
            .bind(Uuid::new_v4())
            .bind(gif_id)
            .bind(thread_id.to_string())
            .bind(owner)
            .execute(&pool)
            .await?;

            let owner_conn = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
                 VALUES($1,$2,$3,$4,'mcp','Owner','h-own',now() + interval '1 day')",
            )
            .bind(owner_conn)
            .bind(org)
            .bind(project)
            .bind(owner)
            .execute(&pool)
            .await?;
            let owner_grant = crate::agent_access::home_grant(&state, owner_conn).await?;

            let allowed = super::media_links(&state, &owner_grant, &[gif_id]).await?;
            let allowed_items = allowed.as_array().expect("media_links array");
            assert_eq!(allowed_items.len(), 1);
            assert_eq!(allowed_items[0]["access"], json!(true));
            assert_eq!(allowed_items[0]["mediaType"], json!("image/gif"));

            let outsider_conn = Uuid::new_v4();
            sqlx::query(
                "INSERT INTO agent_connections(id,org_id,project_id,actor_id,client_id,label,token_hash,expires_at) \
                 VALUES($1,$2,$3,$4,'mcp','Outsider','h-out',now() + interval '1 day')",
            )
            .bind(outsider_conn)
            .bind(org)
            .bind(project)
            .bind(outsider)
            .execute(&pool)
            .await?;
            let outsider_grant = crate::agent_access::Grant {
                id: outsider_conn,
                actor_id: outsider,
                org_id: org,
                project_id: project,
                client_id: "mcp".into(),
            };

            let denied = super::media_links(&state, &outsider_grant, &[gif_id]).await?;
            let denied_items = denied.as_array().expect("media_links array");
            assert_eq!(denied_items.len(), 1);
            assert_eq!(denied_items[0]["access"], json!(false));
            assert_eq!(denied_items[0]["mediaType"], json!("image/gif"));

            Ok(())
        })
        .await;

        unsafe {
            match prev_secret {
                Some(v) => std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", v),
                None => std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET"),
            }
        }
        result
    }
}
