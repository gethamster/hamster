//! OpenShell placement through the tenant's private sandbox-access proxy.
//!
//! Every call uses the owner's own renewable Zitadel token and the Studio
//! authorization context of the thread or team workspace it serves. Access
//! admits only operator-pinned templates with their exact policies and asks Studio to approve
//! each operation; the owner holds no gateway credential.
use super::placement::{Admitted, Authority, Create, Inbound, Phase, Placement, Sandbox};
use crate::openshell::{config, rpc::Rpc, wire};
use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use prost::Message;
use std::{path::PathBuf, sync::Arc, time::Duration};

#[derive(Clone, PartialEq, Message)]
struct PlacementSpec {
    #[prost(message, optional, tag = "7")]
    policy: Option<system_sandbox_placement_policy::SandboxPolicy>,
    #[prost(string, repeated, tag = "8")]
    providers: Vec<String>,
    #[prost(string, repeated, tag = "12")]
    command: Vec<String>,
}

#[derive(Clone, PartialEq, Message)]
struct ProviderAttachment {
    #[prost(string, tag = "1")]
    sandbox: String,
    #[prost(string, tag = "2")]
    provider: String,
    #[prost(message, optional, tag = "4")]
    workspace_scope: Option<wire::Workspace>,
    #[prost(string, tag = "5")]
    request_id: String,
}
#[derive(Clone, PartialEq, Message)]
struct ProviderList {
    #[prost(string, tag = "1")]
    sandbox: String,
    #[prost(message, optional, tag = "2")]
    workspace_scope: Option<wire::Workspace>,
    #[prost(int32, tag = "3")]
    page_size: i32,
}
#[derive(Clone, PartialEq, Message)]
struct ProviderMetadata {
    #[prost(string, tag = "2")]
    name: String,
}
#[derive(Clone, PartialEq, Message)]
struct AttachedProvider {
    #[prost(message, optional, tag = "1")]
    metadata: Option<ProviderMetadata>,
}
#[derive(Clone, PartialEq, Message)]
struct AttachedProviders {
    #[prost(message, repeated, tag = "1")]
    providers: Vec<AttachedProvider>,
}
#[derive(Clone, PartialEq, Message)]
struct ProviderStatusRequest {
    #[prost(string, tag = "1")]
    sandbox: String,
    #[prost(string, tag = "2")]
    provider: String,
    #[prost(message, optional, tag = "4")]
    workspace_scope: Option<wire::Workspace>,
}
#[derive(Clone, PartialEq, Message)]
struct ProviderStatusResponse {
    #[prost(message, optional, tag = "1")]
    status: Option<ProviderStatus>,
}
#[derive(Clone, PartialEq, Message)]
struct ProviderStatus {
    #[prost(int32, tag = "2")]
    state: i32,
}
#[derive(Clone, PartialEq, Message)]
struct IgnoredProviderResponse {}
#[derive(Clone, PartialEq, Message)]
struct PlacementCreate {
    #[prost(message, optional, tag = "1")]
    spec: Option<PlacementSpec>,
    #[prost(string, tag = "2")]
    name: String,
    /// Operator-pinned template: the image and resources access enrolled.
    #[prost(string, tag = "6")]
    workload_template: String,
    #[prost(message, optional, tag = "7")]
    workspace_scope: Option<wire::Workspace>,
    #[prost(string, tag = "8")]
    request_id: String,
}

/// Only the identity, phase and scheduling state of a placed sandbox. Its full
/// native policy is not the runtime client's network-only policy shape, so the
/// spec is never decoded.
#[derive(Clone, PartialEq, Message)]
struct Placed {
    #[prost(message, optional, tag = "1")]
    metadata: Option<wire::Meta>,
    #[prost(message, optional, tag = "3")]
    status: Option<PlacedStatus>,
}
#[derive(Clone, PartialEq, Message)]
struct PlacedStatus {
    #[prost(message, repeated, tag = "5")]
    conditions: Vec<Condition>,
    #[prost(int32, tag = "6")]
    phase: i32,
}
#[derive(Clone, PartialEq, Message)]
struct Condition {
    #[prost(string, tag = "1")]
    r#type: String,
    #[prost(string, tag = "2")]
    status: String,
    #[prost(string, tag = "3")]
    reason: String,
}
#[derive(Clone, PartialEq, Message)]
struct PlacedResponse {
    #[prost(message, optional, tag = "1")]
    sandbox: Option<Placed>,
}

pub struct SandboxAccess {
    rpc: Rpc,
}

impl SandboxAccess {
    pub async fn connect(
        endpoint: String,
        workspace: String,
        identity_file: PathBuf,
        ca_file: Option<PathBuf>,
    ) -> Result<Self> {
        let config = config::Config::transport(endpoint, workspace, identity_file, ca_file)?;
        let placeholder = config::Context {
            actor_id: String::new(),
            organization_id: String::new(),
            conversation_id: String::new(),
            project_id: String::new(),
            external_grant_id: None,
        };
        Ok(Self {
            rpc: Rpc::connect(Arc::new(config), placeholder).await?,
        })
    }

    fn rpc(&self, authority: &Authority, id: Option<&str>) -> Rpc {
        let mut rpc = self.rpc.clone();
        rpc.context = config::Context {
            actor_id: authority.actor.clone(),
            organization_id: authority.organization.clone(),
            conversation_id: authority.conversation.clone(),
            project_id: String::new(),
            external_grant_id: None,
        };
        rpc.sandbox_id = id.map(str::to_owned);
        rpc.runtime = Some(authority.runtime);
        rpc
    }

