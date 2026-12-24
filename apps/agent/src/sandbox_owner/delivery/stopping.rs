//! A thread's pause and the deletion of a finished thread's sandboxes run beside the owner's
//! loop. The provider can take minutes for either, and access lets a deletion through only
//! once every open call on that sandbox has ended. The loop is the only one the owner has: a
//! wait in it holds up the start and stop of every other thread.
use crate::sandbox_owner::*;
use step_timing::Steps;
use tokio::sync::Semaphore;

/// How long the pass that begins one waits for it, so that a quick one ends on that pass.
const AT_ONCE: Duration = Duration::from_millis(100);

/// How many sandboxes of finished threads are deleted at the same time. Access admits 600 of
/// the owner's calls a minute (`OWNER_LIFECYCLE_LIMIT`) and a deletion makes two, a lookup and
/// the delete. Four that each take a second make 480 a minute, which leaves 120 for everything
/// else the owner does. A deletion also holds one of the 128 calls access has open at a time,
/// for as long as it takes.
pub(in crate::sandbox_owner) const DELETIONS_AT_ONCE: usize = 4;

/// What the provider still does for a thread. Dropping it ends the owner's wait.
pub(in crate::sandbox_owner) enum Ending {
    Pause(JoinHandle<Paused>),
    Deletion(JoinHandle<Deleted>),
}

pub(in crate::sandbox_owner) struct Paused {
    pub steps: Steps,
    pub result: Result<placement::Sandbox>,
}

pub(in crate::sandbox_owner) struct Deleted {
    current: Current,
    /// The thread's earlier sandboxes that are gone, by ID.
    earlier: Vec<String>,
    result: Result<()>,
}

/// What became of the thread's current sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Current {
    Gone,
    /// The provider refused to delete it: it is still there with its files.
    Kept,
    /// It may be going. `answered` when the provider takes this request no more.
    Unsettled {
        answered: bool,
    },
}

impl Current {
    fn after(error: &anyhow::Error) -> Self {
        let answer = cleanup::refusal(error);
        // An earlier try of the same request may still carry it out.
        let unsettled = promotion::admitted_without_outcome(error)
            || matches!(answer, None | Some(tonic::Code::NotFound));
        if unsettled {
            Self::Unsettled {
                answered: answer.is_some(),
            }
        } else {
            Self::Kept
        }
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        match self {
            Self::Pause(task) => task.abort(),
            Self::Deletion(task) => task.abort(),
        }
    }
}

fn under_way() -> anyhow::Error {
    // The loop looks at such a thread on every pass (`Owner::ending`), whatever this says.
    backoff::Waiting {
        delay: Duration::from_secs(1),
        state: "the pause or deletion of a thread's sandbox is still under way",
    }
    .into()
}

/// What the task found, or None while it goes on.
async fn ended<T>(task: &mut JoinHandle<T>, first: bool) -> Option<Result<T>> {
    if !first && !task.is_finished() {
        return None;
    }
    let ended = tokio::time::timeout(AT_ONCE, task).await.ok()?;
    Some(ended.context("the task that ends a thread's sandbox failed"))
}

/// Deletes the thread's current sandbox, under the request its journal names, and then its
/// earlier ones, up to the first failure. Each waits for one of `turns`.
async fn delete_all(placement: &dyn Placement, record: &Record, turns: &Semaphore) -> Deleted {
    let current = record.pending_deletion.as_ref().filter(|a| a.retires);
    if let (Some(attempt), Some(authority)) = (current, &record.authority) {
        let _turn = turns.acquire().await;
        let deleted = placement
            .delete_with_request(
                authority,
                &attempt.name,
                &attempt.sandbox_id,
                &attempt.request_id,
            )
            .await;
        if let Err(error) = deleted {
            return Deleted {
                current: Current::after(&error),
                earlier: Vec::new(),
                result: Err(error),
            };
        }
    }
    let mut earlier = Vec::new();
    let result = async {
        for retained in &record.replaced {
            let Ok(previous) = serde_json::from_value::<Record>(retained.clone()) else {
                continue;
            };
            if let (Some(id), Some(authority)) = (&previous.sandbox_id, &previous.authority) {
                let _turn = turns.acquire().await;
                placement.delete(authority, &previous.name, id).await?;
                earlier.push(id.clone());
            }
        }
        anyhow::Ok(())
    }
    .await;
    Deleted {
        current: Current::Gone,
        earlier,
        result,
    }
}

impl Record {
    /// The deletion of the thread's current sandbox began because the thread ended.
    pub(super) fn retires(&self) -> bool {
        self.pending_deletion
            .as_ref()
            .is_some_and(|attempt| attempt.retires)
    }

    /// Whether the deletion it has written down, if any, is of its current sandbox.
    fn deletes_current(&self) -> bool {
        self.pending_deletion.as_ref().is_none_or(|attempt| {
            attempt.name == self.name
                && self.sandbox_id.as_deref() == Some(attempt.sandbox_id.as_str())
        })
    }

