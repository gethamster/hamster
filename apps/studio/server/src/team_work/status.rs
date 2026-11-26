//! The status the Threads list and a thread's detail show, from a thread's attention.
//!
//! Attention (`attention.rs`, `outside_attention.rs`) is derived from stored state and stays
//! Git-free. This module words it as one of: needs_you, waiting, idle, not_started, in_progress,
//! failed, done, stopped. It adds the reason line (`detail`), who a wait is on, and the action the
//! list offers. Done completed work whose branch holds commits nobody sent for review (Our Git is
//! asked about those threads only, after the database read; a Git failure leaves plain Done)
//! carries a warning detail and the Send for review action.
//!
//! The Done rule lives in `is_done` alone: change it there. A close-out of "more coming" keeps a
//! thread out of Done; a member's own status holds until the thread sees new activity.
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

/// A status a member set by hand.
pub(crate) struct Override {
    pub status: String,
    pub by: Uuid,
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
    pub manual: Option<&'a Override>,
    /// The newest nudge of someone about this thread: who sent it and when.
    pub nudged: Option<(Uuid, DateTime<Utc>)>,
    /// The creator was told this thread went idle, after its last activity.
    pub idle_notified: bool,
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
        "change_held" => text("A change conflicts with its base branch"),
        "change_merging" => text("A change is merging"),
        "coding_subscription" => text("A coding subscription must be connected"),
        "message" => text("Waiting for a message"),
        "failed" => text("The agent session failed; retry it"),
        "blocked" | "retry" => text("Delivery needs attention"),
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
        "stopped" => "Stopped",
        _ => "In progress",
    }
}

fn status(key: &str, detail: Option<String>, action: Value) -> Value {
    json!({"key":key,"label":label(key),"detail":detail,"waitingOn":Value::Null,"action":action,"overridden":Value::Null})
}

/// Whether the attention reads as finished work, and the close-out does not say more is coming.
/// The one place that decides Done: attention itself is Done only when every change on the thread
/// is merged (or none is open) and no question waits.
fn is_done(key: &str, facts: &Facts) -> bool {
    matches!(key, "done" | "done_no_change") && facts.more_coming.is_none()
}

