//! Incremental host builds, sandbox images and rendered sandbox policies.
//! Host builds use the Adam revision System pins, exactly as locked. Sandbox images
//! copy that same source (Cargo's own checkout of it) and patch Adam's git dependency
//! to it, since the image cannot fetch the private repository. SUPABUILD_ADAM_DIR
//! swaps in a local Adam checkout for working on Adam itself.
use super::{
    layout::{Layout, slot},
    secrets::{private_dir, private_file},
};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const ADAM_GIT: &str = "git+https://github.com/gethamster/adam.git";
/// The one recipe for thread and team environment images, shared with release builds.
const RECIPE: &str = "sandboxes/environments";
/// The recipe for the agent the owner delivers into those images (a Linux build).
const AGENT_RECIPE: &str = "sandboxes/agent";
/// The recipe for the image Chief's Docker sandbox backend starts sessions from.
const BASE_RECIPE: &str = "sandboxes/native-agent";
/// The tag Chief's Docker sandbox backend looks for; installations bind it at install time.
const BASE_TAG: &str = "adam-sandbox-base:latest";

pub struct Artifacts {
    pub studio: PathBuf,
    pub agent: PathBuf,
    pub sandbox_access: PathBuf,
    pub minion_image: String,
    pub workspace_image: String,
    /// The delivered sandbox agent (`agent.tar.gz` and `agent.json`).
    pub sandbox_agent: PathBuf,
    /// Built only when `.env` names an install OpenRouter key.
    pub model_broker: Option<PathBuf>,
}

/// The Adam source a build uses.
enum Adam {
    /// Cargo's checkout of the revision System pins.
    Pinned(PathBuf),
    /// A developer's checkout named by SUPABUILD_ADAM_DIR.
    Local(PathBuf),
}

impl Adam {
    fn resolve(layout: &Layout) -> Result<Self> {
        if let Some(local) = &layout.adam_override {
            return Ok(Self::Local(local.clone()));
        }
        let mut command = Command::new("cargo");
        command
            .args(["metadata", "--locked", "--format-version", "1"])
            .arg("--manifest-path")
            .arg(layout.system.join("apps/agent/Cargo.toml"))
            .current_dir(&layout.system)
            .stderr(Stdio::inherit());
        without_outer_cargo(&mut command);
        let output = command.output()?;
        if !output.status.success() {
            bail!("resolving the pinned Adam revision failed");
        }
        let root = pinned_root(&serde_json::from_slice(&output.stdout)?)?;
        if !root.join("Cargo.toml").is_file() {
            bail!("Cargo's Adam checkout is incomplete at {}", root.display());
        }
        Ok(Self::Pinned(root))
    }

    fn root(&self) -> &Path {
        match self {
            Self::Pinned(root) | Self::Local(root) => root,
        }
    }
}

/// The workspace root of Cargo's checkout of the pinned `adam` crate, from `cargo metadata`.
fn pinned_root(metadata: &Value) -> Result<PathBuf> {
    let package = metadata["packages"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|package| {
            package["name"] == "adam"
                && package["source"]
                    .as_str()
                    .is_some_and(|source| source.starts_with(ADAM_GIT))
        })
        .context("apps/agent does not depend on a pinned Adam revision")?;
    let manifest = Path::new(
        package["manifest_path"]
            .as_str()
            .context("adam manifest path")?,
    );
    // <checkout>/crates/adam/Cargo.toml
    manifest
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .context("unexpected Adam checkout layout")
}

/// Puts a committed lockfile back after a build that patched Adam to a local checkout.
struct RestoreLockfile {
    path: PathBuf,
    original: Vec<u8>,
}

impl RestoreLockfile {
    fn new(path: PathBuf) -> Result<Self> {
        let original = fs::read(&path)?;
        Ok(Self { path, original })
    }
}

