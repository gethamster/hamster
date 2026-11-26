//! Who a reason for attention asks. A wait that needs a person reads "Needs you" only to the
//! people it asks, and "Waiting on <name>" to everyone else (accepted scope "Thread statuses that
//! say what's needed"; Max, 26 November 2026).
//!
//! A proposal asks its named deciders and the people asked to review it (the same set the
//! document's byline shows, `knowledge_files::waiting_on`); with none named it asks the thread's
//! owner and participants. Any other wait with no named person asks the owner and participants.
//! A thread with no people recorded asks nobody in particular, which reads "Needs you" to all.
use super::*;
use std::collections::HashMap;

/// The people one thread's waits ask, resolved from its pending proposals.
#[derive(Default, Clone)]
pub(super) struct Asked {
    /// Who the pending proposals ask, per proposal: its named people, else `thread`.
    pub(super) proposals: Vec<Uuid>,
    /// The thread's owner and participants.
    pub(super) thread: Vec<Uuid>,
}

/// Stored people of threads, from two statements for any number of threads.
pub(super) struct People {
    thread: HashMap<Uuid, Vec<Uuid>>,
    /// Per thread and proposed file: the members it names or asked to review it.
    named: HashMap<(Uuid, Uuid), Vec<Uuid>>,
}

pub(super) async fn load(conn: &mut sqlx::PgConnection, threads: &[Uuid]) -> AppResult<People> {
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
    for people in thread.values_mut().chain(named.values_mut()) {
        people.sort_unstable();
        people.dedup();
    }
    Ok(People { thread, named })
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
    /// Who `thread`'s waits ask, given its pending `proposals`.
    pub(super) fn asked(&self, thread: Uuid, proposals: &[Uuid]) -> Asked {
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
        Asked {
            proposals: asked,
            thread: everyone,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proposal_asks_its_named_people_else_the_owner_and_participants() {
        let (thread, file, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let (owner, member, decider) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut people = People {
            thread: HashMap::from([(thread, vec![owner, member])]),
            named: HashMap::new(),
        };
        let none = people.asked(thread, &[file]);
        assert_eq!(none.proposals.len(), 2);
        assert!(none.proposals.contains(&owner) && none.proposals.contains(&member));
        people.named.insert((thread, file), vec![decider]);
        assert_eq!(people.asked(thread, &[file]).proposals, vec![decider]);
        // Another proposal naming nobody still asks the thread's people; the sets join.
        assert_eq!(people.asked(thread, &[file, other]).proposals.len(), 3);
        // A thread with no people recorded asks nobody in particular.
        assert!(people.asked(Uuid::new_v4(), &[file]).thread.is_empty());
    }
}
