//! What a thread with no delegated work waits for: the changes members raised on it from
//! branches they pushed (`create threads/<id>/changes`) and the knowledge brought to it, and
//! whether anyone works on it (a local session joined, or recent entries on its timeline).
//!
//! Without this a record thread whose only work is outside reads "Shape the idea · Needs you"
//! even after its change merged (Foundry, 22 November 2026), or while a local session builds it
//! with nothing waiting on anyone (Foundry, 24 November 2026).
use super::*;

/// The latest change raised on a thread from one repository and branch.
pub(super) struct OutsideChange {
    pub(super) id: String,
    pub(super) state: String,
    pub(super) requested_by: Uuid,
}

/// Outside work on one thread.
#[derive(Default)]
pub(super) struct Outside {
    pub(super) changes: Vec<OutsideChange>,
    pub(super) proposals: Vec<Uuid>,
    /// A local session joined, someone acted on the thread or a document (a result, lesson or
    /// decision) was put on it, within `ACTIVE_WITHIN`.
    pub(super) active: bool,
    /// A session marked the thread finished (`workspace::join::finish_in_tx`) and nobody joined, reopened it, or left a question open since. An open proposal reopens it too: `derive_outside` asks for it first.
    pub(super) finished: bool,
    /// An open question on the thread (`workspace_questions`): its text and who it waits for.
    /// It reopens a finished thread.
    pub(super) question: Option<(String, Option<Uuid>)>,
    /// Who this thread's waits ask, filled in after the stored signals are read.
    pub(super) asked: Asked,
}

/// The stage of a thread whose change awaits approval.
const REVIEW_STAGE: &str = "Review the change";

/// How long after its last entry a thread with no delegated work still reads as in progress.
const ACTIVE_WITHIN: &str = "7 days";

/// Timeline entries that show work on a thread. Adding or removing a participant alone does not.
pub(crate) const WORK_KINDS: &str = "'joined','message','comment','revision','review_requested','shared','proposal','decision','change','outcome','media'";

/// An open proposal or an open question on `thread` (a `thread_id` SQL expression). Either one
/// reopens a thread a session marked finished, the same way a later join does.
pub(crate) fn open_work(thread: &str) -> String {
    let decided = crate::knowledge_files::acceptance::PROPOSAL_DECIDED;
    format!(
        "(EXISTS(SELECT 1 FROM knowledge_file_proposals p WHERE p.thread_id={thread} AND NOT {decided}) \
         OR {})",
        open_question(thread)
    )
}

/// An open question on `thread`. A stopped delivery's question is withdrawn and does not
/// count, as in the pending-questions view.
pub(crate) fn open_question(thread: &str) -> String {
    format!(
        "((EXISTS(SELECT 1 FROM team_questions q WHERE q.thread_id={thread} AND q.answer IS NULL AND q.wait_for_answer) \
              AND NOT EXISTS(SELECT 1 FROM team_work sw WHERE sw.thread_id={thread} AND sw.state='stopped')) \
         OR EXISTS(SELECT 1 FROM workspace_questions q WHERE q.thread_id={thread} AND q.status='open'))"
    )
}

