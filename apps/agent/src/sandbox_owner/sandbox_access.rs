//! OpenShell placement through the tenant's private sandbox-access proxy.
//!
//! Every call uses the owner's own renewable Zitadel token and the Studio
//! authorization context of the thread or team workspace it serves. Access
//! admits only operator-pinned templates with their exact policies and asks Studio to approve
//! each operation; the owner holds no gateway credential.
use super::placement::{Admitted, Authority, Create, Inbound, Phase, Placement, Sandbox, Trouble};
use crate::openshell::{config, rpc::Rpc, wire};
use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use prost::Message;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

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
    #[prost(string, tag = "4")]
    message: String,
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
        self.poll(authority, name, PHASE_WITHIN, done)
            .await?
            .ok_or_else(phase_deadline)
    }

    /// Looks the sandbox up until `done` accepts it. `None` when `within` passed first.
    async fn poll(
        &self,
        authority: &Authority,
        name: &str,
        within: Duration,
        mut done: impl FnMut(&Sandbox) -> bool + Send,
    ) -> Result<Option<Sandbox>> {
        // Lookups share the tenant rate limit, so pending phases use a growing
        // pause. A failed lookup returns to the owner's existing retry pacing.
        let deadline = tokio::time::Instant::now() + within;
        let mut polls = 0;
        loop {
            if let Some(sandbox) = self.sandbox(authority, name).await?
                && done(&sandbox)
            {
                return Ok(Some(sandbox));
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(None);
            }
            tokio::time::sleep(phase_pause(polls)).await;
            polls += 1;
        }
    }

    async fn wait_ready(&self, authority: &Authority, name: &str, id: &str) -> Result<()> {
        let settled = |s: &Sandbox| {
            s.id != id
                || s.unschedulable
                || s.trouble == Some(Trouble::Quota)
                || matches!(s.phase, Phase::Ready | Phase::Failed | Phase::Deleting)
        };
        let began = tokio::time::Instant::now();
        let mut under_way = began;
        let settled_or_stuck = |s: &Sandbox| {
            if s.coming_up {
                under_way = tokio::time::Instant::now();
            }
            s.asleep || settled(s) || under_way.elapsed() >= START_RETRY_AFTER
        };
        let mut sandbox = self
            .poll(authority, name, PHASE_WITHIN, settled_or_stuck)
            .await?
            .ok_or_else(phase_deadline)?;
        if sandbox.asleep || !settled(&sandbox) {
            self.start_again(authority, name, id, sandbox.asleep)
                .await?;
            let left = PHASE_WITHIN.saturating_sub(began.elapsed());
            sandbox = self
                .poll(authority, name, left, settled)
                .await?
                .ok_or_else(phase_deadline)?;
        }
        ensure!(sandbox.id == id, "OpenShell sandbox identity changed");
        // No node ever has room for a sandbox whose disk is gone.
        ensure!(
            sandbox.trouble != Some(Trouble::DiskLost),
            "the volume behind the sandbox's disk no longer exists"
        );
        if sandbox.trouble == Some(Trouble::Quota) {
            return Err(super::capacity::disk_wait());
        }
        if sandbox.unschedulable {
            return Err(super::backoff::no_capacity(
                "OpenShell readiness wait returned",
            ));
        }
        ensure!(
            sandbox.phase == Phase::Ready,
            "OpenShell sandbox failed readiness"
        );
        Ok(())
    }

    /// Asks the gateway to start a sandbox that is still `Starting` once more. A
    /// sandbox whose main process ended, as a workspace's does when a transfer
    /// quiesces it, keeps that phase with nothing running until the gateway's own
    /// deadline minutes later. The gateway repeats the start of a `Starting`
    /// sandbox for the same generation. On Kubernetes that removes the pod, and with it
    /// the node and the image it loads, so one that is `coming_up` is left alone.
    /// A refusal because the sandbox's container still runs an earlier start ends the
    /// wait: the sandbox cannot become ready until it is stopped, and the caller decides
    /// how. Another refusal changes nothing: the wait goes on, unless the start is
    /// `asleep`, which only another start ends.
    async fn start_again(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        asleep: bool,
    ) -> Result<()> {
        let Some(current) = self.sandbox(authority, name).await? else {
            return Ok(());
        };
        if current.id != id || current.phase != Phase::Starting || current.coming_up {
            return Ok(());
        }
        if let Err(error) = self
            .lifecycle(authority, "/openshell.v1.OpenShell/StartSandbox", name, id)
            .await
        {
            tracing::warn!(sandbox = name, error = %format!("{error:#}"), "a sandbox that stayed Starting refused another start");
            if asleep || super::placement::already_running(&error) {
                return Err(error);
            }
        } else {
            tracing::info!(
                sandbox = name,
                "started a sandbox that stayed Starting again"
            );
        }
        Ok(())
    }
}

fn phase_deadline() -> anyhow::Error {
    crate::openshell::rpc::status_error(
        "OpenShell readiness wait returned",
        &tonic::Status::deadline_exceeded(
            "sandbox did not reach the expected phase within four minutes",
        ),
    )
}

/// How long a sandbox may take to reach the phase a lifecycle call asked for.
const PHASE_WITHIN: Duration = Duration::from_secs(240);
/// How long a sandbox may stay `Starting` before the owner asks for its start
/// again. A start on a Standalone host is ready in a few seconds. On Kubernetes it may
/// load its image for minutes; the provider says so (`coming_up`), and this counts from
/// when it last did. Tests wait 2 s.
const START_RETRY_AFTER: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 30 });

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
/// `$1` is the workspace root, `$2` the source's own workspace helper.
///
/// Sandboxes created before the owner wrapped their command in
/// `kata-workspace run` run the delivery bootstrap directly beneath the sandbox
/// supervisor (PID 1). Quiescence cannot track that launcher, so it refuses every
/// export, and ending the launcher ends the sandbox's main process, which fails the
/// sandbox and cancels this stream. While that launcher still waits for its agent
/// nothing runs in the workspace, so thaw it and export it unquiesced, leaving the
/// launcher alone. Every other source is quiesced, then exported.
///
/// The agent harness's own state stays out of the copy whatever helper the source
/// carries (decision workspace-move-leaves-out-harness-state): once nothing runs, it
/// is moved into a `.system-import-` folder, which every helper leaves out of an
/// export, and moved back when the export ends, whether it succeeded or not. A
/// source helper older than oss-openshell-kata d0a452c counts it otherwise, and a
/// large session store failed every copy (Foundry, 1 Dec 2026). What a cut export
/// left aside is moved back first. This shell stays the export's parent, which the
/// helper's quiescence check allows.
const SOURCE_EXPORT: &str = r#"root=$1 helper=$2 aside="$1/.system-import-harness-state"
names="adam.db adam.db-wal adam.db-shm adam.db-journal sandbox cache"
restore() {
  [ -d "$aside" ] && [ ! -L "$aside" ] || return 0
  for name in $names; do
    if { [ -e "$aside/$name" ] || [ -L "$aside/$name" ]; } &&
      ! { [ -e "$root/.adam/$name" ] || [ -L "$root/.adam/$name" ]; }; then
      mv "$aside/$name" "$root/.adam/$name"
    fi
  done
  rmdir "$aside" 2>/dev/null
  return 0
}
hide() {
  [ -d "$root/.adam" ] && [ ! -L "$root/.adam" ] || return 0
  mkdir -m 700 "$aside" 2>/dev/null
  [ -d "$aside" ] && [ ! -L "$aside" ] || return 1
  for name in adam.db adam.db-wal adam.db-shm adam.db-journal; do
    if [ -f "$root/.adam/$name" ] && [ ! -L "$root/.adam/$name" ]; then
      mv "$root/.adam/$name" "$aside/$name" || return 1
    fi
  done
  for name in sandbox cache; do
    if [ -d "$root/.adam/$name" ] && [ ! -L "$root/.adam/$name" ]; then
      mv "$root/.adam/$name" "$aside/$name" || return 1
    fi
  done
}
restore
legacy=
for process in /proc/[0-9]*; do
  [ "$(cut -d' ' -f4 "$process/stat" 2>/dev/null)" = 1 ] || continue
  tr '\0' '\n' < "$process/cmdline" 2>/dev/null | grep -qx system-bootstrap && legacy=1
done
if [ -n "$legacy" ] && [ ! -s /tmp/system-agent.start ]; then
  "$helper" thaw || exit
else
  "$helper" quiesce || exit
fi
trap restore EXIT
trap 'exit 143' TERM
trap 'exit 129' HUP
trap 'exit 130' INT
hide || exit 1
"$helper" export"#;

