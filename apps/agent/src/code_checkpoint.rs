//! Code checkpoints for a thread environment: the thread's repositories leave the
//! sandbox as one self-describing archive that System keeps, so a replacement
//! sandbox continues from the last checkpoint instead of a fresh clone.
//!
//! Per repository the archive holds a git bundle of every local branch plus a
//! snapshot commit of the working tree (`git add -A` in a private index, so the
//! session's index and files are untouched). Bundles exclude what `origin/HEAD`
//! already has; `/sandbox/app` has no remote and is bundled whole.
//!
//! Restore runs in the new sandbox's entry before the agent serves. It only ever
//! writes into a repository that is still the pristine clone (or an absent app),
//! so a restart, a repeated boot or work done since restore is never overwritten.
use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
};

/// One request part; base64 of it stays well inside the 2 MiB relay and body limits.
pub const PART_BYTES: usize = 1024 * 1024;
/// Parts per checkpoint. Each is one owner upload into the new sandbox.
pub const MAX_PARTS: usize = 16;
pub const MAX_BYTES: usize = PART_BYTES * MAX_PARTS;
pub const SANDBOX: &str = "/sandbox";
/// Where the restore outcome is written for the agent to read.
pub const REPORT: &str = "/sandbox/.coding/restore.json";
const STATE: &str = "/sandbox/.coding/checkpoint.json";
const MAGIC: &[u8; 8] = b"SYSCKPT1";
const SNAPSHOT_REF: &str = "refs/system/checkpoint";
const RESTORE_REFS: &str = "refs/system/restore";
const MARKER: &str = "system-code-checkpoint";
const MAX_REPOSITORIES: usize = 32;
pub(crate) const MAX_SCOPE_STORE_BYTES: usize = 1024 * 1024;
const MAX_SCOPE_METADATA_BYTES: usize = 1024;
const SCOPE_TRAILER: &[u8; 8] = b"SYSSCOP1";
const SCOPE_PIN_FILE: &str = "checkpoint-scope.json";
const BOOT_CHECKPOINT: &str = "/sandbox/.system-minion/current/code";

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RestoreInput {
    #[schemars(with = "String")]
    checkpoint_id: uuid::Uuid,
}

/// Explicit follow-up recovery uses the same bounded archive verification and
/// pristine-workspace checks as lifecycle restoration.
pub(crate) async fn restore_retained(
    client: crate::client::StudioClient,
    input: RestoreInput,
) -> anyhow::Result<Value> {
    use base64::Engine;
    ensure!(
        !crate::coding::Supervisor::in_sandbox()?.any_running()?,
        "Wait for the coding session to finish before restoring code"
    );
    let checkpoint = input.checkpoint_id;
    let metadata = client
        .execute(
            "team.code_checkpoint.read",
            json!({"checkpointId":checkpoint}),
        )
        .await?;
    let parts = metadata["parts"]
        .as_u64()
        .context("Missing checkpoint part count")?;
    ensure!(
        (1..=MAX_PARTS as u64).contains(&parts),
        "Invalid checkpoint part count"
    );
    let placed = tempfile::tempdir()?;
    std::fs::write(
        placed.path().join("checkpoint.json"),
        serde_json::to_vec(&json!({
            "id":metadata["id"],"digest":metadata["digest"],"parts":parts,
            "generation":metadata["generation"],"savedAt":metadata["savedAt"]
        }))?,
    )?;
    for part in 0..parts {
        let response = client
            .execute(
                "team.code_checkpoint.read",
                json!({"checkpointId":checkpoint,"part":part}),
            )
            .await?;
        let bytes = base64::engine::general_purpose::STANDARD.decode(
            response["data"]
                .as_str()
                .context("Missing checkpoint data")?,
        )?;
        ensure!(
            bytes.len() <= PART_BYTES
                && response["part"] == part
                && response["sha256"].as_str() == Some(sha256(&bytes).as_str()),
            "Checkpoint part failed integrity verification"
        );
        std::fs::write(placed.path().join(format!("part-{part:04}")), bytes)?;
    }
    ensure!(
        !crate::coding::Supervisor::in_sandbox()?.any_running()?,
        "A coding session started; retained code was not restored"
    );
    let same_thread = crate::minion::binding()?
        .and_then(|binding| binding.thread_id)
        .is_some_and(|thread| metadata["sourceThreadId"] == thread.to_string());
    let mut report = tokio::task::spawn_blocking(move || {
        restore_checkpoint(placed.path(), Path::new(SANDBOX), same_thread)
    })
    .await?;
    report["sourceThreadId"] = metadata["sourceThreadId"].clone();
    std::fs::create_dir_all(
        Path::new(REPORT)
            .parent()
            .context("Restore report directory")?,
    )?;
    std::fs::write(REPORT, serde_json::to_vec(&report)?)?;
    Ok(report)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Head {
    pub branch: Option<String>,
    pub commit: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Branch {
    pub name: String,
    pub commit: String,
    pub upstream: Option<String>,
}

/// What a repository looked like; its digest identifies the checkpoint content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RepositoryState {
    /// Relative to the sandbox root: `app` or `repos/<name>`.
    pub dir: String,
    pub head: Head,
    pub snapshot: String,
    pub branches: Vec<Branch>,
    /// `origin/HEAD` when the bundle was cut; its commits are prerequisites.
    pub base: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    #[serde(flatten)]
    state: RepositoryState,
    offset: usize,
    length: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Store {
    name: String,
    sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u32,
    repositories: Vec<Entry>,
}

fn valid_store(name: &str) -> bool {
    name.strip_prefix("scope-")
        .and_then(|n| n.strip_suffix(".db"))
        .is_some_and(|pin| pin.len() == 64 && pin.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub(crate) fn remember_scope(root: &Path, name: &str, digest: &str) -> anyhow::Result<()> {
    ensure!(
        std::fs::symlink_metadata(root)?.is_dir(),
        "Not the scope store directory"
    );
    let mut staged = tempfile::NamedTempFile::new_in(root)?;
    serde_json::to_writer(
        &mut staged,
        &Store {
            name: name.into(),
            sha256: digest.into(),
        },
    )?;
    staged.persist(root.join(SCOPE_PIN_FILE))?;
    Ok(())
}

fn read_regular(path: &Path, limit: usize) -> anyhow::Result<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit as u64,
        "Not a bounded regular file"
    );
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "Not a regular file");
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "File exceeds its size limit");
    Ok(bytes)
}

