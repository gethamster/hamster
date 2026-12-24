//! What knowledge records were derived from, checked for all of them together.
//!
//! A record shows only to someone who may read every record behind it. Its caller often holds a
//! database connection, and sometimes the organization's row that every change of access waits
//! for. So the steps are loaded level by level, and the access of all of them is asked once,
//! instead of twice for each step.
use super::{ExecutionContext, knowledge};
use crate::{AppState, error::AppResult};
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashMap, HashSet};
use uuid::Uuid;

/// Steps from a record to the oldest one behind it. A longer chain, or a cycle, is refused, so
/// it cannot be used to evade a source's permission.
const DEPTH: usize = 16;
/// Steps of one record in all.
const STEPS: usize = 250;

/// Which steps lead on from a record.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Follow {
    /// The record it was made from. The one it replaced must be readable, no more.
    Sources,
    /// Also the history of the record it replaced.
    SourcesAndReplaced,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct Step {
    id: Uuid,
    version: i64,
    knowledge: bool,
    source_resource_id: Option<Uuid>,
    source_version: Option<i64>,
    supersedes_id: Option<Uuid>,
    deleted: bool,
    superseded: bool,
}

/// The steps behind some records of one organization.
pub(super) struct Ancestry(HashMap<Uuid, Step>);

impl Ancestry {
    pub(super) async fn load(
        conn: &mut PgConnection,
        org: Uuid,
        records: &[Uuid],
        follow: Follow,
    ) -> AppResult<Self> {
        let mut steps = HashMap::new();
        let mut level: BTreeSet<Uuid> = records.iter().copied().collect();
        // Past this many, one of the records has more than `STEPS` and is refused.
        let most = level.len().saturating_mul(STEPS);
        for _ in 0..DEPTH {
            if level.is_empty() || steps.len() > most {
                break;
            }
            let ids: Vec<Uuid> = level.into_iter().collect();
            let read: Vec<Step> = sqlx::query_as("SELECT r.id,r.version,k.resource_id IS NOT NULL AS knowledge,k.source_resource_id,k.source_version,k.supersedes_id,k.tombstoned_at IS NOT NULL AS deleted,EXISTS(SELECT 1 FROM intelligence_records n WHERE n.supersedes_id=r.id AND n.tombstoned_at IS NULL) AS superseded FROM resources r LEFT JOIN intelligence_records k ON k.resource_id=r.id WHERE r.id=ANY($1) AND r.org_id=$2")
                .bind(&ids)
                .bind(org)
                .fetch_all(&mut *conn)
                .await?;
            let behind: Vec<Uuid> = read
                .iter()
                .flat_map(|step| {
                    let replaced = step
                        .supersedes_id
                        .filter(|_| follow == Follow::SourcesAndReplaced);
                    [step.source_resource_id, replaced].into_iter().flatten()
                })
                .collect();
            steps.extend(read.into_iter().map(|step| (step.id, step)));
            level = behind
                .into_iter()
                .filter(|id| !steps.contains_key(id))
                .collect();
        }
        Ok(Self(steps))
    }

    /// Those of the steps that the actor and the whole audience may read.
    pub(super) async fn accessible(
        &self,
        state: &AppState,
        conn: &mut PgConnection,
        ctx: &ExecutionContext,
    ) -> AppResult<HashSet<Uuid>> {
        let ids: BTreeSet<Uuid> = self
            .0
            .values()
            .flat_map(|step| [Some(step.id), step.supersedes_id])
            .flatten()
            .collect();
        let ids: Vec<Uuid> = ids.into_iter().collect();
        knowledge::accessible_among(state, conn, ctx, &ids).await
    }

    /// Whether `record` is current knowledge whose every source is still the version it was
    /// made from. Loaded with [`Follow::Sources`] or more.
    pub(super) fn current(&self, record: Uuid, accessible: &HashSet<Uuid>) -> bool {
        let mut id = record;
        let mut expected = None;
        let mut seen = HashSet::new();
        for depth in 0..DEPTH {
            if !seen.insert(id) || !accessible.contains(&id) {
                return false;
            }
            let Some(step) = self.0.get(&id) else {
                return false;
            };
            if step
                .supersedes_id
                .is_some_and(|replaced| !accessible.contains(&replaced))
                || expected.is_some_and(|version| version != step.version)
                || step.deleted
                || step.superseded
                || (depth == 0 && !step.knowledge)
            {
                return false;
            }
            let Some(source) = step.source_resource_id else {
                return true;
            };
            if step.source_version.is_none() {
                return false;
            }
            (id, expected) = (source, step.source_version);
        }
        false
    }