impl Drop for RestoreLockfile {
    fn drop(&mut self) {
        if fs::read(&self.path).ok().as_deref() == Some(self.original.as_slice()) {
            return;
        }
        if let Err(error) = fs::write(&self.path, &self.original) {
            eprintln!("[dev] could not restore {}: {error}", self.path.display());
        }
    }
}

fn adam_crates(adam: &Path) -> Result<Vec<(String, String)>> {
    let mut crates = Vec::new();
    for entry in fs::read_dir(adam.join("crates"))? {
        let dir = entry?.path();
        let Ok(manifest) = fs::read_to_string(dir.join("Cargo.toml")) else {
            continue;
        };
        let manifest: toml::Value = manifest.parse()?;
        if let Some(name) = manifest
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(|n| n.as_str())
        {
            let folder = dir
                .file_name()
                .context("crate folder")?
                .to_string_lossy()
                .into_owned();
            crates.push((name.to_owned(), folder));
        }
    }
    crates.sort();
    Ok(crates)
}

fn render_override(crates: &[(String, String)], root: &str) -> String {
    let mut text = String::from(
        "# Generated by `system dev`; patches Adam's git dependency to a local checkout.\n[patch.\"https://github.com/gethamster/adam.git\"]\n",
    );
    for (name, folder) in crates {
        text.push_str(&format!(
            "{name} = {{ path = \"{root}/crates/{folder}\" }}\n"
        ));
    }
    text
}

/// Drops the outer `cargo run` environment and model credentials from a build command.
fn without_outer_cargo(command: &mut Command) {
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy();
        if key.starts_with("CARGO_") && key != "CARGO_HOME"
            || key == "ANTHROPIC_API_KEY"
            || key == "CLAUDE_CODE_OAUTH_TOKEN"
        {
            command.env_remove(key.as_ref());
        }
    }
}

/// Runs a build step with inherited output, without the outer `cargo run` environment.
fn step(what: &str, command: &mut Command) -> Result<()> {
    without_outer_cargo(command);
    eprintln!("==> {what}");
    let started = std::time::Instant::now();
    if !command.status()?.success() {
        bail!("{what} failed");
    }
    eprintln!("    {what}: {:.1}s", started.elapsed().as_secs_f64());
    Ok(())
}

fn cargo(layout: &Layout, what: &str, manifest: &Path, extra: &[&str]) -> Result<()> {
    cargo_build(layout, what, manifest, extra, true)
}

fn cargo_build(
    layout: &Layout,
    what: &str,
    manifest: &Path,
    extra: &[&str],
    locked: bool,
) -> Result<()> {
    let mut command = Command::new("cargo");
    command.arg("build");
    if locked {
        command.arg("--locked");
    }
    command.arg("--manifest-path").arg(manifest).args(extra);
    command.current_dir(&layout.system);
    step(what, &mut command)
}

/// Builds Chief against the pinned Adam as locked, or patched to a local checkout.
fn chief(layout: &Layout, adam: &Adam) -> Result<()> {
    const WHAT: &str = "Build Chief (system-agent)";
    let manifest = layout.system.join("apps/agent/Cargo.toml");
    let Adam::Local(root) = adam else {
        return cargo(layout, WHAT, &manifest, &["--bin", "system-agent"]);
    };
    let host_override = layout.path("build/adam-override.toml");
    private_file(
        &host_override,
        render_override(&adam_crates(root)?, &root.to_string_lossy()).as_bytes(),
    )?;
    let config = host_override.to_string_lossy().into_owned();
    // Patching rewrites Adam's entries in the lockfile; the committed one stays as it was.
    let _restore = RestoreLockfile::new(manifest.with_file_name("Cargo.lock"))?;
    cargo_build(
        layout,
        WHAT,
        &manifest,
        &["--config", &config, "--bin", "system-agent"],
        false,
    )
}

/// Paths a build never reads, mirroring the image's Dockerfile.dockerignore.
fn excluded(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    matches!(
        name.as_ref(),
        "target" | ".git" | ".adam" | "node_modules" | ".DS_Store"
    ) || name.starts_with(".env")
        || path.ends_with("extension/_manifest.json")
        || path.ends_with("extension/discovery-manifest.json")
}

