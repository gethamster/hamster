//! Who a reason for attention asks. A wait that needs a person reads "Needs you" only to the
//! people it asks, and "Waiting on <name>" to everyone else (accepted scope "Thread statuses that
//! say what's needed"; Max, 26 November 2026).
//!
//! A proposal asks its named deciders and the people asked to review it (the same set the
//! document's byline shows, `knowledge_files::waiting_on`); with none named it asks the thread's
//! owner and participants. A pending change asks its named reviewers (excluding its raiser); with
//! none named it asks the other project members with Merge Git, or the sole Merge Git member in a
//! solo project so self-merge still reads "Needs you". Any other wait with no named person asks
//! the owner and participants. A thread with no people recorded asks nobody in particular, which
//! reads "Needs you" to all.
use super::*;
use std::collections::{HashMap, HashSet};

/// The people one thread's waits ask, resolved from its pending proposals and changes.
#[derive(Default, Clone)]
pub(super) struct Asked {
    /// Who the pending proposals ask, per proposal: its named people, else `thread`.
    pub(super) proposals: Vec<Uuid>,
    /// Who the pending changes ask, per change: its named reviewers (excluding its raiser),
    /// else other project members with Merge Git, else the sole Merge Git member (solo self-merge),
    /// else `thread`.
    pub(super) changes: Vec<Uuid>,
    /// The thread's owner and participants.
    pub(super) thread: Vec<Uuid>,
}

/// Stored people of threads, read in batch for any number of threads.
#[derive(Default)]
pub(super) struct People {
    thread: HashMap<Uuid, Vec<Uuid>>,
    /// Per thread and proposed file: the members it names or asked to review it.
    named: HashMap<(Uuid, Uuid), Vec<Uuid>>,
    /// Per thread and change ID: the active named reviewers (`review_requested` minus `review_withdrawn`).
    change_reviewers: HashMap<(Uuid, String), Vec<Uuid>>,
    /// Per thread: active org members who hold `git_merge` on the thread's project.
    mergers: HashMap<Uuid, Vec<Uuid>>,
}

pub(super) async fn load(conn: &mut sqlx::PgConnection, threads: &[Uuid]) -> AppResult<People> {
    if threads.is_empty() {
        return Ok(People::default());
    }
    let mut thread = HashMap::<Uuid, Vec<Uuid>>::new();
    // ponytail: a record thread's owner is its creator; a delivery's starter is a member row too.
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT thread_id,user_id FROM workspace_thread_members WHERE thread_id=ANY($1) \
         UNION SELECT id,creator_id FROM resources WHERE id=ANY($1) AND creator_id IS NOT NULL",
    )
    .bind(threads)
    .fetch_all(&mut *conn)
    .await?;
    for (id, member) in rows {
        thread.entry(id).or_default().push(member);
    }
    // ponytail: deciders are read from the proposal's entry, written when it was brought to the
    // thread, so a revision that changes deciders is not seen until it is brought again.
    let rows: Vec<(Uuid, String, Vec<Uuid>)> = sqlx::query_as(
        "SELECT thread_id,subject_id,addressed FROM thread_activity \
         WHERE thread_id=ANY($1) AND kind IN ('proposal','review_requested') AND subject_kind='document'",
    )
    .bind(threads)
    .fetch_all(&mut *conn)
    .await?;
    let mut named = HashMap::<(Uuid, Uuid), Vec<Uuid>>::new();
    for (id, file, addressed) in rows {
        if let Ok(file) = file.parse() {
            named.entry((id, file)).or_default().extend(addressed);
        }
    }
    // Active named reviewers for each change on these threads; newest request or withdrawal wins.
    let rows: Vec<(Uuid, String, String, Vec<Uuid>)> = sqlx::query_as(
        "SELECT thread_id,subject_id,kind,addressed FROM thread_activity \
         WHERE thread_id=ANY($1) AND subject_kind='change' \
           AND kind IN ('review_requested','review_withdrawn') AND subject_id IS NOT NULL \
         ORDER BY created_at DESC, id DESC",
    )
    .bind(threads)
    .fetch_all(&mut *conn)
    .await?;
    let mut change_reviewers = HashMap::<(Uuid, String), Vec<Uuid>>::new();
    let mut seen = HashSet::<(Uuid, String, Uuid)>::new();
    for (id, change_id, kind, addressed) in rows {
        for member in addressed {
            if !seen.insert((id, change_id.clone(), member)) {
                continue;
            }
            if kind == "review_requested" {
                change_reviewers
                    .entry((id, change_id.clone()))
                    .or_default()
                    .push(member);
            }
        }
    }
    // Active project members who hold Merge Git on each thread's project (evaluated once per project).
    let rows: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "WITH thread_projects AS (\
             SELECT r.id AS thread_id, r.org_id, r.project_id \
             FROM resources r \
             WHERE r.id=ANY($1) AND r.project_id IS NOT NULL\
         ), \
         projects AS (\
             SELECT DISTINCT org_id, project_id FROM thread_projects\
         ), \
         mergers AS (\
             SELECT p.project_id, m.user_id \
             FROM projects p \
             JOIN memberships m ON m.org_id=p.org_id AND m.active \
             JOIN users u ON u.id=m.user_id AND u.active \
             WHERE authz_permission_valid(p.org_id, m.user_id, p.project_id, 'git_merge', false, ARRAY[]::uuid[])\
         ) \
         SELECT tp.thread_id, mg.user_id \
         FROM thread_projects tp \
         JOIN mergers mg ON mg.project_id=tp.project_id",
    )
    .bind(threads)
    .fetch_all(&mut *conn)
    .await?;
    let mut mergers = HashMap::<Uuid, Vec<Uuid>>::new();
    for (id, member) in rows {
        mergers.entry(id).or_default().push(member);
    }
    for people in thread
        .values_mut()
        .chain(named.values_mut())
        .chain(change_reviewers.values_mut())
        .chain(mergers.values_mut())
    {
        people.sort_unstable();
        people.dedup();
    }
    Ok(People {
        thread,
        named,
        change_reviewers,
        mergers,
    })
}