pub(crate) fn read_scope_store(root: &Path, name: &str, limit: usize) -> anyhow::Result<Vec<u8>> {
    ensure!(valid_store(name), "Unsafe scope store name");
    ensure!(
        std::fs::symlink_metadata(root)?.is_dir(),
        "Not the scope store directory"
    );
    read_regular(&root.join(name), limit)
}

fn frozen_store(root: &Path) -> anyhow::Result<Option<(Store, Vec<u8>)>> {
    let root = root.join(".coding");
    match std::fs::symlink_metadata(&root) {
        Ok(metadata) => ensure!(metadata.is_dir(), "Not the scope store directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let marker = match read_regular(&root.join(SCOPE_PIN_FILE), MAX_SCOPE_METADATA_BYTES) {
        Ok(marker) => marker,
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let store: Store = serde_json::from_slice(&marker)?;
    let bytes = read_scope_store(&root, &store.name, MAX_SCOPE_STORE_BYTES)?;
    ensure!(
        sha256(&bytes) == store.sha256,
        "Scope store no longer matches its saved digest"
    );
    Ok(Some((store, bytes)))
}

/// A captured checkpoint ready for upload.
pub struct Archive {
    pub bytes: Vec<u8>,
    /// sha256 of `bytes`: integrity of what System stores and returns.
    pub digest: String,
    /// sha256 of the repository states: unchanged work yields the same value.
    pub state_digest: String,
    store_digest: Option<String>,
    pub repositories: Vec<RepositoryState>,
}

fn sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    git_env(dir, args, &[])
}

fn git_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> anyhow::Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        .args(args)
        .envs(env.iter().copied())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .output()
        .with_context(|| format!("running git {}", args.first().unwrap_or(&"")))?;
    if !output.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// `None` when the command fails (a missing ref, an unborn HEAD).
pub(crate) fn git_ok(dir: &Path, args: &[&str]) -> Option<String> {
    git(dir, args).ok().filter(|out| !out.is_empty())
}

/// Private scratch space inside the repository's own git directory: always
/// writable where the repository is, and never part of its working tree.
fn scratch(dir: &Path) -> anyhow::Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new()
        .prefix("system-checkpoint-")
        .tempdir_in(dir.join(".git"))?)
}

fn is_repository(dir: &Path) -> bool {
    dir.join(".git").is_dir()
}

