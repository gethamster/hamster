//! The status the Threads list and a thread's detail show, from a thread's attention.
//!
//! Attention (`attention.rs`, `outside_attention.rs`) is derived from stored state and stays
//! Git-free. This module words it as one of: needs_you, waiting, idle, not_started, in_progress,
//! failed, done, closed. It adds the reason line (`detail`), who a wait is on, and the action the
//! list offers. Done completed work whose branch holds commits nobody sent for review (Our Git is
//! asked about those threads only, after the database read; a Git failure leaves plain Done)
//! carries a warning detail and the Send for review action.
//!
//! The Done rule lives in `is_done` alone: change it there. A close-out of "more coming" keeps a
//! thread out of Done, and so does a session joining (or a Reopen) after the work settled: Done
//! reopens on real work only, and returns when that work settles or closes out (decision 3b0dca1d).
//!
//! Closed is the one end state and the only status set by hand (`team_work::lifecycle`), always
//! with a reason. A thread whose delivery was stopped reads Dropped by mapping, not by a
//! stored row, so every way a delivery stops reads the same; a Reopen after the stop lifts it.
use crate::AppState;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// How long a thread with nothing waiting on anyone may be quiet before it reads Idle.
const IDLE_AFTER: Duration = Duration::hours(24);

const UNRAISED_DETAIL: &str = "Commits on this thread's branch were not sent for review";

/// What Our Git found for a done thread: the repository and the head of its unraised branch.
pub(crate) type Unraised = (Uuid, String);

/// Whether Our Git must be asked: finished work with nothing merged is the only reading an
/// unraised branch can change.
fn candidate(attention: &Value) -> bool {
    attention["key"] == "done_no_change"
}

/// Why a person closed a thread, with the words the web app, Slack and agent reads show for it.
/// A finished thread reads Closed; its detail line gives the reason. Only it carries the done mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CloseReason {
    Finished,
    Replaced,
    Dropped,
}

impl CloseReason {
    pub(crate) fn parse(reason: &str) -> Self {
        match reason {
            "finished" => Self::Finished,
            "replaced" => Self::Replaced,
            _ => Self::Dropped,
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Finished => "Closed",
            Self::Replaced => "Replaced",
            Self::Dropped => "Dropped",
        }
    }
}

/// The words of a closed thread's status, from its attention; none while it is open.
pub(crate) fn closed_label(attention: &Value) -> Option<&str> {
    let status = &attention["status"];
    (status["key"] == "closed")
        .then(|| status["label"].as_str())
        .flatten()
}

/// The latest Close or Reopen of a thread (`thread_closures`).
pub(crate) struct Closure {
    /// Closed; false is a Reopen.
    pub closed: bool,
    /// `finished`, `replaced` or `dropped`, when closed.
    pub reason: Option<String>,
    pub replaced_by: Option<Uuid>,
    pub note: Option<String>,
    pub by: Option<Uuid>,
    pub at: DateTime<Utc>,
}

/// What the status needs to know about the thread beyond its attention.
pub(crate) struct Facts<'a> {
    pub viewer: Uuid,
    /// Who started the thread: a delivery's starter, else the thread's creator.
    pub starter: Option<Uuid>,
    /// The last time the thread or its delivery changed.
    pub last_activity: DateTime<Utc>,
    pub now: DateTime<Utc>,
    /// Whether the thread shows any sign of work (team work, a message, a record, a discussion).
    pub has_activity: bool,
    pub names: &'a HashMap<Uuid, String>,
    pub unraised: Option<&'a Unraised>,
    /// The agent's close-out: `more_coming` with its reason keeps the thread out of Done.
    pub more_coming: Option<&'a str>,
    pub closure: Option<&'a Closure>,
    /// When the thread's delivery was stopped, and by whom.
    pub stopped: Option<(DateTime<Utc>, Option<Uuid>)>,
    /// A session joined, or someone reopened the thread, after its work last settled; or a
    /// question, or a proposal the viewer may read, is open on it.
    pub rejoined: bool,
    /// The titles of the threads the viewer may read, for "Replaced by".
    pub titles: &'a HashMap<Uuid, String>,
    /// The newest nudge of someone about this thread: who sent it and when.
    pub nudged: Option<(Uuid, DateTime<Utc>)>,
}

/// The short reason line a wait reads as.
fn detail(wf: &Value) -> Option<String> {
    let text = |s: &str| Some(s.to_owned());
    match wf["kind"].as_str()? {
        "question" => Some(format!(
            "Question: {}",
            wf["message"]
                .as_str()
                .unwrap_or_default()
                .chars()
                .take(90)
                .collect::<String>()
        )),
        "knowledge_acceptance" => text("Proposed knowledge waits for a decision"),
        "change_review" => text("A change waits for review"),
        "change_checks" => wf["message"].as_str().map(str::to_owned),
        "change_held" => text("A change conflicts with its base branch"),
        "change_merging" => text("A change is merging"),
        "coding_subscription" => text("A coding subscription must be connected"),
        "message" => text("Waiting for a message"),
        "failed" => text("The agent session failed; retry it"),
        "blocked" | "retry" | "environment_stopped" => text("Delivery needs attention"),
        "environment" if wf["sandboxQueue"] == true => wf["message"].as_str().map(str::to_owned),
        "environment" if wf["waitsForMachine"] == true => text("Waiting for a free machine"),
        "environment" => text("Preparing the delivery environment"),
        _ => None,
    }
}

