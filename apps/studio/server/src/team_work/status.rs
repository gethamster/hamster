//! The status the Threads list and a thread's detail show, from a thread's attention.
//!
//! Attention (`attention.rs`, `outside_attention.rs`) is derived from stored state and stays
//! Git-free. This module words it as one of: needs_you, waiting, idle, not_started, in_progress,
//! failed, done, stopped. It adds the reason line (`detail`), who a wait is on, and the action the
//! list offers. Done completed work whose branch holds commits nobody sent for review (Our Git is
//! asked about those threads only, after the database read; a Git failure leaves plain Done)
//! carries a warning detail and the Send for review action.
//!
//! The Done rule lives in `is_done` alone: change it there.
use crate::AppState;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// How long a thread with nothing waiting on anyone may be quiet before it reads Idle.
const IDLE_AFTER: Duration = Duration::hours(24);

const UNRAISED_DETAIL: &str = "Commits on this thread's branch were not sent for review";

/// What Our Git found for a done thread: the repository and the head of its unraised branch.
pub(crate) type Unraised = (Uuid, String);

/// Whether attention reads as finished work. The one place that decides Done.
fn is_done(key: &str) -> bool {
    matches!(key, "done" | "done_no_change")
}

/// Whether Our Git must be asked: finished work with nothing merged is the only reading an
/// unraised branch can change.
fn candidate(attention: &Value) -> bool {
    attention["key"] == "done_no_change"
}

/// What the status needs to know about the thread beyond its attention.
pub(crate) struct Facts<'a> {
    pub viewer: Uuid,
    pub creator: Option<Uuid>,
    pub updated_at: DateTime<Utc>,
    pub now: DateTime<Utc>,
    /// Whether the thread shows any sign of work (a message, a record, a discussion). A thread
    /// without any and without team work reads Not started.
    pub has_activity: bool,
    pub names: &'a HashMap<Uuid, String>,
    pub unraised: Option<&'a Unraised>,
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

fn nudge(recipient: Uuid, facts: &Facts) -> Value {
    if recipient == facts.viewer {
        return Value::Null;
    }
    json!({"kind":"nudge","recipientId":recipient,"recipientName":facts.names.get(&recipient)})
}

/// The status of one thread from its attention (`key`, `stage`, `state`, `waitingFor`).
pub(crate) fn derive(attention: &Value, facts: &Facts) -> Value {
    let wf = &attention["waitingFor"];
    let key = attention["key"].as_str().unwrap_or_default();
    let status = |key: &str, label: &str, detail: Option<String>, action: Value| json!({"key":key,"label":label,"detail":detail,"waitingOn":Value::Null,"action":action});
    if key == "stopped" {
        return status("stopped", "Stopped", None, Value::Null);
    }
    if is_done(key) {
        return match facts.unraised {
            Some((repository, head)) => {
                let action = match facts.creator {
                    Some(creator) if creator != facts.viewer => nudge(creator, facts),
                    _ => json!({"kind":"send_for_review","repositoryId":repository,"head":head}),
                };
                status("done", "Done", Some(UNRAISED_DETAIL.into()), action)
            }
            None => status("done", "Done", None, Value::Null),
        };
    }
    if wf["kind"] == "failed" || attention["stage"] == "Execution failed" {
        return status("failed", "Failed", detail(wf), Value::Null);
    }
    if attention["state"] == "Needs you" {
        return status("needs_you", "Needs you", detail(wf), Value::Null);
    }
    let actor = wf["actorId"].as_str().and_then(|v| v.parse::<Uuid>().ok());
    if wf["actionRequired"] == true
        && let Some(actor) = actor
    {
        let name = facts.names.get(&actor);
        let mut waiting = status(
            "waiting",
            &format!("Waiting on {}", name.map_or("a teammate", String::as_str)),
            detail(wf),
            nudge(actor, facts),
        );
        waiting["waitingOn"] = json!({"id":actor,"name":name});
        return waiting;
    }
    let quiet = facts.now - facts.updated_at > IDLE_AFTER;
    if wf.is_null() && attention["state"] == "Working" && quiet {
        let action = facts.creator.map_or(Value::Null, |c| nudge(c, facts));
        return status(
            "idle",
            "Idle",
            Some("Quiet for over 24 hours".into()),
            action,
        );
    }
    if key == "open" {
        return match (facts.has_activity, quiet) {
            (false, _) => status("not_started", "Not started", None, Value::Null),
            (true, true) => {
                let action = facts.creator.map_or(Value::Null, |c| nudge(c, facts));
                status(
                    "idle",
                    "Idle",
                    Some("Quiet for over 24 hours".into()),
                    action,
                )
            }
            (true, false) => status("in_progress", "In progress", None, Value::Null),
        };
    }
    status("in_progress", "In progress", detail(wf), Value::Null)
}

