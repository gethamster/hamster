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

pub fn prepare(mut options: InstallOptions) -> Result<PreparedInstall> {
    let fresh = !options.state.join("credentials.json").exists();
    init::initialize(&options.scope, &options.state)?;
    options.state = options.state.canonicalize()?;
    check_existing(&options)?;
    if fresh {
        offset_config(&options)?;
    }
    let downloads = tempfile::tempdir_in(&options.state)?;
    let manifest_path = fetch(
        &options.source,
        "distribution-manifest.json",
        downloads.path(),
    )?;
    let manifest: Value = serde_json::from_slice(&fs::read(&manifest_path)?)?;
    validate_manifest(&manifest)?;
    let version = manifest["version"].as_str().expect("validated version");
    let releases = options.state.join("releases");
    archive::private_directory(&releases)?;
    let release_root = releases.join(version);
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
    safe_name(asset)?;
    let cached = cache.join(asset);
    if let Ok(metadata) = fs::symlink_metadata(&cached) {
        ensure!(
            !metadata.file_type().is_symlink(),
            "cached archive cannot be a symlink"
        );
    }
    if !cached.exists() {
        let downloaded = fetch(source, asset, downloads)?;
        archive::verify(&downloaded, &manifest["assets"][asset])?;
        let staging = tempfile::NamedTempFile::new_in(cache)?;
        fs::copy(downloaded, staging.path())?;
        staging.persist(&cached)?;
    }
    archive::verify(&cached, &manifest["assets"][asset])?;
    Ok(cached)
}
fn check_existing(options: &InstallOptions) -> Result<()> {
    let path = options.state.join("installation.json");
    if path.exists() {
        let receipt: Value = serde_json::from_slice(&fs::read(path)?)?;
        ensure!(
            receipt["scope"] == options.scope && receipt["portOffset"] == options.port_offset,
            "existing installation scope and port offset must be preserved"
        );
    }
    Ok(())
}
fn fetch(source: &ReleaseSource, asset: &str, directory: &Path) -> Result<PathBuf> {
    safe_name(asset)?;
    match source {
        ReleaseSource::Directory(root) => Ok(root.join(asset)),
        ReleaseSource::Github(version) => {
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
            runtime::run_command(&mut command, Duration::from_secs(1800), 1024 * 1024)
                .with_context(|| {
                    format!(
                        "cannot download {asset}; authenticate gh for the private System repository"
                    )
                })?;
            Ok(directory.join(asset))
        }
    }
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
    if scope == "foundry" {
        let source = &manifest["bootstrapSources"]["foundry"];
        ensure!(
            source["repository"] == "gethamster/signals"
                && source["sourceCommit"]
                    .as_str()
                    .is_some_and(|commit| commit.len() == 40
                        && commit.bytes().all(|c| c.is_ascii_hexdigit())),
            "missing qualified Foundry bootstrap source identity"
        );
        let asset = source["asset"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing Foundry source archive"))?;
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
fn read_private_json(path: &Path) -> Result<Value> {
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
            ),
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
        ),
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
        let socket = Path::new("/var/run/docker.sock")
            .canonicalize()
            .context("the local Docker socket is unavailable")?;
        use std::os::unix::fs::FileTypeExt;
        ensure!(
            fs::metadata(&socket)?.file_type().is_socket(),
            "local Docker endpoint must be a Unix socket"
        );
        lock["docker"] = json!({"socket":socket,"workspace_root":workspace});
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
        ),
        Duration::from_secs(30),
    )?;
    ensure!(
        output == format!("{id} linux/arm64"),
        "loaded image identity or architecture differs from manifest"
    );
    Ok(())
}
fn offset_config(options: &InstallOptions) -> Result<()> {
    if options.port_offset == 0 {
        return Ok(());
    }
    for entry in fs::read_dir(options.state.join("config"))? {
        let path = entry?.path();
        if !path.is_file() {
            continue;
        }
        let Ok(original) = fs::read_to_string(&path) else {
            continue;
        };
        let updated = offset_text(&original, &options.scope, options.port_offset)?;
        if updated != original {
            let permissions = fs::metadata(&path)?.permissions();
            archive::private_write(&path, updated.as_bytes())?;
            fs::set_permissions(&path, permissions)?;
        }
    }
    Ok(())
}
pub(super) fn offset_text(original: &str, scope: &str, offset: u16) -> Result<String> {
    let base = if scope == "local" { 17400 } else { 17300 };
    let urls = regex::Regex::new(
        r"(?P<host>https?://(?:127\.0\.0\.1|(?:[a-zA-Z0-9-]+\.)?localhost)):(?P<port>[0-9]+)",
    )?;
    let updated = urls.replace_all(original, |captures: &regex::Captures<'_>| {
        let port = captures["port"].parse::<u32>().unwrap_or(0);
        if (base..base + 100).contains(&port) {
            format!("{}:{}", &captures["host"], port + u32::from(offset))
        } else {
            captures[0].to_owned()
        }
    });
    match serde_json::from_str::<Value>(&updated) {
        Ok(value) => Ok(serde_json::to_string_pretty(&offset_json(value, base, offset))? + "\n"),
        Err(_) => Ok(updated.into_owned()),
    }
}
fn offset_json(value: Value, base: u32, offset: u16) -> Value {
    match value {
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| offset_json(item, base, offset))
                .collect(),
        ),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| {
                    let value = if ["port", "preview_port"].contains(&key.as_str()) {
                        value
                            .as_u64()
                            .filter(|port| (u64::from(base)..u64::from(base + 100)).contains(port))
                            .map(|port| json!(port + u64::from(offset)))
                            .unwrap_or(value)
                    } else {
                        offset_json(value, base, offset)
                    };
                    (key, value)
                })
                .collect(),
        ),
        other => other,
    }
}
