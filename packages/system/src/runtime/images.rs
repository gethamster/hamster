use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

pub(super) struct Recipe {
    pub name: &'static str,
    pub path: &'static str,
    pub dependencies: &'static [(&'static str, &'static str)],
    pub native_package: bool,
}
pub(super) struct Recipes;
impl Recipes {
    pub fn all() -> Vec<Recipe> {
        vec![
            Recipe {
                name: "discover",
                path: "discovery/containers/host-docker/Dockerfile",
                dependencies: &[
                    ("DISCOVERY_IMAGE", "discover"),
                    ("RUNS_IMAGE", "discover-runs"),
                ],
                native_package: true,
            },
            Recipe {
                name: "deliver",
                path: "delivery/containers/host-docker/Dockerfile",
                dependencies: &[
                    ("DELIVERY_IMAGE", "deliver"),
                    ("BRIDGE_IMAGE", "deliver-bridge"),
                ],
                native_package: false,
            },
            Recipe {
                name: "release",
                path: "releases/containers/host-docker/Dockerfile",
                dependencies: &[
                    ("RELEASES_IMAGE", "release"),
                    ("REGISTRY_IMAGE", "registry"),
                ],
                native_package: false,
            },
            Recipe {
                name: "signals",
                path: "signals/containers/host-docker/Dockerfile",
                dependencies: &[
                    ("SIGNALS_IMAGE", "signals"),
                    ("CLICKSTACK_IMAGE", "clickstack"),
                ],
                native_package: false,
            },
            Recipe {
                name: "walgit",
                path: "foundations/containers/host-docker/Dockerfile",
                dependencies: &[("WALGIT_IMAGE", "walgit"), ("RUSTFS_IMAGE", "rustfs")],
                native_package: false,
            },
            Recipe {
                name: "studio",
                path: "apps/studio/Dockerfile",
                dependencies: &[],
                native_package: false,
            },
        ]
    }
}
pub(super) fn hash(value: &str, prefix: &str, length: usize) -> bool {
    value.strip_prefix(prefix).is_some_and(|value| {
        value.len() == length
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
pub(super) fn validate_image(identity: &str, inspected: &Value) -> Result<()> {
    ensure!(
        hash(identity, "sha256:", 64),
        "input requires complete immutable image ID"
    );
    ensure!(
        inspected["Id"] == identity
            && inspected["Architecture"] == "arm64"
            && inspected["Os"] == "linux",
        "input image identity/platform differs"
    );
    Ok(())
}
pub(super) fn validate_native(native: &Value, commit: &str) -> Result<()> {
    ensure!(
        hash(commit, "", 40),
        "native package source commit is invalid"
    );
    ensure!(
        native["platform"]["os"] == "Linux"
            && native["platform"]["architecture"] == "aarch64"
            && native["source"]["gitCommit"] == commit
            && native["source"]["dirty"] == false,
        "qualified Linux native package must match clean System source"
    );
    ensure!(
        native["artifacts"]["nativeDeploymentId"]
            .as_str()
            .is_some_and(|id| hash(id, "build:", 32)),
        "native deployment identity is invalid"
    );
    Ok(())
}
pub(super) fn verify_package(
    package: &Path,
    expected: &str,
    commit: &str,
    verifier: &Path,
) -> Result<Value> {
    ensure!(
        hash(expected, "", 64),
        "native package manifest hash is invalid"
    );
    let bytes =
        fs::read(package.join("manifest.json")).context("native package manifest missing")?;
    ensure!(
        bytes.len() <= 8 * 1024 * 1024,
        "native package manifest exceeds bound"
    );
    ensure!(
        format!("{:x}", Sha256::digest(&bytes)) == expected,
        "native package manifest hash differs"
    );
    let native: Value =
        serde_json::from_slice(&bytes).context("native package manifest invalid")?;
    validate_native(&native, commit)?;
    super::build::command(
        "python3",
        &[
            verifier.as_os_str(),
            "verify".as_ref(),
            "--package".as_ref(),
            package.as_os_str(),
            "--manifest-sha256".as_ref(),
            expected.as_ref(),
        ],
        false,
    )?;
    Ok(native)
}
pub(super) fn verify_command(arguments: &[String]) -> Result<Value> {
    let options = super::options(
        arguments,
        &["--package", "--manifest-sha256", "--source-commit"],
    )?;
    let installed = Path::new("/usr/local/lib/system/native_package.py");
    let source = crate::resources::repository_root().join("apps/agent/scripts/native_package.py");
    let verifier = if installed.is_file() {
        installed
    } else {
        &source
    };
    let native = verify_package(
        Path::new(&options["--package"]),
        &options["--manifest-sha256"],
        &options["--source-commit"],
        verifier,
    )?;
    Ok(json!({"verified":true,"nativeDeploymentId":native["artifacts"]["nativeDeploymentId"]}))
}