/// The people a wait asks: `actorIds`, else the one `actorId` (waits recorded before the list).
fn actors(wf: &Value) -> Vec<Uuid> {
    match wf["actorIds"].as_array() {
        Some(ids) => ids.iter().filter_map(uuid).collect(),
        None => uuid(&wf["actorId"]).into_iter().collect(),
    }
}

/// "Ada", "Ada and Bo", "Ada, Bo and 2 others".
fn list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).to_owned(),
        [a, b] => format!("{a} and {b}"),
        [a, b, rest @ ..] => format!("{a}, {b} and {} others", rest.len()),
    }
}

fn nudge(recipient: Uuid, facts: &Facts) -> Value {
    if recipient == facts.viewer {
        return Value::Null;
    }
    json!({"kind":"nudge","recipientId":recipient,"recipientName":facts.names.get(&recipient)})
}

fn label(key: &str) -> &'static str {
    match key {
        "needs_you" => "Needs you",
        "waiting" => "Waiting",
        "idle" => "Idle",
        "not_started" => "Not started",
        "failed" => "Failed",
        "done" => "Done",
        "closed" => "Closed",
        _ => "In progress",
    }
}

fn status(key: &str, detail: Option<String>, action: Value) -> Value {
    json!({"key":key,"label":label(key),"detail":detail,"waitingOn":Value::Null,"action":action,"closed":Value::Null})
}

/// Closed, worded by its reason, with the detail and who closed it, when.
fn closed(
    reason: &str,
    replaced_by: Option<Uuid>,
    note: Option<&str>,
    by: Option<Uuid>,
    at: Option<DateTime<Utc>>,
    facts: &Facts,
) -> Value {
    let title = replaced_by.and_then(|id| facts.titles.get(&id));
    let mut line = match (reason, title) {
        ("finished", _) => "Finished".to_owned(),
        ("replaced", Some(title)) => format!("Replaced by “{title}”"),
        ("replaced", None) => "Replaced by another thread".to_owned(),
        _ => "Dropped".to_owned(),
    };
    if let Some(note) = note {
        line.push_str(&format!(": {note}"));
    }
    let mut value = status("closed", Some(line), Value::Null);
    value["label"] = json!(CloseReason::parse(reason).label());
    value["closed"] = json!({
        "reason": reason,
        "note": note,
        "by": by,
        "byName": by.and_then(|b| facts.names.get(&b)),
        "at": at,
        "replacedBy": title.map(|title| json!({"id": replaced_by, "title": title})),
    });
    value
}

/// Whether the attention reads as finished work.
fn settled(key: &str) -> bool {
    matches!(key, "done" | "done_no_change")
}

/// Whether the attention reads as finished work, and the close-out does not say more is coming.
/// The one place that decides Done: attention itself is Done only when every change on the thread
/// is merged (or none is open) and no question waits.
fn is_done(key: &str, facts: &Facts) -> bool {
    settled(key) && facts.more_coming.is_none()
}