fn hash_tree(hasher: &mut Sha256, root: &Path, path: &Path) -> Result<()> {
    if excluded(path) {
        return Ok(());
    }
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_dir() {
        let mut entries: Vec<PathBuf> = fs::read_dir(path)?
            .map(|e| e.map(|e| e.path()))
            .collect::<Result<_, _>>()?;
        entries.sort();
        for entry in entries {
            hash_tree(hasher, root, &entry)?;
        }
    } else if metadata.is_file() {
        hasher.update(path.strip_prefix(root)?.to_string_lossy().as_bytes());
        hasher.update([0]);
        hasher.update(fs::read(path)?);
        hasher.update([0]);
    }
    Ok(())
}

/// A hash of everything a recipe's build can read: the Dockerfile and its allowlist of
/// System paths (`!path` lines in Dockerfile.dockerignore), and for the agent the model,
/// the Adam override and the Adam source. Both image targets share one; see `fingerprint`.
fn sources(
    layout: &Layout,
    recipe: &str,
    adam: Option<&Path>,
    model: Option<(&str, &str)>,
) -> Result<Sha256> {
    let recipe = layout.system.join(recipe);
    let ignore = fs::read_to_string(recipe.join("Dockerfile.dockerignore"))?;
    let mut hasher = Sha256::new();
    hasher.update(fs::read(recipe.join("Dockerfile"))?);
    hasher.update(ignore.as_bytes());
    // Release-only inputs (the Git bundles) are absent from a checkout build.
    for allowed in ignore
        .lines()
        .filter_map(|line| line.strip_prefix('!'))
        .filter(|allowed| layout.system.join(allowed.trim()).exists())
    {
        hash_tree(
            &mut hasher,
            &layout.system,
            &layout.system.join(allowed.trim()),
        )?;
    }
    if let Some(adam) = adam {
        if let Some((provider, model_id)) = model {
            hasher.update(provider.as_bytes());
            hasher.update([0]);
            hasher.update(model_id.as_bytes());
            hasher.update([0]);
        }
        hasher.update(fs::read(layout.path("build/image/adam-override.toml"))?);
        hasher.update(b"adam\0");
        hash_tree(&mut hasher, adam, adam)?;
    }
    Ok(hasher)
}

