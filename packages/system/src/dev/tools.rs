//! Installs the pinned OpenShell release into the state's bin/ when absent.
//! Archives are verified against the published System OpenShell release digests.
use super::secrets::private_dir;
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};

const RELEASE: &str =
    "https://github.com/gethamster/oss-openshell/releases/download/v0.1.6-system.1";

pub const VERSION: &str = "0.1.6-system.1";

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
                "d7a2d3019ee7b0dfd5559a2272a7173eeef0a4275c9ad7f99dab9c2c14e0e7a5",
            ),
            (
                "openshell-gateway-aarch64-apple-darwin.tar.gz",
                "4b48caa9506eb669c7c71e027784cf7690b3c590a27cec17f35477e8e5213d1f",
            ),
        ]),
        ("linux", "x86_64") => Ok([
            (
                "openshell-x86_64-unknown-linux-musl.tar.gz",
                "6186d42a17b9cab082a5dbc3e7d78613ad0ac8b9a182be97b593a17377e90e93",
            ),
            (
                "openshell-gateway-x86_64-unknown-linux-gnu.tar.gz",
                "ec6f72e78c1dfda5e5a8e7923b85601905fae15bccac6b379c3505898a001220",
            ),
        ]),
        ("linux", "aarch64") => Ok([
            (
                "openshell-aarch64-unknown-linux-musl.tar.gz",
                "f4948e4abdb8c96b5de90dd9a64526430d72d9b36390ac3d52f15ef90b03094a",
            ),
            (
                "openshell-gateway-aarch64-unknown-linux-gnu.tar.gz",
                "ad9aabccdb60aba1291b5de6e929fad63eec61e694ce0ea8e857a4b43c695f61",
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