    /// Whether the recorded sandbox is no longer the one the gateway shows this owner
    /// under its name: none at all (deleted, or hidden because the owner may no longer
    /// reach it), or a replacement.
    async fn absent(&self, authority: &Authority, name: &str, id: &str) -> Result<bool> {
        Ok(self
            .sandbox(authority, name)
            .await?
            .is_none_or(|current| current.id != id))
    }

    async fn lifecycle(
        &self,
        authority: &Authority,
        method: &'static str,
        name: &str,
        id: &str,
    ) -> Result<()> {
        let operation = uuid::Uuid::new_v4().to_string();
        let _: PlacedResponse = self
            .rpc(authority, Some(id))
            .unary(
                method,
                lifecycle_request(name, self.rpc.scope()),
                &operation,
            )
            .await?;
        Ok(())
    }

    async fn wait(
        &self,
        authority: &Authority,
        name: &str,
        done: impl Fn(&Sandbox) -> bool + Send,
    ) -> Result<Sandbox> {
        // Lookups share the tenant rate limit, so pending phases use a growing
        // pause. A failed lookup returns to the owner's existing retry pacing.
        let deadline = tokio::time::Instant::now() + PHASE_WITHIN;
        let mut polls = 0;
        loop {
            if let Some(sandbox) = self.sandbox(authority, name).await?
                && done(&sandbox)
            {
                return Ok(sandbox);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(crate::openshell::rpc::status_error(
                    "OpenShell readiness wait returned",
                    &tonic::Status::deadline_exceeded(
                        "sandbox did not reach the expected phase within four minutes",
                    ),
                ));
            }
            tokio::time::sleep(phase_pause(polls)).await;
            polls += 1;
        }
    }

    async fn wait_ready(&self, authority: &Authority, name: &str, id: &str) -> Result<()> {
        let sandbox = self
            .wait(authority, name, |s| {
                s.id != id
                    || s.unschedulable
                    || matches!(s.phase, Phase::Ready | Phase::Failed | Phase::Deleting)
            })
            .await?;
        ensure!(sandbox.id == id, "OpenShell sandbox identity changed");
        if sandbox.unschedulable {
            return Err(crate::openshell::rpc::status_error(
                "OpenShell readiness wait returned",
                &tonic::Status::resource_exhausted("sandbox has no schedulable capacity"),
            ));
        }
        ensure!(
            sandbox.phase == Phase::Ready,
            "OpenShell sandbox failed readiness"
        );
        Ok(())
    }
}

/// How long a sandbox may take to reach the phase a lifecycle call asked for.
const PHASE_WITHIN: Duration = Duration::from_secs(240);

/// The pause before the next phase lookup: 1 s, growing by half to 5 s. A sandbox
/// that starts at once is seen as soon as before; one that takes minutes costs 12
/// lookups a minute, not 30.
fn phase_pause(polls: u32) -> Duration {
    Duration::from_millis(match polls {
        0 => 1000,
        1 => 1500,
        2 => 2250,
        3 => 3375,
        _ => 5000,
    })
}

/// The pause before the next provider status lookup: 200 ms, doubling to 2 s. An
/// installation that settles at once is seen as soon as before; one that never
/// settles costs 18 lookups in its 30 s, not 150, which alone spent the tenant's
/// access limit.
fn status_pause(polls: u32) -> Duration {
    Duration::from_millis((200u64 << polls.min(4)).min(2000))
}

#[cfg(test)]
mod pause_tests {
    use super::{PHASE_WITHIN, phase_pause, status_pause};
    use std::time::Duration;

    /// Lookups made when nothing settles: one, then one after each pause that
    /// starts before `within` has passed.
    fn lookups(within: Duration, pause: fn(u32) -> Duration) -> u32 {
        let (mut elapsed, mut polls) = (Duration::ZERO, 0);
        while elapsed < within {
            elapsed += pause(polls);
            polls += 1;
        }
        polls + 1
    }

    #[test]
    fn a_slow_phase_change_stays_far_below_the_access_limit() {
        assert_eq!(phase_pause(0), Duration::from_secs(1));
        assert_eq!(phase_pause(40), Duration::from_secs(5));
        // 120 lookups before, a whole minute of the tenant's limit.
        assert!(lookups(PHASE_WITHIN, phase_pause) <= 52);
        assert!(lookups(Duration::from_secs(60), phase_pause) <= 16);
    }

    #[test]
    fn a_provider_that_never_installs_stays_far_below_the_access_limit() {
        assert_eq!(status_pause(0), Duration::from_millis(200));
        assert_eq!(status_pause(4), Duration::from_secs(2));
        assert_eq!(status_pause(40), Duration::from_secs(2));
        // 150 lookups before, more than the tenant's limit for the minute.
        assert!(lookups(Duration::from_secs(30), status_pause) <= 20);
    }
}

/// The response header in which sandbox access reports a project-template
/// sandbox's start image.
const START_IMAGE_HEADER: &str = "x-system-start-image";
/// The longest start image report the owner forwards.
const MAX_START_IMAGE: usize = 2048;

