//! Installs the pinned OpenShell release into the state's bin/ when absent.
//! Archives are verified against the published System OpenShell release digests.
use super::secrets::private_dir;
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};

const RELEASE: &str =
    "https://github.com/gethamster/oss-openshell/releases/download/v0.1.6-system.6";

pub const VERSION: &str = "0.1.6-system.6";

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
                "b7adf709133d1427026267ae195bb253e7366afe1781676977f7e5fbe718ad82",
            ),
            (
                "openshell-gateway-aarch64-apple-darwin.tar.gz",
                "37096ad2ce826d52fdfbae2dea13ed2ac886df53d139cb52765c110a0bb7340d",
            ),
        ]),
        ("linux", "x86_64") => Ok([
            (
                "openshell-x86_64-unknown-linux-musl.tar.gz",
                "dde991da1567a1f08a42ea422a2e09e8a0e16ca66be9181dad195f11ff6b6b6b",
            ),
            (
                "openshell-gateway-x86_64-unknown-linux-gnu.tar.gz",
                "bb31844b9909bbb787d02d61474e5631c37735d4741508398093dd20b885c98f",
            ),
        ]),
        ("linux", "aarch64") => Ok([
            (
                "openshell-aarch64-unknown-linux-musl.tar.gz",
                "58cb95c300e128ce5ae1d4fd5a3ecaec384fa66367000f54f755c30c2a145683",
            ),
            (
                "openshell-gateway-aarch64-unknown-linux-gnu.tar.gz",
                "3ff57ea930a1e33475b3608ca22a4957ab6bea1986fefef5f4fc2620593f2bf4",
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
