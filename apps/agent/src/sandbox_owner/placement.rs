//! The provider-neutral surface through which the owner places whole thread and
//! team environments. OpenShell through sandbox-access is the one implementation;
//! another provider implements the same operations.
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// A UUID actor for System's own team placement (no human starts a workspace).
/// Studio authorizes it only for the project's team workspace.
pub const SYSTEM_PLACEMENT_ACTOR: &str = "00000000-0000-4000-8000-000000000001";

/// The Studio authorization context every placement call carries.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Authority {
    #[serde(default)]
    pub runtime: crate::openshell::runtime::Runtime,
    /// Thread starter, or [`SYSTEM_PLACEMENT_ACTOR`] for a team workspace.
    pub actor: String,
    pub organization: String,
    /// The thread's conversation, or the project for a team workspace.
    pub conversation: String,
    /// The named size; the base template is Standard. A step-up changes it.
    #[serde(
        default,
        skip_serializing_if = "super::delivery::size::Size::is_standard"
    )]
    pub size: super::delivery::size::Size,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Provisioning,
    Ready,
    Stopping,
    Stopped,
    Starting,
    Failed,
    /// The main process ended with success. The provider may still run the
    /// container it ended in, and then refuses a start until that is stopped.
    Completed,
    /// The provider accepted deletion; the environment never serves again.
    Deleting,
    Other,
}

/// Provider-visible state of one environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sandbox {
    pub id: String,
    pub phase: Phase,
    /// The provider has no node that can take it yet, as while its node pool
    /// scales up.
    pub unschedulable: bool,
    /// The provider put its start to sleep: nothing of it runs or asks for a node until
    /// it is started again, although it is still reported as starting.
    pub asleep: bool,
    /// The provider says that its start is under way, from the request until it is up. It
    /// ends one that takes too long by itself.
    pub coming_up: bool,
    /// What the provider says went wrong, when it says so in a form the owner acts on.
    pub trouble: Option<Trouble>,
}

/// A provider-reported cause that decides whether a sandbox can still serve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The controller could not allocate storage within the workspace quota.
    Quota,
    /// It did not start before the provider's own deadline, for example because no node
    /// had room. The provider stopped it; its disk is untouched and it can start again.
    StartTimedOut,
    /// The cluster no longer has the sandbox behind the provider's record.
    Gone,
    /// The volume behind its disk no longer exists.
    DiskLost,
}

/// Identity returned by create admission, independent of readiness.
pub struct Admitted {
    pub sandbox_id: String,
    pub start_image: Option<serde_json::Value>,
}

/// The `oom_kill` count in a cgroup v2 `memory.events` file.
pub fn oom_kill_count(events: &str) -> Option<u64> {
    events.lines().find_map(|line| {
        line.strip_prefix("oom_kill ")
            .and_then(|count| count.trim().parse().ok())
    })
}

/// The sandbox's own workspace helper answered and refused to export the workspace (for
/// example an older image's helper that cannot carry an absolute link). Unlike a transport
/// failure, asking again gets the same answer.
#[derive(Debug)]
pub struct HelperRefused {
    pub exit_code: i32,
    pub stderr: String,
}

impl std::fmt::Display for HelperRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "workspace preflight exited {}: {}",
            self.exit_code,
            self.stderr.trim()
        )
    }
}

impl std::error::Error for HelperRefused {}

/// The operator-pinned workload template (image and resources) for each environment.
pub const THREAD_TEMPLATE: &str = "thread-minion";
pub const WORKSPACE_TEMPLATE: &str = "team-workspace";

/// What to run in a new environment.
pub struct Create<'a> {
    /// Durable operation identity for a reconciled transfer; fresh placements may omit it.
    pub request_id: Option<&'a str>,
    pub name: &'a str,
    pub template: &'a str,
    pub policy: &'a system_sandbox_placement_policy::SandboxPolicy,
    pub providers: &'a [String],
    pub command: &'a [&'a str],
}

/// How a [`Placement::run`] command ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub exit_code: i32,
    /// The last bytes the command wrote to stderr.
    pub stderr: Vec<u8>,
}

/// Byte stream from a forwarded sandbox port.
pub type Inbound = adam::BoxStream<'static, Result<bytes::Bytes, adam::BoxError>>;

#[async_trait]
pub trait Placement: Send + Sync {
    /// Reads a bounded helper response without interpreting its output as commands.
    async fn capture(
        &self,
        _authority: &Authority,
        _name: &str,
        _id: &str,
        _command: Vec<String>,
    ) -> Result<Vec<u8>> {
        anyhow::bail!("placement does not support helper responses")
    }