/// Access's start image report, forwarded to Studio as is: a bounded JSON
/// object naming its source. Studio validates the variants; anything else is
/// dropped rather than guessed.
fn start_image(metadata: &tonic::metadata::MetadataMap) -> Option<serde_json::Value> {
    let value = metadata.get(START_IMAGE_HEADER)?.to_str().ok()?;
    if value.len() > MAX_START_IMAGE {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(value)
        .ok()
        .filter(|report| report["source"].is_string())
}

fn provider_installed(state: i32, attached: bool) -> Result<bool> {
    if state == if attached { 3 } else { 5 } {
        return Ok(true);
    }
    ensure!(
        !matches!(state, 5..=7),
        "provider installation did not become ready"
    );
    Ok(false)
}

/// A start or stop names a target phase, so repeating it is harmless, and the owner
/// re-reads the phase before every retry. It therefore carries no request ID: the
/// gateway keeps a failed at-most-once request as an unresolved admission forever,
/// and a caller with 1000 of them is refused every mutation.
fn lifecycle_request(name: &str, workspace_scope: Option<wire::Workspace>) -> wire::Lifecycle {
    wire::Lifecycle {
        name: name.into(),
        workspace_scope,
        request_id: String::new(),
    }
}

const WORKSPACE_ARCHIVE_LIMIT: usize = 1024 * 1024 * 1024 + 128 * 1024 * 1024;

/// Exports a move's source, including one whose launcher predates the wrapped command.
///
/// Sandboxes created before the owner wrapped their command in
/// `kata-workspace run` run the delivery bootstrap directly beneath the sandbox
/// supervisor (PID 1). Quiescence cannot track that launcher, so it refuses every
/// export, and ending the launcher ends the sandbox's main process, which fails the
/// sandbox and cancels this stream. While that launcher still waits for its agent
/// nothing runs in the workspace, so thaw it and export it unquiesced, leaving the
/// launcher alone. Every other source is quiesced and exported as before.
const SOURCE_EXPORT: &str = r#"legacy=
for process in /proc/[0-9]*; do
  [ "$(cut -d' ' -f4 "$process/stat" 2>/dev/null)" = 1 ] || continue
  tr '\0' '\n' < "$process/cmdline" 2>/dev/null | grep -qx system-bootstrap && legacy=1
done
if [ -n "$legacy" ] && [ ! -s /tmp/system-agent.start ]; then
  /usr/local/bin/kata-workspace thaw
  exec /usr/local/bin/kata-workspace export
fi
exec /usr/local/bin/kata-workspace quiesce-export"#;

pub(super) fn source_export_command() -> Vec<String> {
    vec!["/bin/sh".into(), "-c".into(), SOURCE_EXPORT.into()]
}

#[cfg(test)]
mod lifecycle_tests {
    #[test]
    fn a_start_or_stop_takes_no_gateway_admission() {
        let request = super::lifecycle_request("tw-1", None);
        assert_eq!(request.name, "tw-1");
        assert!(request.request_id.is_empty());
    }
}

#[cfg(test)]
mod start_image_tests {
    use super::start_image;
    use tonic::metadata::MetadataMap;

    fn with(value: &str) -> MetadataMap {
        let mut metadata = MetadataMap::new();
        metadata.insert(super::START_IMAGE_HEADER, value.parse().unwrap());
        metadata
    }

    #[test]
    fn the_access_report_is_forwarded_as_is_and_anything_else_dropped() {
        let report = r#"{"source":"thread-image","image":"registry.example/thread-minion@sha256:cc","reason":"stale-base"}"#;
        assert_eq!(
            start_image(&with(report)),
            Some(serde_json::from_str(report).unwrap())
        );
        assert_eq!(start_image(&MetadataMap::new()), None);
        for broken in ["not json", "{}", r#"{"source":1}"#, "[]"] {
            assert_eq!(start_image(&with(broken)), None, "{broken}");
        }
        let long = format!(r#"{{"source":"snapshot","image":"{}"}}"#, "a".repeat(2048));
        assert_eq!(start_image(&with(&long)), None);
    }
}

#[cfg(test)]
mod readiness_tests {
    use super::provider_installed;
    #[tokio::test]
    async fn readiness_lookup_denial_fails_without_waiting_four_minutes() {
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(403)
                    .set_body_json(serde_json::json!({"error":{"code":"forbidden"}})),
            )
            .mount(&server)
            .await;
        let access =
            super::SandboxAccess::connect(server.uri(), "eval".into(), identity.path.clone(), None)
                .await
                .unwrap();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            access.wait_ready(&super::Authority::default(), "tw-project1", "sandbox-1"),
        )
        .await
        .expect("a failed lookup is not a pending sandbox phase");
        let error = result.unwrap_err();
        assert_eq!(
            error.downcast_ref::<tonic::Status>().unwrap().code(),
            tonic::Code::PermissionDenied
        );
    }
    #[tokio::test]
    async fn readiness_unschedulable_reports_capacity_without_waiting_four_minutes() {
        use prost::Message;
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let server = wiremock::MockServer::start().await;
        let response = super::PlacedResponse {
            sandbox: Some(super::Placed {
                metadata: Some(crate::openshell::wire::Meta {
                    id: "sandbox-1".into(),
                    name: "tw-project1".into(),
                    ..Default::default()
                }),
                status: Some(super::PlacedStatus {
                    phase: 1,
                    conditions: vec![super::Condition {
                        r#type: "PodScheduled".into(),
                        status: "False".into(),
                        reason: "Unschedulable".into(),
                    }],
                }),
            }),
        }
        .encode_to_vec();
        let mut frame = vec![0];
        frame.extend_from_slice(&(response.len() as u32).to_be_bytes());
        frame.extend_from_slice(&response);
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .insert_header("content-type", "application/grpc")
                    .insert_header("grpc-status", "0")
                    .set_body_bytes(frame),
            )
            .expect(1)
            .mount(&server)
            .await;
        let access =
            super::SandboxAccess::connect(server.uri(), "eval".into(), identity.path.clone(), None)
                .await
                .unwrap();
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            access.wait_ready(&super::Authority::default(), "tw-project1", "sandbox-1"),
        )
        .await
        .expect("confirmed scheduling refusal must fail fast")
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<tonic::Status>().unwrap().code(),
            tonic::Code::ResourceExhausted
        );
        assert!(super::super::backoff::refused_by_caller(&error));
    }
    #[test]
    fn persistence_is_not_installation_and_revocation_is_not_attachment() {
        for state in [0, 1, 2, 4] {
            assert!(!provider_installed(state, true).unwrap());
            assert!(!provider_installed(state, false).unwrap());
        }
        assert!(provider_installed(3, true).unwrap());
        assert!(provider_installed(5, false).unwrap());
        assert!(provider_installed(5, true).is_err());
        assert!(!provider_installed(3, false).unwrap());
        for state in [6, 7] {
            assert!(provider_installed(state, true).is_err());
            assert!(provider_installed(state, false).is_err());
        }
    }
}

