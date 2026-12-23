//! The installed release's agent, delivered into each sandbox at start.
//!
//! Thread and team workspace images carry the operating system, toolchains and
//! dependency caches; they declare what they offer an agent as an image contract
//! (`/usr/local/share/system-sandbox/contract`, see `sandbox_bundle.py`). The agent comes from the release the
//! owner itself was installed from: `apps/agent/scripts/sandbox_bundle.py` packages it
//! beside the owner's executable (`<package>/sandbox/agent.{tar.gz,json}`), so a sandbox
//! and the Studio it serves always run one release.
//!
//! Every sandbox runs [`BOOTSTRAP`]. At each start it waits for the owner to place the
//! agent in `/sandbox/.system-agent` (kept across restarts, replaced when the digest
//! changes) and to name its digest in `/tmp/system-agent.start`, verifies every file
//! against that digest, checks the image contract and runs the delivered entry. A
//! restarted or replacement sandbox therefore gets the agent installed now. A running
//! sandbox keeps the agent it started with until its next start (an idle stop and wake,
//! a reboot, a replacement or a transfer): the owner never interrupts a running
//! generation for a release.
use super::placement::{Authority, Placement};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const ARCHIVE: &str = "/sandbox/.system-agent.tar.gz";

/// The sandbox command. `$1` is the role (thread or workspace). An image without a
/// contract still carries its own agent and entry, and runs them as before.
const BOOTSTRAP: &str = r#"set -eu
contract=/usr/local/share/system-sandbox/contract
if [ ! -f "$contract" ]; then
  if [ "$1" = workspace ]; then exec /usr/local/bin/system-minion-entry /usr/local/bin/system-agent; fi
  exec /usr/local/bin/system-minion-entry
fi
agent=/sandbox/.system-agent
start=/tmp/system-agent.start
rm -f "$start"
rm -rf /sandbox/.system-minion/boot
echo "waiting for the lifecycle owner to deliver the agent" >&2
t0=$(date +%s%3N 2>/dev/null || echo 0)
until [ -s "$start" ]; do sleep 0.2 2>/dev/null || sleep 1; done
echo "step_timing bootstrap step=wait_agent_delivery elapsed_ms=$(( $(date +%s%3N 2>/dev/null || echo 0) - t0 ))" >&2
digest=$(cat "$start")
cd "$agent"
if [ "$(sha256sum SHA256SUMS | cut -c1-64)" != "$digest" ] || ! sha256sum --quiet --strict -c SHA256SUMS; then
  echo "the delivered agent does not match digest $digest" >&2
  exit 1
fi
if [ "$(cat contract)" != "$(cat "$contract")" ]; then
  echo "this image offers sandbox contract $(cat "$contract"); the delivered agent needs $(cat contract)" >&2
  exit 1
fi
cd /sandbox
exec "$agent/bin/system-minion-entry" "$1""#;

/// Reports the image contract and the digest of the agent already in the sandbox.
const PROBE: &str = r#"cat /usr/local/share/system-sandbox/contract 2>/dev/null || echo
if [ -f /sandbox/.system-agent/SHA256SUMS ]; then
  sha256sum /sandbox/.system-agent/SHA256SUMS | cut -c1-64
else
  echo
fi"#;

/// Whether the bootstrap waits for its agent: `waiting` when the image takes a delivered
/// agent and the start pointer is gone. The bootstrap removes the pointer at every start,
/// so a sandbox whose processes restarted outside System (a gateway restart restarts the
/// workload on Docker and Podman) answers `waiting` with its agent gone.
pub(super) const AWAITING_SCRIPT: &str = r#"if [ ! -f /usr/local/share/system-sandbox/contract ]; then echo carried
elif [ -s /tmp/system-agent.start ]; then echo started
else echo waiting
fi"#;

/// `$1` the digest; `$2` the release the bundle came with, or nothing; `$3`, when given,
/// the uploaded archive to install first. The bundle is extracted beside the current one,
/// verified, made read-only and swapped in; then the start pointer names it.
///
/// The release goes into `bin/system-agent.revision`, where the agent reads its own
/// (`system_service_lifecycle::version::source_commit`). It is written at every start and
/// is not in the bundle or its digest: a release that changes no agent code keeps the
/// agent in place and only renames it. A sandbox starts without it rather than not at all.
const PLACE: &str = r#"set -eu
agent=/sandbox/.system-agent
if [ "$#" -gt 2 ]; then
  next=$agent.next
  if [ -e "$next" ]; then chmod -R u+w "$next"; rm -rf "$next"; fi
  mkdir -m 700 "$next"
  tar -xzf "$3" -C "$next" --no-same-owner
  cd "$next"
  test "$(sha256sum SHA256SUMS | cut -c1-64)" = "$1"
  sha256sum --quiet --strict -c SHA256SUMS
  chmod -R a-w "$next"
  cd /sandbox
  if [ -e "$agent" ]; then chmod -R u+w "$agent"; rm -rf "$agent"; fi
  mv "$next" "$agent"
  rm -f "$3"
