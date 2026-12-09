//! One overlap check (accepted decision 144ffc24, "One overlap check runs when a thread opens and
//! when a session joins one").
//!
//! An idea (a title, a brief and what a session said it works on) is compared with the project's
//! open threads, including threads that are only the record of work in a local session, the
//! decisions proposed or accepted on them in the last [`DECISION_DAYS`] days and the notes of the
//! local sessions joined to them. A word search picks at most [`CANDIDATES`] candidates, with
//! words that many of the project's threads share counting less. The instance's Decisions model
//! then answers one yes-or-no question per candidate. Without a model, or when its call fails, a
//! stricter word score decides, and the result says it matched on words only. The check never
//! fails the call it runs in.
//!
//! Each match is sorted by the matched thread's state (decision 144ffc24, revised 1 Dec 2026): a
//! match with active work is an overlap, a match with finished work (Done, or every change on it
//! settled, and nothing reopened it since) is related work. Only the first time two threads are
//! found to overlap does each thread get one `overlap` entry in its conversation, addressed to both
//! owners and the members whose sessions joined either thread. Related work is context for the
//! session or Chief: no entry, no alert. Either way the answer steers to joining the matched thread
//! (joining a finished one reopens it) instead of opening a new one.
use crate::{AppState, error::AppResult, knowledge_files::graph};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

/// How long a thread stays a candidate after its last activity.
pub(crate) const ACTIVE_DAYS: i32 = 30;
/// How far back a proposed or accepted decision counts.
const DECISION_DAYS: i32 = 14;
/// The most candidates the word search hands to the model.
pub(crate) const CANDIDATES: usize = 8;
/// The most threads read for one check.
const THREADS: i64 = 300;
/// A backstop on what one raise or join can do through scope links (`super::scope`): the most
/// threads it describes, and so the most it can link and tell. A change in a busy area must not
/// alert every thread there at once; the result counts the rest in `more`.
pub(crate) const SCOPE_LINKS: usize = 5;
/// A candidate the word search keeps scores at least this much.
const RECALL_MIN: f64 = 2.0;
/// Without a model, a candidate overlaps when the words they share are a large enough part of
/// both texts (the geometric mean of the two shares, [`Recalled::mutual`]) and number at least
/// [`WORDS_SHARED`]. Shares, not scores, so it holds in a project with two threads as in one with
/// three hundred. Measuring both ways matters at scale: on Foundry's 205 threads (30 Nov 2026) a
/// long, loosely related thread covered more of an idea than the two real matches did, but the
/// idea covered under a tenth of it, against over a quarter of each real match.
const WORDS_MUTUAL: f64 = 0.25;
const WORDS_SHARED: usize = 5;
/// The model's answer at which a candidate overlaps.
const MEANING_MIN: f64 = 0.5;
/// How much of a candidate the model reads.
const EXCERPT: usize = 700;

/// A local session on a candidate thread.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Session {
    pub member: Uuid,
    pub name: String,
    pub branch: Option<String>,
    pub note: Option<String>,
}

/// An open thread the idea is compared with.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Candidate {
    pub thread: Uuid,
    pub title: String,
    pub brief: String,
    pub private: bool,
    pub owner: Option<(Uuid, String)>,
    pub state: String,
    pub sessions: Vec<Session>,
    /// Titles of decisions proposed or accepted on the thread recently.
    pub decisions: Vec<String>,
    /// The thread's work is finished ([`FINISHED`]): a match with it is related work, not an overlap.
    pub finished: bool,
}

impl Candidate {
    /// Everything the check reads of the candidate.
    pub(crate) fn text(&self) -> String {
        let mut parts = vec![self.title.clone(), self.brief.clone()];
        parts.extend(self.sessions.iter().filter_map(|s| s.note.clone()));
        parts.extend(self.decisions.iter().cloned());
        parts.join("\n")
    }
}

/// How a candidate was judged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MatchedBy {
    Meaning,
    Words,
}

impl MatchedBy {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Meaning => "meaning",
            Self::Words => "words",
        }
    }
}

/// A candidate's word score: the weight of each word it shares with the idea.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Recalled {
    pub index: usize,
    pub score: f64,
    /// The share of the idea's own word weight the candidate covers, 0 to 1.
    pub coverage: f64,
    /// The share of the candidate's own word weight the idea covers, 0 to 1.
    pub candidate_coverage: f64,
    /// Shared words, heaviest first.
    pub shared: Vec<String>,
}

/// Word weights over the candidates: a word in many threads weighs little.
fn weights(texts: &[BTreeSet<String>]) -> HashMap<String, f64> {
    let mut frequency: HashMap<String, usize> = HashMap::new();
    for words in texts {
        for word in words {
            *frequency.entry(word.clone()).or_default() += 1;
        }
    }
    let total = texts.len() as f64;
    frequency
        .into_iter()
        // Smoothed: a word in every thread still counts a little, so a project with few
        // threads still recalls a candidate that shares many of the idea's words.
        .map(|(word, df)| (word, (1.0 + (total + 1.0) / (df as f64 + 0.5)).ln()))
        .collect()
}

