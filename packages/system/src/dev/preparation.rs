//! Local dependency service: trusted controller and Linux engine outside threads.
use super::{
    layout::{Layout, ports},
    secrets::{Secrets, private_dir, private_file},
    services,
};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

pub struct Preparation {
    releases: PathBuf,
    controller: PathBuf,
    python: PathBuf,
    runtime: Value,
    token: String,
}

pub(super) fn hash(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// One installation-owned binding supplies worker, engine and controller pins.
/// No repository contributes a preparation executable or credentials.
pub fn prepare(layout: &Layout, _secrets: &Secrets, image: &str) -> Result<Option<Preparation>> {
    let mut path = std::env::var_os("SUPABUILD_PREPARATION_INSTALLATION")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            layout
                .system
                .join("distribution/dependency-preparation/local.json")
        });
    if !path.is_file() {
        let platform = services::docker(&[
            "image",
            "inspect",
            "--format",
            "{{.Os}}/{{.Architecture}}",
            image,
        ])?;
        let tools = layout.path("dependency-preparation-tools");
        eprintln!("==> Provision the pinned dependency preparation tools");
        let status = Command::new("python3")
            .arg(layout.system.join("scripts/dev-dependency-preparation.py"))
            .arg("--system")
            .arg(&layout.system)
            .arg("--state")
            .arg(&tools)
            .arg("--platform")
            .arg(platform)
            .status()?;
        if !status.success() {
            bail!(
                "pinned dependency preparation tools could not be provisioned; check source authentication and Docker"
            );
        }
        path = tools.join("local.json");
    }
    let mut installation: Value = serde_json::from_slice(&fs::read(&path)?)?;
    let root = path
        .parent()
        .context("preparation installation directory missing")?;
    let resolve = |value: &Value| -> Result<PathBuf> {
        let path = PathBuf::from(
            value
                .as_str()
                .context("preparation installation path missing")?,
        );
        Ok(if path.is_absolute() {
            path
        } else {
            root.join(path)
        }
        .canonicalize()?)
    };
    let releases = resolve(&installation["releases_binary"])?;
    let controller = resolve(&installation["controller"])?;
    let python = resolve(&installation["python"])?;
    for field in ["worker_binary", "preparation_module"] {
        installation["runtime"][field] = json!(resolve(&installation["runtime"][field])?);
    }
    let runtime = &mut installation["runtime"];
    for (file, digest) in [
        ("worker_binary", "worker_sha256"),
        ("preparation_module", "preparation_sha256"),
    ] {
        if hash(Path::new(
            runtime[file].as_str().context("preparation file missing")?,
        ))? != runtime[digest]
        {
            bail!("installed preparation {file} differs from its pinned digest");
        }
    }
    let platform = services::docker(&[
        "image",
        "inspect",
        "--format",
        "{{.Os}}/{{.Architecture}}",
        image,
    ])?;
    if runtime["platform"] != platform {
        bail!("installed preparation worker does not match the thread image platform");
    }
    let directory = layout.path("dependency-preparation");
    private_dir(&directory)?;
    let token_path = directory.join("service-token");
    let token = if token_path.is_file() {
        fs::read_to_string(&token_path)?
    } else {
        let token = super::secrets::token()?;
        private_file(&token_path, token.as_bytes())?;
        token
    };
    if token.len() < 32 || token.chars().any(char::is_whitespace) {
        bail!("invalid local preparation service token");
    }

    let name = format!("base-{}.tar", image.trim_start_matches("sha256:"));
    let archive = directory.join(&name);
    let shared = shared_archives();
    if !archive.is_file() {
        link_or_save(shared.as_deref(), &name, image, &archive)?;
    } else if let Some(shared) = &shared {
        adopt(shared, &name, &archive);
    }
    runtime["base_image_archive"] = json!(archive);
    runtime["base_image_sha256"] = json!(hash(&archive)?);
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let owned = name
            .strip_prefix("base-")
            .and_then(|value| value.strip_suffix(".tar"))
            .is_some_and(|value| {
                value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
            });
        if entry.path() != archive && owned && entry.file_type()?.is_file() {
            fs::remove_file(entry.path())?;
        }
    }
    if let Some(shared) = &shared {
        prune_unlinked(shared);
    }

    runtime["docker_context"] = json!(services::docker(&["context", "show"])?);
    private_file(
        &directory.join("controller.json"),
        &serde_json::to_vec_pretty(&json!({
            "api_url": origin(), "api_token_env":"RELEASES_API_TOKEN", "runtime":runtime
        }))?,
    )?;
    private_file(&directory.join("scopes.json"), b"[]")?;
    Ok(Some(Preparation {
        releases,
        controller,
        python,
        runtime: runtime.clone(),
        token,
    }))
}

/// One copy of each base image archive for every slot: slots hard-link to it instead
/// of saving their own (3 GB each). None with a custom SUPABUILD_DEV_HOME, which keeps
/// its state self-contained.
fn shared_archives() -> Option<PathBuf> {
    if std::env::var_os("SUPABUILD_DEV_HOME").is_some() {
        return None;
    }
    let dir = super::layout::home()
        .ok()?
        .join(".local/share/supabuild/shared/base-images");
    private_dir(&dir).ok()?;
    Some(dir)
}

/// Links `archive` to the shared copy, saving that copy first if no slot has. Any
/// failure to share (another file system, a copy pruned meanwhile) saves a private one.
fn link_or_save(shared: Option<&Path>, name: &str, image: &str, archive: &Path) -> Result<()> {
    if let Some(shared) = shared {
        let source = shared.join(name);
        if (source.is_file() || save(image, &source).is_ok())
            && fs::hard_link(&source, archive).is_ok()
        {
            return Ok(());
        }
    }
    save(image, archive)
}