/// The repositories a thread works in, relative to `root`, in a stable order.
pub fn repositories(root: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(root.join("repos"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| is_repository(&entry.path()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .map(|name| format!("repos/{name}"))
        .collect();
    found.sort();
    if is_repository(&root.join("app")) {
        found.push("app".into());
    }
    found
}

fn valid_dir(dir: &str) -> bool {
    dir == "app"
        || dir.strip_prefix("repos/").is_some_and(|name| {
            !name.is_empty()
                && name.len() <= 255
                && name != "."
                && name != ".."
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
}

/// Snapshot the working tree (tracked and untracked, honouring .gitignore) as a
/// commit on top of HEAD, without touching the session's index or files. Fixed
/// identity and dates make the snapshot of unchanged work the same commit.
fn snapshot(dir: &Path, head: Option<&str>) -> anyhow::Result<String> {
    let scratch = scratch(dir)?;
    let index = scratch.path().join("index");
    let real = dir.join(".git/index");
    if real.is_file() {
        std::fs::copy(&real, &index)?;
    }
    let index = index.to_str().context("index path")?;
    let env = [
        ("GIT_INDEX_FILE", index),
        ("GIT_AUTHOR_NAME", "System"),
        ("GIT_AUTHOR_EMAIL", "system@localhost"),
        ("GIT_COMMITTER_NAME", "System"),
        ("GIT_COMMITTER_EMAIL", "system@localhost"),
        ("GIT_AUTHOR_DATE", "1700000000 +0000"),
        ("GIT_COMMITTER_DATE", "1700000000 +0000"),
    ];
    git_env(dir, &["add", "-A", "--", "."], &env)?;
    let tree = git_env(dir, &["write-tree"], &env)?;
    let mut args = vec!["commit-tree", "--no-gpg-sign", tree.as_str()];
    if let Some(head) = head {
        args.extend(["-p", head]);
    }
    args.extend(["-m", "System code checkpoint"]);
    git_env(dir, &args, &env)
}

fn branches(dir: &Path) -> anyhow::Result<Vec<Branch>> {
    let listing = git(
        dir,
        &[
            "for-each-ref",
            "--format=%(refname:strip=2)%09%(objectname)%09%(upstream:short)",
            "refs/heads",
        ],
    )?;
    Ok(listing
        .lines()
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let name = parts.next()?.to_owned();
            let commit = parts.next()?.to_owned();
            let upstream = parts.next().filter(|u| !u.is_empty()).map(str::to_owned);
            Some(Branch {
                name,
                commit,
                upstream,
            })
        })
        .collect())
}

fn capture_one(root: &Path, dir: &str) -> anyhow::Result<(RepositoryState, Vec<u8>)> {
    let path = root.join(dir);
    let commit = git_ok(&path, &["rev-parse", "--verify", "-q", "HEAD^{commit}"]);
    let branch = git_ok(&path, &["symbolic-ref", "-q", "--short", "HEAD"]);
    let snapshot = snapshot(&path, commit.as_deref())?;
    git(&path, &["update-ref", SNAPSHOT_REF, &snapshot])?;
    let base = git_ok(
        &path,
        &[
            "rev-parse",
            "--verify",
            "-q",
            "refs/remotes/origin/HEAD^{commit}",
        ],
    );
    let scratch = scratch(&path)?;
    let bundle = scratch.path().join("repo.bundle");
    let bundle_path = bundle.to_str().context("bundle path")?;
    let exclude = base.as_ref().map(|b| format!("^{b}"));
    let mut args = vec![
        "bundle",
        "create",
        "-q",
        bundle_path,
        SNAPSHOT_REF,
        "--branches",
    ];
    if let Some(exclude) = &exclude {
        args.push(exclude);
    }
    git(&path, &args)?;
    let state = RepositoryState {
        dir: dir.to_owned(),
        head: Head { branch, commit },
        snapshot,
        branches: branches(&path)?,
        base,
    };
    Ok((state, std::fs::read(&bundle)?))
}

/// Capture every repository under `root`; `None` when there is nothing to keep.
pub fn capture(root: &Path) -> anyhow::Result<Option<Archive>> {
    let dirs = repositories(root);
    if dirs.is_empty() {
        return Ok(None);
    }
    ensure!(
        dirs.len() <= MAX_REPOSITORIES,
        "Too many repositories to checkpoint"
    );
    let mut entries = Vec::new();
    let mut bundles = Vec::new();
    for dir in &dirs {
        let (state, bundle) =
            capture_one(root, dir).with_context(|| format!("checkpointing {dir}"))?;
        let offset = bundles.len();
        bundles.extend_from_slice(&bundle);
        entries.push(Entry {
            state,
            offset,
            length: bundle.len(),
        });
    }
    let repositories: Vec<RepositoryState> = entries.iter().map(|e| e.state.clone()).collect();
    let state_digest = sha256(&serde_json::to_vec(&repositories)?);
    let manifest = Manifest {
        version: 1,
        repositories: entries,
    };
    let mut bytes = encode(&manifest, &bundles)?;
    let store = match frozen_store(root) {
        Ok(store) => store,
        Err(error) => {
            tracing::warn!(%error, "Skipping the saved scope store");
            None
        }
    };
    let mut store_digest = None;
    if let Some((store, data)) = store {
        let extension = encode_store(&store, &data)?;
        if bytes.len() + extension.len() <= MAX_BYTES {
            store_digest = Some(sha256(&extension));
            bytes.extend_from_slice(&extension);
        } else {
            tracing::warn!(name = %store.name, "Scope store does not fit in the checkpoint");
        }
    }
    ensure!(
        bytes.len() <= MAX_BYTES,
        "The code checkpoint is {} MiB, over the {} MiB limit; commit and push the work so it survives on the remote, and keep large generated files out of the repository or in .gitignore",
        bytes.len().div_ceil(1024 * 1024),
        MAX_BYTES / (1024 * 1024)
    );
    Ok(Some(Archive {
        digest: sha256(&bytes),
        state_digest,
        store_digest,
        repositories,
        bytes,
    }))
}

fn encode(manifest: &Manifest, bundles: &[u8]) -> anyhow::Result<Vec<u8>> {
    let manifest = serde_json::to_vec(manifest)?;
    let mut bytes = Vec::with_capacity(12 + manifest.len() + bundles.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&u32::try_from(manifest.len())?.to_be_bytes());
    bytes.extend_from_slice(&manifest);
    bytes.extend_from_slice(bundles);
    Ok(bytes)
}

fn parse(bytes: &[u8]) -> anyhow::Result<(Manifest, &[u8], &[u8])> {
    ensure!(
        bytes.len() >= 12 && &bytes[..8] == MAGIC,
        "Not a code checkpoint"
    );
    let length = u32::from_be_bytes(bytes[8..12].try_into()?) as usize;
    let body = bytes.get(12..12 + length).context("Truncated checkpoint")?;
    let manifest: Manifest = serde_json::from_slice(body)?;
    ensure!(manifest.version == 1, "Unknown checkpoint version");
    ensure!(
        manifest.repositories.len() <= MAX_REPOSITORIES,
        "Too many repositories in checkpoint"
    );
    let payload = &bytes[12 + length..];
    let mut bundle_end = 0;
    for entry in &manifest.repositories {
        ensure!(valid_dir(&entry.state.dir), "Unsafe checkpoint directory");
        let end = entry
            .offset
            .checked_add(entry.length)
            .filter(|&end| end <= payload.len())
            .context("Checkpoint bundle out of range")?;
        bundle_end = bundle_end.max(end);
    }
    Ok((manifest, &payload[..bundle_end], &payload[bundle_end..]))
}

fn encode_store(store: &Store, data: &[u8]) -> anyhow::Result<Vec<u8>> {
    let metadata = serde_json::to_vec(store)?;
    let mut extension = Vec::new();
    extension.extend_from_slice(SCOPE_TRAILER);
    extension.extend_from_slice(&u32::try_from(metadata.len())?.to_be_bytes());
    extension.extend_from_slice(&metadata);
    extension.extend_from_slice(data);
    Ok(extension)
}

fn parse_store(extension: &[u8]) -> anyhow::Result<(Store, &[u8])> {
    ensure!(
        extension.len() >= 12 && &extension[..8] == SCOPE_TRAILER,
        "Unknown scope store extension"
    );
    let length = u32::from_be_bytes(extension[8..12].try_into()?) as usize;
    ensure!(
        length <= MAX_SCOPE_METADATA_BYTES,
        "Scope store metadata is too large"
    );
    let metadata = extension
        .get(12..12 + length)
        .context("Truncated scope store extension")?;
    let store: Store = serde_json::from_slice(metadata)?;
    ensure!(valid_store(&store.name), "Unsafe checkpoint store name");
    let bytes = &extension[12 + length..];
    ensure!(
        bytes.len() <= MAX_SCOPE_STORE_BYTES,
        "Checkpoint store is too large"
    );
    Ok((store, bytes))
}

/// Remove bundles for sources the replacement sandbox is no longer allowed to read.
pub(crate) fn restrict(bytes: &[u8], directories: &[String]) -> anyhow::Result<Option<Vec<u8>>> {
    let (mut manifest, bundles, _) = parse(bytes)?;
    let allowed =
        |entry: &Entry| entry.state.dir == "app" || directories.contains(&entry.state.dir);
    if manifest.repositories.iter().all(allowed) {
        return Ok(None);
    }
    manifest.repositories.retain(allowed);
    let mut retained = Vec::new();
    for entry in &mut manifest.repositories {
        let offset = retained.len();
        retained.extend_from_slice(&bundles[entry.offset..entry.offset + entry.length]);
        entry.offset = offset;
    }
    // The store holds evidence from a checkout. If any repo was excluded, do not copy it.
    Ok(Some(encode(&manifest, &retained)?))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Restored {
    pub dir: String,
    /// `restored`, `already_restored`, `kept_existing` or `failed`.
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Whether uncommitted work at checkpoint time is back in the working tree.
    pub working_tree_restored: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl Restored {
    fn new(dir: &str, status: &'static str) -> Self {
        Self {
            dir: dir.to_owned(),
            status,
            branch: None,
            commit: None,
            working_tree_restored: false,
            notes: vec![],
        }
    }
    fn note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }
}

/// A clean clone with no local branch work beyond `origin/HEAD`. Repository
/// checkout also creates the delivery branch at that same initial commit.
fn pristine_clone(dir: &Path) -> anyhow::Result<bool> {
    if !git(dir, &["status", "--porcelain", "--untracked-files=all"])?.is_empty() {
        return Ok(false);
    }
    let heads = branches(dir)?;
    let head = git_ok(dir, &["rev-parse", "--verify", "-q", "HEAD^{commit}"]);
    let base = git_ok(
        dir,
        &[
            "rev-parse",
            "--verify",
            "-q",
            "refs/remotes/origin/HEAD^{commit}",
        ],
    );
    Ok(head == base
        && heads
            .iter()
            .all(|branch| Some(branch.commit.as_str()) == base.as_deref()))
}

fn marker(dir: &Path) -> PathBuf {
    dir.join(".git").join(MARKER)
}

fn restore_one(root: &Path, id: &str, entry: &Entry, bundles: &[u8]) -> Restored {
    let state = &entry.state;
    let path = root.join(&state.dir);
    if std::fs::read_to_string(marker(&path)).is_ok_and(|m| m.trim() == id) {
        return Restored::new(&state.dir, "already_restored");
    }
    let prepared = if state.dir == "app" {
        if path.exists() {
            return Restored::new(&state.dir, "kept_existing")
                .note("The application already exists in this sandbox; its files were kept.");
        }
        std::fs::create_dir_all(&path)
            .map_err(anyhow::Error::from)
            .and_then(|()| git(&path, &["init", "-q"]).map(|_| ()))
    } else if !is_repository(&path) {
        Err(anyhow::anyhow!(
            "The repository was not cloned in this sandbox, so its checkpoint cannot be applied"
        ))
    } else {
        match pristine_clone(&path) {
            Ok(true) => Ok(()),
            Ok(false) => {
                return Restored::new(&state.dir, "kept_existing")
                    .note("The repository already has work in this sandbox; it was kept.");
            }
            Err(error) => Err(error),
        }
    };
    let bundle = &bundles[entry.offset..entry.offset + entry.length];
    match prepared.and_then(|()| apply(&path, id, state, bundle)) {
        Ok(restored) => restored,
        Err(error) => Restored::new(&state.dir, "failed").note(format!("{error:#}")),
    }
}

fn apply(
    path: &Path,
    id: &str,
    state: &RepositoryState,
    bundle: &[u8],
) -> anyhow::Result<Restored> {
    let scratch = scratch(path)?;
    let file = scratch.path().join("repo.bundle");
    std::fs::write(&file, bundle)?;
    let file = file.to_str().context("bundle path")?;
    git(path, &["bundle", "verify", "-q", file])
        .context("The checkpoint needs commits this clone does not have")?;
    git(
        path,
        &[
            "fetch",
            "-q",
            "--no-tags",
            "--update-head-ok",
            file,
            &format!("+refs/heads/*:{RESTORE_REFS}/heads/*"),
            &format!("+{SNAPSHOT_REF}:{SNAPSHOT_REF}"),
        ],
    )?;
    let mut restored = Restored::new(&state.dir, "restored");
    for branch in &state.branches {
        let (tip, note) = branch_tip(path, branch);
        if let Some(note) = note {
            restored = restored.note(note);
        }
        git(
            path,
            &["update-ref", &format!("refs/heads/{}", branch.name), &tip],
        )?;
        if let Some(upstream) = &branch.upstream
            && remote_tip(path, upstream).is_some()
        {
            git(
                path,
                &[
                    "branch",
                    "-q",
                    &format!("--set-upstream-to={upstream}"),
                    &branch.name,
                ],
            )?;
        }
    }
    match (&state.head.branch, &state.head.commit) {
        (Some(branch), Some(_)) => {
            git(path, &["checkout", "-q", "-f", branch, "--"])?;
        }
        (Some(branch), None) => {
            git(
                path,
                &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
            )?;
        }
        (None, Some(commit)) => {
            git(path, &["checkout", "-q", "-f", "--detach", commit, "--"])?;
        }
        (None, None) => bail!("Checkpoint has neither a branch nor a commit"),
    }
    let head = git_ok(path, &["rev-parse", "--verify", "-q", "HEAD^{commit}"]);
    if head == state.head.commit {
        match &head {
            Some(head) => {
                git(path, &["read-tree", "-m", "-u", head, &state.snapshot])?;
                git(path, &["reset", "-q"])?;
            }
            None => {
                git(path, &["read-tree", "-u", "--reset", &state.snapshot])?;
            }
        }
        restored.working_tree_restored = true;
    } else {
        restored = restored.note(format!(
            "The branch moved on after the checkpoint, so uncommitted changes were not applied; they are in {SNAPSHOT_REF} (git diff HEAD {SNAPSHOT_REF})"
        ));
    }
    for stale in git(path, &["for-each-ref", "--format=%(refname)", RESTORE_REFS])?.lines() {
        git(path, &["update-ref", "-d", stale])?;
    }
    std::fs::write(marker(path), id)?;
    restored.branch = git_ok(path, &["symbolic-ref", "-q", "--short", "HEAD"]);
    restored.commit = head;
    Ok(restored)
}

fn remote_tip(path: &Path, upstream: &str) -> Option<String> {
    git_ok(
        path,
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/remotes/{upstream}^{{commit}}"),
        ],
    )
}

fn descends(path: &Path, ancestor: &str, descendant: &str) -> bool {
    ancestor != descendant
        && git(path, &["merge-base", "--is-ancestor", ancestor, descendant]).is_ok()
}

/// Where a restored branch points: the checkpoint's commit, unless this clone
/// already has the same line of work further along (a commit pushed after the
/// checkpoint, or the default branch moving on). Diverged history keeps the
/// thread's commits; the remote's stay on their remote-tracking ref.
fn branch_tip(path: &Path, branch: &Branch) -> (String, Option<String>) {
    let local = git_ok(
        path,
        &[
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/heads/{}^{{commit}}", branch.name),
        ],
    );
    let upstream = branch.upstream.as_deref().and_then(|u| remote_tip(path, u));
    for (newer, source) in [(local, "this clone"), (upstream, "its remote")] {
        if let Some(newer) = newer
            && descends(path, &branch.commit, &newer)
        {
            return (
                newer,
                Some(format!(
                    "{} was further along in {source} than in the checkpoint; kept the newer commits",
                    branch.name
                )),
            );
        }
    }
    (branch.commit.clone(), None)
}

/// What the owner placed beside the parts: System's receipt for this checkpoint.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Placed {
    id: String,
    digest: String,
    parts: usize,
    saved_at: Option<String>,
    generation: Option<i64>,
    error: Option<String>,
}

fn read_placed(dir: &Path) -> anyhow::Result<(Placed, Vec<u8>)> {
    let placed: Placed =
        serde_json::from_slice(&read_regular(&dir.join("checkpoint.json"), PART_BYTES)?)?;
    if let Some(error) = &placed.error {
        bail!("System could not provide the checkpoint: {error}");
    }
    ensure!(
        (1..=MAX_PARTS).contains(&placed.parts),
        "Invalid checkpoint part count"
    );
    let mut bytes = Vec::new();
    for index in 0..placed.parts {
        bytes.extend(read_regular(
            &dir.join(format!("part-{index:04}")),
            PART_BYTES,
        )?);
        ensure!(bytes.len() <= MAX_BYTES, "Checkpoint too large");
    }
    ensure!(
        sha256(&bytes) == placed.digest,
        "Checkpoint digest mismatch"
    );
    Ok((placed, bytes))
}

/// Restore the checkpoint the owner placed in `placed` into `root`. Always
/// returns a report; a failure is described, never fatal to the entry.
pub fn restore(placed: &Path, root: &Path) -> Value {
    restore_checkpoint(placed, root, true)
}

fn restore_checkpoint(placed: &Path, root: &Path, restore_scope: bool) -> Value {
    let (receipt, bytes) = match read_placed(placed) {
        Ok(read) => read,
        Err(error) => return json!({"status":"failed","error":format!("{error:#}")}),
    };
    let (manifest, bundles, extension) = match parse(&bytes) {
        Ok(parsed) => parsed,
        Err(error) => {
            return json!({"status":"failed","checkpointId":receipt.id,"error":format!("{error:#}")});
        }
    };
    let repositories: Vec<Restored> = manifest
        .repositories
        .iter()
        .map(|entry| restore_one(root, &receipt.id, entry, bundles))
        .collect();
    let failed = repositories.iter().any(|r| r.status == "failed");
    let store =
        (restore_scope && !extension.is_empty()).then(|| restore_extension(root, extension));
    let partial = failed
        || store
            .as_ref()
            .is_some_and(|store| store["status"] == "failed");
    let restored = store
        .iter()
        .filter(|s| s["status"] == "restored")
        .map(|s| &s["name"])
        .collect::<Vec<_>>();
    json!({"status": if partial {"partial"} else {"restored"},
        "checkpointId": receipt.id, "savedAt": receipt.saved_at,
        "generation": receipt.generation, "repositories": repositories,
        "scopeStores": restored, "scopeStore": store})
}

fn restore_extension(root: &Path, extension: &[u8]) -> Value {
    let (store, bytes) = match parse_store(extension) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("Scope store was not restored: {error:#}");
            return json!({"status":"failed","error":error.to_string()});
        }
    };
    if let Err(error) = restore_store(root, &store, bytes) {
        eprintln!("Scope store {} was not restored: {error:#}", store.name);
        return json!({"name":store.name,"status":"failed","error":error.to_string()});
    }
    json!({"name":store.name,"status":"restored"})
}

