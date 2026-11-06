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
    runtime: Value,
}

fn hash(path: &Path) -> Result<String> {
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
pub fn prepare(layout: &Layout, secrets: &Secrets, image: &str) -> Result<Option<Preparation>> {
    let path = std::env::var_os("SUPABUILD_PREPARATION_INSTALLATION")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            layout
                .system
                .join("distribution/dependency-preparation/local.json")
        });
    if !path.is_file() {
        eprintln!(
            "[dev] Dependency preparation tools are not installed; threads install normally ({})",
            path.display()
        );
        return Ok(None);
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
    let archive = directory.join(format!("base-{}.tar", image.trim_start_matches("sha256:")));
    if !archive.is_file() {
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
        fs::rename(temporary, &archive)?;
    }
    runtime["base_image_archive"] = json!(archive);
    runtime["base_image_sha256"] = json!(hash(&archive)?);
    runtime["docker_context"] = json!(services::docker(&["context", "show"])?);
    private_file(
        &directory.join("controller.json"),
        &serde_json::to_vec_pretty(&json!({
            "api_url": origin(), "api_token_env":"RELEASES_API_TOKEN", "runtime":runtime
        }))?,
    )?;
    private_file(&directory.join("scopes.json"), b"[]")?;
    private_file(
        &directory.join("enrollment.json"),
        &serde_json::to_vec(&[&secrets.organization])?,
    )?;
    Ok(Some(Preparation {
        releases,
        controller,
        runtime: runtime.clone(),
    }))
}

pub fn origin() -> String {
    format!("http://127.0.0.1:{}", ports().preparation)
}

impl Preparation {
    pub fn studio(&self, layout: &Layout, secrets: &Secrets, image: &str, command: &mut Command) {
        command
            .env("STUDIO_MANAGED_RELEASES_URL", origin())
            .env(
                "STUDIO_DEPENDENCY_PREPARATION_TOKEN",
                &secrets.service_secret,
            )
            .env(
                "STUDIO_MANAGED_RELEASES_ORGANIZATIONS",
                json!([secrets.organization]).to_string(),
            )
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
    pub fn api(&self, layout: &Layout, secrets: &Secrets) -> Command {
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
            .arg("--enrollment-tenants")
            .arg(state.join("enrollment.json"))
            .arg("--artifact-spool")
            .arg(state.join("artifacts"))
            .env("RELEASES_PREPARATION_TOKEN", &secrets.service_secret)
            .env("RELEASES_API_TOKEN", &secrets.service_secret)
            .env(
                "RELEASES_SOURCE_BROKER_URL",
                format!(
                    "http://127.0.0.1:{}/internal/managed-releases",
                    ports().studio
                ),
            );
        command
    }
    pub fn controller(&self, layout: &Layout, secrets: &Secrets) -> Command {
        let mut command = super::stack::command("python3");
        command
            .arg(&self.controller)
            .arg("--config")
            .arg(layout.path("dependency-preparation/controller.json"))
            .arg("--state")
            .arg(layout.path("dependency-preparation/workers"))
            .env("RELEASES_PREPARATION_TOKEN", &secrets.service_secret)
            .env("RELEASES_API_TOKEN", &secrets.service_secret);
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
