//! Journaled cleanup of a known allocation before its name can advance.
use super::{Owner, Record, kept_disks::Disk, placement::Authority, state::PendingDeletion};
use anyhow::{Context, Result, ensure};
use sha2::Digest;
use std::time::Duration;
use tokio::task::JoinHandle;

/// How often the owner looks at a deletion the provider is still carrying out: one
/// lookup each time. A Podman sandbox that ignores SIGTERM takes 45 to 90 seconds.
const DELETION_POLL: Duration = Duration::from_secs(10);

/// The code of an explicit RPC rejection: only that is an acknowledged failure of a deletion.
/// Connection, TLS, timeout and unavailable errors have none and keep the same mutation
/// identity.
pub(super) fn refusal(error: &anyhow::Error) -> Option<tonic::Code> {
    let code = error.downcast_ref::<tonic::Status>()?.code();
    matches!(
        code,
        tonic::Code::FailedPrecondition
            | tonic::Code::InvalidArgument
            | tonic::Code::PermissionDenied
            | tonic::Code::Unauthenticated
            | tonic::Code::NotFound
            | tonic::Code::AlreadyExists
            | tonic::Code::Unimplemented
            | tonic::Code::OutOfRange
    )
    .then_some(code)
}

pub(super) struct Pending {
    attempt: PendingDeletion,
    pub task: JoinHandle<Result<()>>,
}

pub(super) struct RetainedStops {
    sandbox_id: String,
    check_key: String,
    owner_key: String,
    /// The predecessor's retention is over: the task deletes it when nothing is lost
    /// with it (`spare`).
    over: bool,
    spare: bool,
    pub task: JoinHandle<Result<Found>>,
}

/// What a cleanup task found of a replaced workspace's sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Found {
    /// It is there, stopped or deleted as asked.
    Present,
    /// The provider has no such sandbox. That says nothing about its disk, which a
    /// cluster can keep after the sandbox.
    Missing,
    /// It is there, but the volume behind its disk no longer exists.
    NoDisk,
}

/// The provider did not say whether it has the sandbox.
#[derive(Debug)]
struct NotLookedUp;

impl std::fmt::Display for NotLookedUp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the replaced sandbox could not be looked up")
    }
}

impl std::error::Error for NotLookedUp {}

/// How long a replaced workspace sandbox keeps its disk, stopped, before the owner
/// deletes it. Only a disk whose files a successor holds (`COPIED`), or on which no agent
/// ever started (`never_started`, deleted without waiting), is ever deleted: any other
/// may be the only copy of the workspace's files, so when this long has passed the
/// owner reports it once and keeps it for a person to decide (`kept_disks.rs`).
pub(super) const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Where a replaced record notes when the owner first saw it replaced, in Unix seconds.
const REPLACED_AT: &str = "replacedAt";
/// Where a replaced record notes that the owner keeps it because Studio still records it as
/// the workspace's sandbox (an archived project's last serving one, or one a successor has
/// not yet replaced in Studio). Its retention starts only once Studio stops recording it.
const KEPT_RECORDED: &str = "keptRecorded";

/// Where a replaced record notes that its successor holds a committed copy of its
/// files. Only such a record may be deleted as soon as its successor serves.
const COPIED: &str = "copied";
/// What the owner knows of a replaced sandbox the provider no longer has.
pub(super) const SANDBOX_MISSING: &str = "sandbox missing, disk not checked";

/// Marks a replaced record whose files its successor holds.
pub(super) fn mark_copied(value: &mut serde_json::Value) {
    if let Some(fields) = value.as_object_mut() {
        fields.insert(COPIED.into(), true.into());
    }
}

/// Whether a replaced record's successor holds a committed copy of its files.
pub(super) fn copied(value: &serde_json::Value) -> bool {
    value[COPIED] == true
}

/// Whether a replaced record has been kept for [`RETENTION`]. One with no time yet is not.
fn retained(value: &serde_json::Value, now: u64) -> bool {
    value[REPLACED_AT]
        .as_u64()
        .is_some_and(|at| now.saturating_sub(at) >= RETENTION.as_secs())
}