/// The status of one thread from its attention (`key`, `stage`, `state`, `waitingFor`).
pub(crate) fn derive(attention: &Value, facts: &Facts) -> Value {
    let wf = &attention["waitingFor"];
    let key = attention["key"].as_str().unwrap_or_default();
    // A member's own word holds until the thread sees new activity.
    if let Some(manual) = facts.manual.filter(|m| m.at >= facts.last_activity) {
        let who = facts
            .names
            .get(&manual.by)
            .map_or("a member", String::as_str);
        let mut held = status(
            &manual.status,
            Some(format!(
                "Set to {} by {who} on {}",
                label(&manual.status),
                manual.at.format("%-d %b %Y")
            )),
            Value::Null,
        );
        held["overridden"] =
            json!({"by":manual.by,"byName":facts.names.get(&manual.by),"at":manual.at});
        return held;
    }
    if key == "stopped" {
        return status("stopped", None, Value::Null);
    }
    if matches!(key, "done" | "done_no_change")
        && let Some(reason) = facts.more_coming
    {
        return status(
            "in_progress",
            Some(format!("More coming: {reason}")),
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
        if facts.idle_notified {
            line.push_str("; its creator was told");
        }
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
    status("in_progress", detail(wf), Value::Null)
}

/// The stored facts of each of `ids`, in one statement.
struct Stored {
    starter: Option<Uuid>,
    last_activity: DateTime<Utc>,
    has_activity: bool,
    more_coming: Option<String>,
    manual: Option<Override>,
    nudged: Option<(Uuid, DateTime<Utc>)>,
    idle_notified: bool,
}

async fn load(state: &AppState, ids: &[Uuid]) -> HashMap<Uuid, Stored> {
    let rows = sqlx::query(&format!(
        "SELECT r.id,COALESCE(w.actor_id,r.creator_id) AS starter,GREATEST(r.updated_at,COALESCE(w.updated_at,r.updated_at),COALESCE((SELECT max(e.created_at) FROM thread_activity e WHERE e.thread_id=r.id AND e.kind IN ({})),r.updated_at)) AS last_activity, \
         (w.thread_id IS NOT NULL OR EXISTS(SELECT 1 FROM workspace_messages m WHERE m.thread_id=r.id) OR EXISTS(SELECT 1 FROM workspace_artifacts a WHERE a.thread_id=r.id) OR EXISTS(SELECT 1 FROM workspace_discussions d WHERE d.thread_id=r.id)) AS has_activity, \
         CASE WHEN c.kind='more_coming' THEN c.reason END AS more_coming,o.status AS override_status,o.set_by AS override_by,o.set_at AS override_at,\
         (SELECT n.sender_id FROM thread_nudges n WHERE n.thread_id=r.id ORDER BY n.created_at DESC LIMIT 1) AS nudge_by,(SELECT max(n.created_at) FROM thread_nudges n WHERE n.thread_id=r.id) AS nudge_at,\
         i.notified_at AS idle_notified_at \
         FROM resources r LEFT JOIN team_work w ON w.thread_id=r.id LEFT JOIN thread_closeouts c ON c.thread_id=r.id LEFT JOIN thread_status_overrides o ON o.thread_id=r.id LEFT JOIN thread_idle_notices i ON i.thread_id=r.id WHERE r.id=ANY($1)",
        super::attention::WORK_KINDS
    ))
    .bind(ids)
    .fetch_all(&state.pool)
    .await
    .inspect_err(|error| tracing::warn!(%error, "Thread status facts could not be read"))
    .unwrap_or_default();
    rows.into_iter()
        .map(|row| {
            let last_activity: DateTime<Utc> = row.get("last_activity");
            let manual = match (
                row.get::<Option<String>, _>("override_status"),
                row.get::<Option<Uuid>, _>("override_by"),
                row.get::<Option<DateTime<Utc>>, _>("override_at"),
            ) {
                (Some(status), Some(by), Some(at)) => Some(Override { status, by, at }),
                _ => None,
            };
            (
                row.get("id"),
                Stored {
                    starter: row.get("starter"),
                    last_activity,
                    has_activity: row.get("has_activity"),
                    more_coming: row.get("more_coming"),
                    manual,
                    nudged: match (
                        row.get::<Option<Uuid>, _>("nudge_by"),
                        row.get::<Option<DateTime<Utc>>, _>("nudge_at"),
                    ) {
                        (Some(by), Some(at)) => Some((by, at)),
                        _ => None,
                    },
                    idle_notified: row
                        .get::<Option<DateTime<Utc>>, _>("idle_notified_at")
                        .is_some_and(|at| at > last_activity),
                },
            )
        })
        .collect()
}

/// Who a status names: the people of waits, starters and overrides, looked up once.
async fn names(state: &AppState, ids: Vec<Uuid>) -> HashMap<Uuid, String> {
    sqlx::query_as::<_, (Uuid, String)>("SELECT id,name FROM users WHERE id=ANY($1)")
        .bind(ids)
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

/// One thread's attention, from the detail: adds its `status`.
pub(crate) async fn add_one(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    attention: &mut Value,
) {
    let stored = load(state, &[thread]).await.remove(&thread);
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
        stored.manual.as_ref().map(|m| m.by),
        stored.nudged.map(|n| n.0),
    ]
    .into_iter()
    .flatten()
    .chain(actors(&attention["waitingFor"]))
    .collect();
    let names = names(state, ids).await;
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
        idle_notified: stored.idle_notified,
        manual: stored.manual.as_ref(),
    };
    attention["status"] = derive(attention, &facts);
}

/// Adds `status` to the attention of each thread summary of the list (`workspace::list`): three
/// statements for the page (stored facts, names, kept branch findings) however many threads it holds.
pub(crate) async fn add_to_summaries(state: &AppState, actor: Uuid, summaries: &mut [Value]) {
    let ids: Vec<Uuid> = summaries.iter().filter_map(|s| uuid(&s["id"])).collect();
    let stored = load(state, &ids).await;
    let mut candidates = Vec::new();
    let mut people = HashSet::from([actor]);
    for summary in summaries.iter() {
        let attention = &summary["teamWork"]["attention"];
        people.extend(actors(&attention["waitingFor"]));
        if let Some(thread) = uuid(&summary["id"]) {
            if let Some(s) = stored.get(&thread) {
                people.extend(s.starter);
                people.extend(s.manual.as_ref().map(|m| m.by));
                people.extend(s.nudged.map(|n| n.0));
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
            idle_notified: s.idle_notified,
            manual: s.manual.as_ref(),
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
        manual: Option<(&'a str, i64)>,
        notified: bool,
    }
    const BASE: Case = Case {
        unraised: None,
        mine: true,
        idle: false,
        active: true,
        more_coming: None,
        manual: None,
        notified: false,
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
        let manual = case.manual.map(|(status, minutes_after)| Override {
            status: status.into(),
            by: other,
            at: last + Duration::minutes(minutes_after),
        });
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
                idle_notified: case.notified,
                manual: manual.as_ref(),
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
            "stopped"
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
        assert_eq!(read(open.clone(), None, false, true, true)["key"], "idle");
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
        // Done never holds while something is open: attention decides, a "done" close-out forces nothing.
        let open =
            json!({"key":"needs_you","state":"Needs you","waitingFor":{"kind":"change_review"}});
        assert_eq!(read(open, None, true, false, true)["key"], "needs_you");
        // A thread that stays open through many cycles with everything merged is still Done.
        assert_eq!(read(done, None, true, true, true)["key"], "done");
    }

    #[test]
    fn a_members_own_status_holds_until_the_thread_sees_new_activity() {
        let working = json!({"key":"in_progress","state":"Working","waitingFor":null});
        let held = read_with(
            working.clone(),
            Case {
                manual: Some(("done", 1)),
                ..BASE
            },
        );
        assert_eq!(held["key"], "done");
        assert_eq!(held["overridden"]["byName"], "Bo");
        assert!(
            held["detail"]
                .as_str()
                .unwrap()
                .starts_with("Set to Done by Bo on ")
        );
        // Activity after the member's word clears it: the status reads from the thread again.
        let cleared = read_with(
            working,
            Case {
                manual: Some(("done", -1)),
                ..BASE
            },
        );
        assert_eq!(cleared["key"], "in_progress");
        assert_eq!(cleared["overridden"], Value::Null);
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
