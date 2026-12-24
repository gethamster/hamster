//! A thread's pause and the deletion of a finished thread's sandboxes run beside the owner's
//! loop. The provider can take minutes for either, and access lets a deletion through only
//! once every open call on that sandbox has ended. The loop is the only one the owner has: a
//! wait in it holds up the start and stop of every other thread.
use crate::sandbox_owner::*;
use step_timing::Steps;

/// How long the pass that begins one waits for it, so that a quick one ends on that pass.
const AT_ONCE: Duration = Duration::from_millis(100);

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
    /// The thread's earlier sandboxes that are gone, by ID.
    pub earlier: Vec<String>,
    pub result: Result<()>,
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

/// Deletes the thread's current sandbox and then its earlier ones, up to the first refusal.
async fn delete_all(placement: &dyn Placement, record: &Record) -> Deleted {
    let mut earlier = Vec::new();
    let result = async {
        if let (Some(sandbox), Some(authority)) = (&record.sandbox_id, &record.authority) {
            placement.delete(authority, &record.name, sandbox).await?;
        }
        for retained in &record.replaced {
            let Ok(previous) = serde_json::from_value::<Record>(retained.clone()) else {
                continue;
            };
            if let (Some(id), Some(authority)) = (&previous.sandbox_id, &previous.authority) {
                placement.delete(authority, &previous.name, id).await?;
                earlier.push(id.clone());
            }
        }
        anyhow::Ok(())
    }
    .await;
    Deleted { earlier, result }
}

impl Owner {
    /// Goes on with a thread whose pause or deletion is under way, whatever Studio wants of it
    /// by now: its sandbox is not started, checked or deleted meanwhile. None when nothing is
    /// under way, or a pause ended that Studio no longer waits for.
    pub(in crate::sandbox_owner) async fn settle_ending(
        &mut self,
        key: &str,
        env: &Value,
    ) -> Option<Result<()>> {
        let (deletion, over) = match self.ending.get(key)? {
            Ending::Deletion(task) => (true, task.is_finished()),
            Ending::Pause(task) => (false, task.is_finished()),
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

    /// The end of the deletion of every sandbox the thread's `record` names, which this begins
    /// unless it is under way.
    pub(super) async fn delete_sandboxes(
        &mut self,
        thread: &str,
        record: &Record,
    ) -> Result<Deleted> {
        let first = !self.ending.contains_key(thread);
        if first {
            let (placement, record) = (self.placement.clone(), record.clone());
            let task = tokio::spawn(async move { delete_all(placement.as_ref(), &record).await });
            self.ending
                .insert(thread.to_owned(), Ending::Deletion(task));
        }
        let Some(Ending::Deletion(task)) = self.ending.get_mut(thread) else {
            bail!("no deletion of this thread's sandboxes is under way");
        };
        let deleted = ended(task, first).await.ok_or_else(under_way)?;
        self.ending.remove(thread);
        deleted
    }
}
