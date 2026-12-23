//! Detaches from the sandboxes an environment replaced the managed providers it no longer
//! wants. OpenShell does not delete a provider while any sandbox still has it attached, so
//! a revoke in Studio waits for this.
//!
//! An environment can keep hundreds of old records (815 on hosted, 23 December 2026), most
//! of whose sandboxes are gone, and access admits 600 calls a minute. So the records are
//! worked through in the background, in small paced batches for one environment at a time,
//! and every answer is kept: a sandbox that is gone is never looked up again, also by the
//! next owner process, and a released one only when the wanted providers change. Nothing
//! waits for it: not the current sandbox's own providers, whose order (attach, publish,
//! acknowledge) is `providers::Refresh`, and no start, stop or check.
use super::{Owner, Record, backoff::Backoff, placement::Authority, placement::Placement};
use anyhow::Result;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant as Clock};
use tokio::{task::JoinHandle, time::Instant};

/// The most sandboxes in one batch. Its answers are saved when it ends, so a stopped owner
/// repeats at most this many lookups.
const BATCH: usize = 50;
/// The pause before each sandbox: at most 300 lookups a minute, half of what access admits
/// for the whole installation.
const PACE: Duration = Duration::from_millis(200);
/// The wait after access refused a call because the minute's calls are spent. The refusal
/// names no time; its window ends within a minute, and a refused call spends nothing.
const SPENT_PAUSE: Duration = Duration::from_secs(10);
/// The longest wait before a sandbox whose release failed is tried again.
const RETRY_CAP: Duration = Duration::from_secs(300);
/// Where a replaced record notes when the provider answered that its sandbox is gone, in
/// Unix seconds. A sandbox identity never comes back.
const GONE: &str = "sandboxGoneAt";

/// Whether the provider answered that this replaced record's sandbox is gone.
pub(super) fn gone(value: &Value) -> bool {
    value[GONE].is_u64()
}

/// The providers an environment still wants.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Keep {
    providers: Vec<String>,
    installation: Option<String>,
}

struct Target {
    name: String,
    id: String,
    authority: Authority,
}

enum Answer {
    /// The provider no longer has this sandbox.
    Gone,
    Released,
    Failed(anyhow::Error),
}

/// What a batch learned, by sandbox identity, and whether access stopped it early.
#[derive(Default)]
struct Answers {
    by_sandbox: Vec<(String, Answer)>,
    spent: bool,
}

struct Batch {
    key: String,
    keep: Keep,
    task: JoinHandle<Answers>,
}

pub(super) struct ReplacedReleases {
    /// Environments with replaced sandboxes to go through, and what each still wants.
    wanted: HashMap<String, Keep>,
    /// Existing sandboxes released by this process, and for which wanted providers.
    released: HashMap<String, Keep>,
    /// Paces the sandboxes whose release failed, by identity.
    failing: Backoff,
    batch: Option<Batch>,
    /// No batch starts before this.
    resume: Option<Instant>,
}

impl Default for ReplacedReleases {
    fn default() -> Self {
        Self {
            wanted: HashMap::new(),
            released: HashMap::new(),
            failing: Backoff::capped(RETRY_CAP),
            batch: None,
            resume: None,
        }
    }
}

impl ReplacedReleases {
    /// The sandboxes of `record` that may still hold a provider outside `keep`.
    fn open(&self, record: &Record, keep: &Keep) -> Vec<Target> {
        record
            .replaced
            .iter()
            .filter(|value| {
                value[GONE].is_null()
                    && value["sandboxId"]
                        .as_str()
                        .is_some_and(|id| self.released.get(id) != Some(keep))
            })
            .filter_map(|value| {
                let old: Record = serde_json::from_value(value.clone()).ok()?;
                Some(Target {
                    name: old.name,
                    id: old.sandbox_id?,
                    authority: old.authority?,
                })
            })
            .collect()
    }

    pub(super) fn abort(&self) {
        if let Some(batch) = &self.batch {
            batch.task.abort();
        }
    }

    /// Ends the wait before a failed sandbox is tried again, as if it had passed.
    #[cfg(test)]
    pub(super) fn elapse(&mut self, id: &str) {
        self.failing.elapse(id);
    }

    #[cfg(test)]
    pub(super) fn idle(&self) -> bool {
        self.batch.is_none() && self.wanted.is_empty()
    }
}

async fn release(targets: Vec<Target>, keep: Keep, placement: Arc<dyn Placement>) -> Answers {
    let mut answers = Answers::default();
    for target in targets {
        tokio::time::sleep(PACE).await;
        let answer = match release_one(placement.as_ref(), &target, &keep).await {
            Ok(answer) => answer,
            // Not an answer about this sandbox: it is the next batch's first.
            Err(error) if crate::openshell::rpc::rate_limited(&error) => {
                answers.spent = true;
                break;
            }
            Err(error) => Answer::Failed(error),
        };
        answers.by_sandbox.push((target.id, answer));
    }
    answers
}

