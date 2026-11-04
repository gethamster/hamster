use super::{InstallOptions, PreparedInstall, ReleaseSource, archive};
use crate::bootstrap::{init, runtime};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

pub fn prepare(options: InstallOptions) -> Result<PreparedInstall> {
    let selected = super::tracks::resolve(&options, super::tracks::docker_target()?)?;
    prepare_selected(options, selected)
}

pub(super) fn prepare_selected(
    mut options: InstallOptions,
    selected: Option<super::tracks::Selection>,
) -> Result<PreparedInstall> {
    if let Some(selection) = &selected {
        super::tracks::validate_distribution(selection, &options.scope)?;
        options.source = selection.source.clone();
        options.track = Some(selection.track);
    }
    init::initialize_for_install(&options.scope, &options.state, options.port_offset)?;
    options.state = options.state.canonicalize()?;
    let downloads = tempfile::tempdir_in(&options.state)?;
    let mut manifest: Value = if let Some(selection) = &selected {
        selection.manifest.clone()
    } else {
        let manifest_path = fetch(
            &options.source,
            "distribution-manifest.json",
            downloads.path(),
            4 * 1024 * 1024,
        )?;
        serde_json::from_slice(&fs::read(&manifest_path)?)?
    };
    validate_manifest(&manifest)?;
    let version = manifest["version"].as_str().expect("validated version");
    let releases = options.state.join("releases");
    archive::private_directory(&releases)?;
    let cache_key = manifest["_system_target_manifest_sha256"]
        .as_str()
        .map(|digest| format!("track-{digest}"))
        .unwrap_or_else(|| version.to_owned());
    let release_root = releases.join(cache_key);
    archive::private_directory(&release_root)?;
    let installed_manifest = release_root.join("distribution-manifest.json");
    if installed_manifest.exists() {
        let previous: Value = serde_json::from_slice(&fs::read(&installed_manifest)?)?;
        ensure!(
            previous == manifest,
            "release version already exists with different manifest contents"
        );
    } else {
        archive::private_write(&installed_manifest, &serde_json::to_vec_pretty(&manifest)?)?;
    }
    let clickstack = clickstack_requested(&options, &manifest)?;
    let assets = selected_assets_for_features(&manifest, &options.scope, clickstack)?;
    for (asset, directory) in &assets {
        let cached = cache_asset(
            &options.source,
            asset,
            &manifest,
            &release_root,
            downloads.path(),
        )?;
        if let Some(directory) = directory {
            archive::extract(&cached, &release_root.join(directory))?;
        }
    }
    let agent_extract = release_root.join("native");
    let mut agent_roots = fs::read_dir(&agent_extract)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.path());
    let agent_root = agent_roots
        .next()
        .ok_or_else(|| anyhow::anyhow!("native application archive is empty"))?;
    ensure!(
        agent_roots.next().is_none(),
        "native archive has ambiguous application roots"
    );
    if let Some(selection) = selected {
        manifest["_system_release"] = selection.snapshot()?;
    }
    let prepared = PreparedInstall {
        options,
        manifest,
        studio_root: release_root.join("studio"),
        resources_root: release_root.join("resources/resources"),
        agent_root,
        release_root,
    };
    Ok(prepared)
}
pub(super) fn cache_asset(
    source: &ReleaseSource,
    asset: &str,
    manifest: &Value,
    cache: &Path,
    downloads: &Path,
) -> Result<PathBuf> {
    cache_asset_with(source, asset, manifest, cache, downloads, download_asset)
}

