//! What a thread with no delegated work waits for: the changes members raised on it from
//! branches they pushed (`create threads/<id>/changes`) and the knowledge brought to it.
//!
//! Without this a record thread whose only work is outside reads "Shape the idea · Needs you"
//! even after its change merged (Foundry, 22 November 2026).
use super::*;

/// The latest change raised on a thread from one repository and branch.
pub(super) struct OutsideChange {
    pub(super) state: String,
    pub(super) requested_by: Uuid,
}

/// Outside work on one thread.
#[derive(Default)]
pub(super) struct Outside {
    pub(super) changes: Vec<OutsideChange>,
    pub(super) proposals: Vec<Uuid>,
}

/// Each thread's latest change per repository and raised branch, and its knowledge proposals,
/// for `threads`, which have no team work.
pub(super) async fn outside(
    conn: &mut sqlx::PgConnection,
    threads: &[Uuid],
) -> AppResult<std::collections::HashMap<Uuid, Outside>> {
    let mut found = std::collections::HashMap::<Uuid, Outside>::new();
    if threads.is_empty() {
        return Ok(found);
    }
    let changes = sqlx::query(
        "SELECT DISTINCT ON (s.thread_id,s.repository_id,s.source_branch) s.thread_id,s.state,s.requested_by \
         FROM source_submissions s WHERE s.thread_id=ANY($1) AND s.source_branch IS NOT NULL \
         ORDER BY s.thread_id,s.repository_id,s.source_branch,s.created_at DESC,s.id DESC",
    )
    .bind(threads)
    .fetch_all(&mut *conn)
    .await?;
    for row in changes {
        found
            .entry(row.get("thread_id"))
            .or_default()
            .changes
            .push(OutsideChange {
                state: row.get("state"),
                requested_by: row.get("requested_by"),
            });
    }
    let proposals = sqlx::query(&format!(
        "SELECT p.thread_id,p.file_id FROM knowledge_file_proposals p WHERE p.thread_id=ANY($1) AND NOT {} ORDER BY p.thread_id,p.file_id",
        crate::knowledge_files::acceptance::PROPOSAL_DECIDED
    ))
    .bind(threads)
    .fetch_all(&mut *conn)
    .await?;
    for row in proposals {
        found
            .entry(row.get("thread_id"))
            .or_default()
            .proposals
            .push(row.get("file_id"));
    }
    Ok(found)
}

/// The attention of a thread whose only work is outside, or none when it has none to show.
/// Knowledge awaiting a decision comes first, then a held change (its raiser merges the base),
/// then a change merging, then a change awaiting approval and merge. A thread whose changes all merged (a rejected one
/// aside) reads as merged.
pub(super) fn derive_outside(outside: &Outside, viewer: Uuid) -> Option<Value> {
    if !outside.proposals.is_empty() {
        let count = outside.proposals.len();
        return Some(action(
            viewer,
            None,
            "Review needed",
            "Review needed",
            json!({"kind":"knowledge_acceptance","message":format!("{count} proposed knowledge change{} awaiting acceptance or rejection.", if count == 1 { " is" } else { "s are" }),"count":count,"documentIds":outside.proposals}),
        ));
    }
    if let Some(held) = outside.changes.iter().find(|c| c.state == "held") {
        return Some(action(
            viewer,
            Some(held.requested_by),
            "Resolve the conflicts in your change",
            "Change held",
            json!({"kind":"change_held","message":"The change conflicts with its base branch. Who raised it merges the base, resolves the conflicts, pushes and raises it again."}),
        ));
    }
    if outside.changes.iter().any(|c| c.state == "approved") {
        return Some(progress(
            "Merging the change",
            json!({"kind":"change_merging","message":"A change raised on this thread was approved and is merging."}),
        ));
    }
    if outside.changes.iter().any(|c| c.state == "pending") {
        return Some(action(
            viewer,
            None,
            "Review the change",
            "Review the change",
            json!({"kind":"change_review","message":"A change raised on this thread waits for a person with Merge Git to approve and merge it."}),
        ));
    }
    outside
        .changes
        .iter()
        .any(|c| c.state == "merged")
        .then(|| json!({"stage":"Merged","state":"Done","waitingFor":null}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(state: &str, by: Uuid) -> OutsideChange {
        OutsideChange {
            state: state.into(),
            requested_by: by,
        }
    }

    /// Foundry, 22 November 2026: thread "Thread page as timeline + messaging" had one change
    /// raised from a local branch, which merged, and still read "Needs you · Shape the idea".
    #[test]
    fn a_thread_whose_outside_change_merged_reads_as_merged() {
        let viewer = Uuid::new_v4();
        let merged = Outside {
            changes: vec![change("merged", viewer)],
            ..Outside::default()
        };
        assert_eq!(
            derive_outside(&merged, viewer),
            Some(json!({"stage":"Merged","state":"Done","waitingFor":null}))
        );
        // A rejected change beside a merged one leaves the thread merged.
        let mixed = Outside {
            changes: vec![change("rejected", viewer), change("merged", viewer)],
            ..Outside::default()
        };
        assert_eq!(derive_outside(&mixed, viewer).unwrap()["state"], "Done");
    }

    #[test]
    fn open_outside_work_asks_the_person_who_can_act() {
        let (raiser, other) = (Uuid::new_v4(), Uuid::new_v4());
        let open = Outside {
            changes: vec![change("merged", raiser), change("pending", raiser)],
            ..Outside::default()
        };
        let review = derive_outside(&open, other).unwrap();
        assert_eq!(review["stage"], "Review the change");
        assert_eq!(review["state"], "Needs you");
        // An approved change is merging: nobody is asked.
        let merging = Outside {
            changes: vec![change("approved", raiser)],
            ..Outside::default()
        };
        assert_eq!(derive_outside(&merging, other).unwrap()["state"], "Working");
        // A held change waits for whoever raised it.
        let held = Outside {
            changes: vec![change("held", raiser)],
            ..Outside::default()
        };
        assert_eq!(derive_outside(&held, raiser).unwrap()["state"], "Needs you");
        assert_eq!(derive_outside(&held, other).unwrap()["state"], "Working");
        // Knowledge awaiting a decision comes first, even after a merge.
        let proposed = Outside {
            changes: vec![change("merged", raiser)],
            proposals: vec![Uuid::new_v4()],
        };
        assert_eq!(
            derive_outside(&proposed, other).unwrap()["waitingFor"]["kind"],
            "knowledge_acceptance"
        );
    }

    #[test]
    fn a_thread_with_no_outside_work_or_only_rejected_changes_has_none() {
        let viewer = Uuid::new_v4();
        assert_eq!(derive_outside(&Outside::default(), viewer), None);
        let rejected = Outside {
            changes: vec![change("rejected", viewer)],
            ..Outside::default()
        };
        assert_eq!(derive_outside(&rejected, viewer), None);
    }
}