/// A thread's owner and participants: who its waits ask when they name nobody else.
pub(crate) async fn owner_and_participants(
    conn: &mut sqlx::PgConnection,
    thread: Uuid,
) -> AppResult<Vec<Uuid>> {
    let people = load(conn, &[thread]).await?;
    Ok(people.thread.get(&thread).cloned().unwrap_or_default())
}

impl People {
    /// Who `thread`'s waits ask, given its pending `proposals` and `changes`.
    pub(super) fn asked(
        &self,
        thread: Uuid,
        proposals: &[Uuid],
        changes: &[outside_attention::OutsideChange],
    ) -> Asked {
        let everyone = self.thread.get(&thread).cloned().unwrap_or_default();
        let mut asked: Vec<Uuid> = proposals
            .iter()
            .flat_map(|file| match self.named.get(&(thread, *file)) {
                Some(named) if !named.is_empty() => named.clone(),
                _ => everyone.clone(),
            })
            .collect();
        asked.sort_unstable();
        asked.dedup();

        let mergers = self.mergers.get(&thread);
        let mut change_asked = Vec::new();
        for change in changes.iter().filter(|c| c.state == "pending") {
            let named: Vec<Uuid> = self
                .change_reviewers
                .get(&(thread, change.id.clone()))
                .into_iter()
                .flatten()
                .copied()
                .filter(|id| *id != change.requested_by)
                .collect();
            if !named.is_empty() {
                change_asked.extend(named);
                continue;
            }
            if let Some(mergers) = mergers.filter(|m| !m.is_empty()) {
                let teammates: Vec<Uuid> = mergers
                    .iter()
                    .copied()
                    .filter(|id| *id != change.requested_by)
                    .collect();
                if !teammates.is_empty() {
                    change_asked.extend(teammates);
                } else {
                    change_asked.extend(mergers.iter().copied());
                }
                continue;
            }
            let others: Vec<Uuid> = everyone
                .iter()
                .copied()
                .filter(|id| *id != change.requested_by)
                .collect();
            if !others.is_empty() {
                change_asked.extend(others);
            } else {
                change_asked.extend(everyone.iter().copied());
            }
        }
        change_asked.sort_unstable();
        change_asked.dedup();

        Asked {
            proposals: asked,
            changes: change_asked,
            thread: everyone,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(id: &str, by: Uuid) -> outside_attention::OutsideChange {
        outside_attention::OutsideChange {
            id: id.into(),
            state: "pending".into(),
            requested_by: by,
        }
    }

    #[test]
    fn a_proposal_asks_its_named_people_else_the_owner_and_participants() {
        let (thread, file, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (owner, member, decider) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut people = People {
            thread: HashMap::from([(thread, vec![owner, member])]),
            ..Default::default()
        };
        let none = people.asked(thread, &[file], &[]);
        assert_eq!(none.proposals.len(), 2);
        assert!(none.proposals.contains(&owner) && none.proposals.contains(&member));
        people.named.insert((thread, file), vec![decider]);
        assert_eq!(people.asked(thread, &[file], &[]).proposals, vec![decider]);
        // Another proposal naming nobody still asks the thread's people; the sets join.
        assert_eq!(people.asked(thread, &[file, other], &[]).proposals.len(), 3);
        // A thread with no people recorded asks nobody in particular.
        assert!(people.asked(Uuid::new_v4(), &[file], &[]).thread.is_empty());
    }

    #[test]
    fn a_pending_change_asks_named_reviewers_else_teammate_mergers_else_solo_owner() {
        let thread = Uuid::new_v4();
        let (author, teammate_a, teammate_b, reviewer) = (
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
            Uuid::new_v4(),
        );
        let change = pending("github:1268946705:174", author);

        // Multi-member project, no explicit reviewers: asks teammates with Merge Git, not author.
        let mut people = People {
            thread: HashMap::from([(thread, vec![author])]),
            mergers: HashMap::from([(thread, vec![author, teammate_a, teammate_b])]),
            ..Default::default()
        };
        let mut expected = vec![teammate_a, teammate_b];
        expected.sort_unstable();
        assert_eq!(
            people.asked(thread, &[], std::slice::from_ref(&change)).changes,
            expected
        );

        // Explicit named reviewer overrides project mergers and excludes author.
        people
            .change_reviewers
            .insert((thread, change.id.clone()), vec![author, reviewer]);
        assert_eq!(
            people.asked(thread, &[], std::slice::from_ref(&change)).changes,
            vec![reviewer]
        );

        // Solo-owner project (only author has Merge Git): keeps author so self-merge still asks them.
        let solo = People {
            thread: HashMap::from([(thread, vec![author])]),
            mergers: HashMap::from([(thread, vec![author])]),
            ..Default::default()
        };
        assert_eq!(
            solo.asked(thread, &[], std::slice::from_ref(&change)).changes,
            vec![author]
        );

        // Solo Merge Git holder with a non-merger participant on the thread still asks the sole merger.
        let solo_with_viewer = People {
            thread: HashMap::from([(thread, vec![author, teammate_a])]),
            mergers: HashMap::from([(thread, vec![author])]),
            ..Default::default()
        };
        assert_eq!(
            solo_with_viewer
                .asked(thread, &[], std::slice::from_ref(&change))
                .changes,
            vec![author]
        );
    }
}