/// The status of one thread from its attention (`key`, `stage`, `state`, `waitingFor`).
pub(crate) fn derive(attention: &Value, facts: &Facts) -> Value {
    let wf = &attention["waitingFor"];
    let mut key = attention["key"].as_str().unwrap_or_default();
    // Closed wins over every fact: it is the one end state, and only a Reopen lifts it.
    if let Some(c) = facts.closure.filter(|c| c.closed) {
        return closed(
            c.reason.as_deref().unwrap_or("dropped"),
            c.replaced_by,
            c.note.as_deref(),
            c.by,
            Some(c.at),
            facts,
        );
    }
    // A stopped delivery reads Dropped until a Reopen after the stop.
    if key == "stopped" {
        let (stopped_at, by) = facts.stopped.unwrap_or((facts.last_activity, None));
        if !facts.closure.is_some_and(|c| c.at >= stopped_at) {
            return closed(
                "dropped",
                None,
                Some("the delivery was stopped"),
                by,
                Some(stopped_at),
                facts,
            );
        }
        // Reopened: the thread reads from its activity, as one with no delivery does.
        key = "open";
    }
    if matches!(key, "done" | "done_no_change")
        && let Some(reason) = facts.more_coming
    {
        // A list reads on one line here; the thread shows its items and who claimed them.
        let reason = crate::thread_conversation::remaining::detail(reason)
            .unwrap_or_else(|| reason.to_owned());
        return status(
            "in_progress",
            Some(format!("More coming: {reason}")),
            Value::Null,
        );
    }
    if is_done(key, facts) && facts.rejoined {
        return status(
            "in_progress",
            Some("Reopened: new work joined the thread".into()),
            Value::Null,
        );
    }
    if is_done(key, facts) {
        return match facts.unraised {
            Some((repository, head)) => {
                let action = match facts.starter {
                    Some(starter) if starter != facts.viewer => nudge(starter, facts),
                    _ => json!({"kind":"send_for_review","repositoryId":repository,"head":head}),
                };
                status("done", Some(UNRAISED_DETAIL.into()), action)
            }
            None => status("done", None, Value::Null),
        };
    }
    if wf["kind"] == "failed" || attention["stage"] == "Execution failed" {
        return status("failed", detail(wf), Value::Null);
    }
    if attention["state"] == "Needs you" {
        return status("needs_you", detail(wf), Value::Null);
    }
    let actors = actors(wf);
    if wf["actionRequired"] == true
        && let Some(&first) = actors.first()
    {
        let named: Vec<&str> = actors
            .iter()
            .map(|a| facts.names.get(a).map_or("a teammate", String::as_str))
            .collect();
        let mut waiting = status("waiting", detail(wf), nudge(first, facts));
        waiting["label"] = json!(format!("Waiting on {}", list(&named)));
        waiting["waitingOn"] = json!({
            "id":first,"name":facts.names.get(&first),
            "members":actors.iter().map(|a| json!({"id":a,"name":facts.names.get(a)})).collect::<Vec<_>>(),
        });
        return waiting;
    }
    let quiet = facts.now - facts.last_activity > IDLE_AFTER;
    let idle = || {
        let action = facts.starter.map_or(Value::Null, |s| nudge(s, facts));
        let mut line = String::from("Quiet for over 24 hours");
        if let Some((by, at)) = facts.nudged.filter(|(_, at)| *at > facts.last_activity) {
            line.push_str(&format!(
                "; {} nudged on {}",
                facts.names.get(&by).map_or("a member", String::as_str),
                at.format("%-d %b")
            ));
        }
        status("idle", Some(line), action)
    };
    if wf.is_null() && attention["state"] == "Working" && quiet {
        return idle();
    }
    if key == "open" {
        return match (facts.has_activity, quiet) {
            (false, _) => status("not_started", None, Value::Null),
            (true, true) => idle(),
            (true, false) => status("in_progress", None, Value::Null),
        };
    }
    let mut result = status("in_progress", detail(wf), Value::Null);
    if wf["sandboxQueue"] == true {
        result["label"] = json!("Queued");
    }
    result
}

/// The stored facts of each of `ids`, in one statement.
struct Stored {
    starter: Option<Uuid>,
    last_activity: DateTime<Utc>,
    has_activity: bool,
    more_coming: Option<String>,
    closure: Option<Closure>,
    stopped: Option<(DateTime<Utc>, Option<Uuid>)>,
    /// A session joined, someone reopened the thread, or a question is open.
    rejoined: bool,
    /// Its open proposals. They keep it out of Done for those who may read one (`reopened_for`).
    proposals: Vec<Uuid>,
    nudged: Option<(Uuid, DateTime<Utc>)>,
}

/// The stored facts of `threads`, as `actor` gets them.
async fn load_for(
    state: &AppState,
    actor: Uuid,
    threads: &[(Uuid, &Value)],
) -> HashMap<Uuid, Stored> {
    let ids: Vec<Uuid> = threads.iter().map(|(id, _)| *id).collect();
    let mut stored = load(state, &ids).await;
    let held: Vec<(Uuid, Uuid)> = threads
        .iter()
        .filter(|(_, attention)| settled(attention["key"].as_str().unwrap_or_default()))
        .filter_map(|(id, _)| Some((*id, stored.get(id).filter(|s| !s.rejoined)?)))
        .flat_map(|(id, s)| s.proposals.iter().map(move |file| (id, *file)))
        .collect();
    for thread in reopened_for(state, actor, &held).await {
        if let Some(s) = stored.get_mut(&thread) {
            s.rejoined = true;
        }
    }
    stored
}

/// The threads of the open `proposals` (thread, file) that `actor` may read. Almost always
/// asked of none: a proposal the reader has keeps the attention itself out of Done.
async fn reopened_for(state: &AppState, actor: Uuid, proposals: &[(Uuid, Uuid)]) -> HashSet<Uuid> {
    if proposals.is_empty() {
        return HashSet::new();
    }
    let read = async {
        let mut conn = state.pool.acquire().await?;
        super::attention::readable_proposals::among(&mut conn, &state.authz, actor, proposals).await
    };
    match read.await {
        Ok(readable) => readable.into_iter().map(|(thread, _)| thread).collect(),
        Err(error) => {
            tracing::warn!(%error, "Open proposals left out of a status: access not read");
            HashSet::new()
        }
    }
}