    /// Whether `record`, which a conversation has already seen, may still be read: every step
    /// behind it against the actual actor and destination. A version advance makes a derived
    /// record stale, not invisible historical data. Loaded with [`Follow::SourcesAndReplaced`].
    pub(super) fn observed(&self, record: Uuid, accessible: &HashSet<Uuid>) -> bool {
        enum Visit {
            Enter(Uuid, usize, bool, Option<i64>),
            Exit(Uuid, bool, Option<i64>),
        }
        let mut pending = vec![Visit::Enter(record, 0, true, None)];
        let mut active = HashSet::new();
        let mut complete = HashSet::new();
        let mut visited = 0;
        while let Some(visit) = pending.pop() {
            let (id, depth, current, expected) = match visit {
                Visit::Exit(id, current, expected) => {
                    active.remove(&id);
                    complete.insert((id, current, expected));
                    continue;
                }
                Visit::Enter(id, depth, current, expected) => (id, depth, current, expected),
            };
            if complete.contains(&(id, current, expected)) {
                continue;
            }
            visited += 1;
            if depth >= DEPTH || visited > STEPS || !active.insert(id) || !accessible.contains(&id)
            {
                return false;
            }
            let Some(step) = self.0.get(&id) else {
                return false;
            };
            if expected.is_some_and(|version| version < 1 || version > step.version)
                || step.deleted
                || (current && step.superseded)
            {
                return false;
            }
            pending.push(Visit::Exit(id, current, expected));
            // What it replaced remains part of the privacy ceiling, not current knowledge.
            if let Some(replaced) = step.supersedes_id {
                pending.push(Visit::Enter(replaced, depth + 1, false, None));
            }
            if let Some(source) = step.source_resource_id {
                if step.source_version.is_none_or(|version| version < 1) {
                    return false;
                }
                pending.push(Visit::Enter(source, depth + 1, true, step.source_version));
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn step(n: u128) -> Step {
        Step {
            id: id(n),
            version: 1,
            knowledge: true,
            source_resource_id: None,
            source_version: None,
            supersedes_id: None,
            deleted: false,
            superseded: false,
        }
    }

    fn made_from(n: u128, source: u128) -> Step {
        Step {
            source_resource_id: Some(id(source)),
            source_version: Some(1),
            ..step(n)
        }
    }

    fn replaces(n: u128, old: u128) -> Step {
        Step {
            supersedes_id: Some(id(old)),
            ..step(n)
        }
    }

    fn old(step: Step) -> Step {
        Step {
            superseded: true,
            ..step
        }
    }

    fn ancestry(steps: impl IntoIterator<Item = Step>) -> Ancestry {
        Ancestry(steps.into_iter().map(|step| (step.id, step)).collect())
    }

    fn all(ancestry: &Ancestry) -> HashSet<Uuid> {
        ancestry.0.keys().copied().collect()
    }

    /// `current` and `observed` of record 1, when every step may be read.
    fn both(steps: impl IntoIterator<Item = Step>) -> (bool, bool) {
        let ancestry = ancestry(steps);
        let accessible = all(&ancestry);
        (
            ancestry.current(id(1), &accessible),
            ancestry.observed(id(1), &accessible),
        )
    }

    #[test]
    fn one_step_nobody_may_read_hides_the_record() {
        let ancestry = ancestry([
            Step {
                supersedes_id: Some(id(3)),
                ..made_from(1, 2)
            },
            made_from(2, 4),
            old(made_from(3, 5)),
            step(4),
            step(5),
        ]);
        let accessible = all(&ancestry);
        assert!(ancestry.current(id(1), &accessible));
        assert!(ancestry.observed(id(1), &accessible));
        for hidden in 1..=5 {
            let mut fewer = accessible.clone();
            fewer.remove(&id(hidden));
            assert!(!ancestry.observed(id(1), &fewer), "step {hidden}");
            // Current knowledge asks only for the replaced record itself, not its sources.
            assert_eq!(
                ancestry.current(id(1), &fewer),
                hidden == 5,
                "step {hidden}"
            );
        }
    }

    #[test]
    fn a_source_that_moved_on_is_stale_but_still_seen() {
        let moved = Step {
            version: 2,
            ..step(2)
        };
        assert_eq!(both([made_from(1, 2), moved]), (false, true));
        let never_seen = Step {
            source_version: Some(3),
            ..made_from(1, 2)
        };
        assert_eq!(both([never_seen, step(2)]), (false, false));
        let unversioned = Step {
            source_version: None,
            ..made_from(1, 2)
        };
        assert_eq!(both([unversioned, step(2)]), (false, false));
    }

    #[test]
    fn deleted_replaced_and_missing_records_are_refused() {
        let deleted = Step {
            deleted: true,
            ..step(2)
        };
        assert_eq!(both([made_from(1, 2), deleted]), (false, false));
        assert_eq!(both([made_from(1, 2), old(step(2))]), (false, false));
        assert_eq!(both([old(step(1))]), (false, false));
        assert_eq!(
            both([made_from(1, 2)]),
            (false, false),
            "in no organization"
        );
        assert_eq!(both([replaces(1, 2), old(step(2))]), (true, true));
        let plain = Step {
            knowledge: false,
            ..step(1)
        };
        assert_eq!(both([plain]), (false, true));
    }

    #[test]
    fn a_cycle_and_a_chain_of_more_than_sixteen_are_refused() {
        assert_eq!(both([made_from(1, 2), made_from(2, 1)]), (false, false));
        let chain = |length: u128| {
            (1..length)
                .map(|n| made_from(n, n + 1))
                .chain([step(length)])
        };
        assert_eq!(both(chain(16)), (true, true));
        assert_eq!(both(chain(17)), (false, false));
    }

    #[test]
    fn a_record_with_more_than_250_steps_is_refused() {
        // Each replaces one record and is made from another: twice as many on each level.
        let tree = |levels: u32| {
            let last = 2_u128.pow(levels);
            (1..last).map(move |n| {
                let record = if 2 * n >= last {
                    step(n)
                } else {
                    Step {
                        supersedes_id: Some(id(2 * n + 1)),
                        ..made_from(n, 2 * n)
                    }
                };
                Step {
                    superseded: n > 1 && n % 2 == 1,
                    ..record
                }
            })
        };
        assert!(both(tree(7)).1, "127 steps");
        assert!(!both(tree(8)).1, "255 steps");
    }
}
