//! The pinned Claude sign-in client for a stack behind a public origin.
//!
//! Hosted Claude sign-in runs only the client version Studio pins in
//! `apps/studio/provider-clients.json`, which also pins each developer platform's
//! build. Studio runs this file with its own secrets, so it must match the pin
//! exactly: on download and again on every start.
use super::{layout::Layout, login, preparation::hash, secrets::private_dir};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

pub const BINARY_SETTING: &str = "SYSTEM_CLAUDE_BINARY";

/// This machine's pinned build of the client.
struct Pin {
    version: String,
    url: String,
    sha256: String,
    bytes: u64,
}

/// The pinned client for Studio, or `None` when Studio needs none from the stack:
/// a loopback origin signs in without the pin unless `STUDIO_PROVIDER_SIGNIN=hosted`
/// asks for the hosted sign-in, and an explicit setting wins.
pub fn pinned(layout: &Layout) -> Result<Option<PathBuf>> {
    let configured = std::env::var_os(BINARY_SETTING).is_some_and(|value| !value.is_empty());
    let forced = std::env::var("STUDIO_PROVIDER_SIGNIN").is_ok_and(|value| value == "hosted");
    if configured || !(forced || hosted(&login::origin())) {
        return Ok(None);
    }
    let pin = read_pin(&layout.system.join("apps/studio/provider-clients.json"))?;
    // Shared by every slot and checkout: the client is about 280 MB.
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    let cache = Path::new(&home).join(".local/share/supabuild/clients");
    let path = cache.join(format!("claude-{}-{}", pin.version, platform()?));
    if matches(&path, &pin)? {
        return Ok(Some(path));
    }
    eprintln!(
        "==> Download the pinned Claude {} sign-in client",
        pin.version
    );
    private_dir(&cache).with_context(|| format!("creating {}", cache.display()))?;
    download(&pin, &cache, &path)?;
    Ok(Some(path))
}

fn read_pin(manifest: &Path) -> Result<Pin> {
    let pins: Value = serde_json::from_slice(
        &fs::read(manifest).with_context(|| format!("reading {}", manifest.display()))?,
    )
    .with_context(|| format!("parsing {}", manifest.display()))?;
    let claude = &pins["clients"]["claude"];
    let platform = docker_platform()?;
    let entry = &claude["platforms"][platform];
    let text = |value: &Value, what: &str| {
        value
            .as_str()
            .map(str::to_owned)
            .with_context(|| format!("the Claude pin has no {what} for {platform}"))
    };
    Ok(Pin {
        version: text(&claude["version"], "version")?,
        url: text(&entry["url"], "url")?,
        sha256: text(&entry["sha256"], "sha256")?,
        bytes: entry["bytes"]
            .as_u64()
            .with_context(|| format!("the Claude pin has no size for {platform}"))?,
    })
}

/// Whether `path` holds exactly the pinned client.
fn matches(path: &Path, pin: &Pin) -> Result<bool> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() && metadata.len() == pin.bytes => {
            Ok(hash(path)? == pin.sha256)
        }
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// Downloads into a temporary file of this process, so concurrent stacks never share
/// one, and places it only once it matches the pin.
fn download(pin: &Pin, cache: &Path, path: &Path) -> Result<()> {
    let response = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(30))
        // As the image build bounds it: a stalled transfer fails instead of hanging the stack.
        .timeout(Duration::from_secs(600))
        .build()?
        .get(&pin.url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .with_context(|| format!("downloading {}", pin.url))?;
    let mut file = tempfile::NamedTempFile::new_in(cache)?;
    io::copy(&mut response.take(pin.bytes + 1), &mut file)
        .with_context(|| format!("downloading {}", pin.url))?;
    file.as_file().sync_all()?;
    if !matches(file.path(), pin)? {
        bail!(
            "the downloaded Claude {} client differs from its pin",
            pin.version
        );
    }
    fs::set_permissions(file.path(), fs::Permissions::from_mode(0o755))?;
    file.persist(path)
        .with_context(|| format!("placing {}", path.display()))?;
    Ok(())
}

/// A public origin makes Studio a hosted install, by the same rule Studio applies.
fn hosted(origin: &str) -> bool {
    url::Url::parse(origin)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| {
            host != "localhost"
                && !host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
}

/// This machine's platform as `provider-clients.json` names it.
fn docker_platform() -> Result<&'static str> {
    Ok(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "darwin/arm64",
        ("macos", "x86_64") => "darwin/amd64",
        ("linux", "aarch64") => "linux/arm64",
        ("linux", "x86_64") => "linux/amd64",
        (os, arch) => bail!("no pinned Claude sign-in client for {os}/{arch}"),
    })
}

fn platform() -> Result<String> {
    Ok(docker_platform()?.replace('/', "-"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_public_origin_is_hosted() {
        assert!(hosted("https://a-b.trycloudflare.com"));
        assert!(!hosted("http://localhost:28765"));
        assert!(!hosted("http://127.0.0.1:28765"));
    }

    #[test]
    fn the_shipped_pin_covers_this_machine() {
        let manifest =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/studio/provider-clients.json");
        let pin = read_pin(&manifest).unwrap();
        assert!(pin.url.starts_with("https://") && pin.url.contains(&pin.version));
        assert_eq!(pin.sha256.len(), 64);
    }

    #[test]
    fn only_the_exact_pinned_file_matches() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("claude");
        fs::write(&path, b"client").unwrap();
        let pin = |sha256: &str, bytes| Pin {
            version: "1".into(),
            url: String::new(),
            sha256: sha256.into(),
            bytes,
        };
        let real = hash(&path).unwrap();
        assert!(matches(&path, &pin(&real, 6)).unwrap());
        assert!(!matches(&path, &pin(&real, 7)).unwrap());
        assert!(!matches(&path, &pin(&"0".repeat(64), 6)).unwrap());
        assert!(!matches(&directory.path().join("missing"), &pin(&real, 6)).unwrap());
    }
}