// A stopped predecessor is revalidated through the paced background sweep.
const RETAINED_RECHECK: Duration = Duration::from_secs(10 * 60);
// At most twelve historical allocations a minute; an already stopped allocation
// needs one lookup, while a stop normally needs four calls including verification.
const RETAINED_INTERVAL: Duration = Duration::from_secs(5);

struct RetainedTarget {
    name: String,
    id: String,
    authority: Authority,
    check_key: String,
    current: bool,
    over: bool,
    spare: bool,
}

/// Whether `value` is the replaced sandbox of `record` that `check_key` names.
pub(super) fn is(record: &Record, value: &serde_json::Value, check_key: &str) -> bool {
    RetainedTarget::from_record(record, value)
        .ok()
        .flatten()
        .is_some_and(|target| target.check_key == check_key)
}

/// Whether no agent ever started in this replaced sandbox, so that it holds nobody's
/// files. In doubt it is not: a boot that began leaves its generation or its agent.
fn never_started(old: &Record) -> bool {
    old.never_started && old.agent_digest.is_none() && old.generation.is_none()
}

/// Whether `value` is a replaced sandbox of `record` that is gone although no successor
/// holds its files.
pub(super) fn left_without_sandbox(record: &Record, value: &serde_json::Value) -> bool {
    super::replaced_releases::gone(value)
        && !copied(value)
        && serde_json::from_value(value.clone()).is_ok_and(|old| !never_started(&old))
        && value[KEPT_RECORDED].is_null()
        && value["name"].as_str() != Some(&record.name)
        && value["sandboxId"].as_str() != record.sandbox_id.as_deref()
}

impl RetainedTarget {
    fn from_record(current: &Record, value: &serde_json::Value) -> Result<Option<Self>> {
        let old: Record = serde_json::from_value(value.clone())?;
        let empty = never_started(&old);
        let Some(id) = old.sandbox_id else {
            return Ok(None);
        };
        let protected =
            old.name == current.name || current.sandbox_id.as_deref() == Some(id.as_str());
        let authority = old
            .authority
            .or_else(|| current.authority.clone())
            .context("retained workspace authority missing")?;
        let bytes = serde_json::to_vec(&(&old.name, &id, &authority))?;
        // One Studio still records has no time yet (`stamp_replaced`), empty or not.
        let over = retained(value, super::workspace::image::now())
            || (empty && value[REPLACED_AT].is_u64());
        Ok(Some(Self {
            name: old.name,
            id,
            authority,
            check_key: format!("retained:{:x}", sha2::Sha256::digest(bytes)),
            current: protected,
            over: !protected && over,
            spare: empty || copied(value),
        }))
    }

    async fn stop(
        self,
        placement: std::sync::Arc<dyn super::placement::Placement>,
    ) -> Result<Found> {
        let Some(found) = placement
            .sandbox(&self.authority, &self.name)
            .await
            .context(NotLookedUp)?
            .filter(|found| found.id == self.id)
        else {
            return Ok(Found::Missing);
        };
        ensure!(
            !self.current,
            "retained predecessor is still the current workspace"
        );
        if self.over && self.spare {
            placement
                .delete(&self.authority, &self.name, &self.id)
                .await?;
            return Ok(Found::Present);
        }
        // A sandbox whose disk is gone is never placed, so it holds no compute. The
        // provider refuses to stop it while it waits; its start deadline ends that.
        let no_disk = found.trouble == Some(super::placement::Trouble::DiskLost);
        let unplaced = no_disk
            && matches!(
                found.phase,
                super::placement::Phase::Provisioning | super::placement::Phase::Starting
            );
        if found.phase != super::placement::Phase::Stopped && !unplaced {
            let stopped = placement
                .stop(&self.authority, &self.name, &self.id)
                .await?;
            ensure!(
                stopped.id == self.id && stopped.phase == super::placement::Phase::Stopped,
                "retained workspace stop is not confirmed"
            );
        }
        Ok(if no_disk {
            Found::NoDisk
        } else {
            Found::Present
        })
    }
}