/// Counts what a workspace copy would carry, without stopping anything, by the rules
/// of the pinned helper (oss-openshell-kata d0a452c): it leaves out the helper's own
/// names, rebuildable caches and build output, the agent harness's own state and
/// runtime-only files. Prints `<entries> <bytes>`. The source's own helper cannot
/// check this: an older one counts the harness state, which grows without end.
/// `$1` is the workspace root.
const MEASURE_WORKSPACE: &str = r#"cd "$1" || exit 1
find . -mindepth 1 \
  \( \( -path ./.system-processes -o -path ./.system-quiesced -o -path './.system-import-*' \) -prune \) -o \
  \( -type d \( -path ./.adam/sandbox -o -path ./.adam/cache -o -path ./.cache \
     -o -path ./.cargo/registry -o -path ./.cargo/git -o -path ./.npm/_cacache \
     -o -path ./.bun/install/cache \) -prune \) -o \
  \( -type d -name target -execdir test -f Cargo.toml \; -prune \) -o \
  \( -type d -name node_modules -execdir test -f package.json \; -prune \) -o \
  \( -type f \( -path ./.adam/adam.db -o -path ./.adam/adam.db-wal \
     -o -path ./.adam/adam.db-shm -o -path ./.adam/adam.db-journal \) \) -o \
  \( -type s -o -type p -o -type c -o -type b \) -o \
  \( -type f -printf 'f %s\n' \) -o -printf 'e\n' |
  awk '{ entries++; if ($1 == "f") bytes += $2 } END { printf "%d %d\n", entries, bytes }'"#;

/// The pinned helper's copy limits (oss-openshell-kata `MAX_BYTES`, `MAX_ENTRIES`).
const COPY_BYTES: u64 = 1024 * 1024 * 1024;
const COPY_ENTRIES: u64 = 100_000;

pub(super) fn measure_workspace_command() -> Vec<String> {
    ["/bin/sh", "-c", MEASURE_WORKSPACE, "measure", "/sandbox"]
        .map(str::to_owned)
        .to_vec()
}

/// Whether a measured workspace fits one copy. Over a limit is the helper's own
/// refusal: asking again gets the same answer until the files change.
pub(super) fn measured_fits(output: &[u8]) -> Result<()> {
    let text = String::from_utf8_lossy(output);
    let mut fields = text.split_whitespace().map(str::parse::<u64>);
    let (Some(Ok(entries)), Some(Ok(bytes)), None) = (fields.next(), fields.next(), fields.next())
    else {
        anyhow::bail!("workspace measure returned no counts");
    };
    let over = if bytes > COPY_BYTES {
        Some(format!(
            "workspace archive byte limit exceeded ({bytes} bytes)"
        ))
    } else if entries > COPY_ENTRIES {
        Some(format!(
            "workspace archive entry limit exceeded ({entries} entries)"
        ))
    } else {
        None
    };
    match over {
        Some(stderr) => Err(super::placement::HelperRefused {
            exit_code: 1,
            stderr,
        }
        .into()),
        None => Ok(()),
    }
}

/// Where a transfer stages its archive in the target. The workspace helper keeps
/// `.system-import-*` names out of every export and import.
const STAGED_ARCHIVE: &str = "/sandbox/.system-import-archive";
/// The most one staging request carries: below the body limit a proxy in front of
/// sandbox access may set (128 MiB on a Standalone host), and large enough that a
/// 1 GiB workspace takes twelve of the tenant's calls. Tests split at 4 MiB.
pub(super) const STAGING_PART: usize = if cfg!(test) { 4 } else { 96 } * 1024 * 1024;
/// How long a request of a transfer under way waits for Access's next admission
/// window when the tenant's calls for the minute are spent, and how often it asks.
const ADMISSION_WAIT: Duration = Duration::from_secs(75);
const ADMISSION_PAUSE: Duration = Duration::from_secs(10);
/// How far the owner may send ahead of the target's acknowledgements. The provider
/// ends an exec whose unread stdin passes 4 MiB.
const STAGING_WINDOW: usize = 1024 * 1024;
/// The block the target acknowledges; a quarter of the window, so a full window
/// always holds a block the target can acknowledge.
const STAGING_BLOCK: usize = 256 * 1024;
/// How long the target may take to acknowledge a block before the transfer fails.
const STAGING_STALL: Duration = Duration::from_secs(120);

/// Appends stdin to the staged archive and writes the size of each block it stored.
/// The first part starts the archive again and removes what an import that was cut
/// short left beside it: the helper's staging directory, `.system-import-<uuid>`,
/// which can hold a whole copy of the workspace. A target that takes a second copy
/// after an owner restart must not keep it.
const STAGE_PART: &str = r#"set -eu
umask 077
if [ "$3" != append ]; then
  rm -rf "${1%/*}"/.system-import-????????-????-????-????-????????????
  : > "$1"
fi
while :; do
  stored=$(head -c "$2" | tee -a "$1" | wc -c)
  [ "$stored" -gt 0 ] || exit 0
  echo "$stored"
done"#;

/// Appends stdin to `$1.part` (started again by the first part) and writes the size of
/// each block it stored, as STAGE_PART does for a transfer. It removes nothing else.
const STAGE_FILE: &str = r#"set -eu
umask 077
mkdir -p "${1%/*}"
if [ "$3" != append ]; then : > "$1.part"; fi
while :; do
  stored=$(head -c "$2" | tee -a "$1.part" | wc -c)
  [ "$stored" -gt 0 ] || exit 0
  echo "$stored"
done"#;

/// Moves a staged upload into place once it holds every byte; removes it otherwise.
const COMMIT_FILE: &str = r#"set -eu
stored=$(wc -c < "$1.part")
if [ "$stored" -ne "$2" ]; then
  rm -f "$1.part"
  echo "staged upload holds $stored of $2 bytes" >&2
  exit 1
fi
mv "$1.part" "$1""#;

/// The largest upload sent as one stdin, held in memory; a larger one streams from disk
/// in acknowledged blocks (`Staging::file`) and can never pass the provider's 4 MiB of
/// unread stdin.
const INLINE_UPLOAD: usize = STAGING_WINDOW;

/// Imports the staged archive once it holds every byte, and removes it either way.
const IMPORT_STAGED: &str = r#"set -eu
stored=$(wc -c < "$1")
if [ "$stored" -ne "$2" ]; then
  rm -f "$1"
  echo "staged workspace archive holds $stored of $2 bytes" >&2
  exit 1
fi
status=0
/usr/local/bin/kata-workspace import < "$1" || status=$?
rm -f "$1"
exit "$status""#;

pub(super) fn stage_part_command(script: &str, path: &str, first: bool) -> Vec<String> {
    [
        "/bin/sh",
        "-c",
        script,
        "stage",
        path,
        &STAGING_BLOCK.to_string(),
        if first { "new" } else { "append" },
    ]
    .map(str::to_owned)
    .to_vec()
}

fn commit_file_command(path: &str, bytes: usize) -> Vec<String> {
    [
        "/bin/sh",
        "-c",
        COMMIT_FILE,
        "commit",
        path,
        &bytes.to_string(),
    ]
    .map(str::to_owned)
    .to_vec()
}