fn restore_store(root: &Path, store: &Store, bytes: &[u8]) -> anyhow::Result<()> {
    ensure!(sha256(bytes) == store.sha256, "Scope store digest mismatch");
    let dir = root.join(".coding");
    std::fs::create_dir_all(&dir)?;
    ensure!(
        std::fs::symlink_metadata(&dir)?.is_dir(),
        "Not the scope store directory"
    );
    let target = dir.join(&store.name);
    let mut staged = tempfile::NamedTempFile::new_in(&dir)?;
    staged.write_all(bytes)?;
    match staged.persist_noclobber(&target) {
        Ok(_) => {}
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            ensure!(
                read_scope_store(&dir, &store.name, MAX_SCOPE_STORE_BYTES)? == bytes,
                "Existing scope store differs"
            );
        }
        Err(error) => return Err(error.error.into()),
    }
    remember_scope(&dir, &store.name, &store.sha256)
}

pub(crate) fn repair_scope(root: &Path, name: &str, digest: &str) -> anyhow::Result<()> {
    repair_scope_from(Path::new(BOOT_CHECKPOINT), root, name, digest)
}

pub(crate) fn repair_scope_from(
    placed: &Path,
    root: &Path,
    name: &str,
    digest: &str,
) -> anyhow::Result<()> {
    let (_, bytes) = read_placed(placed)?;
    let (_, _, extension) = parse(&bytes)?;
    let (store, data) = parse_store(extension)?;
    ensure!(
        store.name == name && store.sha256 == digest && sha256(data) == digest,
        "Checkpoint does not match the Studio freeze receipt"
    );
    std::fs::create_dir_all(root)?;
    ensure!(
        std::fs::symlink_metadata(root)?.is_dir(),
        "Not the scope store directory"
    );
    let mut staged = tempfile::NamedTempFile::new_in(root)?;
    staged.write_all(data)?;
    staged.persist(root.join(name))?;
    Ok(())
}