/// Deletes the exact sandbox if the provider still has it.
pub(super) async fn delete_found(
    placement: &dyn super::placement::Placement,
    authority: &Authority,
    name: &str,
    id: &str,
) -> Result<Found> {
    let found = placement.sandbox(authority, name).await?;
    if found.is_none_or(|found| found.id != id) {
        return Ok(Found::Missing);
    }
    placement.delete(authority, name, id).await?;
    Ok(Found::Present)
}

/// Select the next physical allocation without changing the logical generation.
pub(super) fn next_name(name: &str, minimum: i64) -> Result<String> {
    let (base, prior) = match name.rsplit_once('-') {
        Some((base, number)) if base.contains('-') => (
            base,
            number.parse::<i64>().context("invalid allocation suffix")?,
        ),
        _ => (name, 0),
    };
    let number = prior
        .checked_add(1)
        .context("allocation suffix exhausted")?
        .max(minimum);
    let next = format!("{base}-{number}");
    if !super::placement::valid_name(&next) {
        return Err(super::backoff::Exhausted(format!(
            "allocation name exceeds provider bounds: {name} has no next name"
        ))
        .into());
    }
    Ok(next)
}

/// The next target name of a move. A move with its own request identity
/// (`Promotion::identity`) never runs out of names: past the provider's bound it wraps
/// back to the lowest number, skipping the names in `taken` (the source and the
/// workspaces it replaced). Its create identity includes the move's own part, so a
/// wrapped name replays no earlier move's request. A move without one keeps
/// [`next_name`] (hosted p2923bad ran out at `-999`, 30 Nov 2026).
pub(super) fn next_target_name(
    name: &str,
    minimum: i64,
    wraps: bool,
    taken: &[&str],
) -> Result<String> {
    let mut next = match next_name(name, minimum) {
        Ok(next) => next,
        Err(error) if !wraps => return Err(error),
        // The generation can be past the bound by itself: count on from this name.
        Err(_) => next_name(name, 0).or_else(|_| next_name(&wrapped_base(name, 0), 0))?,
    };
    // At most one name per taken one is skipped, and the wrap happens at most once.
    for _ in 0..=taken.len() + 1 {
        if !taken.contains(&next.as_str()) {
            return Ok(next);
        }
        next = next_name(&next, 0).or_else(|_| next_name(&wrapped_base(&next, 0), 0))?;
    }
    Err(super::backoff::Exhausted(format!("no free sandbox name after {name}")).into())
}

/// `name` with its number set to `number`, so that `next_name` gives `number + 1`.
fn wrapped_base(name: &str, number: i64) -> String {
    match name.rsplit_once('-') {
        Some((base, suffix)) if base.contains('-') && suffix.parse::<i64>().is_ok() => {
            format!("{base}-{number}")
        }
        _ => format!("{name}-{number}"),
    }
}

impl Owner {
    /// Stop the immediate predecessor before allocating its successor. Historical
    /// predecessors are reclaimed separately and cannot delay this transition.
    pub(super) async fn stop_replaced_workspace_compute(&mut self, key: &str) -> Result<bool> {
        self.settle_retained_cleanup().await;
        if self
            .store
            .records
            .get(key)
            .is_none_or(|record| record.replaced.is_empty())
        {
            if let Some(pending) = self.replaced_stops.remove(key) {
                pending.task.abort();
            }
            return Ok(true);
        }
        let record = self.store.get(key)?;
        let value = record.replaced.last().expect("retained predecessor exists");
        let Some(target) = RetainedTarget::from_record(record, value)? else {
            return Ok(true);
        };
        let expected = target.check_key.clone();
        if !target.current && self.retained_checked(&target.check_key) {
            return Ok(true);
        }
        if self
            .retained_cleanup
            .as_ref()
            .is_some_and(|pending| pending.check_key == target.check_key)
        {
            return Ok(false);
        }
        if !self.replaced_stops.contains_key(key) {
            let check_key = target.check_key.clone();
            let placement = self.placement.clone();
            self.replaced_stops.insert(
                key.to_owned(),
                RetainedStops {
                    sandbox_id: target.id.clone(),
                    check_key,
                    owner_key: key.to_owned(),
                    over: false,
                    spare: false,
                    task: tokio::spawn(
                        RetainedTarget {
                            over: false,
                            ..target
                        }
                        .stop(placement),
                    ),
                },
            );
        }
        let pending = self
            .replaced_stops
            .get_mut(key)
            .context("retained stop missing")?;
        let result = match tokio::time::timeout(Duration::from_millis(100), &mut pending.task).await
        {
            Ok(result) => result,
            Err(_) => return Ok(false),
        };
        let pending = self
            .replaced_stops
            .remove(key)
            .context("retained stop missing")?;
        let found = result.context("retained stop task failed")??;
        self.capacity
            .observed(&pending.sandbox_id, found == Found::Present);
        self.retained_checks.insert(
            pending.check_key.clone(),
            std::time::Instant::now() + RETAINED_RECHECK,
        );
        Ok(pending.check_key == expected)
    }

