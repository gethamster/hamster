//! Per-project sandbox snapshots: `system snapshot build`.
//!
//! A project commits `.system/sandbox.Dockerfile` (`ARG BASE` / `FROM ${BASE}`; the
//! build context is the repository root). The recipe installs the toolchain and
//! dependencies and places the project at [`APP_DIR`]. The result is recorded in a
//! registry file (`snapshots.json`) that sandbox access and the minion owner read.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

/// Where the recipe must place the project inside the image.
pub const APP_DIR: &str = "/usr/local/share/system-minion/app";
/// The entrypoint the base image provides; a snapshot must keep it.
pub const ENTRYPOINT: &str = "/usr/local/bin/system-minion-entry";
const RECIPE: &str = ".system/sandbox.Dockerfile";
const BASE_TAG: &str = "system-snapshot-base";

pub const USAGE: &str = "\
  system snapshot build --project <uuid> --repo <path> --base <image> --registry <snapshots.json> [--allow-dirty]
";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub project: Uuid,
    pub template: String,
    pub image: String,
    pub fingerprint: String,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registry {
    pub snapshots: Vec<Entry>,
}

/// The sandbox template name for a project: `snap-<first 14 hex of its ID>`.
/// OpenShell limits template names to 19 characters.
pub fn template_name(project: Uuid) -> String {
    format!("snap-{}", &project.simple().to_string()[..14])
}

impl Registry {
    /// Reads the registry; a missing file is an empty registry.
    pub fn load(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("{} is not a valid snapshot registry", path.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
        }
    }

    pub fn entry(&self, project: Uuid) -> Option<&Entry> {
        self.snapshots.iter().find(|entry| entry.project == project)
    }

    /// A copy with the entry added, or replaced when the project already has one.
    pub fn with_entry(&self, entry: Entry) -> Self {
        let mut snapshots: Vec<Entry> = self
            .snapshots
            .iter()
            .filter(|old| old.project != entry.project)
            .cloned()
            .collect();
        snapshots.push(entry);
        snapshots.sort_by_key(|entry| entry.project);
        Self { snapshots }
    }

    /// The `project_placements` list for the sandbox access configuration.
    pub fn placements(&self) -> Vec<serde_json::Value> {
        self.snapshots
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "project": entry.project,
                    "template": entry.template,
                    "image": entry.image,
                })
            })
            .collect()
    }

    /// Atomic, owner-only write: temporary file, then rename.
    pub fn save(&self, path: &Path) -> Result<()> {
        let temporary = path.with_extension("tmp");
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)
            .with_context(|| format!("write {}", temporary.display()))?;
        file.write_all(&serde_json::to_vec_pretty(self)?)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    }
}

/// A digest of everything a snapshot build reads: the base image, the recipe and the
/// project source (`source` is a git tree id, plus the content of any allowed
/// uncommitted files). Each input is length-prefixed so inputs cannot run together.
pub fn fingerprint(base_id: &str, recipe: &[u8], source: &str) -> String {
    let mut hasher = Sha256::new();
    for part in [base_id.as_bytes(), recipe, source.as_bytes()] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub struct Request {
    pub project: Uuid,
    pub repo: PathBuf,
    pub base: String,
    pub registry: PathBuf,
    pub allow_dirty: bool,
}

pub fn run(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("build") => build(&parse(&args[1..])?),
        _ => bail!("usage:\n{USAGE}"),
    }
}

fn parse(args: &[String]) -> Result<Request> {
    let (mut project, mut repo, mut base, mut registry) = (None, None, None, None);
    let mut allow_dirty = false;
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        if flag == "--allow-dirty" {
            allow_dirty = true;
            continue;
        }
        let value = args
            .next()
            .with_context(|| format!("{flag} needs a value\n{USAGE}"))?;
        match flag.as_str() {
            "--project" => {
                project = Some(Uuid::parse_str(value).context("--project must be a UUID")?)
            }
            "--repo" => repo = Some(PathBuf::from(value)),
            "--base" => base = Some(value.clone()),
            "--registry" => registry = Some(PathBuf::from(value)),
            other => bail!("unknown option `{other}`\n{USAGE}"),
        }
    }
    Ok(Request {
        project: project.context("--project is required")?,
        repo: repo.context("--repo is required")?,
        base: base.context("--base is required")?,
        registry: registry.context("--registry is required")?,
        allow_dirty,
    })
}

