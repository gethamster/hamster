//! Private ownership and cleanup authority retained before execution admission.

use super::{Remote, wire};
use crate::openshell::{config::Context, rpc::Rpc};
use anyhow::{Result, ensure};
use std::time::Duration;

const READY_TIMEOUT: Duration = Duration::from_secs(720);
const ABSENCE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
pub(super) struct State {
    owner: Option<Context>,
    cleanup: Cleanup,
}
#[derive(Clone, Default)]
enum Cleanup {
    #[default]
    None,
    Pending {
        rpc: Rpc,
        request: Box<wire::Create>,
    },
    Verified {
        rpc: Rpc,
        id: String,
        newly_created: bool,
        delete_request: String,
    },
    Absent,
}
impl State {
    fn pin(&self, context: &Context) -> Result<Self> {
        ensure!(
            self.owner.as_ref().is_none_or(|owner| owner == context),
            "OpenShell handle cannot change its authenticated owner after an admission attempt"
        );
        Ok(Self {
            owner: Some(context.clone()),
            cleanup: self.cleanup.clone(),
        })
    }
    fn with_cleanup(&self, cleanup: Cleanup) -> Self {
        Self {
            owner: self.owner.clone(),
            cleanup,
        }
    }
    fn verify_rpc_owner(&self, rpc: &Rpc) -> Result<()> {
        ensure!(
            self.owner.as_ref() == Some(&rpc.context),
            "OpenShell cleanup owner mismatch"
        );
        Ok(())
    }
}
impl Remote {
    #[cfg(test)]
    pub async fn admit(&self, context: Context) -> Result<()> {
        self.admit_network(context, super::Profile::empty()).await
    }
    #[cfg(test)]
    pub async fn admit_network(&self, context: Context, network: super::Profile) -> Result<()> {
        self.admit_restored_network(context, network.clone(), network)
            .await
    }
    pub async fn admit_restored_network(
        &self,
        context: Context,
        intent: super::Profile,
        network: super::Profile,
    ) -> Result<()> {
        let mut state = self.admission.lock().await;
        *state = state.pin(&context)?;
        if let Some(initial) = self.initial_network.get() {
            ensure!(
                initial == &intent,
                "OpenShell handle cannot change its initial network capability"
            );
        } else {
            self.initial_network
                .set(intent)
                .map_err(|_| anyhow::anyhow!("network capability already pinned"))?;
            self.admitted_network
                .set(network)
                .map_err(|_| anyhow::anyhow!("admitted network already pinned"))?;
        }
        ensure!(
            !matches!(state.cleanup, Cleanup::Absent),
            "OpenShell sandbox was removed; use a new session identity"
        );
        if let Some(rpc) = self.rpc.get() {
            ensure!(
                rpc.context == context,
                "OpenShell handle cannot change its authenticated owner"
            );
            return Ok(());
        }
        let result = self.admit_owned(context, &mut state).await;
        if let Err(error) = result {
            return match self.compensate_owned(&mut state).await {
                Ok(_) => Err(error),
                Err(cleanup) => Err(anyhow::anyhow!(
                    "{error}; OpenShell cleanup unverified: {cleanup}"
                )),
            };
        }
        Ok(())
    }
    async fn admit_owned(&self, context: Context, state: &mut State) -> Result<()> {
        let (mut rpc, sandbox, newly_created) =
            if let Cleanup::Pending { rpc, request } = &state.cleanup {
                let rpc = rpc.clone();
                state.verify_rpc_owner(&rpc)?;
                let response: wire::SandboxResponse = rpc
                    .unary(
                        "/openshell.v1.OpenShell/CreateSandbox",
                        request.clone(),
                        &request.request_id,
                    )
                    .await?;
                (
                    rpc,
                    response
                        .sandbox
                        .ok_or_else(|| anyhow::anyhow!("OpenShell creation omitted sandbox"))?,
                    true,
                )
            } else if let Cleanup::Verified {
                rpc,
                id,
                newly_created,
                ..
            } = &state.cleanup
            {
                // A failed attempt already pinned this generation. A retry must
                // not turn a foreign same-name lookup into new cleanup authority.
                let rpc = rpc.clone();
                state.verify_rpc_owner(&rpc)?;
                let sandbox = rpc
                    .find(&self.name)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("OpenShell retained sandbox is absent"))?;
                rpc.verify(&sandbox, &self.name, Some(id))?;
                (rpc, sandbox, *newly_created)
            } else {
                let rpc = Rpc::connect(self.config.clone(), context).await?;
                if self.expected_id.is_some() {
                    let sandbox = rpc.find(&self.name).await?.ok_or_else(|| {
                        anyhow::anyhow!("persisted OpenShell sandbox no longer exists")
                    })?;
                    (rpc, sandbox, false)
                } else {
                    // Creation establishes the authority's name binding. A fresh
                    // name cannot be looked up through the access proxy first.
                    let request = self.create_request(&rpc);
                    // Retain the exact intent before dispatch, including unknown results.
                    *state = state.with_cleanup(Cleanup::Pending {
                        rpc: rpc.clone(),
                        request: Box::new(request.clone()),
                    });
                    let response: wire::SandboxResponse = rpc
                        .unary(
                            "/openshell.v1.OpenShell/CreateSandbox",
                            request.clone(),
                            &request.request_id,
                        )
                        .await?;
                    (
                        rpc,
                        response
                            .sandbox
                            .ok_or_else(|| anyhow::anyhow!("OpenShell creation omitted sandbox"))?,
                        true,
                    )
                }
            };
        let id = rpc.verify(&sandbox, &self.name, self.expected_id.as_deref())?;
        rpc.sandbox_id = Some(id.clone());
        let delete_request = match &state.cleanup {
            Cleanup::Verified {
                id: retained,
                delete_request,
                ..
            } if retained == &id => delete_request.clone(),
            _ => uuid::Uuid::new_v4().to_string(),
        };
        *state = state.with_cleanup(Cleanup::Verified {
            rpc: rpc.clone(),
            id: id.clone(),
            newly_created,
            delete_request,
        });
        if sandbox.status.as_ref().is_some_and(|status| {
            matches!(status.phase, 7 | 12)
                || (status.phase == 9
                    && self.config.runtime == crate::openshell::runtime::Runtime::Standard)
        }) {
            let operation = uuid::Uuid::new_v4().to_string();
            let _: wire::SandboxResponse = rpc
                .unary(
                    "/openshell.v1.OpenShell/StartSandbox",
                    wire::Lifecycle {
                        name: self.name.clone(),
                        workspace_scope: rpc.scope(),
                        request_id: operation.clone(),
                    },
                    &operation,
                )
                .await?;
        }
        self.wait_ready(
            &rpc,
            &id,
            false,
            self.admitted_network
                .get()
                .ok_or_else(|| anyhow::anyhow!("network capability missing"))?,
        )
        .await?;
        *self.network.write().await = Some(
            self.admitted_network
                .get()
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("network capability missing"))?,
        );
        // Cleanup authority is already retained. Only this point admits execution.
        self.live_id
            .set(id)
            .map_err(|_| anyhow::anyhow!("OpenShell identity already set"))?;
        self.rpc
            .set(rpc)
            .map_err(|_| anyhow::anyhow!("OpenShell execution admission already set"))?;
        Ok(())
    }
    fn create_request(&self, rpc: &Rpc) -> wire::Create {
        wire::Create {
            spec: Some(wire::Spec {
                template: None,
                policy: Some(crate::openshell::network::native_for_runtime(
                    self.admitted_network
                        .get()
                        .expect("admission pins network before creation"),
                    self.config.runtime,
                )),
                command: if self.config.runtime == crate::openshell::runtime::Runtime::Standard {
                    use sha2::{Digest, Sha256};
                    let digest = Sha256::digest(self.name.as_bytes());
                    let mut bytes = [0u8; 16];
                    bytes.copy_from_slice(&digest[..16]);
                    vec![
                        super::WORKSPACE_HELPER.into(),
                        "hold".into(),
                        uuid::Uuid::from_bytes(bytes).to_string(),
                    ]
                } else {
                    vec![
                        "/bin/sh".into(),
                        "-c".into(),
                        "while :; do sleep 3600; done".into(),
                    ]
                },
                tty: false,
            }),
            name: self.name.clone(),
            labels: [(
                "system.horde.sh/conversation".into(),
                rpc.context.conversation_id.clone(),
            )]
            .into(),
            workload_template: self.config.workload_template.clone(),
            workspace_scope: rpc.scope(),
            // The pending state retains this exact request for retries. A new
            // handle must not replay a previous handle's successful creation.
            request_id: self
                .create_operation
                .clone()
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        }
    }
    async fn wait_ready(
        &self,
        rpc: &Rpc,
        id: &str,
        resume: bool,
        requested: &super::Profile,
    ) -> Result<()> {
        let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
        let mut started = false;
        loop {
            let sandbox = rpc
                .find(&self.name)
                .await?
                .ok_or_else(|| anyhow::anyhow!("OpenShell sandbox disappeared during admission"))?;
            rpc.verify(&sandbox, &self.name, Some(id))?;
            ensure!(
                crate::openshell::network::parse_native_for_runtime(
                    sandbox
                        .spec
                        .as_ref()
                        .and_then(|spec| spec.policy.as_ref())
                        .ok_or_else(|| anyhow::anyhow!("native policy missing"))?,
                    self.config.runtime,
                )? == *self
                    .initial_network
                    .get()
                    .ok_or_else(|| anyhow::anyhow!("initial network capability missing"))?,
                "OpenShell sandbox initial network capability differs from request"
            );
            let phase = sandbox
                .status
                .as_ref()
                .map(|status| status.phase)
                .unwrap_or(0);
            if phase == 2 {
                let version = sandbox
                    .status
                    .as_ref()
                    .map_or(0, |status| status.current_policy_version);
                self.verify_active_network(rpc, version, requested).await?;
                return Ok(());
            }
            if resume
                && (matches!(phase, 7 | 12)
                    || (phase == 9
                        && self.config.runtime == crate::openshell::runtime::Runtime::Standard))
                && !started
            {
                let operation = uuid::Uuid::new_v4().to_string();
                let _: wire::SandboxResponse = rpc
                    .unary(
                        "/openshell.v1.OpenShell/StartSandbox",
                        wire::Lifecycle {
                            name: self.name.clone(),
                            workspace_scope: rpc.scope(),
                            request_id: operation.clone(),
                        },
                        &operation,
                    )
                    .await?;
                started = true;
            }
            ensure!(
                !matches!(phase, 3 | 4)
                    && (phase != 9
                        || self.config.runtime == crate::openshell::runtime::Runtime::Standard),
                "OpenShell sandbox failed admission"
            );
            ensure!(
                tokio::time::Instant::now() < deadline,
                "OpenShell sandbox readiness deadline exceeded"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    pub(super) async fn ready(&self, requested: &super::Profile) -> Result<()> {
        let rpc = self.rpc()?;
        self.wait_ready(rpc, self.id().await?, true, requested)
            .await
    }
    pub(crate) async fn commit_initialization(&self) -> Result<()> {
        let mut state = self.admission.lock().await;
        let Cleanup::Verified {
            rpc,
            id,
            delete_request,
            ..
        } = &state.cleanup
        else {
            anyhow::bail!("OpenShell sandbox was removed before initialization completed")
        };
        *state = state.with_cleanup(Cleanup::Verified {
            rpc: rpc.clone(),
            id: id.clone(),
            newly_created: false,
            delete_request: delete_request.clone(),
        });
        Ok(())
    }
    pub(crate) async fn compensate_newly_created(&self) -> Result<bool> {
        let mut state = self.admission.lock().await;
        self.compensate_owned(&mut state).await
    }
    async fn compensate_owned(&self, state: &mut State) -> Result<bool> {
        match &state.cleanup {
            Cleanup::Pending { .. } => anyhow::bail!(
                "creation result is unknown; retry admission with the original owner and request identity before cleanup"
            ),
            Cleanup::Verified {
                newly_created: true,
                ..
            } => {
                self.delete_owned(state).await?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
    pub async fn delete(&self) -> Result<()> {
        let mut state = self.admission.lock().await;
        self.delete_owned(&mut state).await
    }
    async fn delete_owned(&self, state: &mut State) -> Result<()> {
        let (rpc, id, operation) = match &state.cleanup {
            Cleanup::None | Cleanup::Absent => return Ok(()),
            Cleanup::Pending { .. } => anyhow::bail!(
                "OpenShell creation result is unverified; cleanup cannot be confirmed"
            ),
            Cleanup::Verified {
                rpc,
                id,
                delete_request,
                ..
            } => (rpc.clone(), id.clone(), delete_request.clone()),
        };
        state.verify_rpc_owner(&rpc)?;
        let Some(observed) = self.cleanup_observation(&rpc).await? else {
            *state = state.with_cleanup(Cleanup::Absent);
            return Ok(());
        };
        rpc.verify(&observed, &self.name, Some(&id))?;
        let deleted: wire::Deleted = rpc
            .unary(
                "/openshell.v1.OpenShell/DeleteSandbox",
                wire::Delete {
                    name: self.name.clone(),
                    workspace_scope: rpc.scope(),
                    allow_missing: true,
                    request_id: operation.clone(),
                },
                &operation,
            )
            .await?;
        ensure!(
            deleted.sandbox_id.is_empty() || deleted.sandbox_id == id,
            "OpenShell deletion identity mismatch"
        );
        let deadline = tokio::time::Instant::now() + ABSENCE_TIMEOUT;
        loop {
            match self.cleanup_observation(&rpc).await? {
                None => {
                    *state = state.with_cleanup(Cleanup::Absent);
                    return Ok(());
                }
                Some(observed) => {
                    rpc.verify(&observed, &self.name, Some(&id))?;
                }
            }
            ensure!(
                tokio::time::Instant::now() < deadline,
                "OpenShell deletion absence remains unverified; retry cleanup"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    async fn cleanup_observation(&self, rpc: &Rpc) -> Result<Option<wire::Sandbox>> {
        // The access proxy resolves UUID guards before forwarding. Keep that
        // guard on mutations, but read absence without it and verify every
        // present object's exact retained UUID before any mutation.
        let mut observer = rpc.clone();
        observer.sandbox_id = None;
        observer.find(&self.name).await
    }
    pub async fn stop(&self) -> Result<()> {
        let state = self.admission.lock().await;
        let (rpc, id) = match &state.cleanup {
            Cleanup::None | Cleanup::Absent => return Ok(()),
            Cleanup::Pending { .. } => {
                anyhow::bail!("OpenShell creation result is unverified; stop cannot be confirmed")
            }
            Cleanup::Verified { rpc, id, .. } => (rpc, id),
        };
        state.verify_rpc_owner(rpc)?;
        let observed = rpc
            .find(&self.name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("OpenShell sandbox missing before stop"))?;
        rpc.verify(&observed, &self.name, Some(id))?;
        let operation = uuid::Uuid::new_v4().to_string();
        let response: wire::SandboxResponse = rpc
            .unary(
                "/openshell.v1.OpenShell/StopSandbox",
                wire::Lifecycle {
                    name: self.name.clone(),
                    workspace_scope: rpc.scope(),
                    request_id: operation.clone(),
                },
                &operation,
            )
            .await?;
        rpc.verify(
            &response
                .sandbox
                .ok_or_else(|| anyhow::anyhow!("OpenShell stop omitted sandbox"))?,
            &self.name,
            Some(id),
        )?;
        Ok(())
    }
}