/// Who a status names: the people of waits and creators, looked up once.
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

/// One thread's attention, from the detail: adds its `status`.
pub(crate) async fn add_one(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    title: Option<&String>,
    attention: &mut Value,
) {
    let row: Option<(Option<Uuid>, DateTime<Utc>, Option<Uuid>)> =
        sqlx::query_as("SELECT project_id,updated_at,creator_id FROM resources WHERE id=$1")
            .bind(thread)
            .fetch_optional(&state.pool)
            .await
            .ok()
            .flatten();
    let Some((project, updated_at, creator)) = row else {
        return;
    };
    let unraised = match project.filter(|_| candidate(attention)) {
        Some(project) => crate::source::changes::unraised(
            state,
            actor,
            org,
            project,
            vec![(thread, title.cloned().unwrap_or_default())],
        )
        .await
        .remove(&thread),
        None => None,
    };
    let ids = [
        Some(actor),
        creator,
        uuid(&attention["waitingFor"]["actorId"]),
    ]
    .into_iter()
    .flatten()
    .collect();
    let names = names(state, ids).await;
    let facts = Facts {
        viewer: actor,
        creator,
        updated_at,
        now: Utc::now(),
        has_activity: true,
        names: &names,
        unraised: unraised.as_ref(),
    };
    attention["status"] = derive(attention, &facts);
}

/// Adds `status` to the attention of each thread summary of the list (`workspace::list`).
pub(crate) async fn add_to_summaries(state: &AppState, actor: Uuid, summaries: &mut [Value]) {
    // Done candidates by project, so each repository is asked once per project.
    let mut by_project = HashMap::<(Uuid, Uuid), Vec<(Uuid, String)>>::new();
    let mut ids = HashSet::from([actor]);
    for summary in summaries.iter() {
        ids.extend(uuid(&summary["creatorId"]));
        ids.extend(uuid(
            &summary["teamWork"]["attention"]["waitingFor"]["actorId"],
        ));
        if !candidate(&summary["teamWork"]["attention"]) {
            continue;
        }
        if let (Some(thread), Some(org), Some(project)) = (
            uuid(&summary["id"]),
            uuid(&summary["orgId"]),
            uuid(&summary["projectId"]),
        ) {
            let title = summary["title"].as_str().unwrap_or_default().to_owned();
            by_project
                .entry((org, project))
                .or_default()
                .push((thread, title));
        }
    }
    let mut unraised = HashMap::new();
    for ((org, project), threads) in by_project {
        unraised
            .extend(crate::source::changes::unraised(state, actor, org, project, threads).await);
    }
    let names = names(state, ids.into_iter().collect()).await;
    let now = Utc::now();
    for summary in summaries.iter_mut() {
        let id = uuid(&summary["id"]);
        let Some(updated_at) = summary["updatedAt"]
            .as_str()
            .and_then(|v| DateTime::parse_from_rfc3339(v).ok())
        else {
            continue;
        };
        let has_activity = !summary["lastMessage"].is_null()
            || ["artifacts", "prototypes"].iter().any(|k| {
                summary["records"][k]
                    .as_array()
                    .is_some_and(|a| !a.is_empty())
            })
            || summary["discussions"]
                .as_array()
                .is_some_and(|a| !a.is_empty());
        let facts = Facts {
            viewer: actor,
            creator: uuid(&summary["creatorId"]),
            updated_at: updated_at.with_timezone(&Utc),
            now,
            has_activity,
            names: &names,
            unraised: id.and_then(|id| unraised.get(&id)),
        };
        let status = derive(&summary["teamWork"]["attention"], &facts);
        summary["teamWork"]["attention"]["status"] = status;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(
        attention: Value,
        unraised: Option<&Unraised>,
        mine: bool,
        idle: bool,
        active: bool,
    ) -> Value {
        let (viewer, creator, other) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let names = HashMap::from([(creator, "Ada".to_owned()), (other, "Bo".to_owned())]);
        let now = Utc::now();
        derive(
            &attention,
            &Facts {
                viewer,
                creator: Some(if mine { viewer } else { creator }),
                updated_at: if idle { now - Duration::hours(30) } else { now },
                now,
                has_activity: active,
                names: &names,
                unraised,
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
}
