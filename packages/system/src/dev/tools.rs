//! Installs the pinned OpenShell release into the state's bin/ when absent.
//! The release is the signed native OpenShell component that local installs
//! use: the CLI, the gateway, its Docker compute driver and the verified
//! sandbox and supervisor runtime images, so no registry login is needed.
//! The archive is verified against the digest in the signed release catalog.
//!
//! Each target has its own pin, so one platform can move to a new release
//! before the others are built.
use super::secrets::private_dir;
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};

/// The tools every pinned release installs. The gateway starts the Docker
/// compute driver as a separate program from its own directory.
const TOOLS: [&str; 3] = ["openshell", "openshell-gateway", "openshell-driver-docker"];

/// The runtime image bundle beside the tools (`native_sandbox::runtime_images`).
pub const RUNTIME_IMAGES: &str = "runtime-images";

/// The OpenShell release this machine installs.
#[derive(Debug)]
pub struct Pin {
    pub version: &'static str,
    url: &'static str,
    sha256: &'static str,
}

/// Whether `bin` holds every tool and the runtime image bundle.
pub fn installed(bin: &Path) -> bool {
    TOOLS.iter().all(|tool| bin.join(tool).is_file())
        && bin.join(RUNTIME_IMAGES).join("images.json").is_file()
}

/// The general-release native OpenShell component of oss-openshell 34f937a,
/// the P384/ES384 cohort that native installs run.
const MACOS_AARCH64: Pin = Pin {
    version: "0.1.11-system.17",
    url: "https://dl.tryhamster.dev/releases/components/openshell/local-darwin-arm64/34f937aee36e6c92563b0e15ee88bf78890f7135/046ae12594e40baa45d3cc2b65c26f2869e4c2d4833ddc0200396f9448a1e234/system-native-local-darwin-arm64-openshell-046ae12594e40baa.tar.gz",
    sha256: "046ae12594e40baa45d3cc2b65c26f2869e4c2d4833ddc0200396f9448a1e234",
};

const LINUX_X86_64: Pin = Pin {
    version: "0.1.11-system.17",
    url: "https://dl.tryhamster.dev/releases/components/openshell/local-linux-x86_64/34f937aee36e6c92563b0e15ee88bf78890f7135/8797fba49a7c7c879179248af5605a75764e3f3d303b8ca4ecf2342f7b579253/system-native-local-linux-x86_64-openshell-8797fba49a7c7c87.tar.gz",
    sha256: "8797fba49a7c7c879179248af5605a75764e3f3d303b8ca4ecf2342f7b579253",
};

/// The release pinned for this machine.
pub fn pin() -> Result<&'static Pin> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok(&MACOS_AARCH64),
        ("linux", "x86_64") => Ok(&LINUX_X86_64),
        (os, arch) => bail!(
            "no qualified P384 OpenShell release for {os}/{arch}; set SUPABUILD_OPENSHELL_BIN to a directory with OpenShell 0.1.11-system.17 tools and its runtime-images bundle"
        ),
    }
}

pub fn verify(bin: &Path) -> Result<()> {
    let pin = pin()?;
    for tool in TOOLS {
        let path = bin.join(tool);
        let output = Command::new(&path)
            .arg("--version")
            .output()
            .with_context(|| format!("running {} --version", path.display()))?;
        if !output.status.success()
            || String::from_utf8_lossy(&output.stdout).trim() != format!("{tool} {}", pin.version)
        {
            bail!(
                "{} must be the qualified OpenShell {} build",
                path.display(),
                pin.version
            );
        }
    }
    if !installed(bin) {
        bail!(
            "{} must hold the OpenShell runtime-images bundle",
            bin.display()
        );
    }
    Ok(())
}

/// Moves the tools and the runtime image bundle out of an extracted component.
fn place(unpacked: &Path, bin: &Path) -> Result<()> {
    for tool in TOOLS {
        let source = unpacked.join("bin").join(tool);
        if !source.is_file() {
            bail!("{tool} is missing from the OpenShell component");
        }
        fs::rename(&source, bin.join(tool))?;
    }
    let images = unpacked.join(RUNTIME_IMAGES);
    if !images.join("images.json").is_file() {
        bail!("the OpenShell component has no runtime-images bundle");
    }
    let target = bin.join(RUNTIME_IMAGES);
    if target.exists() {
        fs::remove_dir_all(&target)?;
    }
    fs::rename(&images, &target)?;
    Ok(())
}

pub fn install(bin: &Path) -> Result<()> {
    let pin = pin()?;
    private_dir(bin)?;
    let name = pin.url.rsplit('/').next().unwrap_or("openshell.tar.gz");
    eprintln!("==> Download OpenShell {} ({name})", pin.version);
    let client = reqwest::blocking::Client::builder().build()?;
    let bytes = client.get(pin.url).send()?.error_for_status()?.bytes()?;
    let actual: String = Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if actual != pin.sha256 {
        bail!("{name} does not match the pinned release digest");
    }
    let unpacked = tempfile::Builder::new()
        .prefix(".openshell-release-")
        .tempdir_in(bin)?;
    let archive = unpacked.path().join(name);
    fs::write(&archive, &bytes)?;
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(unpacked.path())
        .status()?;
    if !status.success() {
        bail!("extracting {name} failed");
    }
    place(unpacked.path(), bin)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_tools_and_runtime_images_from_the_component() {
        let unpacked = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        fs::create_dir(unpacked.path().join("bin")).unwrap();
        for tool in TOOLS {
            fs::write(unpacked.path().join("bin").join(tool), tool).unwrap();
        }
        assert!(place(unpacked.path(), bin.path()).is_err());
        let images = unpacked.path().join(RUNTIME_IMAGES);
        fs::create_dir(&images).unwrap();
        fs::write(images.join("images.json"), b"{}").unwrap();
        for tool in TOOLS {
            fs::write(unpacked.path().join("bin").join(tool), tool).unwrap();
        }
        place(unpacked.path(), bin.path()).unwrap();
        assert!(installed(bin.path()));
    }

    #[test]
    fn each_target_pins_a_p384_component_with_its_digest() {
        for pin in [&MACOS_AARCH64, &LINUX_X86_64] {
            // Local gateways need P384/ES384, which starts at 0.1.11-system.17.
            assert_eq!(pin.version, "0.1.11-system.17");
            assert!(
                pin.url
                    .starts_with("https://dl.tryhamster.dev/releases/components/openshell/")
            );
            assert!(pin.url.contains(&format!("/{}/", pin.sha256)));
        }
    }
}