async fn load(state: &AppState, ids: &[Uuid]) -> HashMap<Uuid, Stored> {
    load_from_pool(&state.pool, ids).await
}

async fn load_from_pool(pool: &sqlx::PgPool, ids: &[Uuid]) -> HashMap<Uuid, Stored> {
    let rows = sqlx::query(&format!(
        "SELECT r.id,COALESCE(w.actor_id,r.creator_id) AS starter,GREATEST(r.updated_at,COALESCE(w.updated_at,r.updated_at),COALESCE((SELECT max(e.created_at) FROM thread_activity e WHERE e.thread_id=r.id AND e.kind IN ({})),r.updated_at)) AS last_activity, \
         (w.thread_id IS NOT NULL OR EXISTS(SELECT 1 FROM workspace_messages m WHERE m.thread_id=r.id) OR EXISTS(SELECT 1 FROM workspace_artifacts a WHERE a.thread_id=r.id) OR EXISTS(SELECT 1 FROM workspace_discussions d WHERE d.thread_id=r.id)) AS has_activity, \
         CASE WHEN c.kind='more_coming' THEN c.reason END AS more_coming,\
         k.state AS closure_state,k.reason AS closure_reason,k.replaced_by,k.note AS closure_note,k.set_by AS closure_by,k.set_at AS closure_at,\
         CASE WHEN w.state='stopped' THEN w.updated_at END AS stopped_at,\
         CASE WHEN w.state='stopped' THEN (SELECT e.actor_id FROM thread_activity e WHERE e.thread_id=r.id AND e.kind='outcome' AND e.data->>'state'='stopped' ORDER BY e.created_at DESC LIMIT 1) END AS stopped_by,\
         (EXISTS(SELECT 1 FROM thread_activity j WHERE j.thread_id=r.id AND ((j.kind='joined' AND {live}) OR (j.kind='outcome' AND j.data->>'state'='reopened')) AND j.created_at>GREATEST(w.updated_at,CASE WHEN c.kind='done' THEN c.set_at END,(SELECT max(GREATEST(s.created_at,s.updated_at,s.approved_at,s.rejected_at)) FROM source_submissions s WHERE s.thread_id=r.id AND s.source_branch IS NOT NULL AND s.state IN ('merged','rejected')),(SELECT max(x.merged_at) FROM thread_external_changes x WHERE x.thread_id=r.id))) OR {open_question}) AS rejoined,\
         ARRAY(SELECT p.file_id FROM knowledge_file_proposals p WHERE p.thread_id=r.id AND NOT {decided}) AS proposals,\
         (SELECT n.sender_id FROM thread_nudges n WHERE n.thread_id=r.id ORDER BY n.created_at DESC LIMIT 1) AS nudge_by,(SELECT max(n.created_at) FROM thread_nudges n WHERE n.thread_id=r.id) AS nudge_at \
         FROM resources r LEFT JOIN team_work w ON w.thread_id=r.id LEFT JOIN thread_closeouts c ON c.thread_id=r.id LEFT JOIN thread_closures k ON k.thread_id=r.id WHERE r.id=ANY($1)",
        super::attention::WORK_KINDS,
        live = super::attention::LIVE_JOIN,
        open_question = super::attention::open_question("r.id"),
        decided = crate::knowledge_files::acceptance::PROPOSAL_DECIDED,
    ))
    .bind(ids)
    .fetch_all(pool)
    .await
    .inspect_err(|error| tracing::warn!(%error, "Thread status facts could not be read"))
    .unwrap_or_default();
    rows.into_iter()
        .map(|row| {
            let last_activity: DateTime<Utc> = row.get("last_activity");
            let closure = match (
                row.get::<Option<String>, _>("closure_state"),
                row.get::<Option<DateTime<Utc>>, _>("closure_at"),
            ) {
                (Some(state), Some(at)) => Some(Closure {
                    closed: state == "closed",
                    reason: row.get("closure_reason"),
                    replaced_by: row.get("replaced_by"),
                    note: row.get("closure_note"),
                    by: row.get("closure_by"),
                    at,
                }),
                _ => None,
            };
            (
                row.get("id"),
                Stored {
                    starter: row.get("starter"),
                    last_activity,
                    has_activity: row.get("has_activity"),
                    more_coming: row.get("more_coming"),
                    closure,
                    stopped: row
                        .get::<Option<DateTime<Utc>>, _>("stopped_at")
                        .map(|at| (at, row.get("stopped_by"))),
                    rejoined: row.get("rejoined"),
                    proposals: row.get("proposals"),
                    nudged: match (
                        row.get::<Option<Uuid>, _>("nudge_by"),
                        row.get::<Option<DateTime<Utc>>, _>("nudge_at"),
                    ) {
                        (Some(by), Some(at)) => Some((by, at)),
                        _ => None,
                    },
                },
            )
        })
        .collect()
}