/// `system-agent code-restore <placed-dir>`: entry-time restore into /sandbox.
pub fn main(arguments: &[String]) -> i32 {
    let Some(placed) = arguments.first() else {
        eprintln!("usage: system-agent code-restore <checkpoint directory>");
        return 2;
    };
    let report = restore(Path::new(placed), Path::new(SANDBOX));
    eprintln!("code checkpoint restore: {report}");
    // A later boot of the same sandbox finds everything already restored; keep
    // the first report, which says what came back.
    let repeated = report["repositories"]
        .as_array()
        .is_some_and(|r| !r.is_empty() && r.iter().all(|r| r["status"] == "already_restored"));
    if repeated && report["status"] == "restored" && Path::new(REPORT).is_file() {
        return 0;
    }
    let written = Path::new(REPORT)
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(REPORT, report.to_string()));
    if let Err(error) = written {
        eprintln!("writing {REPORT} failed: {error}");
        return 1;
    }
    0
}

/// Last checkpoint System accepted from this sandbox.
#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    state_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    store_digest: Option<String>,
    checkpoint_id: Value,
    #[serde(default)]
    saved_at: u64,
    /// Archive digest System committed; unchanged work re-commits it by digest.
    #[serde(default)]
    digest: String,
}

/// While a session is still writing, save at most this often.
pub(crate) const RUNNING_INTERVAL_SECS: u64 = 60;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn saved(path: &Path) -> Option<Saved> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Capture and hand the checkpoint to System when the work changed since the last
/// one. Parts are content-addressed and System keys the commit by archive digest,
/// so an interrupted or repeated save converges on one checkpoint per digest. `settled` work
/// (no session writing) is always saved; running work at most once a minute.
/// [`crate::coding`] calls this every minute while a supervised session runs.
pub async fn save(client: &crate::client::StudioClient, settled: bool) -> anyhow::Result<Value> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _held = LOCK.lock().await;
    let binding = crate::minion::binding()?
        .filter(|b| b.kind == "thread")
        .context("Code checkpoints are taken only inside a thread environment")?;
    let state = Path::new(STATE);
    let last = saved(state);
    if !settled
        && last
            .as_ref()
            .is_some_and(|s| now().saturating_sub(s.saved_at) < RUNNING_INTERVAL_SECS)
    {
        return Ok(json!({"saved":false,"deferred":true}));
    }
    let Some(archive) = tokio::task::spawn_blocking(|| capture(Path::new(SANDBOX))).await?? else {
        return Ok(json!({"saved":false,"reason":"no repositories"}));
    };
    let unchanged = last.as_ref().is_some_and(|s| {
        s.state_digest == archive.state_digest && s.store_digest == archive.store_digest
    });
    // Unchanged work is confirmed to System at most once a minute, so the time of
    // its latest checkpoint is when this state was last captured, which is what
    // a replacement measures its capture window from.
    if unchanged
        && last
            .as_ref()
            .is_none_or(|s| now().saturating_sub(s.saved_at) < RUNNING_INTERVAL_SECS)
    {
        return Ok(json!({"saved":false,"unchanged":true}));
    }
    let receipt = if unchanged && last.as_ref().is_some_and(|s| s.digest == archive.digest) {
        // System already holds every part of this digest: commit it again.
        let commit = requests(binding.generation, &archive)
            .pop()
            .context("checkpoint commit request")?;
        client.execute("team.code_checkpoint", commit).await?
    } else {
        upload(client, binding.generation, &archive).await?
    };
    let record = Saved {
        state_digest: archive.state_digest.clone(),
        store_digest: archive.store_digest.clone(),
        checkpoint_id: receipt["checkpointId"].clone(),
        saved_at: now(),
        digest: archive.digest.clone(),
    };
    if let Some(parent) = state.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(state, serde_json::to_vec(&record)?)?;
    Ok(
        json!({"saved":true,"unchanged":unchanged,"checkpointId":receipt["checkpointId"],"bytes":archive.bytes.len()}),
    )
}