    /// Requests to move this environment to the Docker-capable runtime.
    async fn docker_requests(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
    ) -> Result<Vec<String>> {
        let bytes = self
            .capture(
                authority,
                name,
                id,
                vec![
                    "/usr/local/bin/kata-workspace".into(),
                    "capabilities".into(),
                ],
            )
            .await?;
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Request {
            version: u32,
            capability: String,
            command_id: String,
        }
        let requests: Vec<Request> = serde_json::from_slice(&bytes)?;
        let mut ids = Vec::new();
        for request in requests {
            anyhow::ensure!(
                request.version == 1
                    && request.capability == "docker"
                    && uuid::Uuid::parse_str(&request.command_id).is_ok(),
                "invalid Docker capability request"
            );
            ids.push(request.command_id);
        }
        Ok(ids)
    }

    /// The Docker command that made request `request`, as the sandbox recorded it
    /// (redacted and bounded there), or `None`: an image older than that record has
    /// no such helper operation, and the move never waits on it.
    async fn docker_trigger(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        request: &str,
    ) -> Option<String> {
        let bytes = self
            .capture(
                authority,
                name,
                id,
                vec![
                    "/usr/local/bin/kata-workspace".into(),
                    "capability-command".into(),
                    request.into(),
                ],
            )
            .await
            .ok()?;
        let command: Option<String> = serde_json::from_slice(&bytes).ok()?;
        command
            .map(|command| bounded_trigger(&command))
            .filter(|c| !c.is_empty())
    }

    /// Processes the memory limit has killed in this environment so far, from its
    /// memory cgroup. A new sandbox starts at zero, so a step-up resets it.
    async fn oom_kills(&self, authority: &Authority, name: &str, id: &str) -> Result<u64> {
        let bytes = self
            .capture(
                authority,
                name,
                id,
                vec!["cat".into(), "/sys/fs/cgroup/memory.events".into()],
            )
            .await?;
        oom_kill_count(&String::from_utf8_lossy(&bytes))
            .context("the memory cgroup reports no oom_kill count")
    }

    /// Counts the complete live export without quiescing; transfer validates frozen bytes.
    async fn preflight_workspace(&self, _source: &Authority, _name: &str, _id: &str) -> Result<()> {
        anyhow::bail!("placement does not support workspace preflight")
    }

    /// Checks, without stopping anything, that the source's files fit one copy by the
    /// pinned helper's rules, whatever helper the source carries (`MEASURE_WORKSPACE`).
    async fn measure_workspace(&self, _source: &Authority, _name: &str, _id: &str) -> Result<()> {
        anyhow::bail!("placement does not support workspace measure")
    }

    /// Quiesces and exports the source in one admitted execution, then verifies its copy.
    async fn transfer_workspace(
        &self,
        _source: &Authority,
        _source_name: &str,
        _source_id: &str,
        _target: &Authority,
        _target_name: &str,
        _target_id: &str,
    ) -> Result<()> {
        anyhow::bail!("placement does not support workspace transfer")
    }