/// Who a status names: the people of waits, starters and closes, looked up once.
async fn names(state: &AppState, ids: Vec<Uuid>) -> HashMap<Uuid, String> {
    sqlx::query_as::<_, (Uuid, String)>("SELECT id,name FROM users WHERE id=ANY($1)")
        .bind(ids)
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
}

/// The titles of the threads (organization, thread) the viewer may read: a closed thread names the
/// thread that replaced it only to someone who can read that one. Few threads are replaced, so one
/// check each.
async fn titles(
    state: &AppState,
    actor: Uuid,
    threads: Vec<(Uuid, Uuid)>,
) -> HashMap<Uuid, String> {
    let mut visible = Vec::new();
    for (org, thread) in threads {
        if state.authz.check(actor, org, thread, "read").await.is_ok() {
            visible.push(thread);
        }
    }
    if visible.is_empty() {
        return HashMap::new();
    }
    sqlx::query_as::<_, (Uuid, String)>("SELECT id,title FROM workspace_threads WHERE id=ANY($1)")
        .bind(visible)
        .fetch_all(&state.pool)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
}

fn uuid(value: &Value) -> Option<Uuid> {
    value.as_str().and_then(|v| v.parse().ok())
}

/// The kept branch findings of the candidate threads, for the projects the viewer may read Git
/// of: one permission check per project, then one query. Nothing asks Our Git.
async fn unraised_for(
    state: &AppState,
    actor: Uuid,
    candidates: &[(Uuid, Uuid, Uuid)],
) -> HashMap<Uuid, Unraised> {
    let mut readable = HashMap::<(Uuid, Uuid), bool>::new();
    let mut threads = Vec::new();
    for (thread, org, project) in candidates {
        let allowed = match readable.get(&(*org, *project)) {
            Some(allowed) => *allowed,
            None => {
                let allowed = state
                    .authz
                    .check(actor, *org, *project, "git_read")
                    .await
                    .is_ok();
                readable.insert((*org, *project), allowed);
                allowed
            }
        };
        if allowed {
            threads.push(*thread);
        }
    }
    if threads.is_empty() {
        return HashMap::new();
    }
    crate::source::changes::unraised(&state.pool, &threads).await
}

/// Whether a thread's settled status is `done`, derived through the same attention and `derive`
/// rules as the Threads list and thread detail (without viewer-specific names, titles, or Git
/// checks, which never change whether `status.key == "done"`).
pub(crate) async fn is_thread_done(
    pool: &sqlx::PgPool,
    thread_id: Uuid,
    phase: &str,
    execution: Option<&str>,
) -> crate::error::AppResult<bool> {
    let (mut attentions, _) = {
        let mut conn = pool.acquire().await?;
        super::attention::projections_in_tx(&mut conn, &[thread_id], Uuid::nil()).await?
    };
    let attention = crate::workspace::thread_attention(
        attentions.remove(&thread_id),
        phase,
        execution,
        true,
        false,
    );
    let Some(stored) = load_from_pool(pool, &[thread_id]).await.remove(&thread_id) else {
        return Ok(false);
    };
    let names = HashMap::new();
    let titles = HashMap::new();
    let facts = Facts {
        viewer: Uuid::nil(),
        starter: stored.starter,
        last_activity: stored.last_activity,
        now: Utc::now(),
        has_activity: stored.has_activity,
        names: &names,
        unraised: None,
        more_coming: stored.more_coming.as_deref(),
        nudged: stored.nudged,
        closure: stored.closure.as_ref(),
        stopped: stored.stopped,
        rejoined: stored.rejoined || !stored.proposals.is_empty(),
        titles: &titles,
    };
    Ok(derive(&attention, &facts)["key"] == "done")
}

/// One thread's attention, from the detail: adds its `status`.
pub(crate) async fn add_one(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    attention: &mut Value,
) {
    let stored = load_for(state, actor, &[(thread, &*attention)])
        .await
        .remove(&thread);
    let Some(stored) = stored else { return };
    let project: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten()
        .flatten();
    let candidates = match project.filter(|_| candidate(attention)) {
        Some(project) => vec![(thread, org, project)],
        None => Vec::new(),
    };
    let unraised = unraised_for(state, actor, &candidates).await;
    let ids = [
        Some(actor),
        stored.starter,
        stored.closure.as_ref().and_then(|c| c.by),
        stored.stopped.and_then(|s| s.1),
        stored.nudged.map(|n| n.0),
    ]
    .into_iter()
    .flatten()
    .chain(actors(&attention["waitingFor"]))
    .collect();
    let names = names(state, ids).await;
    let replaced = stored.closure.as_ref().and_then(|c| c.replaced_by);
    let titles = titles(
        state,
        actor,
        replaced.map(|r| (org, r)).into_iter().collect(),
    )
    .await;
    let facts = Facts {
        viewer: actor,
        starter: stored.starter,
        last_activity: stored.last_activity,
        now: Utc::now(),
        has_activity: stored.has_activity,
        names: &names,
        unraised: unraised.get(&thread),
        more_coming: stored.more_coming.as_deref(),
        nudged: stored.nudged,
        closure: stored.closure.as_ref(),
        stopped: stored.stopped,
        rejoined: stored.rejoined,
        titles: &titles,
    };
    attention["status"] = derive(attention, &facts);
}