fn phase(value: i32) -> Phase {
    match value {
        1 => Phase::Provisioning,
        2 => Phase::Ready,
        3 => Phase::Failed,
        4 => Phase::Deleting,
        6 => Phase::Stopping,
        7 => Phase::Stopped,
        8 => Phase::Starting,
        _ => Phase::Other,
    }
}

/// Kubernetes reports a pod no node can take as `PodScheduled=False` with reason
/// `Unschedulable`; the sandbox controller mirrors it onto the sandbox.
fn unschedulable(conditions: &[Condition]) -> bool {
    conditions.iter().any(|condition| {
        condition.r#type == "PodScheduled"
            && condition.status == "False"
            && condition.reason == "Unschedulable"
    })
}

#[cfg(test)]
mod scheduling_tests {
    use super::{Condition, unschedulable};

    fn condition(r#type: &str, status: &str, reason: &str) -> Condition {
        Condition {
            r#type: r#type.into(),
            status: status.into(),
            reason: reason.into(),
        }
    }

    #[test]
    fn only_a_pod_no_node_can_take_is_unschedulable() {
        assert!(unschedulable(&[
            condition("Ready", "False", "DependenciesNotReady"),
            condition("PodScheduled", "False", "Unschedulable"),
        ]));
        for other in [
            condition("PodScheduled", "True", "PodScheduled"),
            condition("PodScheduled", "False", "SchedulingGated"),
            condition("Ready", "False", "Unschedulable"),
        ] {
            assert!(!unschedulable(&[other]));
        }
        assert!(!unschedulable(&[]));
    }
}

#[async_trait]
impl Placement for SandboxAccess {
    async fn capture(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        command: Vec<String>,
    ) -> Result<Vec<u8>> {
        self.execute(authority, name, id, command, Vec::new(), 1024 * 1024)
            .await
    }