/// The candidates the word search keeps for `idea`, best first, at most [`CANDIDATES`].
pub(crate) fn recall(idea: &str, candidates: &[Candidate]) -> Vec<Recalled> {
    let idea: BTreeSet<String> = graph::tokens(idea).into_iter().collect();
    let texts: Vec<BTreeSet<String>> = candidates
        .iter()
        .map(|c| graph::tokens(&c.text()).into_iter().collect())
        .collect();
    let weight = weights(&texts);
    // A word of the idea that no candidate has weighs as a word in one thread would.
    let unseen = (1.0 + (texts.len() as f64 + 1.0) / 1.5).ln();
    let idea_weight: f64 = idea
        .iter()
        .map(|w| weight.get(w).copied().unwrap_or(unseen))
        .sum::<f64>()
        .max(f64::EPSILON);
    let mut kept: Vec<Recalled> = texts
        .iter()
        .enumerate()
        .filter_map(|(index, words)| {
            let mut shared: Vec<(String, f64)> = words
                .intersection(&idea)
                .map(|w| (w.clone(), weight.get(w).copied().unwrap_or(0.0)))
                .collect();
            shared.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            let score: f64 = shared.iter().map(|(_, w)| w).sum();
            let own: f64 = words
                .iter()
                .map(|w| weight.get(w).copied().unwrap_or(0.0))
                .sum::<f64>()
                .max(f64::EPSILON);
            (score >= RECALL_MIN).then(|| Recalled {
                index,
                score,
                coverage: score / idea_weight,
                candidate_coverage: score / own,
                shared: shared.into_iter().map(|(w, _)| w).collect(),
            })
        })
        .collect();
    kept.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.index.cmp(&b.index)));
    kept.truncate(CANDIDATES);
    kept
}

impl Recalled {
    /// How much the two texts are about the same words, measured both ways (0 to 1).
    pub(crate) fn mutual(&self) -> f64 {
        (self.coverage * self.candidate_coverage).sqrt()
    }
}

/// Whether a recalled candidate overlaps on words alone: the stricter score used without a model.
pub(crate) fn words_overlap(recalled: &Recalled) -> bool {
    recalled.mutual() >= WORDS_MUTUAL && recalled.shared.len() >= WORDS_SHARED
}

fn excerpt(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = flat.chars().take(EXCERPT).collect();
    if cut.len() < flat.len() {
        format!("{cut}…")
    } else {
        cut
    }
}

/// What the model reads: the new work and each candidate, numbered.
pub(crate) fn model_state(idea: &str, candidates: &[&Candidate]) -> String {
    let items: Vec<String> = candidates
        .iter()
        .enumerate()
        .map(|(i, c)| format!("[{}] {}", i + 1, excerpt(&c.text())))
        .collect();
    format!(
        "A software team tracks each piece of work as a thread. Someone is about to start new work.\n\nNew work:\n{}\n\nExisting work on other threads, with what people working on them said and the decisions made there:\n{}",
        excerpt(idea),
        items.join("\n")
    )
}

/// The key of the question about the candidate at `index` in [`model_state`].
pub(crate) fn question_key(index: usize) -> String {
    format!("same_work_{}", index + 1)
}

/// One yes-or-no question per candidate.
pub(crate) fn questions(count: usize) -> Vec<crate::chat::ambient::decide::Question> {
    (0..count)
        .map(|i| crate::chat::ambient::decide::Question::YesNo {
            key: question_key(i),
            instructions: format!(
                "Would building the new work duplicate existing work [{}]: would two people end up building the same feature or behaviour?",
                i + 1
            ),
            criteria: Some((
                "Both change the same feature, screen, message or behaviour for the same people, or one already covers what the other sets out to do.".into(),
                "They only share words or a general area, and each can be built without redoing the other's result.".into(),
            )),
        })
        .collect()
}

/// The model's answer for the candidate at `index`, or `None` when it gave none.
pub(crate) fn answer(answers: &crate::chat::ambient::decide::Answers, index: usize) -> Option<f64> {
    match answers.get(&question_key(index)) {
        Some(crate::chat::ambient::decide::Answer::YesNo(p)) if p.is_finite() => Some(*p),
        _ => None,
    }
}

/// One line saying why a candidate overlaps.
pub(crate) fn why(matched: MatchedBy, p: Option<f64>, shared: &[String]) -> String {
    let words = shared
        .iter()
        .take(6)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    match (matched, p) {
        (MatchedBy::Meaning, Some(p)) => format!(
            "The decision model judged it the same work ({:.0}% sure); shared words: {words}.",
            p * 100.0
        ),
        _ => format!("It shares these words, which few other threads use: {words}."),
    }
}

/// One overlap, as every caller returns it.
pub(crate) fn overlap_json(
    candidate: &Candidate,
    matched: MatchedBy,
    p: Option<f64>,
    shared: &[String],
) -> Value {
    json!({
        "threadId": candidate.thread,
        "title": candidate.title,
        "owner": candidate.owner.as_ref().map(|(id, name)| json!({"id": id, "name": name})),
        "state": candidate.state,
        "sessions": candidate.sessions.iter().map(|s| json!({"memberId": s.member, "name": s.name, "branch": s.branch, "note": s.note})).collect::<Vec<_>>(),
        "decisions": candidate.decisions,
        "finished": candidate.finished,
        "matchedBy": matched.as_str(),
        "p": p,
        "why": why(matched, p, shared),
    })
}