pub(super) fn import_staged_command(bytes: usize) -> Vec<String> {
    [
        "/bin/sh",
        "-c",
        IMPORT_STAGED,
        "import",
        STAGED_ARCHIVE,
        &bytes.to_string(),
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Opens one request of a transfer. A refusal for the tenant's spent minute is
/// waited out: failing here ends the attempt and loses every byte copied so far,
/// and the retry meets the same limit.
async fn admit(
    rpc: &Rpc,
    request: wire::Exec,
) -> Result<(
    tokio::sync::mpsc::Sender<wire::Input>,
    crate::openshell::rpc::ExecEvents,
)> {
    let deadline = tokio::time::Instant::now() + ADMISSION_WAIT;
    loop {
        // A refused request was never admitted; the next one is a new operation.
        let request = wire::Exec {
            request_id: uuid::Uuid::new_v4().to_string(),
            ..request.clone()
        };
        match rpc.exec(request).await {
            Err(error)
                if crate::openshell::rpc::rate_limited(&error)
                    && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(ADMISSION_PAUSE).await;
            }
            admitted => return admitted,
        }
    }
}

/// One staging request: what was sent, and what the target has acknowledged.
struct Part {
    /// Dropped to end the request.
    stdin: Option<tokio::sync::mpsc::Sender<wire::Input>>,
    events: crate::openshell::rpc::ExecEvents,
    sent: usize,
    acknowledged: usize,
    line: Vec<u8>,
    stderr: Vec<u8>,
}

impl Part {
    /// Reads the target's next event. `Some(code)` is its exit.
    async fn progress(&mut self) -> Result<Option<i32>> {
        let event = tokio::time::timeout(STAGING_STALL, self.events.message())
            .await
            .map_err(|_| anyhow::anyhow!("workspace staging made no progress"))??
            .context("workspace staging returned no exit status")?;
        match event.payload {
            Some(wire::event::Payload::Stdout(bytes)) => {
                for byte in bytes.data {
                    if byte != b'\n' {
                        ensure!(
                            byte.is_ascii_digit() && self.line.len() < 20,
                            "workspace staging acknowledgement is invalid"
                        );
                        self.line.push(byte);
                        continue;
                    }
                    let stored: usize = std::str::from_utf8(&self.line)?.parse()?;
                    self.line.clear();
                    self.acknowledged = self
                        .acknowledged
                        .checked_add(stored)
                        .filter(|acknowledged| *acknowledged <= self.sent)
                        .context("workspace staging acknowledged bytes it was not sent")?;
                }
            }
            Some(wire::event::Payload::Stderr(bytes)) => {
                let remaining = 4096 - self.stderr.len();
                self.stderr
                    .extend_from_slice(&bytes.data[..bytes.data.len().min(remaining)]);
            }
            Some(wire::event::Payload::Exit(exit)) => return Ok(Some(exit.exit_code)),
            None => {}
        }
        Ok(None)
    }

    fn exited(&self, code: i32) -> anyhow::Error {
        anyhow::anyhow!(
            "sandbox command exited {}: {}",
            code,
            String::from_utf8_lossy(&self.stderr)
                .chars()
                .take(300)
                .collect::<String>()
        )
    }

    /// Sends one frame once the target has acknowledged enough of the earlier ones.
    async fn send(&mut self, frame: &[u8]) -> Result<()> {
        while self.sent + frame.len() - self.acknowledged > STAGING_WINDOW {
            if let Some(code) = self.progress().await? {
                return Err(self.exited(code));
            }
        }
        self.stdin
            .as_ref()
            .context("workspace staging request closed")?
            .send(wire::Input {
                payload: Some(wire::input::Payload::Stdin(frame.to_vec())),
            })
            .await
            .map_err(|_| anyhow::anyhow!("workspace staging request closed"))?;
        self.sent += frame.len();
        Ok(())
    }

    /// Ends the request and requires the target to have stored every byte sent.
    async fn finish(mut self) -> Result<()> {
        self.stdin = None;
        let code = loop {
            if let Some(code) = self.progress().await? {
                break code;
            }
        };
        if code != 0 {
            return Err(self.exited(code));
        }
        ensure!(
            self.acknowledged == self.sent,
            "workspace staging stored {} of {} bytes",
            self.acknowledged,
            self.sent
        );
        Ok(())
    }
}

/// Bytes on their way into a file in the target, one bounded request at a time.
struct Staging {
    target: String,
    script: &'static str,
    path: String,
    part: Option<Part>,
    parts: usize,
}

impl Staging {
    /// A transfer's archive, staged for `import_staged_command`.
    fn new(target: &str) -> Self {
        Self::staged(target, STAGE_PART, STAGED_ARCHIVE)
    }

    /// One uploaded file, staged beside `path` for `commit_file_command`.
    fn file(target: &str, path: &str) -> Self {
        Self::staged(target, STAGE_FILE, path)
    }

    fn staged(target: &str, script: &'static str, path: &str) -> Self {
        Self {
            target: target.to_owned(),
            script,
            path: path.to_owned(),
            part: None,
            parts: 0,
        }
    }

    async fn open(
        &mut self,
        rpc: &Rpc,
        request: &impl Fn(&str, Vec<String>) -> wire::Exec,
    ) -> Result<&mut Part> {
        if self.part.is_none() {
            let (stdin, events) = admit(
                rpc,
                request(
                    &self.target,
                    stage_part_command(self.script, &self.path, self.parts == 0),
                ),
            )
            .await?;
            self.parts += 1;
            self.part = Some(Part {
                stdin: Some(stdin),
                events,
                sent: 0,
                acknowledged: 0,
                line: Vec::new(),
                stderr: Vec::new(),
            });
        }
        Ok(self.part.as_mut().expect("staging part is open"))
    }

    async fn write(
        &mut self,
        rpc: &Rpc,
        request: &impl Fn(&str, Vec<String>) -> wire::Exec,
        bytes: &[u8],
    ) -> Result<()> {
        for frame in bytes.chunks(65536) {
            let part = self.open(rpc, request).await?;
            part.send(frame).await?;
            if part.sent >= STAGING_PART {
                self.part
                    .take()
                    .expect("staging part is open")
                    .finish()
                    .await?;
            }
        }
        Ok(())
    }

    /// Closes the last request. An empty archive still creates the staged file.
    async fn finish(
        mut self,
        rpc: &Rpc,
        request: &impl Fn(&str, Vec<String>) -> wire::Exec,
    ) -> Result<()> {
        if self.parts == 0 {
            self.open(rpc, request).await?;
        }
        match self.part.take() {
            Some(part) => part.finish().await,
            None => Ok(()),
        }
    }
}

/// Reads an exec to its exit, counting and optionally hashing its output.
async fn drain(
    mut events: crate::openshell::rpc::ExecEvents,
    limit: usize,
    mut digest: Option<&mut sha2::Sha256>,
) -> Result<usize> {
    use sha2::Digest;
    let mut size = 0usize;
    let mut exceeded = false;
    let mut stderr = Vec::new();
    let status = loop {
        let Some(event) = events.message().await? else {
            anyhow::bail!("sandbox command returned no exit status");
        };
        match event.payload {
            Some(wire::event::Payload::Stdout(bytes)) => {
                match size.checked_add(bytes.data.len()) {
                    Some(next) if next <= limit => size = next,
                    // Keep draining: the admitted response must reach its exit.
                    _ => exceeded = true,
                }
                if let Some(digest) = &mut digest {
                    digest.update(&bytes.data);
                }
            }
            Some(wire::event::Payload::Stderr(bytes)) => {
                let remaining = 4096 - stderr.len();
                stderr.extend_from_slice(&bytes.data[..bytes.data.len().min(remaining)]);
            }
            Some(wire::event::Payload::Exit(exit)) => break exit.exit_code,
            None => {}
        }
    };
    // The helper may explain its failure after its output passed the limit:
    // keep that explanation, bounded, beside the limit.
    let exited = (status != 0).then(|| {
        anyhow::anyhow!(
            "sandbox command exited {}: {}",
            status,
            String::from_utf8_lossy(&stderr)
                .chars()
                .take(300)
                .collect::<String>()
        )
    });
    match (exceeded, exited) {
        (true, Some(exited)) => Err(exited.context("sandbox helper output exceeds limit")),
        (true, None) => bail!("sandbox helper output exceeds limit"),
        (false, Some(exited)) => Err(exited),
        (false, None) => Ok(size),
    }
}

pub(super) fn source_export_command() -> Vec<String> {
    [
        "/bin/sh",
        "-c",
        SOURCE_EXPORT,
        "export",
        "/sandbox",
        "/usr/local/bin/kata-workspace",
    ]
    .map(str::to_owned)
    .to_vec()
}

#[cfg(test)]
mod staging_tests {
    use super::STAGE_PART;
    use std::io::Write;

    fn stage(archive: &std::path::Path, mode: &str, bytes: &[u8]) {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", STAGE_PART, "stage"])
            .arg(archive)
            .args(["4", mode])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("run sh");
        child.stdin.take().unwrap().write_all(bytes).unwrap();
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn the_first_part_removes_only_what_a_cut_import_left() {
        let workspace = tempfile::tempdir().unwrap();
        let path = |name: &str| workspace.path().join(name);
        // The helper's staging directory of an import that an owner restart cut.
        let cut = path(".system-import-0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0");
        // The image definitions this transfer keeps until it commits.
        let definitions = path(".system-import-definitions-9bc917d3-cd72-5c32-160a-23f7b40e9b95");
        for directory in [&cut, &definitions] {
            std::fs::create_dir(directory).unwrap();
            std::fs::write(directory.join("file"), "kept or not").unwrap();
        }
        std::fs::write(path("notes.md"), "a workspace file").unwrap();
        let archive = path(".system-import-archive");
        std::fs::write(&archive, "bytes of the cut copy").unwrap();

        stage(&archive, "new", b"abcd");
        assert_eq!(std::fs::read(&archive).unwrap(), b"abcd");
        assert!(!cut.exists());
        assert!(definitions.join("file").exists());
        assert!(path("notes.md").exists());

        // A later part adds to the archive and removes nothing.
        std::fs::create_dir(&cut).unwrap();
        stage(&archive, "append", b"efgh");
        assert_eq!(std::fs::read(&archive).unwrap(), b"abcdefgh");
        assert!(cut.exists());
    }
}

#[cfg(test)]
mod upload_staging_tests {
    use super::{COMMIT_FILE, Chunks, STAGE_FILE, UPLOAD_READ, stdin_overflowed};

    #[test]
    fn only_an_overflowed_stdin_sends_an_upload_again_in_blocks() {
        let overflow =
            anyhow::anyhow!("sandbox command exited 74: ").context("uploading the sandbox agent");
        assert!(stdin_overflowed(&overflow));
        assert!(!stdin_overflowed(&anyhow::anyhow!(
            "sandbox command exited 1: no space"
        )));
        assert!(!stdin_overflowed(&anyhow::anyhow!(
            "OpenShell access returned Unavailable"
        )));
    }

    #[tokio::test]
    async fn a_large_upload_is_never_held_whole() {
        // The agent archive is about 40 MB; the owner's limit on hosted is 64 MiB.
        let file = tempfile::NamedTempFile::new().unwrap();
        let size = 9 * 1024 * 1024 + 7;
        std::fs::write(file.path(), vec![7u8; size]).unwrap();
        let mut chunks = Chunks::open(file.path(), size).await.unwrap();
        let (mut largest, mut total) = (0, 0);
        while let Some(chunk) = chunks.next().await.unwrap() {
            largest = largest.max(chunk.len());
            total += chunk.len();
        }
        assert_eq!(total, size);
        assert!(largest <= UPLOAD_READ, "held {largest} bytes at once");
        assert_eq!(
            chunks.buffer.len(),
            UPLOAD_READ,
            "the only copy is one buffer"
        );
    }

    #[tokio::test]
    async fn a_file_that_changed_size_is_refused() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), vec![1u8; 3 * UPLOAD_READ]).unwrap();
        let mut chunks = Chunks::open(file.path(), 4 * UPLOAD_READ).await.unwrap();
        let ended = loop {
            match chunks.next().await {
                Ok(Some(_)) => continue,
                other => break other,
            }
        };
        assert!(format!("{:#}", ended.unwrap_err()).contains("changed while it was read"));
    }
    use std::io::{Read, Write};

    /// Stages `bytes` as one part with a 4-byte block; returns the acknowledged sizes.
    fn stage(file: &std::path::Path, mode: &str, bytes: &[u8]) -> Vec<usize> {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", STAGE_FILE, "stage"])
            .arg(file)
            .args(["4", mode])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("run sh");
        child.stdin.take().unwrap().write_all(bytes).unwrap();
        let mut acknowledged = String::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut acknowledged)
            .unwrap();
        assert!(child.wait().unwrap().success());
        acknowledged
            .lines()
            .map(|line| line.trim().parse().unwrap())
            .collect()
    }

    fn commit(file: &std::path::Path, bytes: usize) -> bool {
        std::process::Command::new("/bin/sh")
            .args(["-c", COMMIT_FILE, "commit"])
            .arg(file)
            .arg(bytes.to_string())
            .status()
            .unwrap()
            .success()
    }

    #[test]
    fn a_file_is_acknowledged_block_by_block_and_moved_into_place_whole() {
        let sandbox = tempfile::tempdir().unwrap();
        let file = sandbox.path().join("nested/.system-agent.tar.gz");
        let part = sandbox.path().join("nested/.system-agent.tar.gz.part");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&part, "left by a cut upload").unwrap();
        // One block per call: macOS `head` reads ahead from a pipe, the sandbox's does not.
        assert_eq!(stage(&file, "new", b"abcd"), [4]);
        assert_eq!(stage(&file, "append", b"efgh"), [4]);
        assert_eq!(stage(&file, "append", b"ij"), [2]);
        assert_eq!(stage(&file, "append", b"klm"), [3]);
        assert!(!file.exists(), "nothing is in place before the commit");
        assert!(commit(&file, 13));
        assert_eq!(std::fs::read(&file).unwrap(), b"abcdefghijklm");
        assert!(!part.exists());
    }

    #[test]
    fn a_short_upload_is_removed_and_never_moved_into_place() {
        let sandbox = tempfile::tempdir().unwrap();
        let file = sandbox.path().join("agent.tar.gz");
        std::fs::write(&file, "the agent already there").unwrap();
        stage(&file, "new", b"abc");
        assert!(!commit(&file, 4));
        assert_eq!(std::fs::read(&file).unwrap(), b"the agent already there");
        assert!(!sandbox.path().join("agent.tar.gz.part").exists());
    }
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
                        message: String::new(),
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
    /// Answers lookups with `Starting` and these true conditions until a start is asked
    /// for, then `Ready`.
    struct Stuck(
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
        &'static [&'static str],
    );
    impl wiremock::Respond for Stuck {
        fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
            use prost::Message;
            use std::sync::atomic::Ordering;
            let started = if request.url.path().ends_with("/StartSandbox") {
                self.0.fetch_add(1, Ordering::SeqCst);
                true
            } else {
                self.0.load(Ordering::SeqCst) > 0
            };
            let response = super::PlacedResponse {
                sandbox: Some(super::Placed {
                    metadata: Some(crate::openshell::wire::Meta {
                        id: "sandbox-1".into(),
                        name: "tw-project1".into(),
                        ..Default::default()
                    }),
                    status: Some(super::PlacedStatus {
                        phase: if started { 2 } else { 8 },
                        conditions: self
                            .1
                            .iter()
                            .filter(|_| !started)
                            .map(|kind| super::Condition {
                                r#type: (*kind).into(),
                                status: "True".into(),
                                ..Default::default()
                            })
                            .collect(),
                    }),
                }),
            }
            .encode_to_vec();
            let mut frame = vec![0];
            frame.extend_from_slice(&(response.len() as u32).to_be_bytes());
            frame.extend_from_slice(&response);
            wiremock::ResponseTemplate::new(200)
                .insert_header("content-type", "application/grpc")
                .insert_header("grpc-status", "0")
                .set_body_bytes(frame)
        }
    }
    #[tokio::test]
    async fn a_sandbox_that_stays_starting_is_started_again() {
        // Foundry, 11 November 2026: a workspace quiesced for a transfer stayed
        // `Starting` with nothing running until the gateway's five-minute deadline,
        // and the owner waited four of them. Another start had it ready in 2 s.
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let server = wiremock::MockServer::start().await;
        let starts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(Stuck(starts.clone(), &[]))
            .mount(&server)
            .await;
        let access =
            super::SandboxAccess::connect(server.uri(), "eval".into(), identity.path.clone(), None)
                .await
                .unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            access.wait_ready(&super::Authority::default(), "tw-project1", "sandbox-1"),
        )
        .await
        .expect("a sandbox that stays Starting is not waited on for four minutes")
        .expect("the sandbox is ready after its start is repeated");
        assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 1);
    }
    /// A condition's type, status and reason.
    type Said = (&'static str, &'static str, &'static str);
    const COMES_UP: &[Said] = &[
        ("Ready", "False", "DependenciesNotReady"),
        ("Bootstrapping", "True", "SandboxRuntimeGenerationStarting"),
    ];
    const NOTHING: &[Said] = &[("Ready", "False", "DependenciesNotReady")];
    const SILENT: &[Said] = &[];
    const ASLEEP: &[Said] = &[
        ("Ready", "False", "SandboxSuspended"),
        ("Suspended", "True", "PodTerminated"),
    ];
    /// What the gateway says of a container that runs without its supervisor, such as one
    /// whose main process a transfer ended.
    const NOT_CONNECTED: &[Said] = &[("Ready", "False", "SupervisorNotConnected")];

    /// A sandbox that is `Starting` and first says one thing, then after some time another;
    /// `None` is `Ready`. A start makes it `Ready` too. Notes when each start was asked for.
    struct Boot {
        first: &'static [Said],
        lasts: std::time::Duration,
        then: Option<&'static [Said]>,
        began: std::time::Instant,
        starts: std::sync::Arc<std::sync::Mutex<Vec<std::time::Duration>>>,
    }
    impl wiremock::Respond for Boot {
        fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
            use prost::Message;
            let passed = self.began.elapsed();
            let mut starts = self.starts.lock().unwrap();
            if request.url.path().ends_with("/StartSandbox") {
                starts.push(passed);
            }
            let said = match self.then {
                _ if !starts.is_empty() => None,
                _ if passed < self.lasts => Some(self.first),
                then => then,
            };
            let condition = |(kind, status, reason): &Said| super::Condition {
                r#type: (*kind).into(),
                status: (*status).into(),
                reason: (*reason).into(),
                message: String::new(),
            };
            let conditions = said.unwrap_or_default().iter().map(condition).collect();
            let response = super::PlacedResponse {
                sandbox: Some(super::Placed {
                    metadata: Some(crate::openshell::wire::Meta {
                        id: "sandbox-1".into(),
                        name: "tw-project1".into(),
                        ..Default::default()
                    }),
                    status: Some(super::PlacedStatus {
                        phase: if said.is_some() { 8 } else { 2 },
                        conditions,
                    }),
                }),
            }
            .encode_to_vec();
            let mut frame = vec![0];
            frame.extend_from_slice(&(response.len() as u32).to_be_bytes());
            frame.extend_from_slice(&response);
            wiremock::ResponseTemplate::new(200)
                .insert_header("content-type", "application/grpc")
                .insert_header("grpc-status", "0")
                .set_body_bytes(frame)
        }
    }
    /// Waits until that sandbox is ready. Returns when it was asked to start.
    async fn starts_asked_for(
        first: &'static [Said],
        lasts: std::time::Duration,
        then: Option<&'static [Said]>,
    ) -> Vec<std::time::Duration> {
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let server = wiremock::MockServer::start().await;
        let starts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let access =
            super::SandboxAccess::connect(server.uri(), "eval".into(), identity.path.clone(), None)
                .await
                .unwrap();
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(Boot {
                first,
                lasts,
                then,
                began: std::time::Instant::now(),
                starts: starts.clone(),
            })
            .mount(&server)
            .await;
        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            super::super::placement::start(
                &access,
                &super::Authority::default(),
                "tw-project1",
                "sandbox-1",
            ),
        )
        .await
        .expect("it is not waited on for four minutes")
        .expect("it is ready");
        starts.lock().unwrap().clone()
    }
    /// A cluster, 24 December 2026: a workspace had its machine and its containers were up
    /// when the owner asked for its start again after 30 s (2 s here). That removed the pod,
    /// and it began again on another machine.
    #[tokio::test]
    async fn a_start_that_is_under_way_is_never_asked_for_again() {
        let loads = std::time::Duration::from_secs(4);
        let asked = starts_asked_for(COMES_UP, loads, None).await;
        assert!(asked.is_empty(), "{asked:?}");
    }
    /// The provider ended the start, or lost it and names no cause.
    #[tokio::test]
    async fn a_start_that_is_no_longer_under_way_is_asked_for_once_more() {
        let comes_up = std::time::Duration::from_secs(3);
        for then in [ASLEEP, NOTHING] {
            let asked = starts_asked_for(COMES_UP, comes_up, Some(then)).await;
            assert_eq!(asked.len(), 1, "{then:?}");
            assert!(asked[0] >= comes_up, "{then:?}: {asked:?}");
        }
    }
    /// A Standalone host never says that a start is under way: one that hangs there is
    /// asked for again as soon as before.
    #[tokio::test]
    async fn a_start_that_hangs_on_a_standalone_host_is_asked_for_again_as_soon_as_before() {
        let forever = std::time::Duration::from_secs(60);
        for said in [SILENT, NOT_CONNECTED] {
            let asked = starts_asked_for(said, forever, None).await;
            assert_eq!(asked.len(), 1, "{said:?}");
            let soon = std::time::Duration::from_secs(6);
            assert!(asked[0] < soon, "{said:?}: {asked:?}");
        }
    }
    #[tokio::test]
    async fn a_start_the_driver_put_to_sleep_is_repeated_at_once() {
        // 24 December 2026: after five minutes without a machine the driver removes the
        // pod, and the gateway says `Starting` for up to 25 minutes more. The first lookup
        // shows it, so the owner does not first wait for a start that is only slow (2 s
        // here), as it does for one that is under way.
        const SLEEPS: &[&str] = &["Suspended"];
        const BOOTS: &[&str] = &["Bootstrapping"];
        for (shown, at_once) in [(SLEEPS, true), (BOOTS, false)] {
            let identity = system_identity::test_util::IdentityFixture::start().await;
            let server = wiremock::MockServer::start().await;
            let starts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            wiremock::Mock::given(wiremock::matchers::method("POST"))
                .respond_with(Stuck(starts.clone(), shown))
                .mount(&server)
                .await;
            let access = super::SandboxAccess::connect(
                server.uri(),
                "eval".into(),
                identity.path.clone(),
                None,
            )
            .await
            .unwrap();
            let started = tokio::time::timeout(
                std::time::Duration::from_millis(1500),
                super::super::placement::start(
                    &access,
                    &super::Authority::default(),
                    "tw-project1",
                    "sandbox-1",
                ),
            )
            .await;
            assert_eq!(started.is_ok_and(|result| result.is_ok()), at_once);
            let asked = starts.load(std::sync::atomic::Ordering::SeqCst);
            assert_eq!(asked, usize::from(at_once), "{shown:?}");
        }
    }
    /// A gateway with one sandbox whose container still runs the start its main
    /// process ended in, as after a transfer quiesced it. Observed on the Docker
    /// driver (OpenShell 0.1.6-system.6) on 11 November 2026: a start is refused and
    /// leaves the sandbox `Starting`; a stop is taken while it is Completed and
    /// refused while it is `Starting`; a stopped sandbox starts.
    struct Quiesced {
        phase: std::sync::Arc<std::sync::atomic::AtomicI32>,
        calls: std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
    }
    impl wiremock::Respond for Quiesced {
        fn respond(&self, request: &wiremock::Request) -> wiremock::ResponseTemplate {
            use prost::Message;
            use std::sync::atomic::Ordering;
            let refused = |message: &str| {
                wiremock::ResponseTemplate::new(200)
                    .insert_header("content-type", "application/grpc")
                    .insert_header("grpc-status", "9")
                    .insert_header("grpc-message", message)
            };
            let phase = self.phase.load(Ordering::SeqCst);
            if request.url.path().ends_with("/StartSandbox") {
                self.calls.lock().unwrap().push("start");
                if phase != 7 {
                    self.phase.store(8, Ordering::SeqCst);
                    return refused(
                        "start sandbox failed: Docker sandbox is already running generation b128f79d",
                    );
                }
                self.phase.store(2, Ordering::SeqCst);
            } else if request.url.path().ends_with("/StopSandbox") {
                self.calls.lock().unwrap().push("stop");
                if phase == 8 {
                    return refused(
                        "sandbox must be Ready, Completed, Suspended, Error, or in an automatic restart to stop (current phase: Starting)",
                    );
                }
                self.phase.store(7, Ordering::SeqCst);
            }
            let response = super::PlacedResponse {
                sandbox: Some(super::Placed {
                    metadata: Some(crate::openshell::wire::Meta {
                        id: "sandbox-1".into(),
                        name: "tw-project1".into(),
                        ..Default::default()
                    }),
                    status: Some(super::PlacedStatus {
                        phase: self.phase.load(Ordering::SeqCst),
                        conditions: vec![],
                    }),
                }),
            }
            .encode_to_vec();
            let mut frame = vec![0];
            frame.extend_from_slice(&(response.len() as u32).to_be_bytes());
            frame.extend_from_slice(&response);
            wiremock::ResponseTemplate::new(200)
                .insert_header("content-type", "application/grpc")
                .insert_header("grpc-status", "0")
                .set_body_bytes(frame)
        }
    }
    async fn quiesced(
        phase: i32,
    ) -> (
        system_identity::test_util::IdentityFixture,
        wiremock::MockServer,
        super::SandboxAccess,
        std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
    ) {
        let identity = system_identity::test_util::IdentityFixture::start().await;
        let server = wiremock::MockServer::start().await;
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(Quiesced {
                phase: std::sync::Arc::new(std::sync::atomic::AtomicI32::new(phase)),
                calls: calls.clone(),
            })
            .mount(&server)
            .await;
        let access =
            super::SandboxAccess::connect(server.uri(), "eval".into(), identity.path.clone(), None)
                .await
                .unwrap();
        (identity, server, access, calls)
    }
    #[tokio::test]
    async fn a_sandbox_whose_main_process_ended_is_stopped_before_it_is_started() {
        // A start asked first is refused and leaves the sandbox `Starting`, where
        // the gateway takes neither a start nor a stop until its own start deadline
        // (30 minutes unless the installation sets another).
        let (_identity, _server, access, calls) = quiesced(9).await;
        tokio::time::timeout(
            std::time::Duration::from_secs(15),
            super::super::placement::start(
                &access,
                &super::Authority::default(),
                "tw-project1",
                "sandbox-1",
            ),
        )
        .await
        .expect("a quiesced source is ready again in seconds")
        .expect("the stopped sandbox starts");
        assert_eq!(*calls.lock().unwrap(), ["stop", "start"]);
    }
    #[tokio::test]
    async fn a_sandbox_the_gateway_holds_in_starting_is_not_waited_on_for_four_minutes() {
        // An earlier owner asked for the start first. Nothing the owner may ask now
        // changes the phase, so the attempt ends and is tried again later.
        let (_identity, _server, access, calls) = quiesced(8).await;
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            super::super::placement::start(
                &access,
                &super::Authority::default(),
                "tw-project1",
                "sandbox-1",
            ),
        )
        .await
        .expect("a held sandbox ends the attempt once its start is refused again")
        .unwrap_err();
        assert_eq!(
            super::super::backoff::waiting(&error),
            Some(std::time::Duration::from_secs(30)),
            "{error:#}"
        );
        assert_eq!(*calls.lock().unwrap(), ["start", "stop"]);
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
        9 => Phase::Completed,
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