    async fn preflight_workspace(&self, source: &Authority, name: &str, id: &str) -> Result<()> {
        let mut size = 0usize;
        let run = self
            .stream(
                source,
                name,
                id,
                vec!["/usr/local/bin/kata-workspace".into(), "export".into()],
                Vec::new(),
                300,
                &mut |bytes| {
                    size = size.saturating_add(bytes.len());
                    ensure!(
                        size <= WORKSPACE_ARCHIVE_LIMIT,
                        "sandbox helper output exceeds limit"
                    );
                    Ok(())
                },
            )
            .await?;
        ensure!(
            run.exit_code == 0,
            "workspace preflight exited {}: {}",
            run.exit_code,
            String::from_utf8_lossy(&run.stderr)
        );
        Ok(())
    }
    async fn transfer_workspace(
        &self,
        source: &Authority,
        source_name: &str,
        source_id: &str,
        target: &Authority,
        target_name: &str,
        target_id: &str,
    ) -> Result<()> {
        use crate::openshell::rpc::ExecEvents;
        use sha2::{Digest, Sha256};
        use std::sync::atomic::{AtomicU8, Ordering};

        fn request(name: &str, command: Vec<String>, scope: Option<wire::Workspace>) -> wire::Exec {
            wire::Exec {
                sandbox: name.into(),
                command,
                workdir: "/sandbox".into(),
                no_login_shell: true,
                request_id: uuid::Uuid::new_v4().to_string(),
                workspace_scope: scope,
                execution_timeout: Some(wire::Duration {
                    seconds: 300,
                    nanos: 0,
                }),
                ..Default::default()
            }
        }

        async fn receive(
            mut events: ExecEvents,
            mut sender: Option<tokio::sync::mpsc::Sender<wire::Input>>,
            limit: usize,
            mut digest: Option<&mut Sha256>,
            first_failure: &AtomicU8,
            side: u8,
        ) -> Result<usize> {
            let fail = || {
                let _ =
                    first_failure.compare_exchange(0, side, Ordering::Relaxed, Ordering::Relaxed);
            };
            let mut failure: Option<anyhow::Error> = None;
            let mut size = 0usize;
            let mut stderr = Vec::new();
            let mut status = None;
            loop {
                let event = match events.message().await {
                    Ok(Some(event)) => event,
                    Ok(None) => break,
                    Err(drain) => {
                        fail();
                        return Err(match failure {
                            Some(error) => error
                                .context(format!("admitted response drain also failed: {drain:#}")),
                            None => drain,
                        });
                    }
                };
                match event.payload {
                    Some(wire::event::Payload::Stdout(bytes)) => {
                        if first_failure.load(Ordering::Relaxed) != 0 {
                            sender = None;
                            continue;
                        }
                        match size.checked_add(bytes.data.len()) {
                            Some(next) if next <= limit => size = next,
                            _ => {
                                fail();
                                failure =
                                    Some(anyhow::anyhow!("sandbox helper output exceeds limit"));
                                sender = None;
                                continue;
                            }
                        }
                        if let Some(digest) = &mut digest {
                            digest.update(&bytes.data);
                        }
                        if let Some(forward) = &sender {
                            let forwarded = if bytes.data.len() <= 65536 {
                                forward
                                    .send(wire::Input {
                                        payload: Some(wire::input::Payload::Stdin(bytes.data)),
                                    })
                                    .await
                                    .context("workspace import stdin closed")
                            } else {
                                let mut result = Ok(());
                                for chunk in bytes.data.chunks(65536) {
                                    if first_failure.load(Ordering::Relaxed) != 0 {
                                        break;
                                    }
                                    if let Err(error) = forward
                                        .send(wire::Input {
                                            payload: Some(wire::input::Payload::Stdin(
                                                chunk.to_vec(),
                                            )),
                                        })
                                        .await
                                        .context("workspace import stdin closed")
                                    {
                                        result = Err(error);
                                        break;
                                    }
                                }
                                result
                            };
                            if let Err(error) = forwarded {
                                fail();
                                failure = Some(error);
                            }
                            if first_failure.load(Ordering::Relaxed) != 0 {
                                sender = None;
                            }
                        }
                    }
                    Some(wire::event::Payload::Stderr(bytes)) => {
                        // The helper may explain its failure after the relay stops.
                        // Keep draining with the same bounded diagnostic buffer.
                        let remaining = 4096 - stderr.len();
                        stderr.extend_from_slice(&bytes.data[..bytes.data.len().min(remaining)]);
                    }
                    Some(wire::event::Payload::Exit(exit)) => {
                        status = Some(exit.exit_code);
                        break;
                    }
                    _ => {}
                }
            }
            drop(sender);
            let drained = status
                .context("sandbox command returned no exit status")
                .and_then(|status| {
                    ensure!(
                        status == 0,
                        "sandbox command exited {}: {}",
                        status,
                        String::from_utf8_lossy(&stderr)
                            .chars()
                            .take(300)
                            .collect::<String>()
                    );
                    Ok(size)
                });
            if drained.is_err() {
                fail();
            }
            match (failure, drained) {
                (Some(error), Err(drain)) => {
                    Err(error.context(format!("admitted response drain also failed: {drain:#}")))
                }
                (Some(error), Ok(_)) => Err(error),
                (None, result) => result,
            }
        }
        const SOURCE_ERROR: u8 = 1;
        const IMPORT_ERROR: u8 = 2;
        let first_failure = AtomicU8::new(0);

        let source_rpc = self.rpc(source, Some(source_id));
        let (source_stdin, source_events) = source_rpc
            .exec(request(
                source_name,
                source_export_command(),
                self.rpc.scope(),
            ))
            .await?;
        drop(source_stdin);
        let target_rpc = self.rpc(target, Some(target_id));
        let target_execution = target_rpc
            .exec(request(
                target_name,
                vec!["/usr/local/bin/kata-workspace".into(), "import".into()],
                self.rpc.scope(),
            ))
            .await;
        let (target_stdin, target_events) = match target_execution {
            Ok(execution) => execution,
            Err(error) => {
                return match receive(
                    source_events,
                    None,
                    WORKSPACE_ARCHIVE_LIMIT,
                    None,
                    &first_failure,
                    SOURCE_ERROR,
                )
                .await
                {
                    Ok(_) => Err(error),
                    Err(drain) => {
                        Err(error.context(format!("admitted source drain also failed: {drain:#}")))
                    }
                };
            }
        };
        let mut expected = Sha256::new();
        // Rpc::exec owns a channel of eight frames; the relay never queues an archive.
        let (source_result, target_result) = tokio::join!(
            receive(
                source_events,
                Some(target_stdin),
                WORKSPACE_ARCHIVE_LIMIT,
                Some(&mut expected),
                &first_failure,
                SOURCE_ERROR
            ),
            receive(
                target_events,
                None,
                1024 * 1024,
                None,
                &first_failure,
                IMPORT_ERROR
            ),
        );
        // A local relay failure stops forwarding, but both admitted responses still drain.
        let expected_bytes = match (
            first_failure.load(Ordering::Relaxed),
            source_result,
            target_result,
        ) {
            (IMPORT_ERROR, Err(source), Err(target)) => {
                return Err(
                    target.context(format!("admitted source drain also failed: {source:#}"))
                );
            }
            (_, Err(source), Err(target)) => {
                return Err(
                    source.context(format!("admitted importer drain also failed: {target:#}"))
                );
            }
            (_, Err(error), _) | (_, _, Err(error)) => return Err(error),
            (_, Ok(bytes), Ok(_)) => bytes,
        };
        let (stdin, events) = target_rpc
            .exec(request(
                target_name,
                vec!["/usr/local/bin/kata-workspace".into(), "export".into()],
                self.rpc.scope(),
            ))
            .await?;
        drop(stdin);
        let mut copied = Sha256::new();
        let copied_bytes = receive(
            events,
            None,
            WORKSPACE_ARCHIVE_LIMIT,
            Some(&mut copied),
            &first_failure,
            IMPORT_ERROR,
        )
        .await?;
        ensure!(
            copied_bytes == expected_bytes && copied.finalize() == expected.finalize(),
            "workspace transfer verification failed"
        );
        Ok(())
    }