/// "“Title” (owner, state; local sessions: …)" for each match.
fn named(matches: &[Value]) -> String {
    matches
        .iter()
        .map(|o| {
            let owner = o["owner"]["name"].as_str().unwrap_or("no owner");
            let sessions: Vec<String> = o["sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| {
                    s["name"].as_str().map(|name| match s["branch"].as_str() {
                        Some(branch) => format!("{name} on {branch}"),
                        None => name.to_owned(),
                    })
                })
                .collect();
            let local = if sessions.is_empty() {
                String::new()
            } else {
                format!("; local sessions: {}", sessions.join(", "))
            };
            format!(
                "“{}” ({owner}, {}{local})",
                o["title"].as_str().unwrap_or_default(),
                o["state"].as_str().unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The sentence a person reads first about active work: "This overlaps thread X (owner, state)".
pub(crate) fn notice(overlaps: &[Value]) -> Option<String> {
    if overlaps.is_empty() {
        return None;
    }
    Some(format!(
        "This overlaps {}. Tell the person who is on it, and offer to join that thread and work on it together instead of opening a new one; open a new thread only if they say the work is separate, or drop the idea. Wait for their answer before any work starts.",
        named(overlaps)
    ))
}

/// The sentence about finished work on the same idea: context, and the thread follow-up work joins.
pub(crate) fn related_notice(related: &[Value]) -> Option<String> {
    if related.is_empty() {
        return None;
    }
    Some(format!(
        "Related finished work: {}. This is not an overlap and nobody was alerted. If this work follows up on it, it belongs on that thread: offer to join it, which reopens it, instead of opening a new one. Open a new thread only if the person says the work is separate.",
        named(related)
    ))
}

/// A thread's state in plain words.
fn state_label(
    work: Option<&str>,
    closeout: Option<&str>,
    sessions: usize,
    finished: bool,
) -> String {
    match (closeout, work) {
        (Some("done"), _) => "Done".into(),
        _ if finished => "finished: every change on it is settled".into(),
        (_, Some("failed")) => "delivery failed".into(),
        (_, Some("completed")) => "delivered".into(),
        (_, Some(_)) => "in progress in a delivery sandbox".into(),
        (_, None) if sessions > 0 => "in progress in a local session".into(),
        _ => "open".into(),
    }
}

const SETTLED_AT_SQL: &str = "GREATEST(CASE WHEN c.kind='done' THEN c.set_at END,delivery.settled_at,\
    (SELECT max(s.updated_at) FROM source_submissions s WHERE s.thread_id=t.id))";

/// Whether thread `t` (with its effective delivery state and close-out `c` joined) is finished: no open
/// proposal or question, no "more coming", no delivery under way and no change pending, held or
/// merging; it is Done, its delivery completed, or a change on it settled; and since it settled
/// no live session joined (`LIVE_JOIN`: one that raised no change since joining, which settled)
/// and nobody reopened it. The open proposal and question facts are `team_work::attention::open_work`
/// itself, so a stopped delivery's question is withdrawn here exactly as in the Threads list;
/// every change settled counts as finished here too.
fn finished_sql() -> String {
    let open_work = crate::team_work::attention::open_work("t.id");
    format!(
        "COALESCE((NOT {open_work} AND c.kind IS DISTINCT FROM 'more_coming' \
         AND (delivery.state IS NULL OR delivery.state='completed') \
         AND NOT EXISTS(SELECT 1 FROM source_submissions s WHERE s.thread_id=t.id AND s.state NOT IN ('merged','rejected')) \
         AND (c.kind='done' OR delivery.settled_at IS NOT NULL OR EXISTS(SELECT 1 FROM source_submissions s WHERE s.thread_id=t.id)) \
         AND NOT EXISTS(SELECT 1 FROM thread_activity j WHERE j.thread_id=t.id \
           AND ((j.kind='joined' AND {live}) OR (j.kind='outcome' AND j.data->>'state' IN ('more_coming','reopened'))) \
           AND j.created_at>{SETTLED_AT_SQL})),false)",
        live = crate::team_work::attention::LIVE_JOIN,
    )
}

/// The project's open threads active in the last [`ACTIVE_DAYS`] days, other than `exclude` and the
/// threads it follows from or that follow from it (one hop): a declared follow-up is not an overlap.
/// `only` keeps the read to those threads, for a caller that already knows which it needs.
pub(crate) async fn candidates(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    exclude: Option<Uuid>,
    only: Option<&[Uuid]>,
) -> AppResult<Vec<Candidate>> {
    let rows = sqlx::query(&format!(
        "SELECT t.id,t.title,t.brief,r.private,delivery.state AS work,delivery.reopened,c.kind AS closeout, \
           o.user_id AS owner_id,u.name AS owner,{finished} AS finished, \
           CASE WHEN c.kind='done' THEN EXISTS(SELECT 1 FROM thread_activity j \
             WHERE j.thread_id=t.id AND j.kind='joined' AND {live} AND j.created_at>{SETTLED_AT_SQL}) \
             ELSE false END AS live_join \
         FROM workspace_threads t JOIN resources r ON r.id=t.id \
         LEFT JOIN team_work w ON w.thread_id=t.id \
         LEFT JOIN thread_closures k ON k.thread_id=t.id \
         CROSS JOIN LATERAL (SELECT NULLIF(w.state,'stopped') AS state,reopened, \
           CASE WHEN w.state='completed' OR (w.state='stopped' AND w.ended_by='change_merged') \
                THEN w.updated_at END AS settled_at \
           FROM (SELECT {reopened_stop} AS reopened) history) delivery \
         LEFT JOIN thread_closeouts c ON c.thread_id=t.id \
           AND (NOT delivery.reopened OR c.kind='more_coming' OR c.set_at>=k.set_at) \
         LEFT JOIN LATERAL (SELECT m.user_id FROM workspace_thread_members m WHERE m.thread_id=t.id AND m.role='owner' ORDER BY m.user_id LIMIT 1) o ON true \
         LEFT JOIN users u ON u.id=o.user_id \
         WHERE r.org_id=$1 AND r.project_id=$2 AND r.kind='thread' AND ($3::uuid IS NULL OR (t.id<>$3 AND t.follows_from IS DISTINCT FROM $3 \
              AND NOT EXISTS(SELECT 1 FROM workspace_threads x WHERE x.id=$3 AND x.follows_from=t.id))) \
         AND ({closed_as}) IS NULL AND ($6::uuid[] IS NULL OR t.id=ANY($6)) \
         AND greatest(r.updated_at,(SELECT max(a.created_at) FROM thread_activity a WHERE a.thread_id=t.id))>now()-make_interval(days=>$4) \
         ORDER BY r.updated_at DESC,t.id LIMIT $5",
        finished = finished_sql(),
        live = crate::team_work::attention::LIVE_JOIN,
        closed_as = super::lifecycle::closed_as_sql(),
        reopened_stop = super::lifecycle::REOPENED_STOP_SQL,
    ))
    .bind(org)
    .bind(project)
    .bind(exclude)
    .bind(ACTIVE_DAYS)
    .bind(THREADS)
    .bind(only)
    .fetch_all(pool)
    .await?;
    let ids: Vec<Uuid> = rows.iter().map(|r| r.get("id")).collect();
    // Each member's newest join that said what it works on: joining again without a note keeps
    // the note it gave before.
    let mut sessions: HashMap<Uuid, Vec<Session>> = HashMap::new();
    for row in sqlx::query("SELECT DISTINCT ON (e.resource_id,e.actor_id) e.resource_id,e.actor_id,u.name,e.data FROM audit_events e JOIN users u ON u.id=e.actor_id WHERE e.org_id=$1 AND e.resource_id=ANY($2) AND e.action='local_session' AND e.created_at>now()-make_interval(days=>$3) ORDER BY e.resource_id,e.actor_id,(e.data->>'note' IS NULL),e.id DESC")
        .bind(org).bind(&ids).bind(ACTIVE_DAYS).fetch_all(pool).await?
    {
        let data: Value = row.get("data");
        sessions.entry(row.get("resource_id")).or_default().push(Session {
            member: row.get("actor_id"),
            name: row.get("name"),
            branch: data["branch"].as_str().map(str::to_owned),
            note: data["note"].as_str().map(str::to_owned),
        });
    }
    let mut decisions: HashMap<Uuid, Vec<String>> = HashMap::new();
    for row in sqlx::query("SELECT DISTINCT ON (thread_id,subject_id) thread_id,data->>'title' AS title FROM thread_activity WHERE org_id=$1 AND thread_id=ANY($2) AND kind IN ('proposal','decision') AND coalesce(data->>'action','accept')<>'reject' AND data->>'title' IS NOT NULL AND created_at>now()-make_interval(days=>$3) ORDER BY thread_id,subject_id,created_at DESC")
        .bind(org).bind(&ids).bind(DECISION_DAYS).fetch_all(pool).await?
    {
        decisions.entry(row.get("thread_id")).or_default().push(row.get("title"));
    }
    Ok(rows
        .iter()
        .map(|row| {
            let thread: Uuid = row.get("id");
            let sessions = sessions.remove(&thread).unwrap_or_default();
            let finished: bool = row.get("finished");
            let closeout: Option<String> = row.get("closeout");
            let hide_done = !finished && closeout.as_deref() == Some("done");
            let live_join: bool = row.get("live_join");
            let (closeout, local_sessions) = if hide_done {
                (None, usize::from(live_join))
            } else {
                (closeout.as_deref(), sessions.len())
            };
            Candidate {
                thread,
                title: row.get("title"),
                brief: row.get("brief"),
                private: row.get("private"),
                owner: row
                    .get::<Option<Uuid>, _>("owner_id")
                    .zip(row.get::<Option<String>, _>("owner")),
                state: if hide_done
                    && live_join
                    && row.get::<Option<String>, _>("work").as_deref() == Some("completed")
                {
                    "in progress in a local session".into()
                } else {
                    state_label(
                        row.get::<Option<String>, _>("work").as_deref(),
                        closeout,
                        local_sessions,
                        finished,
                    )
                },
                decisions: decisions.remove(&thread).unwrap_or_default(),
                sessions,
                finished,
            }
        })
        .collect())
}

/// What a check found.
#[derive(Debug, Default)]
pub(crate) struct Found {
    /// Matches with active work: recorded on both threads, both owners alerted.
    pub overlaps: Vec<(Candidate, Value)>,
    /// Matches with finished work: context only, nothing recorded.
    pub related: Vec<(Candidate, Value)>,
    /// `meaning` when the model judged, else `words`.
    pub matched_by: Option<MatchedBy>,
    pub compared: usize,
}

impl Found {
    pub(crate) fn json(&self) -> Value {
        let overlaps: Vec<Value> = self.overlaps.iter().map(|(_, v)| v.clone()).collect();
        let related: Vec<Value> = self.related.iter().map(|(_, v)| v.clone()).collect();
        json!({
            "overlaps": overlaps,
            "related": related,
            "join": self.join().map(join_json),
            "matchedBy": self.matched_by.map(MatchedBy::as_str),
            "compared": self.compared,
            "notice": notice(&overlaps),
            "relatedNotice": related_notice(&related),
        })
    }

    /// The thread to steer the session to: the first overlap, else the best related work.
    pub(crate) fn join(&self) -> Option<&Candidate> {
        self.overlaps
            .first()
            .or_else(|| self.related.first())
            .map(|(c, _)| c)
    }
}

/// The thread to join, as answers name it.
fn join_json(c: &Candidate) -> Value {
    json!({
        "threadId": c.thread,
        "title": c.title,
        "owner": c.owner.as_ref().map(|(id, name)| json!({"id": id, "name": name})),
        "state": c.state,
        "finished": c.finished,
    })
}

/// What Chief's thread open returns instead of a new thread when the check found a match, active
/// or finished: nothing was created, and `existingThread` is the thread to join (decision 144ffc24
/// rule 6). `None` when nothing matches.
pub(crate) fn paused_receipt(found: &Found) -> Option<Value> {
    let first = found.join()?;
    let note = if first.finished {
        "No thread was opened: this work follows up on a finished thread. Offer the member to join it, which reopens it, so the follow-up stays on the same thread. Call again with separate true only when the member says the work is separate."
    } else {
        "No thread was opened: this work overlaps a thread that exists. Tell the member who is on it and its state, and offer to join it. Call again with separate true only when the member confirms the work is separate."
    };
    let overlap = found.json();
    let mut receipt = json!({
        "threadId": null,
        "paused": true,
        "existingThread": join_json(first),
        "overlap": overlap,
        "note": note,
    });
    for key in ["notice", "relatedNotice"] {
        if !receipt["overlap"][key].is_null() {
            receipt[key] = receipt["overlap"][key].clone();
        }
    }
    Some(receipt)
}

/// Judges the recalled candidates: with the model when the instance has one, else by words.
pub(crate) async fn judge(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    idea: &str,
    candidates: Vec<Candidate>,
) -> Found {
    let recalled = recall(idea, &candidates);
    let compared = candidates.len();
    if recalled.is_empty() {
        return Found {
            compared,
            ..Found::default()
        };
    }
    let shortlist: Vec<&Candidate> = recalled.iter().map(|r| &candidates[r.index]).collect();
    let asked = crate::chat::ambient::ask_decision_model(
        &state.pool,
        org,
        Some(project),
        &model_state(idea, &shortlist),
        &questions(shortlist.len()),
        json!({"organization": org, "project": project, "tier": "overlap"}),
    )
    .await;
    let answers = match asked {
        Ok(answers) => Some(answers),
        Err(error) => {
            if !error.starts_with("not_configured") {
                tracing::warn!(%org, %project, %error, "overlap check: decision model failed; words decide");
            }
            None
        }
    };
    let matched_by = if answers.is_some() {
        MatchedBy::Meaning
    } else {
        MatchedBy::Words
    };
    let (overlaps, related): (Vec<_>, Vec<_>) = recalled
        .iter()
        .enumerate()
        .filter_map(|(i, r)| {
            let candidate = &candidates[r.index];
            let p = answers.as_ref().and_then(|a| answer(a, i));
            let overlaps = match p {
                Some(p) => p >= MEANING_MIN,
                None => words_overlap(r),
            };
            let matched = if p.is_some() {
                MatchedBy::Meaning
            } else {
                MatchedBy::Words
            };
            overlaps.then(|| {
                (
                    candidate.clone(),
                    overlap_json(candidate, matched, p, &r.shared),
                )
            })
        })
        .partition(|(candidate, _)| !candidate.finished);
    Found {
        overlaps,
        related,
        matched_by: Some(matched_by),
        compared,
    }
}

/// Runs the check for `actor` and keeps only threads they can read. Never fails: a database
/// error is logged and reads as no overlap.
pub(crate) async fn check(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    idea: &str,
    exclude: Option<Uuid>,
) -> Found {
    let all = match candidates(&state.pool, org, project, exclude, None).await {
        Ok(all) => all,
        Err(error) => {
            tracing::warn!(%org, %project, %error, "overlap check could not read threads");
            return Found::default();
        }
    };
    let mut visible = std::collections::HashSet::with_capacity(all.len());
    let thread_ids: Vec<Uuid> = all.iter().map(|c| c.thread).collect();
    for chunk in thread_ids.chunks(500) {
        match state
            .authz
            .filter_visible(actor, org, chunk.to_vec(), "read")
            .await
        {
            Ok(allowed) => visible.extend(allowed),
            Err(error) => {
                tracing::warn!(%org, %project, %error, "overlap check could not authorize threads");
                return Found::default();
            }
        }
    }
    let readable: Vec<_> = all
        .into_iter()
        .filter(|candidate| visible.contains(&candidate.thread))
        .collect();
    judge(state, org, project, idea, readable).await
}

/// The idea a thread stands for: its title, brief and the sessions' notes on it.
pub(crate) async fn thread_idea(
    pool: &sqlx::PgPool,
    org: Uuid,
    thread: Uuid,
) -> AppResult<Option<(Uuid, String)>> {
    let Some(row) = sqlx::query("SELECT t.title,t.brief,r.project_id FROM workspace_threads t JOIN resources r ON r.id=t.id WHERE t.id=$1 AND r.org_id=$2")
        .bind(thread).bind(org).fetch_optional(pool).await? else {
        return Ok(None);
    };
    let Some(project) = row.get::<Option<Uuid>, _>("project_id") else {
        return Ok(None);
    };
    let notes: Vec<String> = sqlx::query_scalar("SELECT DISTINCT ON (actor_id) data->>'note' FROM audit_events WHERE org_id=$1 AND resource_id=$2 AND action='local_session' AND data->>'note' IS NOT NULL ORDER BY actor_id,id DESC")
        .bind(org).bind(thread).fetch_all(pool).await?;
    let title: String = row.get("title");
    let brief: String = row.get("brief");
    let mut idea = vec![title];
    if !brief.is_empty() {
        idea.push(brief);
    }
    idea.extend(notes);
    Ok(Some((project, idea.join("\n"))))
}

/// Checks a thread that was just opened or joined against the project's other threads, and
/// records each overlap found for the first time on both threads. Returns what a receipt shows.
pub(crate) async fn check_thread(state: &AppState, actor: Uuid, org: Uuid, thread: Uuid) -> Value {
    let idea = match thread_idea(&state.pool, org, thread).await {
        Ok(Some(idea)) => idea,
        Ok(None) => return Found::default().json(),
        Err(error) => {
            tracing::warn!(%thread, %error, "overlap check could not read the thread");
            return Found::default().json();
        }
    };
    let (project, idea) = idea;
    let found = check(state, actor, org, project, &idea, Some(thread)).await;
    if let Err(error) = record_pairs(state, org, project, thread, &found).await {
        tracing::warn!(%thread, %error, "overlap check could not record the overlap on the threads");
    }
    found.json()
}

/// The members who hear of an overlap on either thread: owners and members whose sessions joined.
async fn told(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    threads: [Uuid; 2],
) -> AppResult<Vec<Uuid>> {
    Ok(sqlx::query_scalar("SELECT user_id FROM workspace_thread_members WHERE thread_id=ANY($1) AND role='owner' UNION SELECT actor_id FROM audit_events WHERE org_id=$2 AND resource_id=ANY($1) AND action='local_session' AND actor_id IS NOT NULL")
        .bind(&threads[..]).bind(org).fetch_all(conn).await?)
}

/// The pair's key, the same whichever thread found it.
fn pair(a: Uuid, b: Uuid) -> (Uuid, Uuid) {
    if a < b { (a, b) } else { (b, a) }
}

/// One thread to link with another through the `overlap` entry: the other thread, and what the
/// entry says beyond naming it (`why`, `matchedBy` and what the detector adds).
pub(crate) struct Link<'a> {
    pub other: &'a Candidate,
    pub data: Value,
}

/// Records each overlap (active match) once per pair, and nothing for related work.
pub(crate) async fn record_pairs(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    found: &Found,
) -> AppResult<()> {
    let links: Vec<Link<'_>> = found
        .overlaps
        .iter()
        .map(|(other, value)| Link {
            other,
            data: json!({"why": value["why"], "matchedBy": value["matchedBy"], "p": value["p"]}),
        })
        .collect();
    record_links(state, org, project, thread, &links).await?;
    Ok(())
}

/// Links `thread` with each of `links` once per pair, whichever check found the pair first: one
/// `overlap` entry on each thread, addressed to both owners and the members whose sessions
/// joined either thread. A private thread is not named on the other thread. Returns, per link,
/// whether this call linked the pair for the first time. `None` means a scope link stayed
/// quiet because either thread reached [`super::scope::MAX_LINKS_PER_THREAD_PER_DAY`] new
/// incoming/outgoing links during [`super::scope::LINK_WINDOW_HOURS`].
pub(crate) async fn record_links(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    links: &[Link<'_>],
) -> AppResult<Vec<Option<bool>>> {
    if links.is_empty() {
        return Ok(Vec::new());
    }
    let this: Option<(String, bool)> = sqlx::query_as(
        "SELECT t.title,r.private FROM workspace_threads t JOIN resources r ON r.id=t.id WHERE t.id=$1",
    )
    .bind(thread)
    .fetch_optional(&state.pool)
    .await?;
    let Some((title, private)) = this else {
        return Ok(vec![None; links.len()]);
    };
    let mut first = Vec::with_capacity(links.len());
    for Link { other, data } in links {
        let (a, b) = pair(thread, other.thread);
        let operation = |on: Uuid| format!("overlap:{a}:{b}:on:{on}");
        let mut tx = state.pool.begin().await?;
        let scope = data["matchedBy"] == "scope";
        if scope {
            // Lock both ends in a stable order: concurrent raises cannot overrun either
            // thread's incoming/outgoing budget. Idea-overlap checks keep their own behavior.
            for id in [a, b] {
                sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
                    .bind(format!("scope-link:{id}"))
                    .execute(&mut *tx)
                    .await?;
            }
        }
        let linked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM thread_activity WHERE org_id=$1 AND operation_id=$2)",
        )
        .bind(org)
        .bind(operation(thread))
        .fetch_one(&mut *tx)
        .await?;
        if linked {
            first.push(Some(false));
            tx.commit().await?;
            continue;
        }
        if scope {
            let full: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM thread_activity WHERE org_id=$1 AND thread_id=ANY($2) \
                 AND kind='overlap' AND data->>'matchedBy'='scope' AND created_at>now()-make_interval(hours=>$4) \
                 GROUP BY thread_id HAVING count(*) >= $3)",
            ).bind(org).bind(&[a, b][..]).bind(super::scope::MAX_LINKS_PER_THREAD_PER_DAY as i64)
                .bind(super::scope::LINK_WINDOW_HOURS)
                .fetch_one(&mut *tx).await?;
            if full {
                first.push(None);
                tx.commit().await?;
                continue;
            }
        }
        first.push(Some(true));
        let addressed = told(&mut tx, org, [thread, other.thread]).await?;
        for (on, about, about_title, about_private) in [
            (thread, other.thread, other.title.as_str(), other.private),
            (other.thread, thread, title.as_str(), private),
        ] {
            let data = if about_private {
                json!({"private": true, "matchedBy": data["matchedBy"]})
            } else {
                let mut named = data.clone();
                named["threadId"] = json!(about);
                named["title"] = json!(about_title);
                named
            };
            crate::thread_conversation::record(
                &mut tx,
                crate::thread_conversation::Entry {
                    org,
                    project: Some(project),
                    thread: Some(on),
                    actor: None,
                    kind: "overlap",
                    subject: None,
                    addressed: addressed.clone(),
                    body: None,
                    data,
                    operation: operation(on),
                },
            )
            .await?;
        }
        tx.commit().await?;
    }
    Ok(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::ambient::decide::{Answer, Answers};

    fn thread(title: &str) -> Candidate {
        Candidate {
            thread: Uuid::new_v4(),
            title: title.into(),
            brief: title.into(),
            private: false,
            owner: None,
            state: "open".into(),
            sessions: vec![],
            decisions: vec![],
            finished: false,
        }
    }

    /// The thread Chief opened at 01:18 on 30 Nov, with what Max's session said and the decision
    /// accepted on it.
    fn tonights_thread() -> Candidate {
        Candidate {
            owner: Some((Uuid::new_v4(), "Max Tuzzolino".into())),
            state: "in progress in a local session".into(),
            sessions: vec![Session {
                member: Uuid::new_v4(),
                name: "Max Tuzzolino".into(),
                branch: Some("maxtuzz/knowledge-doc-thread".into()),
                note: Some("Max's local session builds the document-to-thread links: the MCP document read, decision events, Slack decision cards and the Studio document page.".into()),
            }],
            decisions: vec!["A knowledge document names the threads that contributed it, read from the records that already link them".into()],
            ..thread("Every knowledge document links to the thread it came from")
        }
    }

    /// Edwin's idea when his thread opened and his session joined it at 01:24.
    const EDWINS_IDEA: &str = "Slack decision cards and Knowledge show the decision's thread and link to the decision in thread context\nWorking on Slack decision cards (showing thread title + link and linking to the decision in thread context across pending and resolved states) and Hamster web UI (deep-linking a decision in thread context + showing the source thread on Knowledge document view).";

    /// Other threads the project had open that night: their words ("thread", "knowledge",
    /// "Studio") are common, so they weigh little.
    fn project() -> Vec<Candidate> {
        let mut all = vec![tonights_thread()];
        all.extend(
            [
                "Studio UI on shadcn: Threads list and Knowledge",
                "Knowledge a local session contributes shows on its thread",
                "The OpenShell gateway never refuses work with 'database is locked'",
                "Studio UX follow-up for continued local review of Threads, Knowledge and Chief",
                "Thread timeline collapses runs of revisions",
                "Delivery sandboxes fetch knowledge on demand",
            ]
            .map(thread),
        );
        all
    }

    #[test]
    fn tonights_two_titles_are_recalled_first() {
        let all = project();
        let recalled = recall(EDWINS_IDEA, &all);
        assert_eq!(
            recalled.first().map(|r| r.index),
            Some(0),
            "the knowledge-document thread is the best candidate: {recalled:?}"
        );
        for word in ["slack", "decision", "card"] {
            assert!(
                recalled[0].shared.iter().any(|w| w == word),
                "shares {word}: {:?}",
                recalled[0].shared
            );
        }
    }

    #[test]
    fn tonights_titles_overlap_on_words_alone_and_unrelated_threads_do_not() {
        let all = project();
        let recalled = recall(EDWINS_IDEA, &all);
        assert!(words_overlap(&recalled[0]), "{:?}", recalled[0]);
        for other in &recalled[1..] {
            assert!(
                !words_overlap(other),
                "{} only shares common words: {other:?}",
                all[other.index].title
            );
        }
    }

    #[test]
    fn the_titles_alone_are_still_handed_to_the_model() {
        // At 01:24 Edwin's thread had only its title; ours had its title, Max's note and the
        // decision. The word search must still pass ours to the model.
        let all = project();
        let recalled = recall(
            "Slack decision cards and Knowledge show the decision's thread and link to the decision in thread context",
            &all,
        );
        assert_eq!(recalled.first().map(|r| r.index), Some(0), "{recalled:?}");
    }

    #[test]
    fn the_old_word_search_misses_tonights_pair() {
        // `threads?q=` needed every word in the title or brief.
        let ours = "every knowledge document links to the thread it came from";
        let every = |q: &str| q.split_whitespace().all(|w| ours.contains(w));
        assert!(!every("slack decision thread"));
        assert!(!every("decision thread link"));
    }

    #[test]
    fn the_model_decides_when_it_answers() {
        let all = project();
        let recalled = recall(EDWINS_IDEA, &all);
        let shortlist: Vec<&Candidate> = recalled.iter().map(|r| &all[r.index]).collect();
        let state = model_state(EDWINS_IDEA, &shortlist);
        assert!(state.contains("[1] Every knowledge document links to the thread it came from"));
        assert!(state.contains("Slack decision cards and Knowledge show"));
        let asked = questions(shortlist.len());
        assert_eq!(asked.len(), shortlist.len());
        let mut answers = Answers::new();
        answers.insert(question_key(0), Answer::YesNo(0.86));
        answers.insert(question_key(1), Answer::YesNo(0.1));
        assert_eq!(answer(&answers, 0), Some(0.86));
        assert_eq!(answer(&answers, 1), Some(0.1));
        assert_eq!(answer(&answers, 5), None);
        let found = overlap_json(&all[0], MatchedBy::Meaning, Some(0.86), &recalled[0].shared);
        assert_eq!(found["matchedBy"], "meaning");
        assert_eq!(found["owner"]["name"], "Max Tuzzolino");
        assert!(found["why"].as_str().unwrap().contains("86% sure"));
        let line = notice(&[found]).unwrap();
        assert!(
            line.starts_with(
                "This overlaps “Every knowledge document links to the thread it came from” (Max Tuzzolino, in progress in a local session; local sessions: Max Tuzzolino on maxtuzz/knowledge-doc-thread)"
            ),
            "{line}"
        );
    }

    #[test]
    fn a_project_with_one_other_thread_still_recalls_it() {
        // Live on a fresh stack, 30 Nov: Max's thread was the only other one, so every word was
        // in "every thread" and the unsmoothed weights recalled nothing from Edwin's title.
        let all = vec![tonights_thread()];
        let recalled = recall(
            "Slack decision cards and Knowledge show the decision's thread and link to the decision in thread context",
            &all,
        );
        assert_eq!(recalled.len(), 1, "{recalled:?}");
        // Without a model the words still decide: the share covered holds at any project size.
        assert!(words_overlap(&recalled[0]), "{recalled:?}");
    }

    #[test]
    fn nothing_overlaps_an_unrelated_idea() {
        let all = project();
        assert!(
            recall("Billing page shows the invoice total in euros", &all).is_empty(),
            "no candidate"
        );
        assert_eq!(notice(&[]), None);
    }

    #[test]
    fn a_strong_overlap_pauses_the_thread_open_and_names_the_thread_to_join() {
        let ours = tonights_thread();
        let found = Found {
            overlaps: vec![(
                ours.clone(),
                overlap_json(&ours, MatchedBy::Meaning, Some(0.9), &["slack".into()]),
            )],
            related: vec![],
            matched_by: Some(MatchedBy::Meaning),
            compared: 7,
        };
        let paused = paused_receipt(&found).unwrap();
        assert_eq!(paused["paused"], true);
        assert!(paused["threadId"].is_null());
        assert_eq!(paused["existingThread"]["threadId"], json!(ours.thread));
        assert_eq!(paused["existingThread"]["owner"]["name"], "Max Tuzzolino");
        assert!(paused["note"].as_str().unwrap().contains("separate true"));
        assert_eq!(paused_receipt(&Found::default()), None);
    }

    /// Jeremiah's follow-up fix on 30 Nov against Max's finished media thread: related work, not
    /// an overlap. The receipt still steers to joining that thread, which reopens it.
    #[test]
    fn a_finished_match_is_related_work_and_still_the_thread_to_join() {
        let finished = Candidate {
            owner: Some((Uuid::new_v4(), "Max Tuzzolino".into())),
            state: "Done".into(),
            finished: true,
            ..thread("Images and short videos on threads, changes and releases")
        };
        let found = Found {
            overlaps: vec![],
            related: vec![(
                finished.clone(),
                overlap_json(&finished, MatchedBy::Meaning, Some(0.8), &["media".into()]),
            )],
            matched_by: Some(MatchedBy::Meaning),
            compared: 40,
        };
        let answer = found.json();
        assert_eq!(answer["overlaps"], json!([]));
        assert!(answer["notice"].is_null(), "no overlap notice: {answer}");
        assert_eq!(answer["related"][0]["finished"], true);
        assert_eq!(answer["join"]["threadId"], json!(finished.thread));
        let related = answer["relatedNotice"].as_str().unwrap();
        assert!(related.starts_with("Related finished work: “Images and short videos on threads, changes and releases” (Max Tuzzolino, Done)"), "{related}");
        assert!(related.contains("which reopens it"), "{related}");
        let paused = paused_receipt(&found).unwrap();
        assert_eq!(paused["existingThread"]["threadId"], json!(finished.thread));
        assert_eq!(paused["existingThread"]["finished"], true);
        assert!(paused["note"].as_str().unwrap().contains("reopens it"));
        assert!(paused.get("notice").is_none());
        assert!(paused["relatedNotice"].is_string());
    }

    #[test]
    fn an_active_match_comes_before_related_work_as_the_thread_to_join() {
        let active = tonights_thread();
        let done = Candidate {
            finished: true,
            ..thread("Every knowledge document links to the thread it came from, first cut")
        };
        let found = Found {
            overlaps: vec![(
                active.clone(),
                overlap_json(&active, MatchedBy::Words, None, &[]),
            )],
            related: vec![(
                done.clone(),
                overlap_json(&done, MatchedBy::Words, None, &[]),
            )],
            matched_by: Some(MatchedBy::Words),
            compared: 9,
        };
        assert_eq!(found.join().map(|c| c.thread), Some(active.thread));
        let answer = found.json();
        assert_eq!(answer["overlaps"].as_array().unwrap().len(), 1);
        assert_eq!(answer["related"].as_array().unwrap().len(), 1);
        assert!(
            answer["notice"]
                .as_str()
                .unwrap()
                .contains("offer to join that thread")
        );
    }

    #[test]
    fn the_word_fallback_measures_both_ways_as_on_foundrys_205_threads() {
        // Measured on Foundry's 205 open threads, 30 Nov 2026, for an idea worded like the
        // document-to-thread links work: (share of the idea, share of the candidate, words).
        let measured = |coverage, candidate_coverage, words: usize| Recalled {
            index: 0,
            score: 1.0,
            coverage,
            candidate_coverage,
            shared: vec!["w".into(); words],
        };
        // The two real threads.
        assert!(words_overlap(&measured(0.324, 0.278, 7)), "Edwin's thread");
        assert!(
            words_overlap(&measured(0.304, 0.282, 6)),
            "the knowledge-document thread"
        );
        // Long, loosely related threads cover more of the idea, but the idea covers little of them.
        for loose in [
            measured(0.363, 0.088, 8), // Refine Knowledge UX
            measured(0.299, 0.089, 5), // Slack decisions get buttons…
            measured(0.297, 0.078, 7), // Knowledge documents open on their current version…
            measured(0.256, 0.074, 5), // Chief's knowledge working copy…
        ] {
            assert!(!words_overlap(&loose), "{loose:?}");
        }
        // Four shared words are not enough, however much of both they are.
        assert!(!words_overlap(&measured(0.9, 0.9, 4)));
    }

    #[test]
    fn a_pair_has_one_key_whichever_thread_finds_it() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        assert_eq!(pair(a, b), pair(b, a));
    }

    #[test]
    fn a_state_reads_in_plain_words() {
        assert_eq!(state_label(None, Some("done"), 1, true), "Done");
        assert_eq!(
            state_label(None, None, 1, true),
            "finished: every change on it is settled"
        );
        assert_eq!(
            state_label(Some("running"), None, 0, false),
            "in progress in a delivery sandbox"
        );
        assert_eq!(
            state_label(None, None, 1, false),
            "in progress in a local session"
        );
        assert_eq!(state_label(None, None, 0, false), "open");
    }

    #[test]
    fn the_candidate_text_carries_notes_and_decisions() {
        let text = tonights_thread().text();
        assert!(text.contains("Slack decision cards"));
        assert!(text.contains("names the threads that contributed it"));
    }
}
