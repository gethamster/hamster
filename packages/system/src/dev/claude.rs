//! The pinned Claude sign-in client for a stack behind a public origin.
//!
//! Hosted Claude sign-in runs only the client version Studio pins in
//! `apps/studio/provider-clients.json`. That file pins Linux builds; a developer
//! machine needs its own platform's build of the same version. Claude's release
//! manifest lists every platform's checksum, and it is trusted only when its
//! Linux checksum matches the pin, so no other checksum needs pinning here.
use super::{layout::Layout, login};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
};

pub const BINARY_SETTING: &str = "SYSTEM_CLAUDE_BINARY";

/// The pinned client for Studio, or `None` when Studio needs none from the stack:
/// a loopback origin signs in without the pin, and an explicit setting wins.
pub fn pinned(layout: &Layout) -> Result<Option<PathBuf>> {
    if std::env::var_os(BINARY_SETTING).is_some() || !hosted(&login::origin()) {
        return Ok(None);
    }
    let pins: Value = serde_json::from_slice(
        &fs::read(layout.system.join("apps/studio/provider-clients.json"))
            .context("reading apps/studio/provider-clients.json")?,
    )?;
    let claude = &pins["clients"]["claude"];
    let version = claude["version"]
        .as_str()
        .context("Claude pin has no version")?;
    let linux = claude["platforms"]["linux/amd64"]["sha256"]
        .as_str()
        .context("Claude pin has no linux/amd64 sha256")?;
    let url = claude["platforms"]["linux/amd64"]["url"]
        .as_str()
        .context("Claude pin has no linux/amd64 url")?;
    let base = url
        .split_once(&format!("/{version}/"))
        .context("Claude pin url does not name its version")?
        .0;
    let platform = platform()?;
    // Shared by every slot: the client is about 280 MB.
    let cache = layout
        .state
        .parent()
        .unwrap_or(&layout.state)
        .join("clients");
    let path = cache.join(format!("claude-{version}-{platform}"));
    if path.is_file() {
        return Ok(Some(path));
    }
    eprintln!("==> Download the pinned Claude {version} sign-in client ({platform})");
    let manifest: Value = get(&format!("{base}/{version}/manifest.json"))?.json()?;
    if manifest["platforms"]["linux-x64"]["checksum"] != linux {
        bail!("Claude {version}'s release manifest does not match Studio's pin");
    }
    let checksum = manifest["platforms"][platform]["checksum"]
        .as_str()
        .with_context(|| format!("Claude {version} has no {platform} build"))?;
    fs::create_dir_all(&cache)?;
    let partial = path.with_extension("partial");
    let mut response = get(&format!("{base}/{version}/{platform}/claude"))?;
    let mut file = fs::File::create(&partial)?;
    let mut digest = Sha256::new();
    let mut buffer = [0; 65536];
    loop {
        let count = response.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
        file.write_all(&buffer[..count])?;
    }
    drop(file);
    if format!("{:x}", digest.finalize()) != checksum {
        let _ = fs::remove_file(&partial);
        bail!("the downloaded Claude {version} client does not match its checksum");
    }
    fs::set_permissions(&partial, fs::Permissions::from_mode(0o755))?;
    fs::rename(&partial, &path)?;
    Ok(Some(path))
}

fn get(url: &str) -> Result<reqwest::blocking::Response> {
    reqwest::blocking::Client::builder()
        .timeout(None)
        .build()?
        .get(url)
        .send()?
        .error_for_status()
        .with_context(|| format!("downloading {url}"))
}

/// A public origin makes Studio a hosted install, as Studio itself decides.
fn hosted(origin: &str) -> bool {
    url::Url::parse(origin)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| {
            host != "localhost"
                && !host
                    .trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
}

fn platform() -> Result<&'static str> {
    Ok(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "darwin-arm64",
        ("macos", "x86_64") => "darwin-x64",
        ("linux", "aarch64") => "linux-arm64",
        ("linux", "x86_64") => "linux-x64",
        (os, arch) => bail!("no pinned Claude sign-in client for {os}/{arch}"),
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_a_public_origin_is_hosted() {
        assert!(super::hosted("https://a-b.trycloudflare.com"));
        assert!(!super::hosted("http://localhost:28765"));
        assert!(!super::hosted("http://127.0.0.1:28765"));
    }
}
