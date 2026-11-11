//! Journaled cleanup of a known allocation before its name can advance.
use super::{Owner, Record, placement::Authority, state::PendingDeletion};
use anyhow::{Context, Result, bail, ensure};
use sha2::Digest;
use std::time::Duration;
use tokio::task::JoinHandle;

pub(super) struct Pending {
    attempt: PendingDeletion,
    pub task: JoinHandle<Result<()>>,
}

pub(super) struct RetainedStops {
    check_key: String,
    pub task: JoinHandle<Result<()>>,
}

fn retained_check_key(key: &str, record: &Record) -> String {
    let encoded = serde_json::to_vec(&(
        &record.name,
        &record.sandbox_id,
        &record.authority,
        &record.promotion,
        &record.generation,
        &record.replaced,
    ))
    .expect("retained JSON values serialize");
    format!("{key}:replaced:{:x}", sha2::Sha256::digest(encoded))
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
    ensure!(
        super::placement::valid_name(&next),
        "allocation name exceeds provider bounds"
    );
    Ok(next)
}

impl Owner {
    /// Retained disks do not need live compute. Only committed predecessors are
    /// eligible; a promotion's authoritative source remains the current record.
    pub(super) async fn stop_replaced_workspace_compute(&mut self, key: &str) -> Result<bool> {
        let Some(record) = self.store.records.get(key) else {
            return Ok(true);
        };
        if !self.replaced_stops.contains_key(key) {
            if record.replaced.is_empty() {
                return Ok(true);
            }
            let check_key = retained_check_key(key, record);
            if self
                .next_check
                .get(&check_key)
                .is_some_and(|at| std::time::Instant::now() < *at)
            {
                return Ok(true);
            }
            let prefix = format!("{key}:replaced:");
            self.next_check
                .retain(|cached, _| !cached.starts_with(&prefix));
            let record = record.clone();
            let placement = self.placement.clone();
            self.store.record(serde_json::json!({
                "event":"workspace_replaced_stop_requested", "subject":key,
            }));
            let task = tokio::spawn(async move {
                let mut first_error = None;
                // Stops are independent, but admission still requires every retained
                // allocation to be absent or confirmed stopped.
                for value in &record.replaced {
                    let result: Result<()> = async {
                        let old: Record = serde_json::from_value(value.clone())?;
                        let Some(id) = old.sandbox_id.as_deref() else {
                            return Ok(());
                        };
                        let authority = old
                            .authority
                            .as_ref()
                            .or(record.authority.as_ref())
                            .context("retained workspace authority missing")?;
                        let Some(found) = placement.sandbox(authority, &old.name).await? else {
                            return Ok(());
                        };
                        if found.id != id {
                            return Ok(());
                        }
                        ensure!(
                            old.name != record.name && record.sandbox_id.as_deref() != Some(id),
                            "retained predecessor is still the current workspace"
                        );
                        if found.phase == super::placement::Phase::Stopped {
                            return Ok(());
                        }
                        let stopped = placement.stop(authority, &old.name, id).await?;
                        ensure!(
                            stopped.id == id && stopped.phase == super::placement::Phase::Stopped,
                            "retained workspace stop is not confirmed"
                        );
                        Ok(())
                    }
                    .await;
                    if let Err(error) = result {
                        tracing::warn!(
                            sandbox_name = ?value["name"].as_str(),
                            sandbox_id = ?value["sandboxId"].as_str(),
                            failure_class = super::backoff::failure_class(&error),
                            "retained workspace stop pending"
                        );
                        first_error.get_or_insert(error);
                    }
                }
                match first_error {
                    Some(error) => Err(error),
                    None => Ok(()),
                }
            });
            self.replaced_stops
                .insert(key.to_owned(), RetainedStops { check_key, task });
        }
        // Match deletion reconciliation: keep fast acknowledgements on this pass,
        // but leave a slow idempotent stop in flight without blocking other work.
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
        result.context("retained stop task failed")??;
        self.store.record(serde_json::json!({
            "event":"workspace_replaced_stopped", "subject":key,
        }));
        let current = self
            .store
            .records
            .get(key)
            .is_some_and(|record| pending.check_key == retained_check_key(key, record));
        if current {
            self.next_check.insert(
                pending.check_key,
                std::time::Instant::now() + super::CHECK_INTERVAL,
            );
        }
        Ok(current)
    }