/// The tool-facing request bodies, separate from transport for testing.
pub fn requests(generation: u64, archive: &Archive) -> Vec<Value> {
    use base64::Engine;
    let chunks: Vec<&[u8]> = archive.bytes.chunks(PART_BYTES).collect();
    let mut bodies: Vec<Value> = chunks
        .iter()
        .enumerate()
        .map(|(index, chunk)| {
            json!({"action":"part","generation":generation,"digest":archive.digest,
                "index":index,"count":chunks.len(),"sha256":sha256(chunk),
                "data":base64::engine::general_purpose::STANDARD.encode(chunk)})
        })
        .collect();
    bodies.push(json!({"action":"commit","generation":generation,
        "digest":archive.digest,"size":archive.bytes.len(),"count":chunks.len(),
        "repositories":archive.repositories}));
    bodies
}

async fn upload(
    client: &crate::client::StudioClient,
    generation: u64,
    archive: &Archive,
) -> anyhow::Result<Value> {
    let mut receipt = Value::Null;
    for body in requests(generation, archive) {
        receipt = client.execute("team.code_checkpoint", body).await?;
    }
    Ok(receipt)
}

#[cfg(test)]
mod scope_checkpoint_tests {
    use super::*;

    fn name(pin: char) -> String {
        format!("scope-{}.db", pin.to_string().repeat(64))
    }