fn cache_asset_with(
    source: &ReleaseSource,
    asset: &str,
    manifest: &Value,
    cache: &Path,
    downloads: &Path,
    download: impl FnOnce(&str, &Path, &str, u64) -> Result<PathBuf>,
) -> Result<PathBuf> {
    safe_name(asset)?;
    let cached = cache.join(asset);
    if let Ok(metadata) = fs::symlink_metadata(&cached) {
        ensure!(
            !metadata.file_type().is_symlink(),
            "cached archive cannot be a symlink"
        );
    }
    if !cached.exists() {
        let limit = manifest["assets"][asset]["bytes"]
            .as_u64()
            .context("asset size missing")?;
        let downloaded = if let Some(uri) = manifest["assetSources"][asset].as_str() {
            let pin = crate::release_tracks::Artifact {
                uri: uri.into(),
                bytes: limit,
                sha256: manifest["assets"][asset]["sha256"]
                    .as_str()
                    .context("asset digest missing")?
                    .into(),
            };
            pin.validate()?;
            ensure!(
                uri.starts_with("https://github.com/gethamster/"),
                "distribution assets require immutable GitHub release URLs"
            );
            download(uri, downloads, asset, limit)?
        } else {
            fetch(source, asset, downloads, limit)?
        };
        archive::verify(&downloaded, &manifest["assets"][asset])?;
        let staging = tempfile::NamedTempFile::new_in(cache)?;
        fs::copy(downloaded, staging.path())?;
        staging.persist(&cached)?;
    }
    archive::verify(&cached, &manifest["assets"][asset])?;
    eprintln!("Using verified {asset}");
    Ok(cached)
}

fn download_asset(uri: &str, directory: &Path, asset: &str, limit: u64) -> Result<PathBuf> {
    download_asset_with(
        uri,
        directory,
        asset,
        limit,
        download_public,
        crate::host_update::fetch_release_asset,
    )
}

fn download_asset_with(
    uri: &str,
    directory: &Path,
    asset: &str,
    limit: u64,
    public: impl FnOnce(&str, &Path, &str, u64) -> Result<PathBuf>,
    authenticated: impl FnOnce(&str, u64, &mut dyn std::io::Write) -> Result<()>,
) -> Result<PathBuf> {
    use std::io::Write;
    if let Ok(path) = public(uri, directory, asset, limit) {
        return Ok(path);
    }
    // Credentials remain scoped to the two existing System repository aliases.
    crate::host_update::model::github_asset(uri)?;
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    authenticated(uri, limit, temporary.as_file_mut())?;
    ensure!(
        temporary.as_file().metadata()?.len() <= limit,
        "release asset exceeds declared size"
    );
    temporary.flush()?;
    let destination = directory.join(asset);
    temporary.persist(&destination)?;
    Ok(destination)
}

#[cfg(test)]
#[path = "release_transport_tests.rs"]
mod transport_tests;
fn fetch(source: &ReleaseSource, asset: &str, directory: &Path, limit: u64) -> Result<PathBuf> {
    safe_name(asset)?;
    match source {
        ReleaseSource::Directory(root) => Ok(root.join(asset)),
        ReleaseSource::Github(version) => {
            if version != "latest" {
                safe_name(version)?;
                let url = format!(
                    "https://github.com/gethamster/oss-system/releases/download/{version}/{asset}"
                );
                if let Ok(path) = download_public(&url, directory, asset, limit) {
                    return Ok(path);
                }
                // Explicit legacy private releases retain authenticated CLI access.
            }
            let mut command = Command::new("gh");
            command.args(["release", "download"]);
            if version != "latest" {
                safe_name(version)?;
                command.arg(if version.starts_with('v') {
                    version.clone()
                } else {
                    format!("v{version}")
                });
            }
            command
                .args(["--repo", "gethamster/system", "--pattern", asset, "--dir"])
                .arg(directory);
            eprintln!("Downloading {asset}...");
            runtime::run_command(&mut command, Duration::from_secs(1800), 1024 * 1024)
                .with_context(|| {
                    format!(
                        "cannot download {asset}; authenticate gh for the private System repository"
                    )
                })?;
            eprintln!(
                "Downloaded {asset} ({} bytes)",
                fs::metadata(directory.join(asset))?.len()
            );
            Ok(directory.join(asset))
        }
    }
}