    /// Removes a predecessor that was deleted, or that the provider no longer has, from
    /// its record, and journals which of the two it was.
    fn forget_retained(&mut self, owner_key: &str, check_key: &str, found: Found) {
        let Some(record) = self.store.records.get(owner_key) else {
            return;
        };
        let (deleted, keep): (Vec<serde_json::Value>, Vec<serde_json::Value>) = record
            .replaced
            .iter()
            .cloned()
            .partition(|value| is(record, value, check_key));
        let saved = self.store.update(owner_key, |record| Record {
            replaced: keep,
            ..record
        });
        let deleted = deleted.first().cloned().unwrap_or_default();
        if let Err(error) = saved {
            self.store
                .record(serde_json::json!({"event":"retained_cleanup_pending",
                "error":format!("{error:#}")}));
            return;
        }
        let (event, detail) = match found {
            Found::Present | Found::NoDisk => ("retained_workspace_deleted", None),
            Found::Missing => ("retained_workspace_missing", Some(SANDBOX_MISSING)),
        };
        self.store
            .record(serde_json::json!({"event":event, "detail":detail,
            "copied":copied(&deleted), "agentNeverStarted":deleted["neverStarted"] == true,
            "subject":owner_key, "name":deleted["name"], "sandboxId":deleted["sandboxId"],
            "replacedAt":deleted[REPLACED_AT]}));
    }

    /// Notes when the owner first saw each replaced record, which starts its retention. The
    /// sandbox Studio records for the workspace (`recorded`) is kept instead: it gets no
    /// time, and a time it already had is cleared, so its retention starts only once Studio
    /// records another sandbox.
    fn stamp_replaced(&mut self, key: &str, recorded: Option<&str>, stopped: bool) {
        // A changed record ends an attempt in flight without its result. A move recorded
        // on a workspace Studio keeps stopped is paused (only a wake resumes it) and
        // does not touch the sandboxes it already replaced, so those still start their
        // retention: an archived project's paused image update must not keep them forever.
        let Some(record) = self.store.records.get(key).filter(|record| {
            !self.promotions.contains_key(key) && (record.promotion.is_none() || stopped)
        }) else {
            return;
        };
        let is_recorded = |value: &serde_json::Value| {
            recorded.is_some() && value["sandboxId"].as_str() == recorded
        };
        if record.replaced.iter().all(|value| {
            if is_recorded(value) {
                value[KEPT_RECORDED] == true && value[REPLACED_AT].is_null()
            } else {
                value[REPLACED_AT].is_u64() && value[KEPT_RECORDED].is_null()
            }
        }) {
            return;
        }
        let now = super::workspace::image::now();
        let mut kept = Vec::new();
        let stamped = record
            .replaced
            .iter()
            .cloned()
            .map(|mut value| {
                let recorded_here = is_recorded(&value);
                if let Some(fields) = value.as_object_mut() {
                    if recorded_here {
                        if fields.get(KEPT_RECORDED) != Some(&true.into()) {
                            kept.push(serde_json::json!({"event":"retained_workspace_kept",
                                "subject":key, "name":fields.get("name"),
                                "sandboxId":fields.get("sandboxId"),
                                "clearedReplacedAt":fields.get(REPLACED_AT),
                                "reason":"Studio records it as the workspace's sandbox"}));
                        }
                        fields.remove(REPLACED_AT);
                        super::kept_disks::forget_report(fields);
                        fields.insert(KEPT_RECORDED.into(), true.into());
                    } else {
                        fields.remove(KEPT_RECORDED);
                        if !fields
                            .get(REPLACED_AT)
                            .is_some_and(serde_json::Value::is_u64)
                        {
                            fields.insert(REPLACED_AT.into(), now.into());
                        }
                    }
                }
                value
            })
            .collect();
        let saved = self.store.update(key, |record| Record {
            replaced: stamped,
            ..record
        });
        if saved.is_ok() {
            for event in kept {
                self.store.record(event);
            }
        }
        if let Err(error) = saved {
            self.store
                .record(serde_json::json!({"event":"retained_cleanup_pending",
                "error":format!("{error:#}")}));
        }
    }