/// Whether the `joined` entry `j` still counts as work in flight: until a change its member raised
/// on the thread after joining (from the joined branch, when the session named one) is merged or
/// rejected. Local sessions rarely close out, so a join must not keep a thread out of Done forever
/// (Foundry, 26 November 2026: thread 87f0cfe2, both changes merged, read In progress for a join).
/// A pull request linked after it merged settles the join when it is linked: its merge can be older.
pub(crate) const LIVE_JOIN: &str = "NOT EXISTS(SELECT 1 FROM source_submissions s WHERE s.thread_id=j.thread_id AND s.requested_by=j.actor_id \
     AND (j.data->>'branch' IS NULL OR s.source_branch=j.data->>'branch') AND s.created_at>j.created_at AND s.state IN ('merged','rejected')) \
     AND NOT EXISTS(SELECT 1 FROM thread_external_changes x WHERE x.thread_id=j.thread_id AND x.raised_by=j.actor_id \
     AND x.merged_at IS NOT NULL AND GREATEST(x.merged_at,x.created_at)>j.created_at)";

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
        "(SELECT DISTINCT ON (s.thread_id,s.repository_id,s.source_branch) s.thread_id,'submission:'||s.id::text AS change_id,s.state,s.requested_by \
          FROM source_submissions s WHERE s.thread_id=ANY($1) AND s.source_branch IS NOT NULL \
          ORDER BY s.thread_id,s.repository_id,s.source_branch,s.created_at DESC,s.id DESC) \
         UNION ALL \
         SELECT x.thread_id,x.provider||':'||x.external_repository_id||':'||x.external_change_id AS change_id,CASE WHEN x.merged_at IS NULL THEN 'pending' ELSE 'merged' END AS state,x.raised_by AS requested_by \
         FROM thread_external_changes x WHERE x.thread_id=ANY($1) AND (x.merged_at IS NOT NULL OR x.closed_at IS NULL)",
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
                id: row.get("change_id"),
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
    let active: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT e.thread_id FROM thread_activity e WHERE e.thread_id=ANY($1) AND e.kind IN ({WORK_KINDS}) AND e.created_at > now()-interval '{ACTIVE_WITHIN}' \
         UNION SELECT a.thread_id FROM workspace_artifacts a WHERE a.thread_id=ANY($1) AND a.created_at > now()-interval '{ACTIVE_WITHIN}'"
    ))
    .bind(threads)
    .fetch_all(&mut *conn)
    .await?;
    for thread in active {
        found.entry(thread).or_default().active = true;
    }
    let questions = sqlx::query(
        "SELECT DISTINCT ON (thread_id) thread_id, text, assignee_id FROM workspace_questions WHERE thread_id=ANY($1) AND status='open' ORDER BY thread_id, created_at DESC",
    )
    .bind(threads)
    .fetch_all(&mut *conn)
    .await?;
    for row in questions {
        found.entry(row.get("thread_id")).or_default().question =
            Some((row.get("text"), row.get("assignee_id")));
    }
    // Finished: the newest close-out says finished (not "more coming") and nothing since has
    // reopened it. A join, a Reopen or an open question does; so does an open proposal, for who
    // may read it (`derive_outside`).
    let finished: Vec<Uuid> = sqlx::query_scalar(&format!(
        "SELECT f.thread_id FROM thread_activity f WHERE f.thread_id=ANY($1) AND f.kind='outcome' AND f.data->>'state'='finished' \
         AND NOT EXISTS(SELECT 1 FROM thread_activity j WHERE j.thread_id=f.thread_id AND ((j.kind='joined' AND {LIVE_JOIN}) OR (j.kind='outcome' AND j.data->>'state' IN ('more_coming','reopened'))) AND j.created_at>f.created_at) \
         AND NOT {open_question}",
        open_question = open_question("f.thread_id"),
    ))
    .bind(threads)
    .fetch_all(&mut *conn)
    .await?;
    for thread in finished {
        found.entry(thread).or_default().finished = true;
    }
    Ok(found)
}

/// The `OutsideChange`s in the `changes` column (a JSON array of `{id, state, by}`).
pub(super) fn changes_from(value: &Value) -> Vec<OutsideChange> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some(OutsideChange {
                id: c["id"].as_str().unwrap_or_default().to_owned(),
                state: c["state"].as_str()?.to_owned(),
                requested_by: c["by"].as_str()?.parse().ok()?,
            })
        })
        .collect()
}