    fn manifest(repositories: Vec<Entry>) -> Manifest {
        Manifest {
            version: 1,
            repositories,
        }
    }

    fn place(dir: &Path, bytes: &[u8]) -> anyhow::Result<()> {
        std::fs::write(dir.join("part-0000"), bytes)?;
        std::fs::write(
            dir.join("checkpoint.json"),
            json!({"id":"c1","parts":1,"digest":sha256(bytes)}).to_string(),
        )?;
        Ok(())
    }

    #[test]
    fn scope_store_capture() -> anyhow::Result<()> {
        let sandbox = tempfile::tempdir()?;
        let root = sandbox.path().join(".coding");
        std::fs::create_dir(&root)?;
        let current = root.join(name('a'));
        let stale = root.join(name('b'));
        std::fs::write(&stale, b"stale")?;
        assert!(frozen_store(sandbox.path())?.is_none());
        remember_scope(&root, &name('a'), &sha256(b"current"))?;
        std::fs::write(&current, b"current")?;
        let (store, bytes) = frozen_store(sandbox.path())?.context("No current store")?;
        assert_eq!(store.name, name('a'));
        assert_eq!(bytes, b"current");

        std::fs::remove_file(&current)?;
        std::os::unix::fs::symlink(&stale, &current)?;
        assert!(frozen_store(sandbox.path()).is_err());
        std::fs::remove_file(&current)?;
        std::fs::File::create(&current)?.set_len(MAX_SCOPE_STORE_BYTES as u64 + 1)?;
        assert!(frozen_store(sandbox.path()).is_err());
        Ok(())
    }

