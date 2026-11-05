//! Per-project sandbox snapshots: `system snapshot build`.
//!
//! A project commits `.system/sandbox.Dockerfile` (`ARG BASE` / `FROM ${BASE}`; the
//! build context is the committed project tree). The recipe installs the toolchain and
//! fills dependency caches under `/usr/local/share/system-minion/seed` (which the thread
//! entry copies into `/sandbox` on first boot) from the lockfiles; a project without a
//! linked repository also places its source at [`APP_DIR`]. The result is recorded in
//! a registry file (`snapshots.json`) that sandbox access and the minion owner read.
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use uuid::Uuid;

/// Where a project without a linked repository places its source inside the image
/// (the thread image ships an example application there).
pub const APP_DIR: &str = "/usr/local/share/system-minion/app";
/// The entrypoint the base image provides; a snapshot must keep it.
pub const ENTRYPOINT: &str = "/usr/local/bin/system-minion-entry";
const RECIPE: &str = ".system/sandbox.Dockerfile";
const BASE_TAG: &str = "system-snapshot-base";
/// The local repository that names built snapshots, `system-snapshot:<template>`.
const SNAPSHOT_REPOSITORY: &str = "system-snapshot";
/// When set, a GitHub token is forwarded to the recipe as the secret `github_token`.
const GITHUB_TOKEN_ENV: &str = "GITHUB_TOKEN";
const GITHUB_TOKEN_SECRET: &str = "id=github_token,env=GITHUB_TOKEN";

pub const USAGE: &str = "\
  system snapshot build --project <uuid> --repo <path> --base <image> --registry <snapshots.json>
                        [--allow-dirty] [--push <registry/repository>]
";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub project: Uuid,
    pub template: String,
    /// A local image ID, or `<repository>@sha256:<digest>` after `--push`.
    pub image: String,
    pub fingerprint: String,
    /// The ID of the base image the snapshot was built on. An entry without it is stale.
    #[serde(default)]
    pub base: String,
    /// The absolute repository path, so the snapshot can be rebuilt on a new base.
    #[serde(default)]
    pub repo: Option<PathBuf>,
    #[serde(default)]
    pub allow_dirty: bool,
    /// The repository the snapshot is pushed to, when it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub push: Option<String>,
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

    /// Adds or replaces `entry` in the registry file under an exclusive lock, so
    /// concurrent builds of different projects cannot drop each other's entries.
    pub fn record(path: &Path, entry: Entry) -> Result<()> {
        let lock_path = path.with_extension("lock");
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)
            .with_context(|| format!("open {}", lock_path.display()))?;
        lock.lock()
            .with_context(|| format!("lock {}", lock_path.display()))?;
        // The lock is released when `lock` is dropped.
        Self::load(path)?.with_entry(entry).save(path)
    }
}

/// A digest of everything a snapshot build reads: the base image, the recipe and the
/// repository files the recipe copies (`source`, from [`source_id`]). Each input is
/// length-prefixed so inputs cannot run together.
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
    pub push: Option<String>,
}

pub fn run(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("build") => build(&parse(&args[1..])?).map(drop),
        _ => bail!("usage:\n{USAGE}"),
    }
}