    /// The record with the deletion of its current sandbox written down. One that has no
    /// answer yet goes on under its own request.
    fn retiring(mut self) -> Self {
        let Some(sandbox) = self.sandbox_id.clone() else {
            return self;
        };
        let begun = self
            .pending_deletion
            .take()
            .filter(|attempt| !attempt.acknowledged);
        let request_id = begun.map_or_else(|| uuid::Uuid::new_v4().to_string(), |b| b.request_id);
        self.pending_deletion = Some(state::PendingDeletion {
            name: self.name.clone(),
            sandbox_id: sandbox,
            request_id,
            acknowledged: false,
            retires: true,
        });
        self
    }

    /// The record after a deletion that did not reach the end. `wanted`: Studio wants the
    /// thread to run by now.
    fn after_failed(mut self, deleted: &Deleted, wanted: bool) -> Self {
        // The next try goes on from here: with more of them than the calls access admits a
        // minute, starting over would never finish.
        self.replaced.retain(|old| {
            !old["sandboxId"]
                .as_str()
                .is_some_and(|id| deleted.earlier.iter().any(|gone| gone == id))
        });
        self.pending_deletion = match deleted.current {
            // The provider says what is there, and Studio what to do with it.
            Current::Kept => None,
            // An earlier sandbox that stays holds up no new start.
            Current::Gone if wanted => None,
            Current::Gone => self.pending_deletion,
            Current::Unsettled { answered } => {
                self.pending_deletion.map(|attempt| state::PendingDeletion {
                    acknowledged: answered,
                    ..attempt
                })
            }
        };
        self
    }
}

impl Owner {
    /// Goes on with a thread whose pause or deletion is under way, whatever Studio wants of it
    /// by now: its sandbox is not started, checked or deleted meanwhile. So does a deletion
    /// that an earlier try or an earlier owner process began. None when nothing is under way,
    /// or a pause ended that Studio no longer waits for.
    pub(in crate::sandbox_owner) async fn settle_ending(
        &mut self,
        key: &str,
        env: &Value,
    ) -> Option<Result<()>> {
        let (deletion, over) = match self.ending.get(key) {
            Some(Ending::Deletion(task)) => (true, task.is_finished()),
            Some(Ending::Pause(task)) => (false, task.is_finished()),
            None if self.store.records.get(key)?.retires() => (true, true),
            None => return None,
        };
        if !over {
            return Some(Err(under_way()));
        }
        if deletion {
            return Some(self.retire_thread(env).await);
        }
        let pausing = matches!(env["phase"].as_str(), Some("quiesced" | "suspending"));
        if env["want"] == "stop" && pausing {
            return Some(self.stop_thread(env).await);
        }
        self.ending.remove(key);
        None
    }

    /// The end of the thread's pause. `begin` holds the steps timed so far on the pass that
    /// begins it.
    pub(super) async fn pause(
        &mut self,
        thread: &str,
        record: &Record,
        sandbox: &str,
        begin: Option<Steps>,
    ) -> Result<Paused> {
        let first = begin.is_some();
        if let Some(mut steps) = begin {
            let placement = self.placement.clone();
            let authority = self.authority(thread)?;
            let (name, sandbox) = (record.name.clone(), sandbox.to_owned());
            let task = tokio::spawn(async move {
                let result = placement.stop(&authority, &name, &sandbox).await;
                steps.mark("placement_stop");
                Paused { steps, result }
            });
            self.ending.insert(thread.to_owned(), Ending::Pause(task));
        }
        let Some(Ending::Pause(task)) = self.ending.get_mut(thread) else {
            bail!("no pause of this thread is under way");
        };
        let paused = ended(task, first).await.ok_or_else(under_way)?;
        self.ending.remove(thread);
        paused
    }

    /// Deletes every sandbox the thread's record names: begins it, unless it is under way, and
    /// fails until it has ended. It is written down before it begins, so no owner process
    /// starts a sandbox that access is deleting. `wanted`: Studio wants the thread to run by
    /// now.
    pub(super) async fn delete_sandboxes(&mut self, thread: &str, wanted: bool) -> Result<()> {
        let first = !self.ending.contains_key(thread);
        if first {
            // Another sandbox's entry is all that names it: replaced, nobody would delete it.
            // `reconcile_prior_cleanup` clears it once that sandbox is gone.
            anyhow::ensure!(
                self.store.get(thread)?.deletes_current(),
                "another cleanup remains pending"
            );
            self.store.update(thread, Record::retiring)?;
            let (placement, turns) = (self.placement.clone(), self.deletion_turns.clone());
            let record = self.store.get(thread)?.clone();
            let task =
                tokio::spawn(async move { delete_all(placement.as_ref(), &record, &turns).await });
            self.ending
                .insert(thread.to_owned(), Ending::Deletion(task));
        }
        let Some(Ending::Deletion(task)) = self.ending.get_mut(thread) else {
            bail!("no deletion of this thread's sandboxes is under way");
        };
        let ended = ended(task, first).await.ok_or_else(under_way)?;
        self.ending.remove(thread);
        let deleted = ended?;
        if deleted.result.is_err() {
            self.store
                .update(thread, |record| record.after_failed(&deleted, wanted))?;
        }
        deleted.result
    }
}