    async fn sync_providers(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        desired: &[String],
        installation: Option<&str>,
    ) -> Result<()> {
        let current = self
            .detach_absent(authority, name, id, desired, installation)
            .await?;
        for provider in desired {
            if !current.contains(provider) {
                let operation = uuid::Uuid::new_v4().to_string();
                let _: IgnoredProviderResponse = self
                    .rpc(authority, Some(id))
                    .unary(
                        "/openshell.v1.OpenShell/AttachSandboxProvider",
                        ProviderAttachment {
                            sandbox: name.into(),
                            provider: provider.clone(),
                            workspace_scope: self.rpc.scope(),
                            request_id: operation.clone(),
                        },
                        &operation,
                    )
                    .await?;
            }
        }
        let mut targets = desired.iter().map(|name| (name, true)).collect::<Vec<_>>();
        targets.extend(
            current
                .iter()
                .filter(|name| {
                    !desired.contains(name)
                        && (name.starts_with("system-provider-")
                            || name.starts_with("claude-sub-")
                            || name.starts_with("openrouter-")
                            || name.starts_with("tuara-")
                            || installation == Some(name.as_str()))
                })
                .map(|name| (name, false)),
        );
        // Attachment persistence precedes supervisor installation. A new exec
        // must not publish an empty provider snapshot while that install races.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        for (provider, attached) in targets {
            let mut polls = 0;
            loop {
                let status: ProviderStatusResponse = self
                    .rpc(authority, Some(id))
                    .unary(
                        "/openshell.v1.OpenShell/GetSandboxProviderStatus",
                        ProviderStatusRequest {
                            sandbox: name.into(),
                            provider: provider.clone(),
                            workspace_scope: self.rpc.scope(),
                        },
                        &uuid::Uuid::new_v4().to_string(),
                    )
                    .await?;
                let state = status.status.context("provider readiness missing")?.state;
                if provider_installed(state, attached)? {
                    break;
                }
                ensure!(
                    tokio::time::Instant::now() < deadline,
                    "provider installation timed out"
                );
                tokio::time::sleep(status_pause(polls)).await;
                polls += 1;
            }
        }
        Ok(())
    }

    async fn release_absent_providers(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        keep: &[String],
        installation: Option<&str>,
    ) -> Result<()> {
        if self.absent(authority, name, id).await? {
            return Ok(());
        }
        self.detach_absent(authority, name, id, keep, installation)
            .await
            .map(|_| ())
    }

    async fn sandbox(&self, authority: &Authority, name: &str) -> Result<Option<Sandbox>> {
        let lookup = self
            .rpc(authority, None)
            .unary_status::<_, PlacedResponse>(
                "/openshell.v1.OpenShell/GetSandbox",
                wire::Get {
                    name: name.into(),
                    workspace_scope: self.rpc.scope(),
                },
                &uuid::Uuid::new_v4().to_string(),
            )
            .await?;
        let found = match lookup {
            Ok(response) => response
                .sandbox
                .context("OpenShell response omitted sandbox")?,
            Err(status) if status.code() == tonic::Code::NotFound => return Ok(None),
            Err(status) => {
                return Err(crate::openshell::rpc::status_error(
                    "OpenShell lookup returned",
                    &status,
                ));
            }
        };
        let id = found
            .metadata
            .as_ref()
            .filter(|meta| meta.name == name)
            .map(|meta| meta.id.clone())
            .context("OpenShell sandbox identity missing")?;
        let status = found.status.unwrap_or_default();
        Ok(Some(Sandbox {
            id,
            phase: phase(status.phase),
            unschedulable: unschedulable(&status.conditions),
        }))
    }

    async fn create(&self, authority: &Authority, spec: &Create<'_>) -> Result<Sandbox> {
        self.create_with_start_image(authority, spec)
            .await
            .map(|(sandbox, _)| sandbox)
    }

    async fn admit_create(&self, authority: &Authority, spec: &Create<'_>) -> Result<Admitted> {
        ensure!(
            super::placement::valid_name(spec.name) && !spec.command.is_empty(),
            "invalid placement {}",
            spec.name
        );
        let operation = spec
            .request_id
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        // Keep the gateway status so the owner can tell a refused replay apart,
        // and the response headers, which carry the start image.
        let created: tonic::Response<PlacedResponse> = self
            .rpc(authority, None)
            .unary_response(
                "/openshell.v1.OpenShell/CreateSandbox",
                PlacementCreate {
                    spec: Some(PlacementSpec {
                        policy: Some(spec.policy.clone()),
                        providers: spec.providers.to_vec(),
                        command: spec.command.iter().map(|part| (*part).to_owned()).collect(),
                    }),
                    name: spec.name.into(),
                    workload_template: spec.template.into(),
                    workspace_scope: self.rpc.scope(),
                    request_id: operation.clone(),
                },
                &operation,
            )
            .await?
            .map_err(|status| {
                crate::openshell::rpc::status_error("OpenShell access returned", &status)
            })?;
        // Access recomputes this header on replay; it is not the original receipt.
        let replayed = created
            .metadata()
            .get("openshell-replayed")
            .is_some_and(|value| value == "true");
        let start_image = if replayed {
            None
        } else {
            start_image(created.metadata())
        };
        let id = created
            .into_inner()
            .sandbox
            .and_then(|sandbox| sandbox.metadata)
            .filter(|meta| meta.name == spec.name && uuid::Uuid::parse_str(&meta.id).is_ok())
            .map(|meta| meta.id)
            .context("OpenShell create omitted the sandbox identity")?;
        Ok(Admitted {
            sandbox_id: id,
            start_image,
        })
    }

    async fn create_with_start_image(
        &self,
        authority: &Authority,
        spec: &Create<'_>,
    ) -> Result<(Sandbox, Option<serde_json::Value>)> {
        let Admitted {
            sandbox_id: id,
            start_image,
        } = self.admit_create(authority, spec).await?;
        self.wait_ready(authority, spec.name, &id).await?;
        Ok((
            Sandbox {
                id,
                phase: Phase::Ready,
                unschedulable: false,
            },
            start_image,
        ))
    }

    async fn start(&self, authority: &Authority, name: &str, id: &str) -> Result<()> {
        let mut current = self
            .sandbox(authority, name)
            .await?
            .context("sandbox is missing")?;
        ensure!(
            current.id == id,
            "sandbox identity changed; explicit recovery is required"
        );
        if current.phase == Phase::Stopping {
            current = self
                .wait(authority, name, |s| {
                    s.id != id || s.phase != Phase::Stopping
                })
                .await?;
        }
        ensure!(current.id == id, "OpenShell sandbox identity changed");
        if current.phase == Phase::Failed {
            // A failed startup must be stopped before OpenShell accepts another start.
            // Keep the same sandbox and storage while reconciling that generation.
            current = match self.stop(authority, name, id).await {
                Ok(stopped) => stopped,
                Err(error) => {
                    // An automatic restart may race the failed-phase observation.
                    // Keep waiting for that same sandbox instead of stopping it again.
                    match self.sandbox(authority, name).await {
                        Ok(Some(restarted))
                            if restarted.id == id
                                && matches!(restarted.phase, Phase::Starting | Phase::Ready) =>
                        {
                            restarted
                        }
                        _ => return Err(error),
                    }
                }
            };
            ensure!(current.id == id, "OpenShell sandbox identity changed");
        }
        // An admitted create is already booting while it reports Provisioning.
        // Starting it again is refused by the gateway and must not invalidate it.
        if !matches!(
            current.phase,
            Phase::Provisioning | Phase::Ready | Phase::Starting
        ) {
            self.lifecycle(authority, "/openshell.v1.OpenShell/StartSandbox", name, id)
                .await?;
        }
        self.wait_ready(authority, name, id).await
    }

    async fn stop(&self, authority: &Authority, name: &str, id: &str) -> Result<Sandbox> {
        // As in `delete`: a sandbox the gateway no longer shows this owner, gone or
        // no longer authorized, can never be stopped by it, so it is stopped here.
        if self.absent(authority, name, id).await? {
            return Ok(Sandbox {
                id: id.to_owned(),
                phase: Phase::Stopped,
                unschedulable: false,
            });
        }
        self.lifecycle(authority, "/openshell.v1.OpenShell/StopSandbox", name, id)
            .await?;
        self.wait(authority, name, |s| s.id != id || s.phase == Phase::Stopped)
            .await
    }

    async fn delete(&self, authority: &Authority, name: &str, id: &str) -> Result<()> {
        self.delete_with_request(authority, name, id, &uuid::Uuid::new_v4().to_string())
            .await
    }

    async fn delete_with_request(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        request_id: &str,
    ) -> Result<()> {
        if self.absent(authority, name, id).await? {
            return Ok(());
        }
        let operation = request_id.to_owned();
        let result: std::result::Result<wire::Deleted, tonic::Status> = self
            .rpc(authority, Some(id))
            .unary_status(
                "/openshell.v1.OpenShell/DeleteSandbox",
                wire::Delete {
                    name: name.into(),
                    workspace_scope: self.rpc.scope(),
                    allow_missing: true,
                    request_id: operation.clone(),
                },
                &operation,
            )
            .await?;
        result.map_err(|status| {
            crate::openshell::rpc::status_error("OpenShell access returned", &status)
        })?;
        Ok(())
    }

    async fn exec(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        command: Vec<String>,
        stdin: Vec<u8>,
    ) -> Result<()> {
        self.execute(authority, name, id, command, stdin, 1024 * 1024)
            .await
            .map(|_| ())
    }

    async fn forward(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        port: u16,
        input: adam::BoxStream<'static, bytes::Bytes>,
    ) -> Result<Inbound> {
        self.rpc(authority, Some(id))
            .forward(name, port, input)
            .await
    }

    async fn hold_model_call(&self) -> Result<Option<super::model_relay::ModelCallHold>> {
        self.rpc.hold_model_call().await
    }
}

