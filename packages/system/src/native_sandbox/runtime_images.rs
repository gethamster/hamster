//! Load the signed local runtime bundle without requiring a registry login.
//!
//! The bundle is part of the OpenShell package and names its own images, so a package with new
//! images needs no matching change here. That trust has an order:
//!
//! 1. The signed catalog holds the checksum of the package, and the package must match it before
//!    `system sandbox prepare` runs. The launcher compares it at each start
//!    (`native_install/runtime.rs`). On a managed host it is compared before it is unpacked, and
//!    each start checks that only the administrator could have changed it since
//!    (`native_install/host.rs`). `cargo dev` compares it before it unpacks it (`dev/tools.rs`).
//! 2. Only then does [`load`] read the names. A name is a label: nothing is fetched by it. It must
//!    be the right one of the two images, with a full digest.
//! 3. Docker must report an identity from the same bundle for the loaded image. The gateway gets
//!    that local identity, not the name.
use super::{docker, tag_image};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{fs, path::Path};

/// The processor whose images this installation runs. The packaging puts one processor's images
/// and names into each package.
const PLATFORM: &str = if cfg!(target_arch = "aarch64") {
    "linux/arm64"
} else {
    "linux/amd64"
};

fn is_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn digest(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|value| is_digest(value))
        .map(str::to_owned)
}

/// Whether `reference` names the image `name`, fixed to one digest, with or without a registry and
/// path in front. The registry does not matter: the image comes from the package, never from
/// there. `scripts/native-runtime-images.py` has the same rule, and both are tested with
/// `distribution/native/openshell-image-name-cases.json`.
fn names_image(reference: &Value, name: &str) -> Result<bool> {
    let part = "[a-z0-9]+(?:[._-]+[a-z0-9]+)*";
    let rule = regex::Regex::new(&format!(
        "^(?:{part}(?::[0-9]+)?/)?(?:{part}/)*{name}@sha256:[0-9a-f]{{64}}$"
    ))?;
    Ok(reference
        .as_str()
        .is_some_and(|reference| rule.is_match(reference)))
}

fn load_one(cli: &Path, directory: &Path, index: &Value, name: &str) -> Result<String> {
    let row = &index["images"][name];
    ensure!(
        names_image(&row["reference"], name)?,
        "the OpenShell package does not name {name} with a full sha256 digest"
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

/// Loads both images of the bundle in `openshell`. The caller has compared that package with its
/// pinned checksum.
pub(crate) fn load(cli: &Path, openshell: &Path) -> Result<(String, String)> {
    let directory = openshell.join("runtime-images");
    let index: Value = serde_json::from_slice(
        &fs::read(directory.join("images.json"))
            .context("the OpenShell component must include its verified local runtime images")?,
    )?;
    ensure!(
        index["schema_version"] == 1 && index["platform"] == PLATFORM,
        "local runtime bundle architecture differs from this installation"
    );
    Ok((
        load_one(cli, &directory, &index, "openshell-sandbox")?,
        load_one(cli, &directory, &index, "openshell-supervisor")?,
    ))
}

#[cfg(test)]
mod tests;