    fn retained_checked(&self, key: &str) -> bool {
        self.retained_checks
            .get(key)
            .is_some_and(|until| std::time::Instant::now() < *until)
    }

    async fn settle_retained_cleanup(&mut self) {
        if !self
            .retained_cleanup
            .as_ref()
            .is_some_and(|pending| pending.task.is_finished())
        {
            return;
        }
        let pending = self
            .retained_cleanup
            .take()
            .expect("finished retained cleanup");
        let result = pending
            .task
            .await
            .context("retained cleanup task failed")
            .and_then(|result| result);
        if let Ok(found) = &result {
            self.capacity.observed(
                &pending.sandbox_id,
                *found == Found::Present && !(pending.over && pending.spare),
            );
        }
        if matches!(result, Ok(Found::Missing)) {
            self.note_gone(&pending.owner_key, &pending.check_key);
        }
        if pending.over && !pending.spare {
            let (key, check) = (&pending.owner_key, &pending.check_key);
            match &result {
                Ok(Found::NoDisk) => self.note_no_disk(key, check),
                Ok(Found::Missing) => self.note_disk(key, check, Disk::SandboxGone),
                Err(error) if error.downcast_ref::<NotLookedUp>().is_some() => {
                    self.note_disk(key, check, Disk::CheckFailed);
                }
                // It is there, stopped or not.
                Ok(Found::Present) | Err(_) => self.note_disk(key, check, Disk::Kept),
            }
        }
        match result {
            Ok(found) if pending.over && pending.spare => {
                self.backoff.succeeded(&pending.check_key);
                self.forget_retained(&pending.owner_key, &pending.check_key, found);
            }
            Ok(_) => {
                self.backoff.succeeded(&pending.check_key);
                self.retained_checks.insert(
                    pending.check_key,
                    std::time::Instant::now() + RETAINED_RECHECK,
                );
            }
            Err(error) => {
                self.backoff
                    .failed(&pending.check_key, std::time::Instant::now());
                self.store.record(serde_json::json!({"event":"retained_cleanup_pending", "error":error.to_string()}));
            }
        }
    }

    /// Notes on the record that its sandbox is gone, so it is not looked up for it again.
    fn note_gone(&mut self, owner_key: &str, check_key: &str) {
        let id = self.store.records.get(owner_key).and_then(|record| {
            let found = |value: &&serde_json::Value| is(record, value, check_key);
            let value = record.replaced.iter().find(found)?;
            value["sandboxId"].as_str().map(str::to_owned)
        });
        if let Some(id) = id
            && let Err(error) = self.mark_gone(owner_key, &[id])
        {
            self.store
                .record(serde_json::json!({"event":"retained_cleanup_pending",
                "error":format!("{error:#}")}));
        }
    }

