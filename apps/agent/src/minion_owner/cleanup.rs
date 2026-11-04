//! Journaled cleanup of a known allocation before its name can advance.
use super::{Owner, Record, placement::Authority, state::PendingDeletion};
use anyhow::{Context, Result, bail, ensure};
use std::time::Duration;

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
        let result = self
            .placement
            .delete_with_request(authority, name, id, &attempt.request_id)
            .await;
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