    async fn sync_providers(
        &self,
        _authority: &Authority,
        _name: &str,
        _id: &str,
        _desired: &[String],
        _installation: Option<&str>,
    ) -> Result<()> {
        anyhow::bail!("provider reconciliation is not implemented")
    }
    /// Detach managed providers that are no longer desired. Does not attach
    /// and does not wait for a running supervisor, so a stopped sandbox can
    /// release a credential.
    async fn release_absent_providers(
        &self,
        _authority: &Authority,
        _name: &str,
        _id: &str,
        _keep: &[String],
        _installation: Option<&str>,
    ) -> Result<()> {
        Ok(())
    }
    /// Tells the placement service that one hosted model call is in progress, from
    /// before the call is sent to the model broker until its response has reached the
    /// sandbox, so that a stop of the service waits for the call. The call is in
    /// progress until the returned hold is dropped.
    /// - `Ok(None)`: there is no hold to take (a placement without the service, or a
    ///   service that gave neither a hold nor a refusal). The call goes ahead.
    /// - `Err`: the service is stopping or did not answer. The response could not reach
    ///   the sandbox, so the call must not be sent.
    async fn hold_model_call(&self) -> Result<Option<super::model_relay::ModelCallHold>> {
        Ok(None)
    }
    async fn sandbox(&self, authority: &Authority, name: &str) -> Result<Option<Sandbox>>;
    /// Admits a create and returns its authoritative identity without waiting for Ready.
    async fn admit_create(&self, authority: &Authority, spec: &Create<'_>) -> Result<Admitted>;
    /// Creates a new environment and waits until it serves; never adopts a name.
    async fn create(&self, authority: &Authority, spec: &Create<'_>) -> Result<Sandbox>;
    /// [`Placement::create`], with the image the provider reports the new
    /// thread environment started from. The report
    /// is the provider's decision, never inferred by the owner.
    async fn create_with_start_image(
        &self,
        authority: &Authority,
        spec: &Create<'_>,
    ) -> Result<(Sandbox, Option<serde_json::Value>)> {
        Ok((self.create(authority, spec).await?, None))
    }
    /// Starts the exact recorded environment if stopped and waits until it serves.
    async fn start(&self, authority: &Authority, name: &str, id: &str) -> Result<()>;
    async fn stop(&self, authority: &Authority, name: &str, id: &str) -> Result<Sandbox>;
    /// Deletes the exact recorded environment; an already missing one is deleted.
    async fn delete(&self, authority: &Authority, name: &str, id: &str) -> Result<()>;
    /// Deletes with the owner's persisted mutation identity.
    async fn delete_with_request(
        &self,
        _authority: &Authority,
        _name: &str,
        _id: &str,
        _request_id: &str,
    ) -> Result<()> {
        anyhow::bail!("placement does not support journaled deletion")
    }
    /// Runs a command to completion with the given stdin; fails on a nonzero exit.
    async fn exec(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        command: Vec<String>,
        stdin: Vec<u8>,
    ) -> Result<()>;
    /// Opens one TCP connection to a port inside the environment.
    async fn forward(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        port: u16,
        input: adam::BoxStream<'static, bytes::Bytes>,
    ) -> Result<Inbound>;

    /// Writes one owner-prepared file atomically at an absolute guest path.
    async fn upload(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        local: &Path,
        remote: &str,
    ) -> Result<()> {
        anyhow::ensure!(
            remote.starts_with("/sandbox/") && !remote.split('/').any(|part| part == ".."),
            "uploads stay inside /sandbox"
        );
        let started = std::time::Instant::now();
        let bytes = tokio::fs::read(local).await?;
        let size = bytes.len();
        let script =
            r#"set -eu; umask 077; mkdir -p "$(dirname "$1")"; cat > "$1.part"; mv "$1.part" "$1""#;
        self.exec(
            authority,
            name,
            id,
            ["/bin/sh", "-c", script, "upload", remote]
                .map(str::to_owned)
                .to_vec(),
            bytes,
        )
        .await?;
        tracing::info!(
            target: "step_timing",
            flow = "upload",
            remote,
            bytes = size,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "step timing"
        );
        Ok(())
    }

    /// Uploads every regular file below `local` to `remote/<relative path>`.
    async fn upload_tree(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        local: &Path,
        remote: &str,
    ) -> Result<()> {
        let mut pending = vec![local.to_path_buf()];
        let mut files = Vec::new();
        while let Some(path) = pending.pop() {
            if path.is_dir() {
                for entry in std::fs::read_dir(&path)? {
                    pending.push(entry?.path());
                }
            } else {
                let relative = path.strip_prefix(local)?.to_str().map(str::to_owned);
                let relative =
                    relative.ok_or_else(|| anyhow::anyhow!("upload path must be UTF-8"))?;
                files.push((path, format!("{}/{relative}", remote.trim_end_matches('/'))));
            }
        }
        // Each file is written atomically to its own path, so they are independent: a
        // few at once instead of one round trip per file. The first failure fails the
        // tree and drops the uploads of its batch still running; the caller's boot is
        // discarded.
        for batch in files.chunks(TREE_UPLOADS_AT_ONCE) {
            futures::future::try_join_all(
                batch
                    .iter()
                    .map(|(path, target)| self.upload(authority, name, id, path, target)),
            )
            .await?;
        }
        Ok(())
    }
}

/// How many files of one tree upload the owner places at once. Each is one command
/// through sandbox access, so this stays small against the tenant's operation limit.
const TREE_UPLOADS_AT_ONCE: usize = 4;

/// Provider-safe sandbox names: lowercase letters, digits and '-'.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 19
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The gateway's hint on a start refused because the sandbox is in an Error
/// phase it only restarts after a stop (a failed main process restarts directly).
const STOP_BEFORE_START: &str = "stop the sandbox before retrying start";
/// A sandbox whose main process completed keeps its container running, and the
/// provider refuses to start it again until it is stopped. Each driver names
/// itself first: "Podman sandbox is already running generation", "Docker sandbox
/// is already running generation", "VM sandbox is already running generation".
const ALREADY_RUNNING: &str = "sandbox is already running generation";

/// Whether the provider refused a start until the sandbox is stopped.
pub fn start_needs_stop(error: &anyhow::Error) -> bool {
    let message = format!("{error:#}");
    error
        .downcast_ref::<tonic::Status>()
        .is_some_and(|status| status.code() == tonic::Code::FailedPrecondition)
        && (message.contains(STOP_BEFORE_START) || message.contains(ALREADY_RUNNING))
}

/// Whether the provider refused a start because the sandbox's container still
/// runs an earlier start.
pub fn already_running(error: &anyhow::Error) -> bool {
    start_needs_stop(error) && format!("{error:#}").contains(ALREADY_RUNNING)
}

/// How soon the owner looks again at a sandbox the gateway holds in `Starting`.
const HELD_STARTING_RETRY: std::time::Duration = std::time::Duration::from_secs(30);

/// The gateway holds the sandbox in `Starting` while its container still runs an
/// earlier start: it refuses the start for that reason and refuses a stop because
/// the sandbox is starting. Only its own start deadline ends that state, so the
/// owner looks again later and waits no further now.
fn held_starting() -> anyhow::Error {
    super::backoff::Waiting {
        delay: HELD_STARTING_RETRY,
        state: "the gateway holds the sandbox in Starting while its container runs an earlier start; it can be stopped after the gateway's start deadline",
    }
    .into()
}

/// Starts the exact recorded environment. A sandbox whose container exited into
/// an Error phase, or whose main process completed while its container still
/// runs, is refused a start until it is stopped, so stop it, keeping its files,
/// and start it again instead of retrying the refused start forever.
pub async fn start(
    placement: &dyn Placement,
    authority: &Authority,
    name: &str,
    id: &str,
) -> Result<()> {
    match placement.start(authority, name, id).await {
        Err(error) if start_needs_stop(&error) => {
            let running = already_running(&error);
            let current = placement
                .sandbox(authority, name)
                .await?
                .context("sandbox is missing")?;
            ensure!(current.id == id, "sandbox identity changed");
            // A sandbox that is starting after another refusal is on its way. One
            // that is starting while its container runs an earlier start is not:
            // ask for the stop, which the gateway takes once it leaves `Starting`.
            if current.phase == Phase::Ready
                || (!running && matches!(current.phase, Phase::Provisioning | Phase::Starting))
            {
                return placement.start(authority, name, id).await;
            }
            if let Err(error) = placement.stop(authority, name, id).await {
                // An automatic restart can begin after the lookup. Only a state
                // refusal can be resolved by observing that same sandbox start.
                if error
                    .downcast_ref::<tonic::Status>()
                    .is_some_and(|status| status.code() == tonic::Code::FailedPrecondition)
                    && let Ok(Some(current)) = placement.sandbox(authority, name).await
                    && current.id == id
                    && matches!(
                        current.phase,
                        Phase::Provisioning | Phase::Starting | Phase::Ready
                    )
                {
                    if running && current.phase != Phase::Ready {
                        return Err(held_starting());
                    }
                    return placement.start(authority, name, id).await;
                }
                return Err(error);
            }
            placement.start(authority, name, id).await
        }
        started => started,
    }
}

/// Studio takes a move's trigger of at most this many characters.
const TRIGGER_CHARS: usize = 160;

/// A recorded Docker command as one bounded line; the sandbox already redacted it.
pub(super) fn bounded_trigger(command: &str) -> String {
    let line = command.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= TRIGGER_CHARS {
        return line;
    }
    let mut short: String = line.chars().take(TRIGGER_CHARS - 1).collect();
    short.push('…');
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_completed_sandbox_is_stopped_before_starting_again_on_every_driver() {
        let refused = |message: &str| {
            crate::openshell::rpc::status_error(
                "OpenShell access returned",
                &tonic::Status::failed_precondition(message.to_owned()),
            )
        };
        // Foundry (Podman) and a `cargo dev` stack (Docker), 11 November 2026.
        for driver in ["Podman", "Docker", "VM"] {
            let error = refused(&format!(
                "start sandbox failed: {driver} sandbox is already running generation \
                 c58fba43-69e0-40b9-9b70-72104ee52c9e"
            ));
            assert!(start_needs_stop(&error), "{driver}");
            assert!(already_running(&error), "{driver}");
        }
        let error_phase = refused(
            "sandbox must be Stopped to start (current phase: Error); stop the sandbox before retrying start",
        );
        assert!(start_needs_stop(&error_phase));
        assert!(!already_running(&error_phase));
        assert!(!start_needs_stop(&refused("sandbox is being deleted")));
        // The same words outside a state refusal are not a reason to stop.
        assert!(!start_needs_stop(&anyhow::anyhow!(
            "Docker sandbox is already running generation 1"
        )));
    }

    #[test]
    fn names_are_provider_safe() {
        for name in ["tm-0123456789ab", "a", "tw-0123456789ab-2"] {
            assert!(valid_name(name), "{name}");
        }
        for name in ["", "-x", "Upper", "a/b", "a_b", "01234567890123456789"] {
            assert!(!valid_name(name), "{name}");
        }
    }
}