    /// Pace historical cleanup across the owner, independently of user work.
    pub(super) async fn reconcile_replaced_workspace_compute(
        &mut self,
        env: &serde_json::Value,
    ) -> bool {
        self.settle_retained_cleanup().await;
        self.report_kept_disks();
        if let Some(pending) = &self.retained_cleanup
            && self
                .store
                .records
                .get(&pending.owner_key)
                .is_none_or(|record| record.replaced.is_empty())
        {
            self.retained_cleanup
                .take()
                .expect("orphaned cleanup")
                .task
                .abort();
        }
        self.retained_checks
            .retain(|_, until| std::time::Instant::now() < *until);
        if self.retained_cleanup.is_some() || std::time::Instant::now() < self.next_retained_cleanup
        {
            return true;
        }
        let Some(project) = env["projectId"].as_str() else {
            return true;
        };
        let key = super::state::workspace_key(project);
        if let Err(error) = self.adopt_environment_authority(env, &key) {
            self.store.record(
                serde_json::json!({"event":"retained_cleanup_pending", "error":error.to_string()}),
            );
            return true;
        }
        let recorded = env["sandboxId"].as_str();
        self.stamp_replaced(&key, recorded, env["want"] == "stop");
        let Some(record) = self.store.records.get(&key) else {
            return true;
        };
        for value in &record.replaced {
            if super::kept_disks::settled(value) {
                continue;
            }
            let target = match RetainedTarget::from_record(record, value) {
                Ok(Some(target)) => target,
                Ok(None) => continue,
                Err(error) => {
                    self.store.record(serde_json::json!({"event":"retained_cleanup_pending", "error":error.to_string()}));
                    continue;
                }
            };
            // The sandbox Studio records for the workspace may be stopped but never expires,
            // whatever Studio wants: `stamp_replaced` gives it no retention time until
            // Studio records another sandbox.
            if (!target.current && self.retained_checked(&target.check_key))
                // Nothing to stop, and it is not due yet.
                || (!target.over && super::replaced_releases::gone(value))
                || !self
                    .backoff
                    .ready(&target.check_key, std::time::Instant::now())
                || self
                    .replaced_stops
                    .values()
                    .any(|pending| pending.check_key == target.check_key)
            {
                continue;
            }
            let check_key = target.check_key.clone();
            let placement = self.placement.clone();
            self.retained_cleanup = Some(RetainedStops {
                sandbox_id: target.id.clone(),
                check_key,
                owner_key: key.clone(),
                over: target.over,
                spare: target.spare,
                task: tokio::spawn(target.stop(placement)),
            });
            self.next_retained_cleanup = std::time::Instant::now() + RETAINED_INTERVAL;
            // Keep fast cleanup results available to a foreground transition.
            tokio::task::yield_now().await;
            self.settle_retained_cleanup().await;
            break;
        }
        true
    }

    /// Reconcile cleanup of an earlier allocation without deleting the current one.
    pub(super) async fn reconcile_prior_cleanup(&mut self, key: &str) -> Result<()> {
        let Some(record) = self.store.records.get(key).cloned() else {
            return Ok(());
        };
        let Some(pending) = record.pending_deletion.as_ref() else {
            return Ok(());
        };
        if record.promotion.is_some()
            || (pending.name == record.name
                && record.sandbox_id.as_deref() == Some(pending.sandbox_id.as_str()))
        {
            return Ok(());
        }
        // Only confirmed absence permits forgetting an old cleanup. An unavailable
        // provider or a reused name must not clear the journal or delete anything.
        ensure!(
            self.placement
                .sandbox(&self.authority(key)?, &pending.name)
                .await?
                .is_none(),
            "prior allocation cleanup remains unresolved"
        );
        if let Some(pending) = self.deletions.remove(key) {
            pending.task.abort();
        }
        self.store.update(key, |r| Record {
            pending_deletion: None,
            ..r
        })?;
        Ok(())
    }