/// OpenShell's Kubernetes driver puts a start to sleep that did not finish within its five
/// minutes: it suspends the sandbox, whose controller removes the pod and says so. The
/// gateway keeps the phase `Starting` and passes the conditions on. A sandbox that is up
/// again can still carry the old condition next to the one that says so.
fn asleep(conditions: &[Condition]) -> bool {
    let is_true = |kind: &str| is_true(conditions, kind);
    let connecting = conditions.iter().any(|condition| {
        condition.r#type == "Ready" && condition.reason == "SupervisorNotConnected"
    });
    is_true("Suspended") && !coming_up(conditions) && !is_true("Ready") && !connecting
}

/// OpenShell's Kubernetes driver says `Bootstrapping` from a start until the pod is ready,
/// also while it waits for a node or loads its image, and never for a stop. It ends such a
/// start itself after five minutes, and the sandbox is then `asleep`. No other driver says it.
fn coming_up(conditions: &[Condition]) -> bool {
    is_true(conditions, "Bootstrapping")
}

fn is_true(conditions: &[Condition], kind: &str) -> bool {
    conditions
        .iter()
        .any(|condition| condition.r#type == kind && condition.status == "True")
}

/// What the scheduler says of a pod whose claim is bound to a volume that was deleted.
/// The claim itself is not looked at: the sandbox controller creates a missing one.
const VOLUME_GONE: &str = "bound to non-existent";

/// The cause the provider names in the sandbox's conditions, if the owner acts on it.
fn trouble(conditions: &[Condition]) -> Option<Trouble> {
    let disk_lost = conditions.iter().any(|condition| {
        condition.r#type == "PodScheduled"
            && condition.status == "False"
            && condition.message.contains(VOLUME_GONE)
    });
    if disk_lost {
        return Some(Trouble::DiskLost);
    }
    conditions
        .iter()
        .filter(|condition| condition.r#type == "Ready" && condition.status == "False")
        .find_map(|condition| match condition.reason.as_str() {
            "ReconcilerError" if condition.message.contains("exceeded quota: ") => {
                Some(Trouble::Quota)
            }
            "ImagePreparationTimedOut" | "ProvisioningTimedOut" => Some(Trouble::StartTimedOut),
            "BackendResourceMissing" | "ComputeResourceMissing" => Some(Trouble::Gone),
            _ => None,
        })
}

#[cfg(test)]
mod scheduling_tests {
    use super::{Condition, Trouble, asleep, coming_up, trouble, unschedulable};

    #[test]
    fn a_refused_disk_is_a_wait_on_the_existing_sandbox() {
        let mut ready = condition("Ready", "False", "ReconcilerError");
        for detail in [
            "requested: persistentvolumeclaims=1, used: persistentvolumeclaims=9, limited: persistentvolumeclaims=9",
            "requested: requests.storage=20Gi, used: requests.storage=180Gi, limited: requests.storage=180Gi",
            "requested: persistentvolumeclaims=1,requests.storage=20Gi, used: persistentvolumeclaims=9,requests.storage=180Gi, limited: persistentvolumeclaims=9,requests.storage=180Gi",
        ] {
            ready.message = format!(
                r#"Error seen: persistentvolumeclaims "workspace-tm-<name>" is forbidden: exceeded quota: sandbox-budget, {detail}"#
            );
            assert_eq!(trouble(std::slice::from_ref(&ready)), Some(Trouble::Quota));
        }
        ready.message = "403 Forbidden".into();
        assert_eq!(trouble(&[ready]), None);
    }

    fn condition(r#type: &str, status: &str, reason: &str) -> Condition {
        Condition {
            r#type: r#type.into(),
            status: status.into(),
            reason: reason.into(),
            message: String::new(),
        }
    }

    #[test]
    fn a_start_timeout_a_lost_sandbox_and_a_lost_disk_are_told_apart() {
        let ready = |reason| [condition("Ready", "False", reason)];
        for reason in ["ImagePreparationTimedOut", "ProvisioningTimedOut"] {
            assert_eq!(trouble(&ready(reason)), Some(Trouble::StartTimedOut));
        }
        for reason in ["BackendResourceMissing", "ComputeResourceMissing"] {
            assert_eq!(trouble(&ready(reason)), Some(Trouble::Gone));
        }
        assert_eq!(trouble(&ready("ContainerExited")), None);
        assert_eq!(trouble(&[]), None);
        let unscheduled = |message: &str| {
            [Condition {
                message: message.into(),
                ..condition("PodScheduled", "False", "Unschedulable")
            }]
        };
        assert_eq!(
            trouble(&unscheduled("0/3 nodes: Insufficient memory.")),
            None
        );
        assert_eq!(
            trouble(&unscheduled(
                "0/1 nodes are available: persistentvolumeclaim \"workspace-tw-1\" bound to \
                 non-existent persistentvolume \"pvc-1\"."
            )),
            Some(Trouble::DiskLost)
        );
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

    #[test]
    fn only_a_start_the_provider_works_on_is_coming_up() {
        let boots = condition("Bootstrapping", "True", "SandboxRuntimeGenerationStarting");
        assert!(coming_up(&[
            condition("Ready", "False", "DependenciesNotReady"),
            boots,
        ]));
        // Asleep, about to sleep, and what a Standalone host says of a container that runs
        // without its supervisor.
        for other in [
            condition("Bootstrapping", "False", ""),
            condition("Suspended", "True", "PodTerminated"),
            condition("Ready", "False", "DependenciesNotReady"),
            condition("Ready", "False", "SupervisorNotConnected"),
        ] {
            assert!(!coming_up(&[other]));
        }
        assert!(!coming_up(&[]));
    }

    #[test]
    fn only_a_suspended_start_that_is_not_coming_up_sleeps() {
        let suspended = || condition("Suspended", "True", "PodTerminated");
        assert!(asleep(&[
            condition("Ready", "False", "SandboxSuspended"),
            suspended(),
        ]));
        for up in [
            condition("Bootstrapping", "True", "SandboxRuntimeGenerationStarting"),
            condition("Ready", "True", "DependenciesReady"),
            condition("Ready", "False", "SupervisorNotConnected"),
        ] {
            assert!(!asleep(&[suspended(), up]));
        }
        assert!(!asleep(&[condition(
            "Suspended",
            "False",
            "PodTerminating"
        )]));
        assert!(!asleep(&[]));
        // The 30 s in which the driver puts it to sleep: no cause is named yet.
        let falling = [condition("Ready", "False", "DependenciesNotReady")];
        assert!(!asleep(&falling) && !unschedulable(&falling));
    }
}

/// How much of a file a streamed upload reads at once.
const UPLOAD_READ: usize = 64 * 1024;

/// Writes stdin beside `$1` and moves it into place once the command's stdin ended.
const UPLOAD_SCRIPT: &str =
    r#"set -eu; umask 077; mkdir -p "$(dirname "$1")"; cat > "$1.part"; mv "$1.part" "$1""#;

/// Whether the provider ended a command because its unread stdin passed its limit.
fn stdin_overflowed(error: &anyhow::Error) -> bool {
    format!("{error:#}").contains("sandbox command exited 74")
}

/// A file read a buffer of [`UPLOAD_READ`] bytes at a time, so an upload never holds
/// more than one buffer of it.
struct Chunks {
    file: tokio::fs::File,
    buffer: Vec<u8>,
    size: usize,
    read: usize,
}

impl Chunks {
    async fn open(local: &Path, size: usize) -> Result<Self> {
        Ok(Self {
            file: tokio::fs::File::open(local).await?,
            buffer: vec![0u8; UPLOAD_READ],
            size,
            read: 0,
        })
    }

    /// The next buffer; `None` at the end, which fails when the file changed size.
    async fn next(&mut self) -> Result<Option<&[u8]>> {
        use tokio::io::AsyncReadExt;
        let read = self.file.read(&mut self.buffer).await?;
        if read == 0 {
            ensure!(
                self.read == self.size,
                "the uploaded file changed while it was read ({} of {} bytes)",
                self.read,
                self.size
            );
            return Ok(None);
        }
        self.read += read;
        Ok(Some(&self.buffer[..read]))
    }
}

impl SandboxAccess {
    /// Sends `local` as the stdin of `command`, streamed from disk a buffer at a time.
    async fn upload_streamed(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        command: Vec<String>,
        local: &Path,
        size: usize,
    ) -> Result<()> {
        let rpc = self.rpc(authority, Some(id));
        let request = wire::Exec {
            sandbox: name.into(),
            command,
            workdir: "/sandbox".into(),
            no_login_shell: true,
            request_id: uuid::Uuid::new_v4().to_string(),
            workspace_scope: self.rpc.scope(),
            execution_timeout: Some(wire::Duration {
                seconds: 300,
                nanos: 0,
            }),
            ..Default::default()
        };
        let (stdin, events) = admit(&rpc, request).await?;
        let mut chunks = Chunks::open(local, size).await?;
        while let Some(chunk) = chunks.next().await? {
            let input = wire::Input {
                payload: Some(wire::input::Payload::Stdin(chunk.to_vec())),
            };
            // A closed request ended the command; its exit status says why.
            if stdin.send(input).await.is_err() {
                break;
            }
        }
        drop(stdin);
        drain(events, 4096, None).await?;
        Ok(())
    }

    /// Streams `local` from disk beside `remote` in acknowledged blocks
    /// (`Staging::file`), one read buffer at a time, and moves the file into place once
    /// every byte of its `size` arrived.
    async fn upload_in_blocks(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        remote: &str,
        local: &Path,
        size: usize,
    ) -> Result<()> {
        let rpc = self.rpc(authority, Some(id));
        let request = |target: &str, command: Vec<String>| wire::Exec {
            sandbox: target.into(),
            command,
            workdir: "/sandbox".into(),
            no_login_shell: true,
            request_id: uuid::Uuid::new_v4().to_string(),
            workspace_scope: self.rpc.scope(),
            execution_timeout: Some(wire::Duration {
                seconds: 300,
                nanos: 0,
            }),
            ..Default::default()
        };
        let mut staging = Staging::file(name, remote);
        let mut chunks = Chunks::open(local, size).await?;
        while let Some(chunk) = chunks.next().await? {
            staging.write(&rpc, &request, chunk).await?;
        }
        let sent = chunks.read;
        staging.finish(&rpc, &request).await?;
        let (stdin, events) = admit(&rpc, request(name, commit_file_command(remote, sent))).await?;
        drop(stdin);
        drain(events, 4096, None).await?;
        Ok(())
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
        if run.exit_code != 0 {
            return Err(super::placement::HelperRefused {
                exit_code: run.exit_code,
                stderr: String::from_utf8_lossy(&run.stderr).into_owned(),
            }
            .into());
        }
        Ok(())
    }
    async fn measure_workspace(&self, source: &Authority, name: &str, id: &str) -> Result<()> {
        let output = self
            .execute(
                source,
                name,
                id,
                measure_workspace_command(),
                Vec::new(),
                4096,
            )
            .await?;
        measured_fits(&output)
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
        use sha2::{Digest, Sha256};

        let request = |name: &str, command: Vec<String>| wire::Exec {
            sandbox: name.into(),
            command,
            workdir: "/sandbox".into(),
            no_login_shell: true,
            request_id: uuid::Uuid::new_v4().to_string(),
            workspace_scope: self.rpc.scope(),
            execution_timeout: Some(wire::Duration {
                seconds: 300,
                nanos: 0,
            }),
            ..Default::default()
        };
        let source_rpc = self.rpc(source, Some(source_id));
        let target_rpc = self.rpc(target, Some(target_id));
        // A refusal for the tenant's spent minute is waited out here too: after an
        // owner restart every lost workspace asks in the same minute.
        let (source_stdin, mut source_events) =
            admit(&source_rpc, request(source_name, source_export_command())).await?;
        drop(source_stdin);

        // The archive reaches the target as a staged file, in bounded requests the
        // target acknowledges block by block, and is imported from that file. The
        // provider ends an exec whose unread stdin passes a few MiB and a proxy may
        // cap one request body, so neither the archive's size nor the importer's
        // speed may decide whether a transfer completes.
        let mut expected = Sha256::new();
        let mut staging = Staging::new(target_name);
        let mut stderr = Vec::new();
        let mut size = 0usize;
        let staged: Result<i32> = async {
            loop {
                let Some(event) = source_events.message().await? else {
                    anyhow::bail!("sandbox command returned no exit status");
                };
                match event.payload {
                    Some(wire::event::Payload::Stdout(bytes)) => {
                        size = size
                            .checked_add(bytes.data.len())
                            .filter(|size| *size <= WORKSPACE_ARCHIVE_LIMIT)
                            .context("sandbox helper output exceeds limit")?;
                        expected.update(&bytes.data);
                        staging
                            .write(&target_rpc, &request, &bytes.data)
                            .await
                            .context("workspace import stdin closed")?;
                    }
                    Some(wire::event::Payload::Stderr(bytes)) => {
                        let remaining = 4096 - stderr.len();
                        stderr.extend_from_slice(&bytes.data[..bytes.data.len().min(remaining)]);
                    }
                    Some(wire::event::Payload::Exit(exit)) => return Ok(exit.exit_code),
                    None => {}
                }
            }
        }
        .await;
        let status = match staged {
            Ok(status) => status,
            Err(error) => {
                // A staging failure stops forwarding; the admitted source still drains.
                return match drain(source_events, WORKSPACE_ARCHIVE_LIMIT, None).await {
                    Ok(_) => Err(error),
                    Err(drain) => {
                        Err(error.context(format!("admitted source drain also failed: {drain:#}")))
                    }
                };
            }
        };
        ensure!(
            status == 0,
            "sandbox command exited {}: {}",
            status,
            String::from_utf8_lossy(&stderr)
                .chars()
                .take(300)
                .collect::<String>()
        );
        staging.finish(&target_rpc, &request).await?;
        let (stdin, events) = admit(
            &target_rpc,
            request(target_name, import_staged_command(size)),
        )
        .await?;
        drop(stdin);
        drain(events, 1024 * 1024, None).await?;

        let (stdin, events) = admit(
            &target_rpc,
            request(
                target_name,
                vec!["/usr/local/bin/kata-workspace".into(), "export".into()],
            ),
        )
        .await?;
        drop(stdin);
        let mut copied = Sha256::new();
        let copied_bytes = drain(events, WORKSPACE_ARCHIVE_LIMIT, Some(&mut copied)).await?;
        ensure!(
            copied_bytes == size && copied.finalize() == expected.finalize(),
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
        let phase = phase(status.phase);
        Ok(Some(Sandbox {
            id,
            phase,
            unschedulable: unschedulable(&status.conditions),
            asleep: phase == Phase::Starting && asleep(&status.conditions),
            coming_up: coming_up(&status.conditions),
            trouble: trouble(&status.conditions),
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
            .map_err(super::capacity::creation_error)?;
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
                asleep: false,
                coming_up: false,
                trouble: None,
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
        if matches!(current.phase, Phase::Failed | Phase::Completed) {
            // A failed startup must be stopped before OpenShell accepts another start.
            // Keep the same sandbox and storage while reconciling that generation.
            // A sandbox whose main process ended, as a workspace's does when a
            // transfer quiesces it, may still run the container it ended in. The
            // provider refuses to start that one, and the gateway then holds it in
            // `Starting`, where it takes neither a start nor a stop until its own
            // start deadline. Stop it first: that is accepted while it is Completed.
            if current.phase == Phase::Completed {
                tracing::info!(
                    sandbox = name,
                    "stopping a sandbox whose main process ended before starting it again"
                );
            }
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
                asleep: false,
                coming_up: false,
                trouble: None,
            });
        }
        let mut steps = super::step_timing::Steps::new("stop_sandbox", name);
        self.lifecycle(authority, "/openshell.v1.OpenShell/StopSandbox", name, id)
            .await?;
        steps.mark("stop_rpc");
        let stopped = self
            .wait(authority, name, |s| s.id != id || s.phase == Phase::Stopped)
            .await;
        steps.mark("wait_stopped");
        stopped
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
        // Access answers only once every open call on the sandbox has ended.
        let mut steps = super::step_timing::Steps::new("stop_sandbox", name);
        steps.mark("delete_begin");
        let result: Result<std::result::Result<wire::Deleted, tonic::Status>> = self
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
            .await;
        steps.mark(match result {
            Ok(Ok(_)) => "delete_end",
            _ => "delete_failed",
        });
        result?.map_err(|status| {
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

    /// A file of at most one window is sent as one stdin, as the default does. A larger
    /// one streams from disk as one stdin, read a buffer at a time, so the owner never
    /// holds it whole: the 40 MB agent archive read whole, and held again to retry, took
    /// hosted owners past their 64 MiB limit (1 Dec 2026). When the provider ends that
    /// command because its unread stdin passed 4 MiB (exit 74, a sandbox that writes more
    /// slowly than the owner sends), it streams again from disk in acknowledged blocks.
    async fn upload(
        &self,
        authority: &Authority,
        name: &str,
        id: &str,
        local: &Path,
        remote: &str,
    ) -> Result<()> {
        ensure!(
            remote.starts_with("/sandbox/") && !remote.split('/').any(|part| part == ".."),
            "uploads stay inside /sandbox"
        );
        let started = std::time::Instant::now();
        let size = usize::try_from(tokio::fs::metadata(local).await?.len())?;
        let command = ["/bin/sh", "-c", UPLOAD_SCRIPT, "upload", remote].map(str::to_owned);
        let blocks = if size <= INLINE_UPLOAD {
            let bytes = tokio::fs::read(local).await?;
            self.exec(authority, name, id, command.to_vec(), bytes)
                .await?;
            false
        } else {
            match self
                .upload_streamed(authority, name, id, command.to_vec(), local, size)
                .await
            {
                Ok(()) => false,
                Err(error) if stdin_overflowed(&error) => {
                    self.upload_in_blocks(authority, name, id, remote, local, size)
                        .await?;
                    true
                }
                Err(error) => return Err(error),
            }
        };
        tracing::info!(
            target: "step_timing",
            flow = "upload",
            remote,
            bytes = size,
            blocks,
            elapsed_ms = started.elapsed().as_millis() as u64,
            "step timing"
        );
        Ok(())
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
    ) -> Result<crate::sandbox_owner::placement::Run> {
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
                    return Ok(crate::sandbox_owner::placement::Run {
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
    use super::{MEASURE_WORKSPACE, SOURCE_EXPORT, measured_fits, source_export_command};
    use std::{fs, path::Path, process::Command};

    #[test]
    fn a_waiting_legacy_launcher_is_exported_without_being_ended() {
        let command = source_export_command();
        assert_eq!(&command[..2], ["/bin/sh", "-c"]);
        assert_eq!(&command[4..], ["/sandbox", "/usr/local/bin/kata-workspace"]);
        // Only the bootstrap directly beneath the sandbox supervisor counts; wrapped
        // sandboxes run it beneath `kata-workspace run` and are quiesced.
        assert!(SOURCE_EXPORT.contains(r#"= 1 ] || continue"#));
        assert!(SOURCE_EXPORT.contains("grep -qx system-bootstrap"));
        // Ending the launcher would end the sandbox's main process and this stream.
        assert!(!SOURCE_EXPORT.contains("kill"));
        assert!(SOURCE_EXPORT.contains("[ ! -s /tmp/system-agent.start ]"));
        assert!(SOURCE_EXPORT.contains(r#""$helper" thaw"#));
        assert!(SOURCE_EXPORT.trim_end().ends_with(r#""$helper" export"#));
        for script in [SOURCE_EXPORT, MEASURE_WORKSPACE] {
            let syntax = Command::new("/bin/sh")
                .args(["-n", "-c", script])
                .status()
                .expect("run sh");
            assert!(syntax.success(), "command must parse");
        }
    }

    /// A helper older than oss-openshell-kata d0a452c: it counts the harness state,
    /// and its limits refuse any export that carries it.
    const OLD_HELPER: &str = r#"#!/bin/sh
echo "$1" >> "$OLD_HELPER_LOG"
case "$1" in
  quiesce|thaw) exit 0 ;;
  export)
    cd "$OLD_HELPER_ROOT" || exit 1
    if [ -e .adam/adam.db ] || [ -e .adam/sandbox ]; then
      echo "kata-workspace: workspace archive byte limit exceeded" >&2; exit 1
    fi
    [ -z "$OLD_HELPER_FAIL" ] || { echo "kata-workspace: refused" >&2; exit 1; }
    find . -mindepth 1 ! -path './.system-import-*' | sort ;;
esac"#;

    fn workspace() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for dir in [".adam/sandbox/sessions/a", ".adam/cache/x", ".adam/compile"] {
            fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        for file in [
            ".adam/adam.db",
            ".adam/adam.db-wal",
            ".adam/compile/manifest.json",
            "notes.md",
        ] {
            fs::write(root.path().join(file), file).unwrap();
        }
        root
    }

    fn export(root: &Path, fail: bool) -> std::process::Output {
        let tools = tempfile::tempdir().unwrap();
        let helper = tools.path().join("kata-workspace");
        fs::write(&helper, OLD_HELPER).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        Command::new("/bin/sh")
            .args(["-c", SOURCE_EXPORT, "export"])
            .arg(root)
            .arg(&helper)
            .env("OLD_HELPER_ROOT", root)
            .env("OLD_HELPER_LOG", tools.path().join("log"))
            .env("OLD_HELPER_FAIL", if fail { "1" } else { "" })
            .output()
            .unwrap()
    }

    fn harness_state_is_back(root: &Path) {
        for kept in [
            ".adam/adam.db",
            ".adam/adam.db-wal",
            ".adam/sandbox/sessions/a",
            ".adam/cache/x",
        ] {
            assert!(
                root.join(kept).exists(),
                "{kept} must be back in the source"
            );
        }
        assert!(!root.join(".system-import-harness-state").exists());
    }

    /// Jeremiah's review, 1 Dec 2026: an old helper in the source counted the session
    /// store, so the first move off an old image could never pass its limits.
    #[test]
    fn an_old_helper_source_exports_without_the_harness_state_and_keeps_it() {
        let root = workspace();
        let run = export(root.path(), false);
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        let listed = String::from_utf8_lossy(&run.stdout);
        assert!(listed.contains("./notes.md") && listed.contains("./.adam/compile/manifest.json"));
        assert!(
            !listed.contains("adam.db") && !listed.contains(".adam/sandbox"),
            "{listed}"
        );
        harness_state_is_back(root.path());
    }

    #[test]
    fn a_failed_export_puts_the_harness_state_back() {
        let root = workspace();
        assert!(!export(root.path(), true).status.success());
        harness_state_is_back(root.path());
    }

    #[test]
    fn what_a_cut_export_left_aside_is_moved_back_first() {
        let root = workspace();
        let aside = root.path().join(".system-import-harness-state");
        fs::create_dir(&aside).unwrap();
        fs::rename(root.path().join(".adam/adam.db"), aside.join("adam.db")).unwrap();
        fs::rename(root.path().join(".adam/sandbox"), aside.join("sandbox")).unwrap();
        let run = export(root.path(), false);
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        harness_state_is_back(root.path());
    }

    #[test]
    fn a_measure_over_a_limit_is_the_helpers_refusal() {
        assert!(measured_fits(b"100000 1073741824\n").is_ok());
        for over in [&b"100001 10\n"[..], b"10 1073741825\n"] {
            let error = measured_fits(over).unwrap_err();
            assert!(
                error
                    .downcast_ref::<super::super::placement::HelperRefused>()
                    .is_some()
            );
        }
        assert!(measured_fits(b"").is_err());
    }

    /// Needs GNU find, as the images have; skipped where `find` has no `-printf`.
    #[test]
    fn the_measure_leaves_out_what_the_pinned_helper_leaves_out() {
        let probe = Command::new("find")
            .args([".", "-maxdepth", "0", "-printf", ""])
            .status();
        if !probe.is_ok_and(|status| status.success()) {
            return;
        }
        let root = workspace();
        fs::create_dir_all(root.path().join("app/target/debug")).unwrap();
        fs::write(root.path().join("app/Cargo.toml"), "x").unwrap();
        fs::write(root.path().join("app/target/debug/big"), "0123456789").unwrap();
        fs::create_dir_all(root.path().join(".system-import-x")).unwrap();
        let run = Command::new("/bin/sh")
            .args(["-c", MEASURE_WORKSPACE, "measure"])
            .arg(root.path())
            .output()
            .unwrap();
        assert!(run.status.success());
        // .adam, .adam/compile, manifest.json, notes.md, app, app/Cargo.toml
        let bytes = ".adam/compile/manifest.json".len() + "notes.md".len() + 1;
        assert_eq!(
            String::from_utf8_lossy(&run.stdout).trim(),
            format!("6 {bytes}")
        );
    }
}