    /// Use the existing owner retry pacing independently of a parked successor.
    pub(super) async fn reconcile_replaced_workspace_compute(
        &mut self,
        env: &serde_json::Value,
    ) -> bool {
        let Some(project) = env["projectId"].as_str() else {
            return true;
        };
        let key = super::state::workspace_key(project);
        if self
            .store
            .records
            .get(&key)
            .is_none_or(|record| record.replaced.is_empty())
        {
            if let Some(pending) = self.replaced_stops.remove(&key) {
                pending.task.abort();
                self.backoff.succeeded(&format!("{key}:replaced"));
            }
            let prefix = format!("{key}:replaced:");
            self.next_check
                .retain(|cached, _| !cached.starts_with(&prefix));
            return true;
        }
        let subject = format!("{key}:replaced");
        let check_key = retained_check_key(
            &key,
            self.store
                .records
                .get(&key)
                .expect("retained workspace exists"),
        );
        let now = std::time::Instant::now();
        if self.next_check.get(&check_key).is_some_and(|at| now < *at) {
            return true;
        }
        let state = format!("{}:{}", env["phase"], env["generation"]);
        if self.backoff.parked(&subject, &state) || !self.backoff.ready(&subject, now) {
            return false;
        }
        let result = match self.adopt_environment_authority(env, &key) {
            Ok(()) => match self.stop_replaced_workspace_compute(&key).await {
                Ok(false) => return false,
                Ok(true) => Ok(()),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        let stopped = result.is_ok();
        let failure = self.settled(
            &subject,
            &env["want"],
            &env["phase"],
            &env["generation"],
            result,
        );
        if !stopped
            && env["want"] == "run"
            && matches!(
                env["phase"].as_str(),
                Some("requested" | "lost" | "suspended" | "starting")
            )
            && let Some((class, mut retry_at)) = failure
        {
            if self.backoff.parked(project, &state) {
                retry_at = None;
            } else if retry_at.is_some() {
                let now = std::time::Instant::now();
                let retry = self
                    .backoff
                    .retry_in(project, now)
                    .max(self.backoff.retry_in(&subject, now));
                retry_at = Some(
                    (chrono::Utc::now()
                        + chrono::Duration::from_std(retry).expect("bounded lifecycle backoff"))
                    .to_rfc3339(),
                );
            }
            self.queue_workspace_start_failure(
                project,
                &env["phase"],
                &env["generation"],
                class,
                retry_at,
            );
            self.publish_workspace_start_status(env).await;
        }
        stopped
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
        match self.placement.sandbox(authority, name).await? {
            None => {
                if let Some(pending) = self.deletions.remove(key) {
                    pending.task.abort();
                }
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
            },
        };
        self.store.update(key, |r| Record {
            pending_deletion: Some(attempt.clone()),
            ..r
        })?;
        if let Some(pending) = self.deletions.get(key) {
            ensure!(
                pending.attempt == attempt,
                "cleanup request identity changed"
            );
        } else {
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
        }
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
            Err(_) => bail!("recorded sandbox deletion is still in flight"),
        };
        self.deletions.remove(key);
        let result = result.context("cleanup task failed")?;
        // Only explicit RPC rejections are acknowledged failures. Connection, TLS,
        // timeout and unavailable errors keep the same mutation identity.
        let acknowledged = result.is_ok()
            || result
                .as_ref()
                .err()
                .and_then(|error| error.downcast_ref::<tonic::Status>())
                .is_some_and(|status| {
                    matches!(
                        status.code(),
                        tonic::Code::FailedPrecondition
                            | tonic::Code::InvalidArgument
                            | tonic::Code::PermissionDenied
                            | tonic::Code::Unauthenticated
                            | tonic::Code::NotFound
                            | tonic::Code::AlreadyExists
                            | tonic::Code::Unimplemented
                            | tonic::Code::OutOfRange
                    )
                });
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
        bail!("recorded sandbox deletion is still pending")
    }
}