fn download_public(uri: &str, directory: &Path, asset: &str, limit: u64) -> Result<PathBuf> {
    use std::io::{Read, Write};
    ensure!(
        limit <= 4 * 1024 * 1024 * 1024,
        "release asset exceeds download limit"
    );
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(1800))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let url = attempt.url();
            if attempt.previous().len() >= 5
                || url.scheme() != "https"
                || !url.username().is_empty()
                || url.password().is_some()
                || !matches!(
                    url.host_str(),
                    Some(
                        "github.com"
                            | "release-assets.githubusercontent.com"
                            | "objects.githubusercontent.com"
                    )
                )
            {
                attempt.error("release asset redirected outside trusted transport")
            } else {
                attempt.follow()
            }
        }))
        .build()?;
    let response = client
        .get(uri)
        .header(reqwest::header::USER_AGENT, "system-installer")
        .send()?
        .error_for_status()?;
    ensure!(
        response
            .content_length()
            .is_none_or(|length| length <= limit),
        "release asset exceeds declared size"
    );
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    let mut progress = crate::download_progress::DownloadProgress::new(
        temporary.as_file_mut(),
        asset,
        response.content_length(),
    );
    let copied = std::io::copy(&mut response.take(limit + 1), &mut progress)?;
    ensure!(copied <= limit, "release asset exceeds declared size");
    progress.finish()?;
    temporary.flush()?;
    let destination = directory.join(asset);
    temporary.persist(&destination)?;
    Ok(destination)
}
fn safe_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            && name != "."
            && name != "..",
        "invalid distribution asset or version name"
    );
    Ok(())
}
pub(super) fn validate_manifest(manifest: &Value) -> Result<()> {
    ensure!(
        manifest["schemaVersion"] == 1 && manifest["repository"] == "gethamster/system",
        "unsupported System distribution manifest"
    );
    ensure!(
        manifest["platform"] == "aarch64-apple-darwin",
        "this distribution requires macOS on Apple Silicon"
    );
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    anyhow::bail!("the published native distribution requires macOS on Apple Silicon");
    #[allow(unreachable_code)]
    {
        safe_name(
            manifest["version"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("missing release version"))?,
        )?;
        let assets = manifest["assets"]
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("missing release assets"))?;
        for (asset, identity) in assets {
            safe_name(asset)?;
            ensure!(identity["bytes"].as_u64().is_some(), "missing asset length");
            ensure!(
                valid_digest(identity["sha256"].as_str().unwrap_or("")),
                "invalid asset SHA-256"
            );
        }
        Ok(())
    }
}
fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}
fn image_id(value: &Value) -> Result<String> {
    let id = value["imageId"].as_str().ok_or_else(|| {
        anyhow::anyhow!("distribution image is missing its portable content identity")
    })?;
    ensure!(
        id.starts_with("sha256:") && valid_digest(&id[7..]),
        "invalid distribution image identity"
    );
    Ok(id.into())
}
#[cfg(test)]
pub(super) fn required_images(manifest: &Value, scope: &str) -> Result<BTreeMap<String, String>> {
    required_images_for_features(manifest, scope, false)
}
pub(super) fn required_images_for_features(
    manifest: &Value,
    scope: &str,
    clickstack: bool,
) -> Result<BTreeMap<String, String>> {
    let images = manifest["images"]
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("missing distribution images"))?;
    let prefix = format!("{scope}/core/");
    let mut result = BTreeMap::new();
    for (key, value) in images {
        if let Some(component) = key.strip_prefix(&prefix) {
            result.insert(component.into(), image_id(value)?);
        }
    }
    ensure!(
        !result.is_empty(),
        "distribution has no selected installation images"
    );
    let sandbox = &manifest["images"]["shared/sandbox/native-base"];
    ensure!(
        sandbox["runtimeAlias"] == "adam-sandbox-base:latest"
            && sandbox["sourceCommit"].as_str().is_some_and(|commit| {
                commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
            }),
        "missing qualified native sandbox dependency identity"
    );
    result.insert("native-sandbox".into(), image_id(sandbox)?);
    let group = if manifest["compositionProfile"] == "host-docker" {
        "core"
    } else {
        "workspace"
    };
    let postgres = format!("{scope}/{group}/postgres");
    result.insert(
        "studio-postgres".into(),
        image_id(&manifest["images"][&postgres])?,
    );
    if clickstack && manifest["compositionProfile"] == "host-docker" {
        result.insert(
            "mongo".into(),
            image_id(&manifest["images"]["shared/signals/mongo"])?,
        );
    }
    Ok(result)
}
#[cfg(test)]
pub(super) fn selected_assets(
    manifest: &Value,
    scope: &str,
) -> Result<BTreeMap<String, Option<String>>> {
    selected_assets_for_features(manifest, scope, false)
}
pub(super) fn selected_assets_for_features(
    manifest: &Value,
    scope: &str,
    clickstack: bool,
) -> Result<BTreeMap<String, Option<String>>> {
    let version = manifest["version"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing version"))?;
    let platform = manifest["platform"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing platform"))?;
    let native = manifest["applications"]["agent"][scope]["asset"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing selected native application"))?;
    let mut assets = BTreeMap::from([
        (
            format!("studio-{version}-{platform}.tar.gz"),
            Some("studio".into()),
        ),
        (
            format!("system-{version}-resources.tar.gz"),
            Some("resources".into()),
        ),
        (native.into(), Some("native".into())),
    ]);
    if scope == "standalone" {
        let source = &manifest["bootstrapSources"]["standalone"];
        ensure!(
            source["repository"] == "gethamster/signals"
                && source["sourceCommit"]
                    .as_str()
                    .is_some_and(|commit| commit.len() == 40
                        && commit.bytes().all(|c| c.is_ascii_hexdigit())),
            "missing qualified Studio bootstrap source identity"
        );
        let asset = source["asset"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing Studio source archive"))?;
        assets.insert(asset.into(), Some("bootstrap-source".into()));
    }
    let images = required_images_for_features(manifest, scope, clickstack)?;
    let archives = manifest["imageArchives"].as_array().ok_or_else(|| {
        anyhow::anyhow!(
            "distribution lacks portable image archives; use a release with installer support"
        )
    })?;
    for id in images.values() {
        let binding = archives
            .iter()
            .find(|binding| {
                binding["imageIds"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|item| item == id))
            })
            .ok_or_else(|| {
                anyhow::anyhow!("distribution lacks an archive for required image {id}")
            })?;
        let asset = binding["asset"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing image archive name"))?;
        assets.insert(asset.into(), None);
    }
    for asset in assets.keys() {
        safe_name(asset)?;
        ensure!(
            manifest["assets"].get(asset).is_some(),
            "selected archive is absent from manifest assets"
        );
    }
    Ok(assets)
}
pub(super) fn clickstack_requested(options: &InstallOptions, manifest: &Value) -> Result<bool> {
    if manifest["compositionProfile"] != "host-docker" {
        return Ok(false);
    }
    if let Some(path) = &options.config {
        let values = read_private_json(path)?;
        let settings = values
            .as_object()
            .context("installation configuration must be a JSON object of string values")?;
        ensure!(
            settings
                .iter()
                .all(|(key, value)| key == "SYSTEM_CLICKSTACK_ENABLED" || value.is_string()),
            "installation configuration must be a JSON object of string values"
        );
        if let Some(value) = settings.get("SYSTEM_CLICKSTACK_ENABLED") {
            return match value.as_str() {
                Some("0") => Ok(false),
                Some("1") => Ok(true),
                _ => anyhow::bail!("SYSTEM_CLICKSTACK_ENABLED must be the string 0 or 1"),
            };
        }
    }
    let lock = options.state.join("images.json");
    match fs::symlink_metadata(&lock) {
        Ok(_) => {
            let value = read_private_json(&lock)?;
            match value["features"].get("clickstack") {
                None => Ok(false),
                Some(value) => value
                    .as_bool()
                    .context("invalid recorded ClickStack feature"),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("cannot read recorded ClickStack feature"),
    }
}
pub(super) fn read_private_json(path: &Path) -> Result<Value> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .context("cannot read private installation configuration")?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
        "installation configuration must be a private regular file (0600)"
    );
    ensure!(
        metadata.len() <= 64 * 1024,
        "installation configuration is too large"
    );
    serde_json::from_reader(file).context("installation configuration must contain valid JSON")
}
pub(super) fn ensure_images(p: &PreparedInstall) -> Result<Value> {
    let docker = super::container::enabled(p)
        .then(|| super::container::docker_configuration(p))
        .transpose()?;
    let clickstack = clickstack_requested(&p.options, &p.manifest)?;
    let required = required_images_for_features(&p.manifest, &p.options.scope, clickstack)?;
    for id in required.values() {
        if inspect_image(p, id).is_ok() {
            continue;
        }
        let archives = p.manifest["imageArchives"]
            .as_array()
            .expect("validated image archives");
        let binding = archives
            .iter()
            .find(|binding| {
                binding["imageIds"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|item| item == id))
            })
            .expect("validated image binding");
        let asset = binding["asset"].as_str().expect("validated image archive");
        runtime::process(
            "docker",
            &super::container::docker_arguments(
                p,
                vec![
                    "image".into(),
                    "load".into(),
                    "--input".into(),
                    p.release_root.join(asset).to_string_lossy().into(),
                ],
            )?,
            Duration::from_secs(1800),
        )?;
        inspect_image(p, id)?;
    }
    let sandbox = &required["native-sandbox"];
    // The retained SDK names this alias; bind it only to the verified distribution image.
    runtime::process(
        "docker",
        &super::container::docker_arguments(
            p,
            vec![
                "image".into(),
                "tag".into(),
                sandbox.clone(),
                "adam-sandbox-base:latest".into(),
            ],
        )?,
        Duration::from_secs(30),
    )?;
    inspect_image_as(p, "adam-sandbox-base:latest", sandbox)?;
    let images: serde_json::Map<String, Value> = required
        .into_iter()
        .filter(|(key, _)| !["studio-postgres", "native-sandbox"].contains(&key.as_str()))
        .map(|(key, value)| (key, json!(value)))
        .collect();
    let mut lock = json!({"schema_version":1,"platform":"linux/arm64","images":images});
    if super::container::enabled(p) {
        let workspace = p.options.state.join("workspaces");
        archive::private_directory(&workspace)?;
        lock["composition_profile"] = json!("host-docker");
        lock["docker"] = docker.expect("validated host Docker configuration");
        lock["application_runtime"] = super::apps::composition(p)?;
        lock["features"] = json!({"clickstack":lock["images"].get("mongo").is_some()});
    }
    Ok(lock)
}
fn inspect_image(p: &PreparedInstall, id: &str) -> Result<()> {
    inspect_image_as(p, id, id)
}
fn inspect_image_as(p: &PreparedInstall, reference: &str, id: &str) -> Result<()> {
    let output = runtime::process(
        "docker",
        &super::container::docker_arguments(
            p,
            vec![
                "image".into(),
                "inspect".into(),
                "--format".into(),
                "{{.Id}} {{.Os}}/{{.Architecture}}".into(),
                reference.into(),
            ],
        )?,
        Duration::from_secs(30),
    )?;
    ensure!(
        output == format!("{id} linux/arm64"),
        "loaded image identity or architecture differs from manifest"
    );
    Ok(())
}
#[cfg(test)]
pub(super) use crate::bootstrap::init::offset_text;
