//! Installs the pinned OpenShell release into the state's bin/ when absent.
//! Archives are verified against the published System OpenShell release digests.
use super::secrets::private_dir;
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};

const RELEASE: &str =
    "https://github.com/gethamster/oss-openshell/releases/download/v0.1.6-system.3";

pub const VERSION: &str = "0.1.6-system.3";

pub fn verify(bin: &Path) -> Result<()> {
    for tool in ["openshell", "openshell-gateway"] {
        let path = bin.join(tool);
        let output = Command::new(&path)
            .arg("--version")
            .output()
            .with_context(|| format!("running {} --version", path.display()))?;
        if !output.status.success()
            || String::from_utf8_lossy(&output.stdout).trim() != format!("{tool} {VERSION}")
        {
            bail!(
                "{} must be the qualified OpenShell {VERSION} build",
                path.display()
            );
        }
    }
    Ok(())
}

fn archives() -> Result<[(&'static str, &'static str); 2]> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok([
            (
                "openshell-aarch64-apple-darwin.tar.gz",
                "bd99ec17ccc0be9307b9475cda106dab0e184cccecc65bad4d4412050fc279d2",
            ),
            (
                "openshell-gateway-aarch64-apple-darwin.tar.gz",
                "73c97ad5423d16cbc7d13040b7d56f1a838653b9b7ec828970022d374eb25f90",
            ),
        ]),
        ("linux", "x86_64") => Ok([
            (
                "openshell-x86_64-unknown-linux-musl.tar.gz",
                "dc2e65df7278004127c03540d77619c0cda02d0f7cbc7bc4a023fd9e087e08e5",
            ),
            (
                "openshell-gateway-x86_64-unknown-linux-gnu.tar.gz",
                "d689c5971c0c029ec2b8e052175fe13b92051752e89463d5bb2d6bda33b66d55",
            ),
        ]),
        ("linux", "aarch64") => Ok([
            (
                "openshell-aarch64-unknown-linux-musl.tar.gz",
                "8934b9b95ba6df7fd37df35b65e71c64fbfaae50ada508d3cc92d61a83cd2684",
            ),
            (
                "openshell-gateway-aarch64-unknown-linux-gnu.tar.gz",
                "39f301a390b5fdb788cb9b225c58c9576a2aeb78001ce2ccb405582e083a205e",
            ),
        ]),
        (os, arch) => bail!("no qualified OpenShell {VERSION} download for {os}/{arch}"),
    }
}

pub fn install(bin: &Path) -> Result<()> {
    let archives = archives()?;
    private_dir(bin)?;
    let client = reqwest::blocking::Client::builder().build()?;
    for (name, digest) in archives {
        eprintln!("==> Download {name}");
        let bytes = client
            .get(format!("{RELEASE}/{name}"))
            .send()?
            .error_for_status()?
            .bytes()?;
        let actual: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if actual != digest {
            bail!("{name} does not match the pinned release digest");
        }
        let archive = bin.join(name);
        fs::write(&archive, &bytes)?;
        let status = Command::new("tar")
            .arg("-xzf")
            .arg(&archive)
            .arg("-C")
            .arg(bin)
            .status()?;
        fs::remove_file(&archive)?;
        if !status.success() {
            bail!("extracting {name} failed");
        }
    }
    for tool in ["openshell", "openshell-gateway"] {
        fs::metadata(bin.join(tool))
            .with_context(|| format!("{tool} missing from the release archive"))?;
    }
    Ok(())
}