/// Turns a slot's private archive (saved before sharing) into a link to the shared copy,
/// or makes it the shared copy. Best effort: on any failure the private copy stays.
fn adopt(shared: &Path, name: &str, archive: &Path) {
    use std::os::unix::fs::MetadataExt;
    let source = shared.join(name);
    if !source.exists() {
        let _ = fs::hard_link(archive, &source);
        return;
    }
    let private = fs::metadata(archive).is_ok_and(|meta| meta.nlink() == 1);
    let link = archive.with_extension("link");
    if private && fs::hard_link(&source, &link).is_ok() && fs::rename(&link, archive).is_err() {
        let _ = fs::remove_file(&link);
    }
}

fn save(image: &str, archive: &Path) -> Result<()> {
    let temporary = archive.with_extension("partial");
    let result = services::docker(&[
        "image",
        "save",
        "--output",
        temporary.to_str().context("invalid base archive path")?,
        image,
    ]);
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    fs::rename(temporary, archive)?;
    Ok(())
}

/// Removes shared archives no slot links to any more. A slot that loses the race
/// between save and link falls back to a private copy, so this never breaks a start.
fn prune_unlinked(shared: &Path) {
    use std::os::unix::fs::MetadataExt;
    let Ok(entries) = fs::read_dir(shared) else {
        return;
    };
    for entry in entries.flatten() {
        let unlinked = entry
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.nlink() == 1);
        let name = entry.file_name();
        if unlinked && name.to_string_lossy().ends_with(".tar") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub fn origin() -> String {
    format!("http://127.0.0.1:{}", ports().preparation)
}

impl Preparation {
    pub fn studio(&self, layout: &Layout, _secrets: &Secrets, image: &str, command: &mut Command) {
        command
            .env("STUDIO_DEPENDENCY_PREPARATION_URL", origin())
            .env("STUDIO_DEPENDENCY_PYTHON", &self.python)
            .env("STUDIO_DEPENDENCY_PREPARATION_TOKEN", &self.token)
            .env(
                "STUDIO_DEPENDENCY_PREPARATION_SCRIPT",
                layout
                    .system
                    .join("packages/dependency-preparation/preparation.py"),
            )
            .env(
                "STUDIO_DEPENDENCY_RUNTIMES_JSON",
                json!([{
                    "platform":self.runtime["platform"],"base_image":image,
                    "implementation":self.runtime["preparation_sha256"],
                    "base_archive_sha256":self.runtime["base_image_sha256"],"toolchains":{}
                }])
                .to_string(),
            );
    }
    pub fn api(&self, layout: &Layout, _secrets: &Secrets) -> Command {
        let mut command = super::stack::command(&self.releases);
        let state = layout.path("dependency-preparation");
        command
            .args([
                "managed-serve",
                "--bind",
                &format!("127.0.0.1:{}", ports().preparation),
            ])
            .arg("--database")
            .arg(state.join("releases.sqlite"))
            .arg("--scopes")
            .arg(state.join("scopes.json"))
            .arg("--artifact-spool")
            .arg(state.join("artifacts"))
            .env("RELEASES_PREPARATION_TOKEN", &self.token)
            .env("RELEASES_API_TOKEN", &self.token)
            .env(
                "RELEASES_SOURCE_BROKER_URL",
                format!(
                    "http://127.0.0.1:{}/internal/managed-releases",
                    ports().studio
                ),
            );
        command
    }
    pub fn controller(&self, layout: &Layout, _secrets: &Secrets) -> Command {
        let mut command = super::stack::command(&self.python);
        command
            .arg(&self.controller)
            .arg("--config")
            .arg(layout.path("dependency-preparation/controller.json"))
            .arg("--state")
            .arg(layout.path("dependency-preparation/workers"))
            .env("RELEASES_API_TOKEN", &self.token);
        command
    }
}

/// Retire only the former slot-owned builders, never an operator's Docker service.
pub fn retire_legacy(layout: &Layout) -> Result<()> {
    let slot = super::layout::slot();
    let label = slot.label();
    let (key, value) = label
        .split_once('=')
        .context("invalid slot ownership label")?;
    let mut retired = Vec::new();
    for (role, image, mount) in [
        (
            "registry",
            "registry@sha256:a3d8aaa63ed8681a604f1dea0aa03f100d5895b6a58ace528858a7b332415373",
            "/var/lib/registry",
        ),
        (
            "docker",
            "docker@sha256:2a232a42256f70d78e3cc5d2b5d6b3276710a0de0596c145f627ecfae90282ac",
            "/var/lib/docker",
        ),
    ] {
        let name = slot.container(role);
        let Ok(raw) = services::docker(&["container", "inspect", &name]) else {
            continue;
        };
        let entries: Value = serde_json::from_str(&raw)?;
        let entry = &entries[0];
        if entry["Config"]["Labels"][key] != value || entry["Config"]["Image"] != image {
            bail!("obsolete builder name {name} belongs to another owner; leaving it untouched");
        }
        let volume_owned = entry["Mounts"].as_array().is_some_and(|mounts| {
            mounts.iter().any(|item| {
                item["Type"] == "volume" && item["Name"] == name && item["Destination"] == mount
            })
        });
        services::docker(&["container", "rm", "--force", &name])?;
        if volume_owned {
            services::docker(&["volume", "rm", &name])?;
        }
        retired.push(json!({"container":name,"volume_retired":volume_owned}));
    }
    if !retired.is_empty() {
        private_file(
            &layout.path("retired-snapshot-resources.json"),
            &serde_json::to_vec_pretty(&retired)?,
        )?;
    }
    Ok(())
}