fn parse(args: &[String]) -> Result<Request> {
    let (mut project, mut repo, mut base, mut registry, mut push) = (None, None, None, None, None);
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
            "--push" => push = Some(value.clone()),
            other => bail!("unknown option `{other}`\n{USAGE}"),
        }
    }
    Ok(Request {
        project: project.context("--project is required")?,
        repo: repo.context("--repo is required")?,
        base: base.context("--base is required")?,
        registry: registry.context("--registry is required")?,
        allow_dirty,
        push,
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

/// Whether a `RUN` line bind-mounts the build context. A bind mount `from=` a
/// stage or a named build context (the snapshot builder's `gitdeps`) reads no
/// file of the repository.
fn binds_context(line: &str) -> bool {
    line.split_whitespace()
        .filter_map(|word| word.strip_prefix("--mount="))
        .any(|mount| {
            let options: Vec<&str> = mount.split(',').collect();
            let kind = options
                .iter()
                .find_map(|option| option.strip_prefix("type="))
                .unwrap_or("bind");
            kind == "bind" && !options.iter().any(|option| option.starts_with("from="))
        })
}

/// The build-context paths the recipe reads: the sources of its `COPY` and `ADD`
/// instructions, relative to the repository root. `None` means the whole repository:
/// the recipe copies `.`, uses a wildcard or a path outside the root, or bind-mounts
/// the context. A recipe that copies only its lockfiles is then rebuilt only when
/// they change, not for every source commit.
fn context_paths(recipe: &str) -> Option<Vec<String>> {
    let joined = recipe.replace("\\\n", " ");
    let mut paths = Vec::new();
    for line in joined.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some((instruction, args)) = words.split_first() else {
            continue;
        };
        if binds_context(line) {
            return None;
        }
        if !matches!(instruction.to_ascii_uppercase().as_str(), "COPY" | "ADD") {
            continue;
        }
        if args.iter().any(|arg| arg.starts_with("--from")) {
            continue; // Another stage or image, not the build context.
        }
        let args: Vec<&str> = args
            .iter()
            .copied()
            .filter(|a| !a.starts_with("--"))
            .collect();
        let args: Vec<String> = match args.first() {
            // The JSON form: COPY ["a", "b", "dest"].
            Some(first) if first.starts_with('[') => serde_json::from_str(&args.join(" ")).ok()?,
            _ => args.iter().map(|a| a.to_string()).collect(),
        };
        let Some((_, sources)) = args.split_last() else {
            continue;
        };
        for source in sources {
            if source.starts_with("<<") || source.contains("://") {
                continue; // A heredoc is in the recipe; a URL is outside the repository.
            }
            let path = source.trim_start_matches("./").trim_end_matches('/');
            if path.is_empty()
                || path == "."
                || path.starts_with('/')
                || path.split('/').any(|part| part == "..")
                || path.contains(['*', '?', '['])
            {
                return None;
            }
            paths.push(path.to_owned());
        }
    }
    paths.sort_unstable();
    paths.dedup();
    Some(paths)
}

/// The source identity of `repo` for a recipe that reads `paths` (`None`: all of it):
/// the git object of each path at HEAD (of the repository, or of its subdirectory when
/// `repo` is inside a larger repository). Uncommitted changes to those paths are
/// refused, or with `allow_dirty` hashed into the identity.
fn source_id(repo: &Path, paths: Option<&[String]>, allow_dirty: bool) -> Result<String> {
    let prefix = git(repo, &["rev-parse", "--show-prefix"])?;
    let prefix = prefix.trim().trim_end_matches('/');
    let object = |path: &str| {
        let rev = match (prefix.is_empty(), path.is_empty()) {
            (true, true) => "HEAD^{tree}".to_owned(),
            (true, false) => format!("HEAD:{path}"),
            (false, true) => format!("HEAD:{prefix}"),
            (false, false) => format!("HEAD:{prefix}/{path}"),
        };
        // A path that is not committed has no object; only --allow-dirty accepts it.
        git(repo, &["rev-parse", "--verify", "--quiet", &rev])
            .map(|id| id.trim().to_owned())
            .unwrap_or_default()
    };
    // The whole repository is the one path "" (pathspec ".").
    let whole = [String::new()];
    let paths = paths.unwrap_or(&whole);
    let tree: String = paths
        .iter()
        .map(|path| format!("{path}={}\n", object(path)))
        .collect();
    if paths.is_empty() {
        return Ok(tree);
    }
    let pathspecs = paths
        .iter()
        .map(|path| if path.is_empty() { "." } else { path.as_str() });
    let mut changed_args = vec![
        "ls-files",
        "-z",
        "-m",
        "-o",
        "--exclude-standard",
        "--full-name",
        "--",
    ];
    changed_args.extend(pathspecs.clone());
    let changed = git(repo, &changed_args)?;
    let mut staged_args = vec!["diff", "--cached", "--name-only", "--"];
    staged_args.extend(pathspecs);
    let staged = git(repo, &staged_args)?;
    if !tree.contains("=\n") && changed.is_empty() && staged.trim().is_empty() {
        return Ok(tree);
    }
    if !allow_dirty {
        bail!(
            "{} has uncommitted changes in the snapshot recipe or the files it copies. Commit \
             them first, or pass --allow-dirty to fingerprint the working files as they are",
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

/// The committed tree of the project directory: `HEAD^{tree}` at the top level of a
/// repository, or `HEAD:<prefix>` for a project inside a larger repository.
fn project_tree(repo: &Path) -> Result<String> {
    let prefix = git(repo, &["rev-parse", "--show-prefix"])?;
    let prefix = prefix.trim().trim_end_matches('/');
    Ok(if prefix.is_empty() {
        "HEAD^{tree}".to_owned()
    } else {
        format!("HEAD:{prefix}")
    })
}

/// Runs `docker build` for the recipe. A clean source builds from `git archive` of
/// the project's committed tree, so ignored build output (`target/`, `node_modules/`)
/// is never sent; the fingerprint covers the files the recipe copies from it. A dirty
/// source (`--allow-dirty`) builds from the working directory.
fn docker_build(repo: &Path, source: &str, args: &[&str]) -> Result<String> {
    let mut build = Command::new("docker");
    build.env("DOCKER_BUILDKIT", "1").arg("build").args(args);
    // A recipe that fetches private git dependencies reads this BuildKit secret; it is
    // never part of a layer, the build arguments or the fingerprint.
    if let Some(token) = github_token() {
        build
            .env(GITHUB_TOKEN_ENV, token)
            .args(["--secret", GITHUB_TOKEN_SECRET]);
    }
    if source.contains("+dirty:") {
        build.arg("-f").arg(repo.join(RECIPE)).arg(repo);
        return finish(
            "docker build",
            build.output().context("docker is required")?,
        );
    }
    // From a subdirectory, `git archive` keeps only that subdirectory's path inside
    // the tree, which for a subdirectory tree is empty. Run it from the top level.
    // The fingerprint (`source`) is not a tree-ish; archive the project tree itself.
    let tree = project_tree(repo)?;
    let top = git(repo, &["rev-parse", "--show-toplevel"])?;
    let mut archive = Command::new("git")
        .arg("-C")
        .arg(top.trim())
        .args(["archive", "--format=tar", &tree])
        .stdout(Stdio::piped())
        .spawn()
        .context("git is required")?;
    let tar = archive.stdout.take().context("git archive output")?;
    // With a context on stdin, `-f` names the recipe inside the archive.
    let output = build
        .args(["-f", RECIPE, "-"])
        .stdin(tar)
        .output()
        .context("docker is required")?;
    if !archive.wait()?.success() {
        bail!("`git archive {tree}` failed in {}", repo.display());
    }
    finish("docker build", output)
}

/// `GITHUB_TOKEN`, else the GitHub CLI's login (so `cargo dev` rebuilds need no setup).
fn github_token() -> Option<String> {
    std::env::var(GITHUB_TOKEN_ENV)
        .ok()
        .or_else(|| {
            let output = Command::new("gh").args(["auth", "token"]).output().ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        })
        .filter(|token| !token.is_empty())
}

fn finish(what: &str, output: std::process::Output) -> Result<String> {
    if !output.status.success() {
        bail!(
            "`{what}` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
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

/// The base image's platform (`os/arch[/variant]`). The snapshot is built for it, so
/// a snapshot cannot run on a different architecture than its base.
fn platform(base_id: &str) -> Result<String> {
    docker(&[
        "image",
        "inspect",
        "--format",
        "{{.Os}}/{{.Architecture}}{{with .Variant}}/{{.}}{{end}}",
        base_id,
    ])
}

fn verify(id: &str, base_id: &str, platform: &str) -> Result<()> {
    for (flag, path, what) in [
        ("-d", APP_DIR, "a directory"),
        ("-e", ENTRYPOINT, "present"),
    ] {
        let status = Command::new("docker")
            .args(["run", "--rm", "--platform", platform])
            .args(["--entrypoint", "test", id, flag, path])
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

/// A repository for `--push`: a registry host and path, without a tag or digest.
fn validate_repository(repository: &str) -> Result<()> {
    let last = repository.rsplit('/').next().unwrap_or_default();
    if !repository.contains('/') || repository.contains('@') || last.contains(':') {
        bail!(
            "--push needs a repository such as registry.example/team/snapshots (no tag or digest)"
        );
    }
    Ok(())
}

/// Pushes the image as `<repository>:<template>` and returns its pinned reference,
/// `<repository>@sha256:<digest>`, from the registry's answer.
fn push(id: &str, repository: &str, template: &str) -> Result<String> {
    let tag = format!("{repository}:{template}");
    docker(&["tag", id, &tag])?;
    eprintln!("==> Pushing snapshot {tag}");
    docker(&["push", "--quiet", &tag])?;
    let json = docker(&["image", "inspect", "--format", "{{json .RepoDigests}}", id])?;
    let digests: Vec<String> = serde_json::from_str(&json).context("repo digests")?;
    let prefix = format!("{repository}@sha256:");
    digests
        .into_iter()
        .find(|digest| digest.starts_with(&prefix))
        .with_context(|| format!("docker push recorded no digest for {repository}"))
}

/// Builds the snapshot unless the registry already has it, and returns its entry.
pub fn build(request: &Request) -> Result<Entry> {
    if let Some(repository) = &request.push {
        validate_repository(repository)?;
    }
    let repo = fs::canonicalize(&request.repo)
        .with_context(|| format!("repository {}", request.repo.display()))?;
    let recipe_path = repo.join(RECIPE);
    let recipe = fs::read(&recipe_path).with_context(|| {
        format!(
            "{} not found; the project has no snapshot recipe",
            recipe_path.display()
        )
    })?;
    let base_id = docker(&["image", "inspect", "--format", "{{.Id}}", &request.base])
        .with_context(|| format!("base image {} is not available locally", request.base))?;
    // A clean build uses the committed recipe inside the archive, so an uncommitted
    // recipe must count as a change like the files it copies.
    let paths = context_paths(&String::from_utf8_lossy(&recipe)).map(|mut paths| {
        paths.push(RECIPE.to_owned());
        paths
    });
    let source = source_id(&repo, paths.as_deref(), request.allow_dirty)?;
    let wanted = Entry {
        project: request.project,
        template: template_name(request.project),
        image: String::new(),
        fingerprint: fingerprint(&base_id, &recipe, &source),
        base: base_id.clone(),
        repo: Some(repo.clone()),
        allow_dirty: request.allow_dirty,
        push: request.push.clone(),
    };

    let registry = Registry::load(&request.registry)?;
    // An entry with other recorded inputs (template, repository, push target) is rewritten.
    if let Some(entry) = registry.entry(request.project)
        && *entry
            == (Entry {
                image: entry.image.clone(),
                ..wanted.clone()
            })
        && image_exists(&entry.image)
    {
        println!("snapshot up to date: {} ({})", entry.template, entry.image);
        return Ok(entry.clone());
    }

    // BuildKit cannot use a bare `sha256:` id in FROM, so the base gets a tag.
    let hex = base_id.strip_prefix("sha256:").unwrap_or(&base_id);
    let tag = format!("{BASE_TAG}:{}", &hex[..12.min(hex.len())]);
    docker(&["tag", &base_id, &tag])?;
    let platform = platform(&base_id)?;
    eprintln!(
        "==> Building snapshot for project {} ({platform})",
        request.project
    );
    // A tag keeps a local snapshot from being a dangling image that `docker image prune` deletes.
    let local_tag = format!("{SNAPSHOT_REPOSITORY}:{}", wanted.template);
    let id = docker_build(
        &repo,
        &source,
        &[
            "--platform",
            &platform,
            "--build-arg",
            &format!("BASE={tag}"),
            "-t",
            &local_tag,
            "-q",
        ],
    )?;
    if !id.starts_with("sha256:") || id.len() != 71 {
        bail!("docker build returned no image id (got `{id}`)");
    }
    verify(&id, &base_id, &platform)?;
    let image = match &request.push {
        Some(repository) => push(&id, repository, &wanted.template)?,
        None => id,
    };
    let entry = Entry { image, ..wanted };
    Registry::record(&request.registry, entry.clone())?;
    println!("snapshot built: {} ({})", entry.template, entry.image);
    Ok(entry)
}

/// Rebuilds each registered snapshot that is not built on `base`, so no thread runs
/// on an old base image. It fails when a stale snapshot cannot be rebuilt.
pub fn rebuild_stale(registry: &Path, base: &str) -> Result<()> {
    let base_id = docker(&["image", "inspect", "--format", "{{.Id}}", base])
        .with_context(|| format!("base image {base} is not available locally"))?;
    for entry in Registry::load(registry)?.snapshots {
        let reason = if entry.base != base_id {
            "base image changed"
        } else if !image_exists(&entry.image) {
            "image is missing"
        } else {
            continue;
        };
        let stale = format!(
            "snapshot {} (project {}) cannot be used: its {reason}",
            entry.template, entry.project
        );
        let fix = format!(
            "Run `cargo dev snapshot {} <repo-path>`, or remove its entry from {}",
            entry.project,
            registry.display()
        );
        let repo = entry
            .repo
            .with_context(|| format!("{stale} and has no recorded repository. {fix}"))?;
        eprintln!("==> Rebuild snapshot {}: {reason}", entry.template);
        build(&Request {
            project: entry.project,
            repo,
            base: base_id.clone(),
            registry: registry.to_path_buf(),
            allow_dirty: entry.allow_dirty,
            push: entry.push,
        })
        .with_context(|| format!("{stale} and could not be rebuilt. {fix}"))?;
    }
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
            base: "sha256:base".into(),
            repo: Some("/repo".into()),
            allow_dirty: false,
            push: None,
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
    fn context_paths_are_what_the_recipe_copies() {
        let notes =
            include_str!("../../../examples/local-projects/notes/.system/sandbox.Dockerfile");
        assert_eq!(
            context_paths(notes).unwrap(),
            [
                ".gitignore",
                "Cargo.lock",
                "Cargo.toml",
                "rust-toolchain.toml",
                "src"
            ]
        );
        let node =
            include_str!("../../../examples/local-projects/hello-node/.system/sandbox.Dockerfile");
        assert_eq!(
            context_paths(node).unwrap(),
            [
                ".gitignore",
                "index.js",
                "package-lock.json",
                "package.json",
                "test"
            ]
        );
        // System's own recipe reads only manifests and lockfiles, so code-only commits
        // keep its snapshot.
        let system = include_str!("../../../.system/sandbox.Dockerfile");
        let paths = context_paths(system).expect("explicit paths, not the whole repository");
        assert!(paths.iter().all(|path| path.ends_with("Cargo.toml")
            || path.ends_with("Cargo.lock")
            || path.ends_with("package.json")
            || path.ends_with("package-lock.json")));
        // Every Cargo and npm manifest of System is in the snapshot, or a thread
        // downloads that workspace's dependencies: add a COPY line for a new one.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut pending = vec![root.clone()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if path.is_dir() {
                    if ![
                        "target",
                        "node_modules",
                        ".git",
                        ".agents",
                        "examples",
                        "vendor",
                    ]
                    .contains(&name.as_str())
                    {
                        pending.push(path);
                    }
                } else if ["Cargo.toml", "Cargo.lock", "package-lock.json"].contains(&name.as_str())
                {
                    let relative = path
                        .strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    assert!(
                        paths.contains(&relative),
                        "{relative} is not copied by .system/sandbox.Dockerfile"
                    );
                }
            }
        }
        // Flags, the JSON form and continued lines; other stages and heredocs are skipped.
        let recipe = "COPY --chown=1:1 ./Cargo.lock \\\n  web/ /a/\n\
                      ADD [\"x y\", \"/b\"]\nCOPY --from=build /out /c\nCOPY <<EOF /d\n";
        assert_eq!(context_paths(recipe).unwrap(), ["Cargo.lock", "web", "x y"]);
        // Anything that may read the whole context hashes the whole repository.
        for whole in [
            "COPY . /app",
            "COPY src/*.rs /app/",
            "COPY ../shared /x",
            "RUN --mount=type=bind,target=/s make",
            "RUN --mount=target=/s make",
        ] {
            assert_eq!(context_paths(whole), None, "{whole}");
        }
        // A bind mount of another stage or a named context reads no repository file.
        assert_eq!(
            context_paths("RUN --mount=type=bind,from=gitdeps,target=/gitdeps make\n").unwrap(),
            Vec::<String>::new()
        );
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
    fn concurrent_records_keep_every_entry() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("snapshots.json");
        std::thread::scope(|scope| {
            for n in 0..16u128 {
                let path = &path;
                scope.spawn(move || {
                    Registry::record(path, entry(Uuid::from_u128(n + 1), "sha256:x")).unwrap()
                });
            }
        });
        assert_eq!(Registry::load(&path).unwrap().snapshots.len(), 16);
    }

    /// The build context is `git archive` of the project tree. The fingerprint is not a
    /// tree-ish, so archiving it failed for every committed build (found when #429's
    /// archive context met #454's path fingerprint).
    #[test]
    fn the_committed_project_tree_is_what_git_archive_sends() {
        let directory = tempfile::tempdir().unwrap();
        let top = directory.path();
        let run = |dir: &Path, args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        run(top, &["init", "-q"]);
        let project = top.join("examples/app");
        fs::create_dir_all(project.join(".system")).unwrap();
        fs::write(project.join(RECIPE), "FROM scratch\n").unwrap();
        fs::write(project.join("Cargo.lock"), "lock\n").unwrap();
        fs::write(top.join("outside.txt"), "not in the context\n").unwrap();
        run(top, &["add", "-A"]);
        run(
            top,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "x",
            ],
        );
        assert_eq!(project_tree(&project).unwrap(), "HEAD:examples/app");
        assert_eq!(project_tree(top).unwrap(), "HEAD^{tree}");
        let archive = Command::new("git")
            .arg("-C")
            .arg(top)
            .args(["archive", "--format=tar", &project_tree(&project).unwrap()])
            .output()
            .unwrap();
        assert!(archive.status.success());
        let listing = String::from_utf8_lossy(&archive.stdout);
        assert!(listing.contains(".system/sandbox.Dockerfile") && listing.contains("Cargo.lock"));
        assert!(!listing.contains("outside.txt"));
        // The fingerprint string is not something git can archive.
        let source = source_id(&project, Some(&["Cargo.lock".to_owned()]), false).unwrap();
        let rejected = Command::new("git")
            .arg("-C")
            .arg(top)
            .args(["archive", "--format=tar", &source])
            .output()
            .unwrap();
        assert!(!rejected.status.success());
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
    fn push_needs_a_repository_without_tag_or_digest() {
        assert!(validate_repository("127.0.0.1:5005/snapshots").is_ok());
        assert!(validate_repository("registry.example/team/snapshots").is_ok());
        assert!(validate_repository("snapshots").is_err());
        assert!(validate_repository("registry.example/snapshots:v1").is_err());
        assert!(validate_repository("registry.example/snapshots@sha256:00").is_err());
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
