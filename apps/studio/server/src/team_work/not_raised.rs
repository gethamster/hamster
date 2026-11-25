//! Completed delivery work whose branch holds commits nobody raised as a change.
//!
//! Attention reads changes, not Git, so such a thread reads Done (`done_no_change`) while its
//! work waits on a branch. The list and the detail ask Our Git about those threads only, after
//! their database read, and turn the answer into `not_raised`. A Git failure leaves Done.
use crate::AppState;
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;

const MESSAGE: &str = "The delivery agent finished and pushed commits to this thread's branch, but no change was raised from them. The member who started the thread, or anyone with Write Git, raises the branch as a change.";

/// The state key a thread with unraised work reads under (`workspace::state_key`).
pub(crate) const KEY: &str = "not_raised";

/// Whether `attention` is the Done of completed work with nothing merged: the only reading
/// an unraised branch can change.
fn candidate(attention: &Value) -> bool {
    attention["key"] == "done_no_change"
}

/// `attention` as a thread with unraised work reads: waiting for no one in particular, since
/// the starter and every member with Write Git may raise it.
fn flagged(mut attention: Value) -> Value {
    attention["key"] = json!(KEY);
    attention["stage"] = json!("Not raised");
    attention["state"] = json!("Needs you");
    attention["waitingFor"] =
        json!({"kind":"not_raised","message":MESSAGE,"actionRequired":true,"actorId":null});
    attention
}

/// One thread's attention, from the detail.
pub(crate) async fn mark_one(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
    title: Option<&String>,
    attention: &mut Value,
) {
    if !candidate(attention) {
        return;
    }
    let project: Option<Uuid> = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten()
        .flatten();
    let Some(project) = project else { return };
    let found = crate::source::changes::unraised(
        state,
        actor,
        org,
        project,
        vec![(thread, title.cloned().unwrap_or_default())],
    )
    .await;
    if found.contains(&thread) {
        *attention = flagged(attention.take());
    }
}

/// The attention of each thread summary of the list (`workspace::list`).
pub(crate) async fn mark_summaries(state: &AppState, actor: Uuid, summaries: &mut [Value]) {
    // Candidates by project, so each repository is asked once per project.
    let mut by_project = std::collections::HashMap::<(Uuid, Uuid), Vec<(Uuid, String)>>::new();
    for summary in summaries.iter() {
        if !candidate(&summary["teamWork"]["attention"]) {
            continue;
        }
        let ids = (
            summary["id"].as_str().and_then(|v| v.parse::<Uuid>().ok()),
            summary["orgId"]
                .as_str()
                .and_then(|v| v.parse::<Uuid>().ok()),
            summary["projectId"]
                .as_str()
                .and_then(|v| v.parse::<Uuid>().ok()),
        );
        let (Some(thread), Some(org), Some(project)) = ids else {
            continue;
        };
        let title = summary["title"].as_str().unwrap_or_default().to_owned();
        by_project
            .entry((org, project))
            .or_default()
            .push((thread, title));
    }
    let mut found = HashSet::new();
    for ((org, project), threads) in by_project {
        found.extend(crate::source::changes::unraised(state, actor, org, project, threads).await);
    }
    for summary in summaries.iter_mut() {
        let flag = summary["id"]
            .as_str()
            .and_then(|v| v.parse::<Uuid>().ok())
            .is_some_and(|id| found.contains(&id));
        if flag {
            let attention = flagged(summary["teamWork"]["attention"].take());
            summary["stage"] = attention["stage"].clone();
            summary["state"] = attention["state"].clone();
            summary["teamWork"]["attention"] = attention;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_done_with_nothing_merged_can_flip_and_it_waits_for_anyone() {
        assert!(candidate(&json!({"key":"done_no_change"})));
        for key in [
            "done",
            "stopped",
            "in_progress",
            "open",
            "needs_you",
            "not_raised",
        ] {
            assert!(!candidate(&json!({"key":key})), "{key}");
        }
        let flipped = flagged(
            json!({"key":"done_no_change","stage":"Execution complete","state":"Done","waitingFor":null}),
        );
        assert_eq!(flipped["key"], KEY);
        assert_eq!(flipped["state"], "Needs you");
        assert_eq!(flipped["waitingFor"]["actorId"], Value::Null);
        assert_eq!(flipped["waitingFor"]["actionRequired"], true);
        // The key the list sends is the one the stage and state name; Done and Needs you elsewhere are unchanged.
        let key = |stage, state| crate::workspace::state_key(stage, state);
        assert_eq!(key("Not raised", "Needs you"), KEY);
        assert_eq!(key("Execution complete", "Done"), "done_no_change");
        assert_eq!(key("Review the change", "Needs you"), "needs_you");
    }
}
