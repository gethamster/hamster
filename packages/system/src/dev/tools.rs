//! Installs the pinned OpenShell release into the state's bin/ when absent.
//! Archives are verified against the published System OpenShell release digests.
//!
//! Each target has its own pin, so one platform can move to a new release
//! before the others are built.
use super::secrets::private_dir;
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

/// How a release serves its archives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Address {
    /// `<base>/<archive name>`: the GitHub releases before 0.1.11.
    Name,
    /// `<base>/<sha256>`: managed releases on dl.tryhamster.dev.
    Digest,
}

/// One archive of a pinned release: the tool it carries, its name and digest.
type Archive = (&'static str, &'static str, &'static str);

/// The OpenShell release this machine installs.
#[derive(Debug)]
pub struct Pin {
    pub version: &'static str,
    base: &'static str,
    address: Address,
    archives: &'static [Archive],
}

impl Pin {
    /// The tools this release installs. From 0.1.11 the gateway starts the
    /// Docker compute driver as a separate program from its own directory.
    pub fn tools(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.archives.iter().map(|(tool, _, _)| *tool)
    }

    fn url(&self, name: &str, digest: &str) -> String {
        match self.address {
            Address::Name => format!("{}/{name}", self.base),
            Address::Digest => format!("{}/{digest}", self.base),
        }
    }
}

const GITHUB_0_1_6_SYSTEM_6: &str =
    "https://github.com/gethamster/oss-openshell/releases/download/v0.1.6-system.6";

const MACOS_AARCH64: Pin = Pin {
    version: "0.1.6-system.6",
    base: GITHUB_0_1_6_SYSTEM_6,
    address: Address::Name,
    archives: &[
        (
            "openshell",
            "openshell-aarch64-apple-darwin.tar.gz",
            "b7adf709133d1427026267ae195bb253e7366afe1781676977f7e5fbe718ad82",
        ),
        (
            "openshell-gateway",
            "openshell-gateway-aarch64-apple-darwin.tar.gz",
            "37096ad2ce826d52fdfbae2dea13ed2ac886df53d139cb52765c110a0bb7340d",
        ),
    ],
};

/// Managed build 770b9432 of oss-openshell main 98702862.
const LINUX_X86_64: Pin = Pin {
    version: "0.1.11-system.2",
    base: "https://dl.tryhamster.dev/components/5e79e77a50abe4c4ac878b0fbbc41039ec451fbc6d1df22a02fbeca88247e83f",
    address: Address::Digest,
    archives: &[
        (
            "openshell",
            "openshell-x86_64-unknown-linux-musl.tar.gz",
            "059d30b00dbd5276128a422ac59eafc7391c05f38319449b41df8bf0f1aac78f",
        ),
        (
            "openshell-gateway",
            "openshell-gateway-x86_64-unknown-linux-gnu.tar.gz",
            "9651f26456d6ba57335b09d7d3fe6187f29dc42bae7c759c9037c73cb6b4bfb0",
        ),
        (
            "openshell-driver-docker",
            "openshell-driver-docker-x86_64-unknown-linux-gnu.tar.gz",
            "32d524c0e2198c1519ea0e9fa25ae80fbfa7d781e8508333cd1f5f2b46c50105",
        ),
    ],
};

const LINUX_AARCH64: Pin = Pin {
    version: "0.1.6-system.6",
    base: GITHUB_0_1_6_SYSTEM_6,
    address: Address::Name,
    archives: &[
        (
            "openshell",
            "openshell-aarch64-unknown-linux-musl.tar.gz",
            "58cb95c300e128ce5ae1d4fd5a3ecaec384fa66367000f54f755c30c2a145683",
        ),
        (
            "openshell-gateway",
            "openshell-gateway-aarch64-unknown-linux-gnu.tar.gz",
            "3ff57ea930a1e33475b3608ca22a4957ab6bea1986fefef5f4fc2620593f2bf4",
        ),
    ],
};

/// The release pinned for this machine.
pub fn pin() -> Result<&'static Pin> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok(&MACOS_AARCH64),
        ("linux", "x86_64") => Ok(&LINUX_X86_64),
        ("linux", "aarch64") => Ok(&LINUX_AARCH64),
        (os, arch) => bail!("no qualified OpenShell download for {os}/{arch}"),
    }
}

pub fn verify(bin: &Path) -> Result<()> {
    let pin = pin()?;
    for tool in pin.tools() {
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
    Ok(())
}

/// Where `tool` landed in an extracted release archive: `bin/<tool>` in the
/// managed release layout, or the archive root in the GitHub releases.
fn extracted(dir: &Path, tool: &str) -> Option<PathBuf> {
    [dir.join("bin").join(tool), dir.join(tool)]
        .into_iter()
        .find(|path| path.is_file())
}

pub fn install(bin: &Path) -> Result<()> {
    let pin = pin()?;
    private_dir(bin)?;
    let client = reqwest::blocking::Client::builder().build()?;
    for &(tool, name, digest) in pin.archives {
        eprintln!("==> Download {name}");
        let bytes = client
            .get(pin.url(name, digest))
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
        let source = extracted(unpacked.path(), tool)
            .with_context(|| format!("{tool} missing from {name}"))?;
        fs::rename(&source, bin.join(tool))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_tool_in_either_release_layout() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(extracted(dir.path(), "openshell-gateway"), None);
        fs::write(dir.path().join("openshell-gateway"), b"flat").unwrap();
        assert_eq!(
            extracted(dir.path(), "openshell-gateway"),
            Some(dir.path().join("openshell-gateway"))
        );
        fs::create_dir(dir.path().join("bin")).unwrap();
        fs::write(dir.path().join("bin/openshell-gateway"), b"managed").unwrap();
        assert_eq!(
            extracted(dir.path(), "openshell-gateway"),
            Some(dir.path().join("bin/openshell-gateway"))
        );
    }

    #[test]
    fn each_target_pins_its_own_release() {
        for pin in [&MACOS_AARCH64, &LINUX_X86_64, &LINUX_AARCH64] {
            let tools: Vec<_> = pin.tools().collect();
            assert_eq!(tools[..2], ["openshell", "openshell-gateway"]);
            // A gateway from 0.1.11 on needs its Docker driver beside it.
            let separate_driver = !pin.version.starts_with("0.1.6-");
            assert_eq!(tools.contains(&"openshell-driver-docker"), separate_driver);
            assert_eq!(pin.address == Address::Digest, separate_driver);
        }
        assert_eq!(
            LINUX_X86_64.url("openshell.tar.gz", "abc"),
            format!("{}/abc", LINUX_X86_64.base)
        );
        assert_eq!(
            MACOS_AARCH64.url("openshell.tar.gz", "abc"),
            format!("{GITHUB_0_1_6_SYSTEM_6}/openshell.tar.gz")
        );
    }
}