async fn release_one(placement: &dyn Placement, target: &Target, keep: &Keep) -> Result<Answer> {
    let Target {
        name,
        id,
        authority,
    } = target;
    // Do not detach credentials from a different sandbox that reuses the name.
    match placement.sandbox(authority, name).await? {
        Some(current) if current.id == *id => {}
        _ => return Ok(Answer::Gone),
    }
    placement
        .release_absent_providers(
            authority,
            name,
            id,
            &keep.providers,
            keep.installation.as_deref(),
        )
        .await?;
    Ok(Answer::Released)
}

impl Owner {
    /// Asks for `keep` to be the only managed providers left on the sandboxes `key`
    /// replaced. The work happens in [`Self::advance_replaced_releases`].
    pub(super) fn release_replaced(&mut self, key: &str, mut keep: Vec<String>) {
        if self
            .store
            .records
            .get(key)
            .is_none_or(|record| record.replaced.is_empty())
        {
            return;
        }
        keep.sort();
        let installation = self.config.model_provider.clone();
        self.replaced_releases.wanted.insert(
            key.to_owned(),
            Keep {
                providers: keep,
                installation,
            },
        );
    }

    /// Saves what the last batch learned and starts the next one. Never waits.
    pub(super) async fn advance_replaced_releases(&mut self) {
        if self
            .replaced_releases
            .batch
            .as_ref()
            .is_some_and(|batch| !batch.task.is_finished())
        {
            return;
        }
        if let Some(Batch { key, keep, task }) = self.replaced_releases.batch.take() {
            match task.await {
                Ok(answers) => self.keep_answers(&key, &keep, answers),
                Err(error) => {
                    self.replaced_releases.resume = Some(Instant::now() + SPENT_PAUSE);
                    self.store
                        .record(json!({"event": "replaced_release_pending",
                        "subject": key, "error": error.to_string()}));
                }
            }
        }
        if self
            .replaced_releases
            .resume
            .is_some_and(|resume| Instant::now() < resume)
        {
            return;
        }
        self.start_batch();
    }

    fn keep_answers(&mut self, key: &str, keep: &Keep, answers: Answers) {
        let releases = &mut self.replaced_releases;
        releases.resume = answers.spent.then(|| Instant::now() + SPENT_PAUSE);
        let (mut gone, mut failed, mut first_error) = (Vec::new(), 0, None);
        let mut released = 0;
        for (id, answer) in answers.by_sandbox {
            match answer {
                Answer::Gone => {
                    releases.failing.succeeded(&id);
                    releases.released.remove(&id);
                    gone.push(id);
                }
                Answer::Released => {
                    released += 1;
                    releases.failing.succeeded(&id);
                    releases.released.insert(id, keep.clone());
                }
                Answer::Failed(error) => {
                    failed += 1;
                    releases.failing.failed(&id, Clock::now());
                    first_error.get_or_insert_with(|| format!("{id}: {error:#}"));
                }
            }
        }
        let mut event = json!({"event": "replaced_released", "subject": key,
            "released": released, "gone": gone.len(), "failed": failed,
            "callsSpent": answers.spent, "error": first_error});
        // A save that fails is repeated with the next one: the answers stay in memory.
        if let Err(error) = self.mark_gone(key, &gone) {
            event["saveError"] = json!(format!("{error:#}"));
        }
        self.store.record(event);
    }

    /// Notes on the records `key` replaced that these sandboxes are gone.
    pub(super) fn mark_gone(&mut self, key: &str, ids: &[String]) -> Result<()> {
        let named = |value: &Value| {
            let id = value["sandboxId"].as_str();
            !gone(value) && id.is_some_and(|id| ids.iter().any(|gone| gone == id))
        };
        let record = self.store.records.get(key);
        if !record.is_some_and(|record| record.replaced.iter().any(named)) {
            return Ok(());
        }
        let at = super::workspace::image::now();
        self.store.update(key, |mut record| {
            for value in record.replaced.iter_mut().filter(|value| named(value)) {
                value[GONE] = Value::from(at);
            }
            record
        })
    }

    /// Starts a batch for the environment with the fewest sandboxes left, so that a long
    /// list does not hold up a short one.
    fn start_batch(&mut self) {
        let now = Clock::now();
        let releases = &mut self.replaced_releases;
        let mut next: Option<(String, Vec<Target>)> = None;
        for (key, keep) in releases.wanted.clone() {
            let open = match self.store.records.get(&key) {
                Some(record) => releases.open(record, &keep),
                None => Vec::new(),
            };
            if open.is_empty() {
                releases.wanted.remove(&key);
                continue;
            }
            let due: Vec<Target> = open
                .into_iter()
                .filter(|target| releases.failing.ready(&target.id, now))
                .collect();
            if !due.is_empty()
                && next
                    .as_ref()
                    .is_none_or(|(_, least)| due.len() < least.len())
            {
                next = Some((key, due));
            }
        }
        let Some((key, mut targets)) = next else {
            return;
        };
        targets.truncate(BATCH);
        let keep = releases.wanted[&key].clone();
        releases.batch = Some(Batch {
            key,
            keep: keep.clone(),
            task: tokio::spawn(release(targets, keep, self.placement.clone())),
        });
    }
}