impl SandboxAccess {
    async fn detach_absent(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        desired: &[String],
        installation: Option<&str>,
    ) -> Result<Vec<String>> {
        let current: AttachedProviders = self
            .rpc(authority, Some(id))
            .unary(
                "/openshell.v1.OpenShell/ListSandboxProviders",
                ProviderList {
                    sandbox: name.into(),
                    workspace_scope: self.rpc.scope(),
                    page_size: 100,
                },
                &uuid::Uuid::new_v4().to_string(),
            )
            .await?;
        let current = current
            .providers
            .into_iter()
            .filter_map(|provider| provider.metadata.map(|metadata| metadata.name))
            .collect::<Vec<_>>();
        for provider in &current {
            let managed = provider.starts_with("system-provider-")
                || provider.starts_with("github-repo-")
                || provider.starts_with("github-user-")
                || provider.starts_with("claude-sub-")
                || provider.starts_with("openrouter-")
                || provider.starts_with("tuara-")
                || installation == Some(provider.as_str());
            if managed && !desired.contains(provider) {
                let operation = uuid::Uuid::new_v4().to_string();
                let _: IgnoredProviderResponse = self
                    .rpc(authority, Some(id))
                    .unary(
                        "/openshell.v1.OpenShell/DetachSandboxProvider",
                        ProviderAttachment {
                            sandbox: name.into(),
                            provider: provider.clone(),
                            workspace_scope: self.rpc.scope(),
                            request_id: operation.clone(),
                        },
                        &operation,
                    )
                    .await?;
            }
        }
        Ok(current)
    }