/// Adds `status` to the attention of each thread summary of the list (`workspace::list`): three
/// statements for the page (stored facts, names, kept branch findings) however many threads it holds,
/// and an access check only when a finished thread has an open proposal (`reopened_for`).
pub(crate) async fn add_to_summaries(state: &AppState, actor: Uuid, summaries: &mut [Value]) {
    let threads: Vec<(Uuid, &Value)> = summaries
        .iter()
        .filter_map(|s| Some((uuid(&s["id"])?, &s["teamWork"]["attention"])))
        .collect();
    let stored = load_for(state, actor, &threads).await;
    let mut candidates = Vec::new();
    let mut replaced = Vec::new();
    let mut people = HashSet::from([actor]);
    for summary in summaries.iter() {
        let attention = &summary["teamWork"]["attention"];
        people.extend(actors(&attention["waitingFor"]));
        if let Some(thread) = uuid(&summary["id"]) {
            if let Some(s) = stored.get(&thread) {
                people.extend(s.starter);
                people.extend(s.closure.as_ref().and_then(|c| c.by));
                people.extend(s.stopped.and_then(|s| s.1));
                people.extend(s.nudged.map(|n| n.0));
                if let (Some(org), Some(by)) = (
                    uuid(&summary["orgId"]),
                    s.closure.as_ref().and_then(|c| c.replaced_by),
                ) {
                    replaced.push((org, by));
                }
            }
            if candidate(attention)
                && let (Some(org), Some(project)) =
                    (uuid(&summary["orgId"]), uuid(&summary["projectId"]))
            {
                candidates.push((thread, org, project));
            }
        }
    }
    let unraised = unraised_for(state, actor, &candidates).await;
    let names = names(state, people.into_iter().collect()).await;
    let titles = titles(state, actor, replaced).await;
    let now = Utc::now();
    for summary in summaries.iter_mut() {
        let Some(thread) = uuid(&summary["id"]) else {
            continue;
        };
        let Some(s) = stored.get(&thread) else {
            continue;
        };
        let facts = Facts {
            viewer: actor,
            starter: s.starter,
            last_activity: s.last_activity,
            now,
            has_activity: s.has_activity,
            names: &names,
            unraised: unraised.get(&thread),
            more_coming: s.more_coming.as_deref(),
            nudged: s.nudged,
            closure: s.closure.as_ref(),
            stopped: s.stopped,
            rejoined: s.rejoined,
            titles: &titles,
        };
        let status = derive(&summary["teamWork"]["attention"], &facts);
        summary["teamWork"]["attention"]["status"] = status;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Case<'a> {
        unraised: Option<&'a Unraised>,
        mine: bool,
        idle: bool,
        active: bool,
        more_coming: Option<&'a str>,
        /// Closed (true) or reopened (false), this many minutes after the last activity, with a reason.
        closure: Option<(bool, i64, Option<&'a str>)>,
        /// The delivery stopped this many minutes after the last activity.
        stopped: Option<i64>,
        rejoined: bool,
    }
    const BASE: Case = Case {
        unraised: None,
        mine: true,
        idle: false,
        active: true,
        more_coming: None,
        closure: None,
        stopped: None,
        rejoined: false,
    };

    fn read_with(attention: Value, case: Case) -> Value {
        let (viewer, starter, other) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let names = HashMap::from([
            (starter, "Ada".to_owned()),
            (other, "Bo".to_owned()),
            (viewer, "Me".to_owned()),
        ]);
        let now = Utc::now();
        let last = if case.idle {
            now - Duration::hours(30)
        } else {
            now - Duration::minutes(5)
        };
        let closure = case.closure.map(|(closed, minutes_after, reason)| Closure {
            closed,
            reason: reason.map(Into::into),
            replaced_by: (reason == Some("replaced")).then_some(Uuid::from_u128(7)),
            note: None,
            by: Some(other),
            at: last + Duration::minutes(minutes_after),
        });
        let titles = HashMap::from([(Uuid::from_u128(7), "Next thread".to_owned())]);
        derive(
            &attention,
            &Facts {
                viewer,
                starter: Some(if case.mine { viewer } else { starter }),
                last_activity: last,
                now,
                has_activity: case.active,
                names: &names,
                unraised: case.unraised,
                more_coming: case.more_coming,
                nudged: None,
                closure: closure.as_ref(),
                stopped: case
                    .stopped
                    .map(|m| (last + Duration::minutes(m), Some(starter))),
                rejoined: case.rejoined,
                titles: &titles,
            },
        )
    }

    fn read(
        attention: Value,
        unraised: Option<&Unraised>,
        mine: bool,
        idle: bool,
        active: bool,
    ) -> Value {
        read_with(
            attention,
            Case {
                unraised,
                mine,
                idle,
                active,
                ..BASE
            },
        )
    }

    #[test]
    fn each_attention_reads_as_one_status() {
        let key = |a| {
            read(a, None, true, false, true)["key"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(
            key(
                json!({"key":"needs_you","state":"Needs you","waitingFor":{"kind":"question","message":"Which?"}})
            ),
            "needs_you"
        );
        assert_eq!(
            key(
                json!({"key":"needs_you","stage":"Execution failed","state":"Needs you","waitingFor":{"kind":"failed"}})
            ),
            "failed"
        );
        assert_eq!(
            key(json!({"key":"done","state":"Done","waitingFor":null})),
            "done"
        );
        assert_eq!(
            key(json!({"key":"done_no_change","state":"Done","waitingFor":null})),
            "done"
        );
        assert_eq!(
            key(json!({"key":"stopped","state":"Done","waitingFor":null})),
            "closed"
        );
        assert_eq!(
            key(json!({"key":"in_progress","state":"Working","waitingFor":null})),
            "in_progress"
        );
        assert_eq!(
            key(json!({"key":"open","state":"Open","waitingFor":null})),
            "in_progress"
        );
    }

    #[test]
    fn a_wait_on_someone_names_them_and_offers_a_nudge() {
        let other = Uuid::from_u128(3);
        let waiting = json!({"key":"in_progress","state":"Working","waitingFor":{"kind":"question","message":"Which?","actionRequired":true,"actorId":other}});
        let status = read(waiting, None, false, false, true);
        assert_eq!(status["key"], "waiting");
        assert_eq!(status["label"], "Waiting on Bo");
        assert_eq!(status["action"]["kind"], "nudge");
        assert_eq!(status["action"]["recipientId"], json!(other));
    }

    #[test]
    fn quiet_threads_read_idle_and_untouched_ones_not_started() {
        let working = json!({"key":"in_progress","state":"Working","waitingFor":null});
        assert_eq!(
            read(working.clone(), None, false, true, true)["key"],
            "idle"
        );
        assert_eq!(
            read(working, None, false, false, true)["key"],
            "in_progress"
        );
        let open = json!({"key":"open","state":"Open","waitingFor":null});
        assert_eq!(
            read(open.clone(), None, false, false, false)["key"],
            "not_started"
        );
        let idle = read(open.clone(), None, false, true, true);
        assert_eq!(idle["key"], "idle");
        assert_eq!(idle["detail"], "Quiet for over 24 hours");
        // Nothing to nudge on your own idle thread.
        assert_eq!(read(open, None, true, true, true)["action"], Value::Null);
    }

    #[test]
    fn unraised_work_is_done_with_a_warning_and_the_owner_may_send_it_for_review() {
        let repo = Uuid::from_u128(9);
        let found = (repo, "a".repeat(40));
        let done = json!({"key":"done_no_change","state":"Done","waitingFor":null});
        let mine = read(done.clone(), Some(&found), true, false, true);
        assert_eq!(mine["key"], "done");
        assert_eq!(mine["detail"], UNRAISED_DETAIL);
        assert_eq!(mine["action"]["kind"], "send_for_review");
        assert_eq!(mine["action"]["head"], found.1);
        assert_eq!(
            read(done.clone(), Some(&found), false, false, true)["action"]["kind"],
            "nudge"
        );
        assert_eq!(read(done, None, true, false, true)["detail"], Value::Null);
        assert!(candidate(&json!({"key":"done_no_change"})) && !candidate(&json!({"key":"done"})));
    }

    #[test]
    fn done_means_finished_and_the_agent_has_nothing_more_coming() {
        let done = json!({"key":"done","state":"Done","waitingFor":null});
        // "More coming, because X" keeps a thread whose changes are all merged out of Done.
        let more = read_with(
            done.clone(),
            Case {
                more_coming: Some("the migration lands next"),
                ..BASE
            },
        );
        assert_eq!(more["key"], "in_progress");
        assert_eq!(more["detail"], "More coming: the migration lands next");
        // A list of what is left reads on one line.
        let list = read_with(
            done.clone(),
            Case {
                more_coming: Some("- Rotate the old keys\n- Remove the fallback"),
                ..BASE
            },
        );
        assert_eq!(
            list["detail"],
            "More coming: Rotate the old keys; Remove the fallback"
        );
        // Done never holds while something is open: attention decides, a "done" close-out forces nothing.
        let open =
            json!({"key":"needs_you","state":"Needs you","waitingFor":{"kind":"change_review"}});
        assert_eq!(read(open, None, true, false, true)["key"], "needs_you");
        // A thread that stays open through many cycles with everything merged is still Done.
        assert_eq!(read(done, None, true, true, true)["key"], "done");
    }

    #[test]
    fn closed_is_the_one_end_state_and_wins_over_every_fact() {
        let waiting =
            json!({"key":"needs_you","state":"Needs you","waitingFor":{"kind":"change_review"}});
        let closed = read_with(
            waiting.clone(),
            Case {
                closure: Some((true, 1, Some("finished"))),
                ..BASE
            },
        );
        assert_eq!(closed["key"], "closed");
        assert_eq!(closed["label"], "Closed");
        assert_eq!(closed["detail"], "Finished");
        assert_eq!(closed["closed"]["byName"], "Bo");
        let replaced = read_with(
            waiting.clone(),
            Case {
                closure: Some((true, 1, Some("replaced"))),
                ..BASE
            },
        );
        assert_eq!(replaced["detail"], "Replaced by “Next thread”");
        assert_eq!(replaced["closed"]["replacedBy"]["title"], "Next thread");
        // A Reopen hands the thread back to its facts.
        let reopened = read_with(
            waiting,
            Case {
                closure: Some((false, 1, None)),
                ..BASE
            },
        );
        assert_eq!(reopened["key"], "needs_you");
        // A failed delivery reads Closed while closed and Failed again once reopened.
        let failed = json!({"key":"needs_you","stage":"Execution failed","state":"Needs you","waitingFor":{"kind":"failed"}});
        let closed_failed = read_with(
            failed.clone(),
            Case {
                closure: Some((true, 1, Some("dropped"))),
                ..BASE
            },
        );
        assert_eq!(closed_failed["key"], "closed");
        let reopened_failed = read_with(
            failed,
            Case {
                closure: Some((false, 1, None)),
                ..BASE
            },
        );
        assert_eq!(reopened_failed["key"], "failed");
    }

    #[test]
    fn a_stopped_delivery_reads_closed_dropped_until_reopened_after_the_stop() {
        let stopped = json!({"key":"stopped","state":"Done","waitingFor":null});
        let dropped = read_with(
            stopped.clone(),
            Case {
                stopped: Some(0),
                ..BASE
            },
        );
        assert_eq!(dropped["key"], "closed");
        assert_eq!(dropped["closed"]["reason"], "dropped");
        assert_eq!(dropped["detail"], "Dropped: the delivery was stopped");
        assert_eq!(dropped["closed"]["byName"], "Ada");
        // Reopened after the stop: reads from its activity.
        let reopened = read_with(
            stopped.clone(),
            Case {
                stopped: Some(0),
                closure: Some((false, 1, None)),
                ..BASE
            },
        );
        assert_eq!(reopened["key"], "in_progress");
        // A Reopen before a later stop does not lift the new stop.
        let stopped_again = read_with(
            stopped,
            Case {
                stopped: Some(2),
                closure: Some((false, 1, None)),
                ..BASE
            },
        );
        assert_eq!(stopped_again["key"], "closed");
    }

    #[test]
    fn done_reopens_when_a_session_joins_and_returns_when_it_settles() {
        let done = json!({"key":"done","state":"Done","waitingFor":null});
        let joined = read_with(
            done.clone(),
            Case {
                rejoined: true,
                ..BASE
            },
        );
        assert_eq!(joined["key"], "in_progress");
        assert_eq!(joined["detail"], "Reopened: new work joined the thread");
        // A later close-out clears `rejoined` (the SQL compares with it): Done again.
        assert_eq!(read_with(done, BASE)["key"], "done");
    }

    #[test]
    fn a_start_says_when_it_waits_for_a_free_machine() {
        let queued = read_with(
            json!({"key":"in_progress","state":"Working","waitingFor":{"kind":"environment","sandboxQueue":true,"message":"All 9 sandbox places are taken."}}),
            BASE,
        );
        assert_eq!(queued["label"], "Queued");
        assert_eq!(queued["detail"], "All 9 sandbox places are taken.");
        let start = |waiting: Value| {
            let attention = json!({"key":"in_progress","state":"Working","waitingFor":waiting});
            read_with(attention, BASE)["detail"].clone()
        };
        assert_eq!(
            start(json!({"kind":"environment","actionRequired":false})),
            "Preparing the delivery environment"
        );
        assert_eq!(
            start(json!({"kind":"environment","actionRequired":false,"waitsForMachine":true})),
            "Waiting for a free machine"
        );
    }

    #[test]
    fn a_wait_on_several_people_names_them() {
        let (ada, bo) = (Uuid::from_u128(2), Uuid::from_u128(3));
        let waiting = json!({"key":"in_progress","state":"Working","waitingFor":{"kind":"knowledge_acceptance","actionRequired":true,"actorId":ada,"actorIds":[ada,bo]}});
        let status = read(waiting, None, false, false, true);
        assert_eq!(status["label"], "Waiting on Ada and Bo");
        assert_eq!(status["waitingOn"]["members"].as_array().unwrap().len(), 2);
        assert_eq!(status["action"]["recipientId"], json!(ada));
        assert_eq!(list(&["A", "B", "C", "D"]), "A, B and 2 others");
    }
}
