//! Installs the pinned OpenShell release into the state's bin/ when absent.
//! Archives are verified against the published v0.1.6 release digests.
use super::secrets::private_dir;
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};

const RELEASE: &str = "https://github.com/NVIDIA/OpenShell/releases/download/v0.1.6";

fn archives() -> Result<[(&'static str, &'static str); 2]> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok([
            (
                "openshell-aarch64-apple-darwin.tar.gz",
                "334e9cf24994a5bfd34691e9835920da15f5ef224cc96be0d4751eadfa279897",
            ),
            (
                "openshell-gateway-aarch64-apple-darwin.tar.gz",
                "8313480f7d00264fc6c8eaad6e522736b20be97bed6a8f309c08fcb10e3c617b",
            ),
        ]),
        (os, arch) => bail!(
            "no pinned OpenShell 0.1.6 download for {os}/{arch}; install `openshell` and \
             `openshell-gateway` 0.1.6 and set SUPABUILD_OPENSHELL_BIN"
        ),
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