fn docker(args: &[&str]) -> Result<String> {
    let output = Command::new("docker")
        .env("DOCKER_BUILDKIT", "1")
        .args(args)
        .output()
        .context("docker is required")?;
    if !output.status.success() {
        bail!(
            "`docker {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

fn git(repo: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .context("git is required")?;
    if !output.status.success() {
        bail!(
            "`git {}` failed in {}: {}",
            args.join(" "),
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?)
}

/// The source identity of `repo`: the git tree of the repository, or of its
/// subdirectory when `repo` is inside a larger repository. Uncommitted changes in
/// that scope are refused, or with `allow_dirty` hashed into the identity.
fn source_id(repo: &Path, allow_dirty: bool) -> Result<String> {
    let prefix = git(repo, &["rev-parse", "--show-prefix"])?;
    let prefix = prefix.trim().trim_end_matches('/');
    let rev = if prefix.is_empty() {
        "HEAD^{tree}".to_owned()
    } else {
        format!("HEAD:{prefix}")
    };
    let tree = git(repo, &["rev-parse", &rev])?.trim().to_owned();
    let changed = git(
        repo,
        &[
            "ls-files",
            "-z",
            "-m",
            "-o",
            "--exclude-standard",
            "--full-name",
            ".",
        ],
    )?;
    let staged = git(repo, &["diff", "--cached", "--name-only", "--", "."])?;
    if changed.is_empty() && staged.trim().is_empty() {
        return Ok(tree);
    }
    if !allow_dirty {
        bail!(
            "{} has uncommitted changes. Commit them first, or pass --allow-dirty to \
             fingerprint the working files as they are",
            repo.display()
        );
    }
    let top = PathBuf::from(git(repo, &["rev-parse", "--show-toplevel"])?.trim());
    let mut hasher = Sha256::new();
    hasher.update(tree.as_bytes());
    let mut names: Vec<&str> = changed.split('\0').filter(|n| !n.is_empty()).collect();
    names.extend(staged.lines());
    names.sort_unstable();
    names.dedup();
    for name in names {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        // A deleted file hashes as empty content.
        hasher.update(fs::read(top.join(name)).unwrap_or_default());
        hasher.update([0]);
    }
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(format!("{tree}+dirty:{digest}"))
}

fn image_exists(reference: &str) -> bool {
    docker(&["image", "inspect", "--format", "{{.Id}}", reference]).is_ok()
}

fn layers(reference: &str) -> Result<Vec<String>> {
    let json = docker(&[
        "image",
        "inspect",
        "--format",
        "{{json .RootFS.Layers}}",
        reference,
    ])?;
    serde_json::from_str(&json).with_context(|| format!("layers of {reference}"))
}

/// The base's layers must be the first layers of the snapshot, so it only adds to the base.
fn layers_extend(base: &[String], snapshot: &[String]) -> bool {
    !base.is_empty() && snapshot.starts_with(base)
}

/// The runtime settings that decide how a thread sandbox starts. The sandbox policy
/// makes the image's working directory writable (`include_workdir`), so a recipe that
/// leaves a different WORKDIR makes `/sandbox` read-only and the minion entry fails.
/// Sandboxes keep some image ENV (PATH) and drop the rest (RUSTUP_HOME), so a recipe
/// cannot rely on ENV either.
const RUNTIME: &str = "{{json .Config.WorkingDir}} {{json .Config.User}} \
                       {{json .Config.Entrypoint}} {{json .Config.Cmd}} {{json .Config.Env}}";

fn runtime(reference: &str) -> Result<String> {
    docker(&["image", "inspect", "--format", RUNTIME, reference])
}

/// The snapshot may add files only; it must start exactly like its base.
fn runtime_unchanged(base: &str, snapshot: &str) -> Result<()> {
    if base != snapshot {
        bail!(
            "the snapshot is not valid: it changes how the sandbox starts \
             (WORKDIR, USER, ENTRYPOINT, CMD or ENV: base {base}, snapshot {snapshot}). \
             End the recipe with `WORKDIR /sandbox`, do not set USER, ENTRYPOINT, CMD or ENV, \
             and put tools on the default PATH (for example in /usr/local/bin)"
        );
    }
    Ok(())
}

fn verify(id: &str, base_id: &str) -> Result<()> {
    for (flag, path, what) in [
        ("-d", APP_DIR, "a directory"),
        ("-e", ENTRYPOINT, "present"),
    ] {
        let status = Command::new("docker")
            .args(["run", "--rm", "--entrypoint", "test", id, flag, path])
            .status()
            .context("docker is required")?;
        if !status.success() {
            bail!("the snapshot is not valid: {path} must be {what}. Fix the recipe");
        }
    }
    if !layers_extend(&layers(base_id)?, &layers(id)?) {
        bail!(
            "the snapshot is not valid: its layers do not start with the base image's layers. \
             The recipe must start with `FROM ${{BASE}}` and must not change the base"
        );
    }
    runtime_unchanged(&runtime(base_id)?, &runtime(id)?)
}

pub fn build(request: &Request) -> Result<()> {
    let recipe_path = request.repo.join(RECIPE);
    let recipe = fs::read(&recipe_path).with_context(|| {
        format!(
            "{} not found; the project has no snapshot recipe",
            recipe_path.display()
        )
    })?;
    let base_id = docker(&["image", "inspect", "--format", "{{.Id}}", &request.base])
        .with_context(|| format!("base image {} is not available locally", request.base))?;
    let source = source_id(&request.repo, request.allow_dirty)?;
    let print = fingerprint(&base_id, &recipe, &source);

    let registry = Registry::load(&request.registry)?;
    // An entry recorded under an older template name is rewritten (a cache-hit rebuild).
    if let Some(entry) = registry.entry(request.project)
        && entry.fingerprint == print
        && entry.template == template_name(request.project)
        && image_exists(&entry.image)
    {
        println!("snapshot up to date: {} ({})", entry.template, entry.image);
        return Ok(());
    }

    // BuildKit cannot use a bare `sha256:` id in FROM, so the base gets a tag.
    let hex = base_id.strip_prefix("sha256:").unwrap_or(&base_id);
    let tag = format!("{BASE_TAG}:{}", &hex[..12.min(hex.len())]);
    docker(&["tag", &base_id, &tag])?;
    eprintln!("==> Building snapshot for project {}", request.project);
    let recipe_arg = recipe_path.to_string_lossy();
    let repo_arg = request.repo.to_string_lossy();
    let id = docker(&[
        "build",
        "-f",
        &recipe_arg,
        "--build-arg",
        &format!("BASE={tag}"),
        "-q",
        &repo_arg,
    ])?;
    if !id.starts_with("sha256:") || id.len() != 71 {
        bail!("docker build returned no image id (got `{id}`)");
    }
    verify(&id, &base_id)?;

    let entry = Entry {
        project: request.project,
        template: template_name(request.project),
        image: id,
        fingerprint: print,
    };
    registry.with_entry(entry.clone()).save(&request.registry)?;
    println!("snapshot built: {} ({})", entry.template, entry.image);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(project: Uuid, image: &str) -> Entry {
        Entry {
            project,
            template: template_name(project),
            image: image.into(),
            fingerprint: "f".repeat(64),
        }
    }

    #[test]
    fn fingerprint_changes_with_each_input() {
        let base = fingerprint("sha256:a", b"recipe", "tree1");
        assert_eq!(base.len(), 64);
        assert_eq!(base, fingerprint("sha256:a", b"recipe", "tree1"));
        assert_ne!(base, fingerprint("sha256:b", b"recipe", "tree1"));
        assert_ne!(base, fingerprint("sha256:a", b"recipe2", "tree1"));
        assert_ne!(base, fingerprint("sha256:a", b"recipe", "tree2"));
        // Inputs cannot be shifted across the boundary.
        assert_ne!(fingerprint("ab", b"c", "d"), fingerprint("a", b"bc", "d"));
    }

    #[test]
    fn template_name_fits_the_gateway_limit() {
        let id = Uuid::parse_str("0b6f2a1e-4c3d-4e5f-8a9b-0c1d2e3f4a5b").unwrap();
        assert_eq!(template_name(id), "snap-0b6f2a1e4c3d4e");
        // OpenShell rejects template names longer than 19 characters.
        assert!(template_name(Uuid::max()).len() <= 19);
    }

    #[test]
    fn upsert_adds_then_replaces() {
        let (one, two) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let registry = Registry::default()
            .with_entry(entry(one, "sha256:old"))
            .with_entry(entry(two, "sha256:two"));
        let replaced = registry.with_entry(entry(one, "sha256:new"));
        assert_eq!(replaced.snapshots.len(), 2);
        assert_eq!(replaced.entry(one).unwrap().image, "sha256:new");
        assert_eq!(registry.entry(one).unwrap().image, "sha256:old");
    }

    #[test]
    fn registry_round_trips_and_placements_omit_fingerprint() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("snapshots.json");
        assert!(Registry::load(&path).unwrap().snapshots.is_empty());
        let registry = Registry::default().with_entry(entry(Uuid::from_u128(7), "sha256:x"));
        registry.save(&path).unwrap();
        assert_eq!(Registry::load(&path).unwrap(), registry);
        let placements = registry.placements();
        assert_eq!(placements[0]["image"], "sha256:x");
        assert_eq!(placements[0]["project"], Uuid::from_u128(7).to_string());
        assert!(placements[0].get("fingerprint").is_none());
    }

    #[test]
    fn layer_prefix_rule() {
        let base: Vec<String> = vec!["a".into(), "b".into()];
        assert!(layers_extend(&base, &["a".into(), "b".into(), "c".into()]));
        assert!(!layers_extend(&base, &["a".into(), "x".into(), "c".into()]));
        assert!(!layers_extend(&base, &["a".into()]));
        assert!(!layers_extend(&[], &["a".into()]));
    }

    #[test]
    fn a_snapshot_must_start_like_its_base() {
        let base = r#""/sandbox" "" null ["/bin/sleep","infinity"] ["PATH=/usr/bin"]"#;
        assert!(runtime_unchanged(base, base).is_ok());
        // The live failure: a recipe left WORKDIR at the app folder.
        let moved = r#""/usr/local/share/system-minion/app" "" null ["/bin/sleep","infinity"] ["PATH=/usr/bin"]"#;
        let error = runtime_unchanged(base, moved).unwrap_err().to_string();
        assert!(error.contains("WORKDIR /sandbox"), "{error}");
        // The second live failure: a rustup proxy put first on PATH by ENV.
        let path = r#""/sandbox" "" null ["/bin/sleep","infinity"] ["PATH=/usr/local/cargo/bin:/usr/bin"]"#;
        assert!(runtime_unchanged(base, path).is_err());
    }

    #[test]
    fn parse_requires_every_option() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let id = Uuid::from_u128(3).to_string();
        let ok = parse(&args(&[
            "--project",
            &id,
            "--repo",
            "/r",
            "--base",
            "b:1",
            "--registry",
            "/s.json",
        ]))
        .unwrap();
        assert!(!ok.allow_dirty);
        assert!(parse(&args(&["--project", "nope"])).is_err());
        assert!(parse(&args(&["--project", &id])).is_err());
    }
}