    pub(super) async fn delete_before_reallocation(
        &mut self,
        key: &str,
        authority: &Authority,
        name: &str,
        id: &str,
    ) -> Result<()> {
        let pending = self.store.get(key)?.pending_deletion.clone();
        if let Some(pending) = &pending {
            ensure!(
                pending.name == name && pending.sandbox_id == id,
                "another cleanup remains pending"
            );
        }
        let attempt = if let Some(inflight) = self.deletions.get(key) {
            ensure!(
                pending.as_ref() == Some(&inflight.attempt),
                "cleanup request identity changed"
            );
            inflight.attempt.clone()
        } else {
            match self.placement.sandbox(authority, name).await? {
                None => {
                    self.store.update(key, |r| Record {
                        pending_deletion: None,
                        ..r
                    })?;
                    return Ok(());
                }
                Some(found) => ensure!(found.id == id, "cleanup target identity changed"),
            }
            let attempt = match pending {
                Some(attempt) if !attempt.acknowledged => attempt,
                _ => PendingDeletion {
                    name: name.into(),
                    sandbox_id: id.into(),
                    request_id: uuid::Uuid::new_v4().to_string(),
                    acknowledged: false,
                    retires: false,
                },
            };
            self.store.update(key, |r| Record {
                pending_deletion: Some(attempt.clone()),
                ..r
            })?;
            let placement = self.placement.clone();
            let authority = authority.clone();
            let request = attempt.clone();
            let task = tokio::spawn(async move {
                placement
                    .delete_with_request(
                        &authority,
                        &request.name,
                        &request.sandbox_id,
                        &request.request_id,
                    )
                    .await
            });
            self.deletions.insert(
                key.into(),
                Pending {
                    attempt: attempt.clone(),
                    task,
                },
            );
            attempt
        };
        // Keep ordinary fast acknowledgements on this pass, but retain a slow RPC
        // under its original journaled identity while other environments converge.
        // Timing out this borrowed handle does not cancel the provider operation.
        let pending = self
            .deletions
            .get_mut(key)
            .context("cleanup task missing")?;
        let result = match tokio::time::timeout(Duration::from_millis(100), &mut pending.task).await
        {
            Ok(result) => result,
            Err(_) => {
                return Err(super::backoff::Waiting {
                    delay: DELETION_POLL,
                    state: "recorded sandbox deletion is still in flight",
                }
                .into());
            }
        };
        self.deletions.remove(key);
        let result = result.context("cleanup task failed")?;
        let acknowledged = match &result {
            Ok(()) => true,
            Err(error) => refusal(error).is_some(),
        };
        if acknowledged {
            self.store.update(key, |r| Record {
                pending_deletion: Some(PendingDeletion {
                    acknowledged: true,
                    ..attempt
                }),
                ..r
            })?;
        }
        result?;
        for _ in 0..5 {
            match self.placement.sandbox(authority, name).await? {
                None => {
                    self.store.update(key, |r| Record {
                        pending_deletion: None,
                        ..r
                    })?;
                    return Ok(());
                }
                Some(found) => ensure!(found.id == id, "cleanup target identity changed"),
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Err(super::backoff::Waiting {
            delay: DELETION_POLL,
            state: "recorded sandbox deletion is still pending",
        }
        .into())
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;

    /// Hosted p2923bad ran out at `tw-5805f6ae9d19-999`, the 19-character bound.
    #[test]
    fn a_move_with_its_own_identity_wraps_instead_of_running_out() {
        let last = "tw-5805f6ae9d19-999";
        assert!(next_name(last, 0).is_err());
        assert!(
            next_target_name(last, 0, false, &[]).is_err(),
            "older moves"
        );
        assert_eq!(
            next_target_name(last, 0, true, &[]).unwrap(),
            "tw-5805f6ae9d19-1"
        );
        assert_eq!(
            next_target_name(last, 0, true, &["tw-5805f6ae9d19-1", "tw-5805f6ae9d19-2"]).unwrap(),
            "tw-5805f6ae9d19-3",
            "the source and the replaced names are skipped"
        );
        // A generation past the bound counts on from the name instead of looping.
        assert_eq!(
            next_target_name("tw-5805f6ae9d19-1", 5000, true, &[]).unwrap(),
            "tw-5805f6ae9d19-2"
        );
        assert_eq!(
            next_target_name("tw-5805f6ae9d19-10", 94, true, &[]).unwrap(),
            "tw-5805f6ae9d19-94",
            "within the bound the generation still sets the floor"
        );
    }
}