/// The digest one image target is recorded under: the shared sources plus the target.
fn fingerprint(sources: &Sha256, target: &str) -> String {
    let mut hasher = sources.clone();
    hasher.update(b"target\0");
    hasher.update(target.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Image label that records the digest of the inputs an image was built from.
const INPUTS_LABEL: &str = "dev.supabuild.inputs";

/// The ID of any local image (another slot's tag, say) built from `digest`.
fn image_with_inputs(digest: &str) -> Option<String> {
    let output = Command::new("docker")
        .args(["image", "ls", "--no-trunc", "--quiet", "--filter"])
        .arg(format!("label={INPUTS_LABEL}={digest}"))
        .output()
        .ok()?;
    let ids = String::from_utf8_lossy(&output.stdout);
    ids.lines().next().map(str::to_owned)
}

/// Builds a sandbox image from the System checkout, unless this slot's tag, or another
/// slot's image, already carries the digest of the same inputs.
fn image(layout: &Layout, sources: &Sha256, what: &str, folder: &str, tag: &str) -> Result<String> {
    // The Dockerfile's SOURCE argument is an input too, so it is part of the digest.
    let digest = fingerprint(sources, &format!("{folder} SOURCE=checkout"));
    if image_label(tag, INPUTS_LABEL).as_deref() == Some(digest.as_str())
        && let Some(id) = local_image_id(tag)
    {
        eprintln!("==> Reuse sandbox image {tag} (inputs unchanged)");
        return Ok(id);
    }
    if let Some(id) = image_with_inputs(&digest)
        && Command::new("docker")
            .args(["tag", &id, tag])
            .status()
            .is_ok_and(|status| status.success())
    {
        eprintln!("==> Reuse sandbox image {tag} (tagged from another slot, inputs unchanged)");
        return Ok(id);
    }
    let recipe = layout.system.join(RECIPE);
    let iid = layout.path(&format!("build/{folder}.iid"));
    let mut command = Command::new("docker");
    command
        .env("DOCKER_BUILDKIT", "1")
        .args(["build", "--progress=plain", "-f"])
        .arg(recipe.join("Dockerfile"))
        .args(["--target", folder])
        .args(["--build-arg", "SOURCE=checkout"])
        .args(["--label", &format!("{INPUTS_LABEL}={digest}")])
        .args(["-t", tag, "--iidfile"])
        .arg(&iid)
        .arg(&layout.system);
    step(what, &mut command)?;
    let id = fs::read_to_string(&iid)?.trim().to_owned();
    if !id.starts_with("sha256:") || id.len() != 71 {
        bail!("{what} produced no immutable image ID");
    }
    Ok(id)
}

/// A digest of the base image recipe folder (its Dockerfile and anything beside it).
fn base_fingerprint(recipe: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    hash_tree(&mut hasher, recipe, recipe)?;
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// The ID of a local image, or `None` when the tag or ID is not present.
fn local_image_id(reference: &str) -> Option<String> {
    let output = Command::new("docker")
        .args(["image", "inspect", "--format", "{{.Id}}", reference])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Image label that records which recipe fingerprint built the sandbox base.
const BASE_LABEL: &str = "system.dev.sandbox-base-fingerprint";

/// Builds the `adam-sandbox-base:latest` image Chief's Docker sandbox backend needs, so
/// Chief can draft knowledge and delegate on a fresh machine.
fn base_image(layout: &Layout) -> Result<()> {
    ensure_base(&layout.system.join(BASE_RECIPE), BASE_TAG).map(|_| ())
}

/// Builds `tag` from `recipe` unless the tagged image already carries the recipe's
/// fingerprint. The tag is machine-wide (Chief needs that exact name), so the record
/// lives on the image, not in a stack slot's state: a second slot reuses the image
/// instead of rebuilding it and moving the tag under the first slot. Returns whether
/// it built.
fn ensure_base(recipe: &Path, tag: &str) -> Result<bool> {
    const WHAT: &str = "Build sandbox base image";
    let digest = base_fingerprint(recipe)?;
    if image_label(tag, BASE_LABEL).as_deref() == Some(digest.as_str()) {
        eprintln!("==> Reuse sandbox image {tag} (inputs unchanged)");
        return Ok(false);
    }
    let mut command = Command::new("docker");
    command
        .env("DOCKER_BUILDKIT", "1")
        .args(["build", "--progress=plain", "-t", tag, "--label"])
        .arg(format!("{BASE_LABEL}={digest}"))
        .arg(recipe);
    step(WHAT, &mut command)?;
    if image_label(tag, BASE_LABEL).as_deref() != Some(digest.as_str()) {
        bail!("{WHAT} did not label {tag} with its recipe fingerprint");
    }
    Ok(true)
}

/// One label of a local image, if the image exists and has it.
fn image_label(reference: &str, label: &str) -> Option<String> {
    let format = format!("{{{{index .Config.Labels \"{label}\"}}}}");
    let output = Command::new("docker")
        .args(["image", "inspect", "--format", &format, reference])
        .output()
        .ok()?;
    let value = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && !value.is_empty() && value != "<no value>").then_some(value)
}

/// Sandbox policies have no direct System egress; callbacks use gateway forwarding.
/// The owner and sandbox access both read these exact files; access admits only them.
fn render_policies(layout: &Layout) -> Result<()> {
    let dir = layout.path("policies");
    private_dir(&dir)?;
    for folder in ["thread-minion", "team-workspace"] {
        let source = fs::read_to_string(layout.examples().join(folder).join("policy.yaml"))?;
        private_file(&dir.join(format!("{folder}.yaml")), source.as_bytes())?;
    }
    Ok(())
}

/// Builds the host binaries and, with `sandboxes`, the sandbox images and agent.
/// Without them the image fields stay empty and sandbox access is not built.
pub fn all(layout: &Layout, sandboxes: bool) -> Result<Artifacts> {
    let system = &layout.system;
    let adam = Adam::resolve(layout)?;
    match &adam {
        Adam::Pinned(root) => eprintln!("==> Adam: pinned revision ({})", root.display()),
        Adam::Local(root) => eprintln!("==> Adam: local checkout {}", root.display()),
    }
    private_dir(&layout.path("build/image"))?;
    private_file(
        &layout.path("build/image/adam-override.toml"),
        render_override(&adam_crates(adam.root())?, "/src/adam").as_bytes(),
    )?;
    // The three host builds use separate target directories and the images build in
    // Docker, so they run side by side: their single-threaded tails (the last crate,
    // linking) overlap instead of adding up. Their progress output interleaves.
    let (images, host) = std::thread::scope(|scope| {
        let studio = scope.spawn(|| {
            cargo(
                layout,
                "Build Studio API",
                &system.join("apps/studio/server/Cargo.toml"),
                &["--example", "local_team"],
            )
        });
        let access = scope.spawn(|| {
            if !sandboxes {
                return Ok(());
            }
            cargo(
                layout,
                "Build sandbox access",
                &system.join("packages/sandbox-access/Cargo.toml"),
                &[],
            )
        });
        let chief = scope.spawn(|| chief(layout, &adam));
        let broker = scope.spawn(|| {
            if !super::model_broker::wanted() {
                return Ok(());
            }
            cargo(
                layout,
                "Build model broker",
                &system.join("packages/model-broker/Cargo.toml"),
                &[],
            )
        });
        let images = scope.spawn(|| {
            if !sandboxes {
                return Ok((String::new(), String::new(), PathBuf::new()));
            }
            images(layout, &adam)
        });
        let host = [studio, access, chief, broker]
            .into_iter()
            .map(joined)
            .collect::<Result<Vec<()>>>();
        (joined(images), host)
    });
    host?;
    let (minion_image, workspace_image, sandbox_agent) = images?;
    Ok(Artifacts {
        studio: system.join("apps/studio/server/target/debug/examples/local_team"),
        agent: system.join("apps/agent/target/debug/system-agent"),
        sandbox_access: system.join("packages/sandbox-access/target/debug/system-sandbox-access"),
        minion_image,
        workspace_image,
        sandbox_agent,
        model_broker: super::model_broker::wanted()
            .then(|| system.join("packages/model-broker/target/debug/system-model-broker")),
    })
}

fn joined<T>(handle: std::thread::ScopedJoinHandle<'_, Result<T>>) -> Result<T> {
    handle
        .join()
        .unwrap_or_else(|_| Err(anyhow::anyhow!("a build step panicked")))
}

/// The thread and team environment images, the agent delivered into them, the sandbox
/// base image and the policies.
fn images(layout: &Layout, adam: &Adam) -> Result<(String, String, PathBuf)> {
    let tag = |folder: &str| format!("{}/{folder}:latest", slot().gateway());
    let sources = sources(layout, RECIPE, None, None)?;
    // The workspace image reuses the minion image's shared layers, so these run in order.
    let minion_image = image(
        layout,
        &sources,
        "Build thread minion image",
        "thread-minion",
        &tag("thread-minion"),
    )?;
    let workspace_image = image(
        layout,
        &sources,
        "Build team workspace image",
        "team-workspace",
        &tag("team-workspace"),
    )?;
    let agent = sandbox_agent(layout, adam.root())?;
    base_image(layout)?;
    render_policies(layout)?;
    Ok((minion_image, workspace_image, agent))
}

/// Builds the Linux agent the owner delivers into each sandbox (`AGENT_RECIPE`) and
/// exports its bundle to the slot's state, reusing it while its sources are unchanged.
fn sandbox_agent(layout: &Layout, adam: &Path) -> Result<PathBuf> {
    const WHAT: &str = "Build sandbox agent";
    let (provider, model_id) = super::model_broker::active_model()?;
    let digest = fingerprint(
        &sources(
            layout,
            AGENT_RECIPE,
            Some(adam),
            Some((provider, &model_id)),
        )?,
        "bundle",
    );
    let output = layout.path("build/sandbox-agent");
    let record = layout.path("build/sandbox-agent.source");
    if fs::read_to_string(&record).ok().as_deref().map(str::trim) == Some(digest.as_str())
        && output.join("agent.json").is_file()
    {
        eprintln!("==> {WHAT}: sources unchanged, reusing it");
        return Ok(output);
    }
    let mut command = Command::new("docker");
    command
        .env("DOCKER_BUILDKIT", "1")
        .args(["build", "--progress=plain", "-f"])
        .arg(layout.system.join(AGENT_RECIPE).join("Dockerfile"))
        .args(["--target", "bundle"])
        .args(["--build-arg", &format!("MODEL_PROVIDER={provider}")])
        .args(["--build-arg", &format!("MODEL_ID={model_id}")])
        .args(["--build-arg", "CARGO_INCREMENTAL=1"])
        .arg("--build-context")
        .arg(format!("override={}", layout.path("build/image").display()))
        .arg("--build-context")
        .arg(format!("adam={}", adam.display()))
        .arg("--output")
        .arg(format!("type=local,dest={}", output.display()))
        .arg(&layout.system);
    step(WHAT, &mut command)?;
    if !output.join("agent.json").is_file() || !output.join("agent.tar.gz").is_file() {
        bail!("{WHAT} produced no bundle");
    }
    private_file(&record, format!("{digest}\n").as_bytes())?;
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn override_patches_every_crate_to_the_given_root() {
        let crates = vec![
            ("adam".into(), "adam".into()),
            (
                "adam-sandbox-openshell".into(),
                "adam-sandbox-openshell".into(),
            ),
        ];
        let text = render_override(&crates, "/src/adam");
        assert!(text.contains("[patch.\"https://github.com/gethamster/adam.git\"]"));
        assert!(text.contains("adam = { path = \"/src/adam/crates/adam\" }"));
        assert!(text.contains(
            "adam-sandbox-openshell = { path = \"/src/adam/crates/adam-sandbox-openshell\" }"
        ));
    }

    #[test]
    fn image_digest_follows_the_dockerfile_and_allowed_inputs() {
        let dir = std::env::temp_dir().join(format!("image-fp-{}", std::process::id()));
        let recipe = dir.join(RECIPE);
        fs::create_dir_all(&recipe).unwrap();
        fs::write(recipe.join("Dockerfile"), "FROM debian\n").unwrap();
        fs::write(recipe.join("Dockerfile.dockerignore"), "*\n!input.txt\n").unwrap();
        fs::write(dir.join("input.txt"), "one").unwrap();
        let layout = Layout {
            system: dir.clone(),
            adam_override: None,
            state: dir.join("state"),
            openshell: PathBuf::new(),
            openshell_gateway: PathBuf::new(),
        };
        let digest =
            |target: &str| fingerprint(&sources(&layout, RECIPE, None, None).unwrap(), target);
        let first = digest("thread-minion");
        assert_eq!(first, digest("thread-minion"));
        assert_ne!(first, digest("team-workspace"));
        fs::write(dir.join("input.txt"), "two").unwrap();
        assert_ne!(first, digest("thread-minion"));
        fs::write(dir.join("input.txt"), "one").unwrap();
        fs::write(recipe.join("Dockerfile"), "FROM debian:bookworm\n").unwrap();
        assert_ne!(first, digest("thread-minion"));

        // Model provider and ID are part of the sandbox agent fingerprint.
        let adam = dir.join("adam");
        fs::create_dir_all(&adam).unwrap();
        fs::write(adam.join("Cargo.toml"), "[workspace]\n").unwrap();
        let override_dir = layout.path("build/image");
        fs::create_dir_all(&override_dir).unwrap();
        fs::write(override_dir.join("adam-override.toml"), "").unwrap();
        let vertex_fp = fingerprint(
            &sources(
                &layout,
                RECIPE,
                Some(&adam),
                Some(("vertex", "gemini-4-hydrogen")),
            )
            .unwrap(),
            "bundle",
        );
        let bedrock_fp = fingerprint(
            &sources(
                &layout,
                RECIPE,
                Some(&adam),
                Some(("bedrock", "us.anthropic.claude-sonnet-4-6")),
            )
            .unwrap(),
            "bundle",
        );
        assert_ne!(vertex_fp, bedrock_fp);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn base_fingerprint_follows_the_recipe_folder() {
        let dir = std::env::temp_dir().join(format!("base-fp-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("Dockerfile"), "FROM debian\n").unwrap();
        let first = base_fingerprint(&dir).unwrap();
        assert_eq!(first, base_fingerprint(&dir).unwrap());
        fs::write(dir.join("Dockerfile"), "FROM debian:bookworm\n").unwrap();
        assert_ne!(first, base_fingerprint(&dir).unwrap());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Two slots share the machine-wide base tag. The second one must reuse the image
    /// (no rebuild, tag unchanged), and only a recipe change may rebuild it. Before the
    /// fix the "already built" record lived in each slot's state, so a new slot rebuilt
    /// and moved the tag under the other slot.
    #[test]
    #[ignore = "needs Docker"]
    fn a_second_slot_reuses_the_shared_base_image() {
        let tag = "system-dev-base-probe:latest";
        let dir = std::env::temp_dir().join(format!("base-probe-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("Dockerfile"), "FROM scratch\nLABEL probe=1\n").unwrap();
        let _ = Command::new("docker").args(["rmi", tag]).output();
        // Slot 0 builds; slot 1 (no state of its own) reuses the same image.
        assert!(ensure_base(&dir, tag).unwrap(), "first slot builds");
        let built = local_image_id(tag).unwrap();
        assert!(!ensure_base(&dir, tag).unwrap(), "second slot reuses");
        assert_eq!(local_image_id(tag).unwrap(), built, "the tag did not move");
        // A recipe change rebuilds.
        fs::write(dir.join("Dockerfile"), "FROM scratch\nLABEL probe=2\n").unwrap();
        assert!(ensure_base(&dir, tag).unwrap(), "a changed recipe rebuilds");
        let _ = Command::new("docker").args(["rmi", tag]).output();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn base_recipe_is_a_dockerfile_folder_in_the_checkout() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert!(root.join(BASE_RECIPE).join("Dockerfile").is_file());
    }

    #[test]
    fn pinned_root_is_cargos_checkout_of_the_git_dependency() {
        let metadata = serde_json::json!({"packages": [
            {"name": "adam", "source": null, "manifest_path": "/elsewhere/crates/adam/Cargo.toml"},
            {"name": "adam", "source": format!("{ADAM_GIT}?rev=f723b8a0#f723b8a0"),
             "manifest_path": "/cargo/git/checkouts/adam-1/f723b8a/crates/adam/Cargo.toml"},
        ]});
        assert_eq!(
            pinned_root(&metadata).unwrap(),
            Path::new("/cargo/git/checkouts/adam-1/f723b8a")
        );
        let unpinned = serde_json::json!({"packages": [{"name": "adam", "source": null,
            "manifest_path": "/elsewhere/crates/adam/Cargo.toml"}]});
        assert!(pinned_root(&unpinned).is_err());
    }
}