/// What a change still open on a thread waits for, or none when every change is merged or ended:
/// a held change (its raiser merges the base), then one merging, then one awaiting approval.
pub(super) fn open_change(
    changes: &[OutsideChange],
    viewer: Uuid,
    reviewers: &[Uuid],
) -> Option<Value> {
    if let Some(held) = changes.iter().find(|c| c.state == "held") {
        return Some(action(
            viewer,
            &[held.requested_by],
            "Resolve the conflicts in your change",
            "Change held",
            json!({"kind":"change_held","message":"The change conflicts with its base branch. Who raised it merges the base, resolves the conflicts and pushes: the change follows the branch."}),
        ));
    }
    if changes.iter().any(|c| c.state == "approved") {
        return Some(progress(
            "Merging the change",
            json!({"kind":"change_merging","message":"A change raised on this thread was approved and is merging."}),
        ));
    }
    changes.iter().any(|c| c.state == "pending").then(|| {
        action(
            viewer,
            reviewers,
            REVIEW_STAGE,
            REVIEW_STAGE,
            json!({"kind":"change_review","message":"A change raised on this thread waits for a person with Merge Git to approve and merge it."}),
        )
    })
}

/// What a thread waits for when checks alone stop every change on it that awaits approval, from
/// the changes as just read from GitHub (`changes`): nobody is asked to review a merge that
/// can't happen yet. A failed check asks who raised the change (`raisers`, by change id); one
/// still running asks nobody. None when a change can be approved now, or waits for more.
pub(crate) fn checks_wait(
    changes: &[Value],
    raisers: &std::collections::HashMap<String, Uuid>,
    viewer: Uuid,
) -> Option<Value> {
    let open: Vec<&Value> = changes.iter().filter(|c| c["state"] == "pending").collect();
    if open.is_empty() || open.iter().any(|c| !c["checksWait"].is_object()) {
        return None;
    }
    let failed: Vec<&Value> = open
        .iter()
        .copied()
        .filter(|c| c["checksWait"]["state"] == "failed")
        .collect();
    let lead = if failed.is_empty() { &open } else { &failed };
    let mut messages: Vec<&str> = Vec::new();
    for message in lead
        .iter()
        .filter_map(|c| c["checksWait"]["message"].as_str())
    {
        if !messages.contains(&message) {
            messages.push(message);
        }
    }
    let label = lead[0]["checksWait"]["label"].as_str()?;
    let waiting = json!({"kind":"change_checks","message":messages.join(" ")});
    let asked: Vec<Uuid> = failed
        .iter()
        .filter_map(|c| raisers.get(c["id"].as_str()?).copied())
        .collect();
    Some(if asked.is_empty() {
        progress(label, waiting)
    } else {
        action(viewer, &asked, label, label, waiting)
    })
}

/// Who raised each external change on `threads`, by the change's id.
pub(crate) async fn raisers(
    pool: &sqlx::PgPool,
    threads: &[Uuid],
) -> std::collections::HashMap<String, Uuid> {
    sqlx::query_as::<_, (String, Uuid)>(
        "SELECT provider||':'||external_repository_id||':'||external_change_id,raised_by FROM thread_external_changes WHERE thread_id=ANY($1)",
    )
    .bind(threads)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|error| {
        tracing::warn!(%error, "Who raised a thread's changes could not be read");
        Vec::new()
    })
    .into_iter()
    .collect()
}

/// Whether an attention asks for a change's review, so its checks can say more.
pub(crate) fn asks_for_review(attention: &Value) -> bool {
    attention["waitingFor"]["kind"] == "change_review" && attention["stage"] == REVIEW_STAGE
}

