use super::{InstallOptions, PreparedInstall, archive};
use crate::bootstrap::runtime;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path, time::Duration};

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