    async fn execute(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        command: Vec<String>,
        stdin: Vec<u8>,
        limit: usize,
    ) -> Result<Vec<u8>> {
        let mut stdout = Vec::new();
        let run = self
            .stream(authority, name, id, command, stdin, 300, &mut |bytes| {
                ensure!(
                    stdout.len().saturating_add(bytes.len()) <= limit,
                    "sandbox helper output exceeds limit"
                );
                stdout.extend_from_slice(bytes);
                Ok(())
            })
            .await?;
        ensure!(
            run.exit_code == 0,
            "sandbox command exited {}: {}",
            run.exit_code,
            String::from_utf8_lossy(&run.stderr)
                .chars()
                .take(300)
                .collect::<String>()
        );
        Ok(stdout)
    }

    /// Runs one command, handing each stdout chunk to `stdout`, and returns how
    /// it ended with the first 4 KiB of stderr.
    #[allow(clippy::too_many_arguments)]
    async fn stream(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        command: Vec<String>,
        stdin: Vec<u8>,
        timeout_seconds: i64,
        stdout: &mut (dyn FnMut(&[u8]) -> Result<()> + Send),
    ) -> Result<crate::minion_owner::placement::Run> {
        let operation = uuid::Uuid::new_v4().to_string();
        let rpc = self.rpc(authority, Some(id));
        let (sender, mut events) = rpc
            .exec(wire::Exec {
                sandbox: name.into(),
                command,
                workdir: "/sandbox".into(),
                stdin,
                no_login_shell: true,
                request_id: operation,
                workspace_scope: self.rpc.scope(),
                execution_timeout: Some(wire::Duration {
                    seconds: timeout_seconds,
                    nanos: 0,
                }),
                ..Default::default()
            })
            .await?;
        drop(sender);
        let mut stderr = Vec::new();
        while let Some(event) = events.message().await? {
            match event.payload {
                Some(wire::event::Payload::Stdout(bytes)) => stdout(&bytes.data)?,
                Some(wire::event::Payload::Stderr(bytes)) if stderr.len() < 4096 => {
                    stderr.extend(bytes.data);
                }
                Some(wire::event::Payload::Exit(exit)) => {
                    return Ok(crate::minion_owner::placement::Run {
                        exit_code: exit.exit_code,
                        stderr,
                    });
                }
                _ => {}
            }
        }
        bail!("sandbox command returned no exit status")
    }
}

#[cfg(test)]
mod legacy_export_tests {
    use super::{SOURCE_EXPORT, source_export_command};

    #[test]
    fn a_waiting_legacy_launcher_is_exported_without_being_ended() {
        let command = source_export_command();
        assert_eq!(&command[..2], ["/bin/sh", "-c"]);
        // Only the bootstrap directly beneath the sandbox supervisor counts; wrapped
        // sandboxes run it beneath `kata-workspace run` and keep quiesce-export.
        assert!(SOURCE_EXPORT.contains(r#"= 1 ] || continue"#));
        assert!(SOURCE_EXPORT.contains("grep -qx system-bootstrap"));
        // Ending the launcher would end the sandbox's main process and this stream.
        assert!(!SOURCE_EXPORT.contains("kill"));
        assert!(SOURCE_EXPORT.contains("[ ! -s /tmp/system-agent.start ]"));
        assert!(SOURCE_EXPORT.contains("exec /usr/local/bin/kata-workspace export"));
        assert!(
            SOURCE_EXPORT
                .trim_end()
                .ends_with("exec /usr/local/bin/kata-workspace quiesce-export")
        );
        let syntax = std::process::Command::new("/bin/sh")
            .args(["-n", "-c", SOURCE_EXPORT])
            .status()
            .expect("run sh");
        assert!(syntax.success(), "export command must parse");
    }
}