/// The attention of a thread whose only work is outside, or none when it has none to show.
/// Knowledge awaiting a decision comes first, then a held change (its raiser merges the base),
/// then a change merging, then a change awaiting approval and merge. With none open, a record
/// thread with at least one raised change automatically reads Done (all changes settled: merged or
/// rejected), unless an active "more coming" close-out or a newer local session join holds it open
/// (`status.rs`). A zero-change record thread reads Done only when explicitly closed out; otherwise
/// a thread someone works on reads as in progress, waiting for nobody, and a quiet one has none so
/// `workspace::lifecycle` gives it its neutral state.
pub(super) fn derive_outside(outside: &Outside, viewer: Uuid) -> Option<Value> {
    let mut asks = Vec::new();
    if let Some((text, assignee)) = &outside.question {
        let asked = assignee
            .map(|id| vec![id])
            .unwrap_or_else(|| outside.asked.thread.clone());
        asks.push(action(
            viewer,
            &asked,
            "Question for you",
            "Waiting for an answer",
            json!({"kind":"question","message":text}),
        ));
    }
    if !outside.proposals.is_empty() {
        let count = outside.proposals.len();
        asks.push(action(
            viewer,
            &outside.asked.proposals,
            "Review needed",
            "Review needed",
            json!({"kind":"knowledge_acceptance","message":format!("{count} proposed knowledge change{} awaiting acceptance or rejection.", if count == 1 { " is" } else { "s are" }),"count":count,"documentIds":outside.proposals}),
        ));
    }
    let reviewers = if !outside.asked.changes.is_empty() {
        &outside.asked.changes
    } else {
        &outside.asked.thread
    };
    asks.extend(open_change(&outside.changes, viewer, reviewers));
    if let Some(reason) = pick(asks) {
        return Some(reason);
    }
    // No change is open. A record thread with at least one raised change automatically reads Done
    // once all of its changes are settled (merged or rejected); a zero-change record thread still
    // requires an explicit finish (`status.rs` still holds it in progress for "more coming" or a
    // newer local session join).
    let merged = outside.changes.iter().any(|c| c.state == "merged");
    if outside.finished || !outside.changes.is_empty() {
        return Some(if merged {
            json!({"stage":"Merged","state":"Done","waitingFor":null})
        } else {
            json!({"stage":"Execution complete","state":"Done","waitingFor":null})
        });
    }
    outside
        .active
        .then(|| json!({"stage":"In progress","state":"Working","waitingFor":null}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(state: &str, by: Uuid) -> OutsideChange {
        OutsideChange {
            id: String::new(),
            state: state.into(),
            requested_by: by,
        }
    }

    /// Foundry, 22 November 2026: thread "Thread page as timeline + messaging" had one change
    /// raised from a local branch, which merged, and still read "Needs you · Shape the idea".
    /// Amended scope 2fee758d: a record thread with at least one raised change automatically reads
    /// Done once all of its changes are settled (merged or rejected) and no proposal or question is
    /// open; a zero-change record thread still requires an explicit finish.
    #[test]
    fn a_record_thread_auto_dones_when_changes_settle_and_zero_change_needs_finish() {
        let viewer = Uuid::new_v4();
        let read = |o: Outside| {
            derive_outside(&o, viewer).map(|a| a["stage"].as_str().unwrap().to_owned())
        };
        let merged = || vec![change("merged", viewer)];
        // Merged change with no close-out (even while active): automatically Done ("Merged").
        let building = Outside {
            changes: merged(),
            active: true,
            ..Default::default()
        };
        assert_eq!(read(building).as_deref(), Some("Merged"));
        // Merged and quiet with no close-out: automatically Done ("Merged").
        assert_eq!(
            read(Outside {
                changes: merged(),
                ..Default::default()
            })
            .as_deref(),
            Some("Merged")
        );
        // Zero changes and active with no close-out: In progress (not Done).
        assert_eq!(
            read(Outside {
                active: true,
                ..Default::default()
            })
            .as_deref(),
            Some("In progress")
        );
        // Zero changes and quiet with no close-out: None (Idle/Not started in status.rs).
        assert_eq!(read(Outside::default()), None);
        // Zero changes with explicit finish: Done ("Execution complete" -> done_no_change).
        assert_eq!(
            read(Outside {
                finished: true,
                ..Default::default()
            })
            .as_deref(),
            Some("Execution complete")
        );
        // Merged + open change: not Done even when finished.
        let open = Outside {
            changes: vec![change("merged", viewer), change("pending", viewer)],
            finished: true,
            ..Default::default()
        };
        assert_eq!(derive_outside(&open, viewer).unwrap()["state"], "Needs you");
    }

    #[test]
    fn checks_that_stop_the_merge_replace_the_ask_for_a_review() {
        let (raiser, merger) = (Uuid::new_v4(), Uuid::new_v4());
        let raisers = std::collections::HashMap::from([("github:9:7".to_owned(), raiser)]);
        let change =
            |state: &str, wait: Value| json!({"id":"github:9:7","state":state,"checksWait":wait});
        let failed =
            json!({"state":"failed","label":"Checks failed","message":"Checks failed: ci."});
        let pending =
            json!({"state":"pending","label":"Waiting for ci","message":"Waiting for ci."});
        let read = |changes: &[Value], viewer| checks_wait(changes, &raisers, viewer);

        // A failed check asks who raised the change, and never someone who can merge it.
        let mine = read(&[change("pending", failed.clone())], raiser).unwrap();
        assert_eq!(
            (&mine["stage"], &mine["state"]),
            (&json!("Checks failed"), &json!("Needs you"))
        );
        let theirs = read(&[change("pending", failed.clone())], merger).unwrap();
        assert_eq!(theirs["state"], "Working");
        assert_eq!(theirs["waitingFor"]["actorIds"], json!([raiser]));
        // Without a known raiser nobody is asked; an empty list would ask everyone.
        let unknown = checks_wait(
            &[change("pending", failed.clone())],
            &Default::default(),
            merger,
        );
        assert_eq!(unknown.unwrap()["state"], "Working");
        // A running check asks nobody, and a failed one leads.
        let runs = read(&[change("pending", pending.clone())], raiser).unwrap();
        assert_eq!(
            (&runs["stage"], &runs["state"]),
            (&json!("Waiting for ci"), &json!("Working"))
        );
        assert_eq!(runs["waitingFor"]["actionRequired"], false);
        let both = read(
            &[
                change("pending", pending),
                change("pending", failed.clone()),
            ],
            merger,
        );
        assert_eq!(both.unwrap()["waitingFor"]["message"], "Checks failed: ci.");
        // One change that can merge now keeps the ask for its review.
        let ready = [change("pending", failed), change("pending", Value::Null)];
        assert_eq!(read(&ready, merger), None);
        assert_eq!(read(&[change("merged", Value::Null)], merger), None);
    }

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
        assert_eq!(derive_outside(&mixed, viewer).unwrap()["stage"], "Merged");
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
            active: true,
            ..Default::default()
        };
        assert_eq!(
            derive_outside(&proposed, other).unwrap()["waitingFor"]["kind"],
            "knowledge_acceptance"
        );
    }

    #[test]
    fn a_thread_with_no_outside_work_has_none_and_only_rejected_changes_settles_done() {
        let viewer = Uuid::new_v4();
        assert_eq!(derive_outside(&Outside::default(), viewer), None);
        let rejected = Outside {
            changes: vec![change("rejected", viewer)],
            ..Outside::default()
        };
        assert_eq!(
            derive_outside(&rejected, viewer),
            Some(json!({"stage":"Execution complete","state":"Done","waitingFor":null}))
        );
    }

    /// Foundry, 24 November 2026: record thread "A quieter thread timeline" (phase discovery,
    /// nothing waiting) read "Needs you · Shape the idea" while a local session built it.
    #[test]
    fn a_record_thread_someone_works_on_reads_in_progress_and_waits_for_nobody() {
        let viewer = Uuid::new_v4();
        let worked = Outside {
            active: true,
            ..Outside::default()
        };
        assert_eq!(
            derive_outside(&worked, viewer),
            Some(json!({"stage":"In progress","state":"Working","waitingFor":null}))
        );
        // A settled change (merged or rejected) with nothing open reads Done; a pending one keeps its own reading.
        let rejected = Outside {
            changes: vec![change("rejected", viewer)],
            active: true,
            ..Outside::default()
        };
        assert_eq!(derive_outside(&rejected, viewer).unwrap()["state"], "Done");
        let merged = Outside {
            changes: vec![change("merged", viewer)],
            active: true,
            ..Outside::default()
        };
        assert_eq!(derive_outside(&merged, viewer).unwrap()["state"], "Done");
        let pending = Outside {
            changes: vec![change("pending", viewer)],
            active: true,
            ..Outside::default()
        };
        assert_eq!(
            derive_outside(&pending, viewer).unwrap()["state"],
            "Needs you"
        );
    }

    fn asked(proposals: Vec<Uuid>, thread: Vec<Uuid>) -> Asked {
        Asked {
            proposals,
            changes: Vec::new(),
            thread,
        }
    }

    /// Max, 26 November 2026: a pending proposal made the thread "Needs you" for every possible
    /// decider, including people not on the thread.
    #[test]
    fn needs_you_shows_only_to_the_people_asked() {
        let (decider, owner, member, outsider) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let state = |o: &Outside, who| derive_outside(o, who).unwrap()["state"].clone();
        // A named decider is asked; a participant who is not named waits on the decider.
        let named = Outside {
            proposals: vec![Uuid::new_v4()],
            asked: asked(vec![decider], vec![owner, member]),
            ..Default::default()
        };
        assert_eq!(state(&named, decider), "Needs you");
        let waiting = derive_outside(&named, member).unwrap();
        assert_eq!(waiting["state"], "Working");
        assert_eq!(waiting["waitingFor"]["actorIds"], json!([decider]));
        assert_eq!(state(&named, outsider), "Working");
        // With no named decider the owner and participants are asked, and nobody else.
        let unnamed = Outside {
            proposals: vec![Uuid::new_v4()],
            asked: asked(vec![owner, member], vec![owner, member]),
            ..Default::default()
        };
        assert_eq!(state(&unnamed, owner), "Needs you");
        assert_eq!(state(&unnamed, member), "Needs you");
        assert_eq!(state(&unnamed, outsider), "Working");
        // A thread with no people recorded asks anyone, as before.
        let nobody = Outside {
            proposals: vec![Uuid::new_v4()],
            ..Default::default()
        };
        assert_eq!(state(&nobody, outsider), "Needs you");
    }

    #[test]
    fn a_change_review_asks_the_owner_and_participants_and_a_wait_does_not_hide_one_for_you() {
        let (decider, owner, outsider) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let review = Outside {
            changes: vec![change("pending", owner)],
            asked: asked(vec![], vec![owner]),
            ..Default::default()
        };
        assert_eq!(
            derive_outside(&review, owner).unwrap()["state"],
            "Needs you"
        );
        let other = derive_outside(&review, outsider).unwrap();
        assert_eq!(other["state"], "Working");
        assert_eq!(other["stage"], "Review the change");
        // A proposal naming someone else must not hide the change review that asks the owner.
        let both = Outside {
            changes: vec![change("pending", owner)],
            proposals: vec![Uuid::new_v4()],
            asked: asked(vec![decider], vec![owner]),
            ..Default::default()
        };
        let read = derive_outside(&both, owner).unwrap();
        assert_eq!(read["state"], "Needs you");
        assert_eq!(read["waitingFor"]["kind"], "change_review");
        assert_eq!(
            derive_outside(&both, decider).unwrap()["waitingFor"]["kind"],
            "knowledge_acceptance"
        );
        assert_eq!(
            derive_outside(&both, outsider).unwrap()["waitingFor"]["kind"],
            "knowledge_acceptance"
        );
    }
}