fi
test "$(sha256sum "$agent/SHA256SUMS" | cut -c1-64)" = "$1"
revision=$agent/bin/system-agent.revision
{
  chmod u+w "$agent/bin" && rm -f "$revision" &&
    { [ -z "$2" ] || { printf '%s\n' "$2" > "$revision" && chmod a-w "$revision"; }; } &&
    chmod a-w "$agent/bin"
} || echo "the agent's release could not be recorded" >&2
printf %s "$1" > /tmp/system-agent.start.part
mv /tmp/system-agent.start.part /tmp/system-agent.start"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Thread,
    Workspace,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Self::Thread => "thread",
            Self::Workspace => "workspace",
        }
    }
}

/// The sandbox command for a role.
pub fn command(role: Role) -> Vec<String> {
    [
        "/bin/sh",
        "-c",
        BOOTSTRAP,
        "system-bootstrap",
        role.as_str(),
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The release's sandbox agent, verified against its record.
#[derive(Debug)]
pub struct SandboxAgent {
    pub digest: String,
    pub contract: u32,
    archive: PathBuf,
    /// The commit of the release that carries this bundle, when known.
    release: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    schema_version: u32,
    contract: u32,
    digest: String,
    archive: ArchiveRecord,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchiveRecord {
    name: String,
    sha256: String,
    bytes: u64,
}

fn hex64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl SandboxAgent {
    /// Loads `DIR/agent.json` and checks `DIR/agent.tar.gz` against it.
    pub fn load(directory: &Path) -> Result<Self> {
        let path = directory.join("agent.json");
        let record: Record = serde_json::from_slice(
            &std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?,
        )
        .with_context(|| format!("{} is not a sandbox agent record", path.display()))?;
        ensure!(
            record.schema_version == 1
                && hex64(&record.digest)
                && hex64(&record.archive.sha256)
                && record.archive.name == "agent.tar.gz",
            "{} is not a sandbox agent record",
            path.display()
        );
        let archive = directory.join(&record.archive.name);
        let bytes =
            std::fs::read(&archive).with_context(|| format!("reading {}", archive.display()))?;
        ensure!(
            bytes.len() as u64 == record.archive.bytes
                && format!("{:x}", Sha256::digest(&bytes)) == record.archive.sha256,
            "{} differs from its record",
            archive.display()
        );
        Ok(Self {
            digest: record.digest,
            contract: record.contract,
            archive,
            release: None,
        })
    }

    #[cfg(test)]
    pub fn fixture(digest: &str) -> Self {
        Self {
            digest: digest.into(),
            contract: 1,
            archive: PathBuf::from("/nonexistent/agent.tar.gz"),
            release: None,
        }
    }

    /// The sandbox agent named by `--sandbox-agent`, or else the one packaged beside
    /// this executable (`<package>/bin/system-agent` and `<package>/sandbox/`). Only the
    /// packaged one is known to be of this executable's release: a Mac takes its Linux
    /// agent from a component of its own.
    pub fn locate(explicit: Option<PathBuf>) -> Result<Option<Self>> {
        if let Some(directory) = explicit {
            return Self::load(&directory).map(Some);
        }
        let packaged = std::env::current_exe()?
            .parent()
            .and_then(Path::parent)
            .map(|root| root.join("sandbox"));
        match packaged.filter(|directory| directory.join("agent.json").is_file()) {
            Some(directory) => Ok(Some(Self {
                release: system_service_lifecycle::version::source_commit(None),
                ..Self::load(&directory)?
            })),
            None => Ok(None),
        }
    }
}

/// What a started sandbox reports before delivery.
#[derive(Debug, PartialEq, Eq)]
struct Probe {
    /// `None` for an image that still carries its own agent.
    contract: Option<String>,
    installed: Option<String>,
}

fn parse_probe(output: &[u8]) -> Result<Probe> {
    let text = std::str::from_utf8(output).context("sandbox probe is not text")?;
    let mut lines = text.lines().map(str::trim);
    let field = |line: Option<&str>| line.filter(|value| !value.is_empty()).map(str::to_owned);
    let probe = Probe {
        contract: field(lines.next()),
        installed: field(lines.next()),
    };
    ensure!(
        probe.contract.as_deref().is_none_or(|c| c.len() <= 16)
            && probe.installed.as_deref().is_none_or(hex64),
        "unexpected sandbox probe output"
    );
    Ok(probe)
}

/// Delivers the installation's agent into a started sandbox and names it for the
/// bootstrap. Does nothing for an image that still carries its own agent.
pub async fn deliver(
    placement: &dyn Placement,
    agent: Option<&SandboxAgent>,
    authority: &Authority,
    name: &str,
    id: &str,
) -> Result<bool> {
    let shell = |script: &str| vec!["/bin/sh".to_owned(), "-c".into(), script.into()];
    let probe = parse_probe(&placement.capture(authority, name, id, shell(PROBE)).await?)?;
    let Some(contract) = probe.contract else {
        return Ok(false);
    };
    let Some(agent) = agent else {
        bail!(
            "the sandbox image expects a delivered agent (sandbox contract {contract}), \
             but this installation has no sandbox agent (pass --sandbox-agent)"
        );
    };
    if contract != agent.contract.to_string() {
        bail!(
            "the sandbox image offers sandbox contract {contract}; the installed agent needs \
             contract {}. Install delivery sandbox images that declare it.",
            agent.contract
        );
    }
    let mut place = shell(PLACE);
    place.extend([
        "system-agent-place".into(),
        agent.digest.clone(),
        agent.release.clone().unwrap_or_default(),
    ]);
    if probe.installed.as_deref() != Some(agent.digest.as_str()) {
        placement
            .upload(authority, name, id, &agent.archive, ARCHIVE)
            .await
            .context("uploading the sandbox agent")?;
        place.push(ARCHIVE.into());
    }
    placement
        .exec(authority, name, id, place, Vec::new())
        .await
        .context("placing the sandbox agent")?;
    Ok(true)
}

/// Whether a sandbox the owner already delivered an agent to waits for one again, which
/// means every process in it restarted outside System. An image that carries its own
/// agent, and an answer the owner cannot read, say nothing (`false`).
pub async fn awaits_delivery(
    placement: &dyn Placement,
    authority: &Authority,
    name: &str,
    id: &str,
) -> bool {
    let command = vec!["/bin/sh".to_owned(), "-c".into(), AWAITING_SCRIPT.into()];
    placement
        .capture(authority, name, id, command)
        .await
        .is_ok_and(|answer| String::from_utf8_lossy(&answer).trim() == "waiting")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn awaiting_reads_the_pointer_the_bootstrap_removes_at_every_start() {
        // The bootstrap removes the pointer before it waits; PLACE writes it last.
        assert!(BOOTSTRAP.contains("start=/tmp/system-agent.start"));
        assert!(BOOTSTRAP.contains("rm -f \"$start\""));
        assert!(PLACE.contains("mv /tmp/system-agent.start.part /tmp/system-agent.start"));
        assert!(AWAITING_SCRIPT.contains("-s /tmp/system-agent.start"));
    }

    #[test]
    fn probe_reads_contract_and_installed_digest() {
        let digest = "a".repeat(64);
        assert_eq!(
            parse_probe(format!("1\n{digest}\n").as_bytes()).unwrap(),
            Probe {
                contract: Some("1".into()),
                installed: Some(digest)
            }
        );
        assert_eq!(
            parse_probe(b"\n\n").unwrap(),
            Probe {
                contract: None,
                installed: None
            }
        );
        assert!(parse_probe(b"1\nnot-a-digest\n").is_err());
    }

    /// Runs [`PLACE`] on a directory that stands for the sandbox. The script gets it as
    /// `$root`, so neither replacement can match inside a directory that is itself below
    /// `/tmp/` or `/sandbox/`.
    fn place(root: &Path, digest: &str, release: &str) {
        let script = PLACE
            .replace("/tmp/", "$root/")
            .replace("/sandbox/", "$root/");
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &script, "system-agent-place", digest, release])
            .env("root", root)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    }

    #[test]
    fn placing_names_the_release_beside_the_agent_and_leaves_the_bundle_alone() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join(".system-agent/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let sums = root.path().join(".system-agent/SHA256SUMS");
        std::fs::write(&sums, "listed files\n").unwrap();
        let digest = format!("{:x}", Sha256::digest(b"listed files\n"));
        let mode = |mode| std::fs::set_permissions(&bin, PermissionsExt::from_mode(mode)).unwrap();
        mode(0o555);
        let named = || std::fs::read_to_string(bin.join("system-agent.revision")).ok();

        place(root.path(), &digest, "abc123");
        assert_eq!(named().as_deref(), Some("abc123\n"));
        // The next release has the same agent: same bundle, new name.
        place(root.path(), &digest, "def456");
        assert_eq!(named().as_deref(), Some("def456\n"));
        // A release that does not know its commit must not leave the last one's name.
        place(root.path(), &digest, "");
        assert_eq!(named(), None);

        assert_eq!(std::fs::read(&sums).unwrap(), b"listed files\n");
        assert_eq!(
            std::fs::read_to_string(root.path().join("system-agent.start")).unwrap(),
            digest
        );
        assert_eq!(
            std::fs::metadata(&bin).unwrap().permissions().mode() & 0o222,
            0
        );
        mode(0o755);
    }

    #[test]
    fn bootstrap_passes_the_role_as_its_only_argument() {
        let command = command(Role::Workspace);
        assert_eq!(command[..2], ["/bin/sh", "-c"]);
        assert_eq!(command[3..], ["system-bootstrap", "workspace"]);
    }
}
