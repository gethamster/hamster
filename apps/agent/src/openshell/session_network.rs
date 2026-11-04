//! Generation-pinned policy updates admit execution only after exact loaded evidence.
#[cfg(test)]
#[path = "session_network_tests.rs"]
mod lifecycle_tests;
use super::{Profile, Remote, wire};
use crate::openshell::network;
use anyhow::{Result, ensure};
use std::time::Duration;

impl Remote {
    pub fn initial_network_intent(&self) -> Result<&Profile> {
        self.initial_network
            .get()
            .ok_or_else(|| anyhow::anyhow!("OpenShell network intent is missing"))
    }
    pub async fn current_network(&self) -> Result<Profile> {
        self.network
            .read()
            .await
            .clone()
            .ok_or_else(|| anyhow::anyhow!("OpenShell network authority is unavailable"))
    }

    pub(super) async fn replace_network(&self, requested: Profile) -> Result<()> {
        ensure!(
            requested.tcp_allow.iter().all(|endpoint| self
                .initial_network_intent()
                .is_ok_and(|initial| initial.contains(endpoint))),
            "network update exceeds immutable initial capability"
        );
        let mut current = self.network.write().await;
        ensure!(
            current.is_some(),
            "OpenShell network authority is unavailable"
        );
        let rpc = self.rpc()?;
        let sandbox = rpc
            .find(&self.name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("OpenShell sandbox disappeared"))?;
        rpc.verify(&sandbox, &self.name, Some(self.id().await?))?;
        let previous = current
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("network authority missing"))?;
        ensure!(
            network::parse_native_for_runtime(
                sandbox
                    .spec
                    .as_ref()
                    .and_then(|spec| spec.policy.as_ref())
                    .ok_or_else(|| anyhow::anyhow!("native policy missing"))?,
                self.config.runtime,
            )? == *self.initial_network_intent()?,
            "OpenShell initial network intent changed"
        );
        self.verify_active_network(
            rpc,
            sandbox
                .status
                .as_ref()
                .map_or(0, |status| status.current_policy_version),
            previous,
        )
        .await?;
        if previous == &requested {
            return Ok(());
        }
        let resource_version = sandbox
            .metadata
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("sandbox metadata missing"))?
            .resource_version;
        ensure!(
            resource_version != 0,
            "OpenShell network update requires resource version"
        );
        let operation = uuid::Uuid::new_v4().to_string();
        // Drop local execution authority before a request that may be applied even if cancelled.
        *current = None;
        let mut cancellation = StopOnCancellation {
            rpc: Some(rpc.clone()),
            name: self.name.clone(),
        };
        let result = self
            .apply_network(&requested, resource_version, &operation)
            .await;
        match result {
            Ok(()) => {
                *current = Some(requested);
                cancellation.rpc = None;
                Ok(())
            }
            Err(error) => {
                // Remain unavailable even when Stop fails. Never turn an unknown
                // revocation outcome into an acknowledged deny-all policy.
                let stopped = stop_runtime(rpc, &self.name).await;
                cancellation.rpc = None;
                match stopped {
                    Ok(()) => Err(anyhow::anyhow!(
                        "{error}; OpenShell execution disabled and sandbox stopped"
                    )),
                    Err(stop) => Err(anyhow::anyhow!(
                        "{error}; OpenShell execution disabled; stop unverified: {stop}"
                    )),
                }
            }
        }
    }

    async fn apply_network(
        &self,
        requested: &Profile,
        resource_version: u64,
        operation: &str,
    ) -> Result<()> {
        let rpc = self.rpc()?;
        let updated: wire::UpdatedPolicy = rpc
            .unary(
                "/openshell.v1.OpenShell/UpdateConfig",
                wire::UpdatePolicy {
                    sandbox: self.name.clone(),
                    policy: Some(network::native_for_runtime(requested, self.config.runtime)),
                    expected_resource_version: resource_version,
                    workspace_scope: rpc.scope(),
                    request_id: operation.into(),
                },
                operation,
            )
            .await?;
        ensure!(
            updated.version > 0 && valid_hash(&updated.policy_hash),
            "invalid OpenShell policy revision"
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let status: wire::PolicyStatus = rpc
                .unary(
                    "/openshell.v1.OpenShell/GetSandboxPolicyStatus",
                    wire::PolicyStatusRequest {
                        sandbox: self.name.clone(),
                        version: updated.version,
                        workspace_scope: rpc.scope(),
                    },
                    &uuid::Uuid::new_v4().to_string(),
                )
                .await?;
            if verify_status(&status, &updated, requested, self.config.runtime)? {
                let observed = rpc.find(&self.name).await?.ok_or_else(|| {
                    anyhow::anyhow!("OpenShell sandbox disappeared after policy update")
                })?;
                rpc.verify(&observed, &self.name, Some(self.id().await?))?;
                ensure!(
                    observed
                        .status
                        .as_ref()
                        .is_some_and(|state| state.current_policy_version == updated.version),
                    "OpenShell active policy changed after load"
                );
                return Ok(());
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "OpenShell policy load remains unverified"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    pub(super) async fn verify_active_network(
        &self,
        rpc: &crate::openshell::rpc::Rpc,
        version: u32,
        requested: &Profile,
    ) -> Result<()> {
        ensure!(version > 0, "OpenShell active policy version missing");
        let status: wire::PolicyStatus = rpc
            .unary(
                "/openshell.v1.OpenShell/GetSandboxPolicyStatus",
                wire::PolicyStatusRequest {
                    sandbox: self.name.clone(),
                    version,
                    workspace_scope: rpc.scope(),
                },
                &uuid::Uuid::new_v4().to_string(),
            )
            .await?;
        let revision = status
            .revision
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("OpenShell policy revision missing"))?;
        ensure!(
            valid_hash(&revision.policy_hash),
            "OpenShell policy hash missing"
        );
        ensure!(
            verify_status(
                &status,
                &wire::UpdatedPolicy {
                    version,
                    policy_hash: revision.policy_hash.clone()
                },
                requested,
                self.config.runtime,
            )?,
            "OpenShell active policy is pending"
        );
        Ok(())
    }
}

struct StopOnCancellation {
    rpc: Option<crate::openshell::rpc::Rpc>,
    name: String,
}
impl Drop for StopOnCancellation {
    fn drop(&mut self) {
        if let Some(rpc) = self.rpc.take() {
            let name = self.name.clone();
            tokio::spawn(async move {
                if stop_runtime(&rpc, &name).await.is_err() {
                    tracing::error!(
                        "cancelled OpenShell policy change left stop unverified; local execution remains disabled"
                    );
                }
            });
        }
    }
}

async fn stop_runtime(rpc: &crate::openshell::rpc::Rpc, name: &str) -> Result<()> {
    let id = rpc
        .sandbox_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("stop requires pinned sandbox identity"))?;
    tokio::time::timeout(Duration::from_secs(60), async {
        let operation = uuid::Uuid::new_v4().to_string();
        let response: wire::SandboxResponse = rpc
            .unary(
                "/openshell.v1.OpenShell/StopSandbox",
                wire::Lifecycle {
                    name: name.into(),
                    workspace_scope: rpc.scope(),
                    request_id: operation.clone(),
                },
                &operation,
            )
            .await?;
        let mut observed = response
            .sandbox
            .ok_or_else(|| anyhow::anyhow!("OpenShell stop omitted sandbox"))?;
        loop {
            rpc.verify(&observed, name, Some(id))?;
            if observed
                .status
                .as_ref()
                .is_some_and(|status| matches!(status.phase, 7 | 9 | 12))
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            observed = rpc.find(name).await?.ok_or_else(|| {
                anyhow::anyhow!("OpenShell sandbox disappeared before stop confirmation")
            })?;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("OpenShell stop deadline exceeded"))?
}

fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn verify_status(
    status: &wire::PolicyStatus,
    updated: &wire::UpdatedPolicy,
    requested: &Profile,
    runtime: crate::openshell::runtime::Runtime,
) -> Result<bool> {
    let revision = status
        .revision
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("OpenShell policy revision missing"))?;
    ensure!(
        revision.version == updated.version && revision.policy_hash == updated.policy_hash,
        "OpenShell policy revision identity changed"
    );
    ensure!(
        network::parse_native_for_runtime(
            revision
                .policy
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("OpenShell policy revision payload missing"))?,
            runtime,
        )? == *requested,
        "OpenShell loaded revision policy differs"
    );
    match revision.status {
        1 => Ok(false),
        2 => {
            ensure!(
                status.active_version == updated.version,
                "OpenShell requested policy is not active"
            );
            Ok(true)
        }
        _ => anyhow::bail!("OpenShell requested policy failed or was superseded"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policy_acknowledgement_requires_exact_loaded_active_revision() {
        let update = wire::UpdatedPolicy {
            version: 2,
            policy_hash: "a".repeat(64),
        };
        let status = wire::PolicyStatus {
            active_version: 2,
            revision: Some(wire::PolicyRevision {
                version: 2,
                policy_hash: update.policy_hash.clone(),
                status: 2,
                policy: Some(network::native(&Profile::empty())),
            }),
        };
        assert!(
            verify_status(
                &status,
                &update,
                &Profile::empty(),
                crate::openshell::runtime::Runtime::Docker
            )
            .expect("loaded")
        );
        for code in [0, 3, 4] {
            let mut invalid = status.clone();
            invalid.revision.as_mut().expect("revision").status = code;
            assert!(
                verify_status(
                    &invalid,
                    &update,
                    &Profile::empty(),
                    crate::openshell::runtime::Runtime::Docker
                )
                .is_err()
            );
        }
        let mut stale = status.clone();
        stale.active_version = 1;
        assert!(
            verify_status(
                &stale,
                &update,
                &Profile::empty(),
                crate::openshell::runtime::Runtime::Docker
            )
            .is_err()
        );
        stale = status.clone();
        stale.revision.as_mut().expect("revision").policy_hash = "b".repeat(64);
        assert!(
            verify_status(
                &stale,
                &update,
                &Profile::empty(),
                crate::openshell::runtime::Runtime::Docker
            )
            .is_err()
        );
    }
}
