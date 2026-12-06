//! Load the signed local runtime bundle without requiring a registry login.
use super::{RUNTIME_IMAGE, SUPERVISOR_IMAGE, docker, tag_image};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{fs, path::Path};

fn digest(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|value| {
            value.strip_prefix("sha256:").is_some_and(|hex| {
                hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
            })
        })
        .map(str::to_owned)
}

fn load_one(
    cli: &Path,
    directory: &Path,
    index: &Value,
    name: &str,
    reference: &str,
) -> Result<String> {
    let row = &index["images"][name];
    ensure!(
        row["reference"] == reference,
        "local {name} runtime pin differs from the installer"
    );
    let filename = format!("{name}.oci.tar");
    ensure!(
        row["file"] == filename,
        "local {name} runtime archive name differs"
    );
    let accepted = [digest(&row["id"]), digest(&row["manifest"])];
    ensure!(
        accepted.iter().all(Option::is_some),
        "local {name} runtime identity is missing"
    );
    let accepted: Vec<String> = accepted.into_iter().flatten().collect();
    let present = || {
        accepted.iter().find_map(|reference| {
            docker(cli, &["image", "inspect", "--format", "{{.Id}}", reference])
                .ok()
                .filter(|found| accepted.contains(found))
        })
    };
    let image = if let Some(image) = present() {
        image
    } else {
        let archive = directory.join(filename);
        ensure!(
            archive.is_file() && !archive.is_symlink(),
            "local {name} runtime archive is missing"
        );
        eprintln!("Loading the {name} runtime into Docker…");
        docker(
            cli,
            &["load", "--quiet", "--input", &archive.to_string_lossy()],
        )?;
        present().with_context(|| format!("local {name} runtime identity differs after load"))?
    };
    tag_image(cli, &image);
    Ok(image)
}

pub(super) fn load(cli: &Path, openshell: &Path) -> Result<(String, String)> {
    let directory = openshell.join("runtime-images");
    let index: Value = serde_json::from_slice(
        &fs::read(directory.join("images.json"))
            .context("the OpenShell component must include its verified local runtime images")?,
    )?;
    let platform = if cfg!(target_arch = "aarch64") {
        "linux/arm64"
    } else {
        "linux/amd64"
    };
    ensure!(
        index["schema_version"] == 1 && index["platform"] == platform,
        "local runtime bundle architecture differs from this installation"
    );
    Ok((
        load_one(cli, &directory, &index, "openshell-sandbox", RUNTIME_IMAGE)?,
        load_one(
            cli,
            &directory,
            &index,
            "openshell-supervisor",
            SUPERVISOR_IMAGE,
        )?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn missing_bundle_never_falls_back_to_a_registry_image() {
        let root = tempfile::tempdir().unwrap();
        let error = load(&root.path().join("must-not-run-docker"), root.path()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("must include its verified local runtime images")
        );
    }

    #[test]
    fn substituted_runtime_is_rejected_before_docker_execution() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("runtime-images");
        fs::create_dir(&directory).unwrap();
        let platform = if cfg!(target_arch = "aarch64") {
            "linux/arm64"
        } else {
            "linux/amd64"
        };
        let value = json!({"schema_version":1,"platform":platform,"images":{
            "openshell-sandbox":{"reference":"untrusted:latest","file":"openshell-sandbox.oci.tar"}
        }});
        fs::write(
            directory.join("images.json"),
            serde_json::to_vec(&value).unwrap(),
        )
        .unwrap();
        let error = load(&root.path().join("must-not-run-docker"), root.path()).unwrap_err();
        assert!(error.to_string().contains("runtime pin differs"));
    }
}
