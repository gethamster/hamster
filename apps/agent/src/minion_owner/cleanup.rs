//! Journaled cleanup of a known allocation before its name can advance.
use super::{Owner, Record, placement::Authority, state::PendingDeletion};
use anyhow::{Context, Result, bail, ensure};
use std::time::Duration;
use tokio::task::JoinHandle;

pub(super) struct Pending {
    attempt: PendingDeletion,
    pub task: JoinHandle<Result<()>>,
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