    #[test]
    fn checkpoint_legacy_compatibility() -> anyhow::Result<()> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct LegacyManifest {
            version: u32,
            repositories: Vec<Entry>,
        }
        let manifest = manifest(vec![Entry {
            state: RepositoryState {
                dir: "repos/example".into(),
                head: Head {
                    branch: None,
                    commit: None,
                },
                snapshot: String::new(),
                branches: Vec::new(),
                base: None,
            },
            offset: 0,
            length: 3,
        }]);
        let legacy = encode(&manifest, b"git")?;
        assert!(parse(&legacy)?.2.is_empty());
        let mut newer = legacy.clone();
        let store = Store {
            name: name('a'),
            sha256: sha256(b"db"),
        };
        newer.extend_from_slice(&encode_store(&store, b"db")?);

        let manifest_end = 12 + u32::from_be_bytes(newer[8..12].try_into()?) as usize;
        let old: LegacyManifest = serde_json::from_slice(&newer[12..manifest_end])?;
        assert_eq!(old.version, 1);

        let entry = &old.repositories[0];
        let payload = &newer[manifest_end..];
        assert_eq!(&payload[entry.offset..entry.offset + entry.length], b"git");
        assert_eq!(parse(&newer)?.1, b"git");
        assert!(restrict(&newer, &["repos/example".into()])?.is_none());
        let restricted = restrict(&newer, &[])?.context("Checkpoint was not restricted")?;
        let (filtered, bundles, extension) = parse(&restricted)?;
        assert!(filtered.repositories.is_empty() && bundles.is_empty() && extension.is_empty());
        Ok(())
    }

    #[test]
    fn scope_store_is_not_restored_across_threads() -> anyhow::Result<()> {
        let placed = tempfile::tempdir()?;
        let sandbox = tempfile::tempdir()?;
        let store = Store {
            name: name('a'),
            sha256: sha256(b"db"),
        };
        let mut bytes = encode(&manifest(Vec::new()), &[])?;
        bytes.extend_from_slice(&encode_store(&store, b"db")?);
        place(placed.path(), &bytes)?;

        let report = restore_checkpoint(placed.path(), sandbox.path(), false);
        assert_eq!(report["status"], "restored");
        assert!(report["scopeStore"].is_null());
        assert!(!sandbox.path().join(".coding").exists());
        assert_eq!(
            restore(placed.path(), sandbox.path())["scopeStore"]["status"],
            "restored"
        );
        Ok(())
    }

    #[test]
    fn scope_store_restore_failures() -> anyhow::Result<()> {
        let placed = tempfile::tempdir()?;
        let sandbox = tempfile::tempdir()?;
        let legacy = encode(&manifest(Vec::new()), &[])?;
        for (name, digest, reason) in [
            (
                "../scope.db".into(),
                sha256(b"db"),
                "Unsafe checkpoint store name",
            ),
            (name('a'), sha256(b"old-db"), "Scope store digest mismatch"),
        ] {
            let mut bytes = legacy.clone();
            bytes.extend_from_slice(&encode_store(
                &Store {
                    name,
                    sha256: digest,
                },
                b"db",
            )?);
            place(placed.path(), &bytes)?;
            let report = restore(placed.path(), sandbox.path());
            assert_eq!(report["status"], "partial");
            assert_eq!(report["scopeStore"]["error"], reason);
            assert!(!sandbox.path().join(".coding").exists());
        }
        Ok(())
    }
}
