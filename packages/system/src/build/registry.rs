use anyhow::{Result, anyhow, ensure};
use reqwest::{StatusCode, blocking::Client, redirect::Policy};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{io::Read, time::Duration};

pub(super) fn scope(registry: &str) -> Result<&'static str> {
    let (host, port) = registry
        .split_once(':')
        .ok_or_else(|| anyhow!("publisher requires a scoped loopback registry"))?;
    ensure!(
        ["localhost", "127.0.0.1"].contains(&host),
        "publisher requires a scoped loopback registry"
    );
    match port {
        "17350" => Ok("standalone"),
        "17450" => Ok("local"),
        _ => Err(anyhow!(
            "publisher requires a scoped installation registry port"
        )),
    }
}
pub(super) fn digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(|v| {
        v.len() == 64
            && v.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    })
}
pub(super) fn name(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty()
            && value.len() <= 101
            && value.as_bytes()[0].is_ascii_lowercase()
            && value
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"/_-".contains(&c))
            && !value.contains("//")
            && !value.ends_with('/'),
        "invalid scoped image name"
    );
    Ok(())
}
pub(super) fn inspect(registry: &str, name: &str, tag: &str) -> Result<Option<(Value, String)>> {
    scope(registry)?;
    self::name(name)?;
    let port = registry.split_once(':').unwrap().1;
    inspect_at(&format!("http://127.0.0.1:{port}"), name, tag)
}
pub(super) fn inspect_at(origin: &str, name: &str, tag: &str) -> Result<Option<(Value, String)>> {
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?;
    let Some((manifest, digest)) = get(
        &client,
        &format!("{origin}/v2/{name}/manifests/{tag}"),
        true,
        true,
    )?
    else {
        return Ok(None);
    };
    let config = manifest["config"]["digest"]
        .as_str()
        .filter(|v| self::digest(v))
        .ok_or_else(|| anyhow!("invalid registry image configuration"))?;
    let (image, actual) = get(
        &client,
        &format!("{origin}/v2/{name}/blobs/{config}"),
        false,
        false,
    )?
    .ok_or_else(|| anyhow!("missing registry configuration"))?;
    ensure!(actual == config, "registry config digest mismatch");
    Ok(Some((image, digest)))
}
fn get(
    client: &Client,
    url: &str,
    manifest: bool,
    allow_missing: bool,
) -> Result<Option<(Value, String)>> {
    let mut request = client.get(url);
    if manifest {
        request=request.header("Accept","application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json");
    }
    let response = request
        .send()
        .map_err(|_| anyhow!("registry request failed; publication outcome unknown"))?;
    if allow_missing && response.status() == StatusCode::NOT_FOUND {
        return Ok(None);
    }
    ensure!(
        response.status() == StatusCode::OK,
        "registry metadata request rejected"
    );
    let mut bytes = Vec::new();
    response
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow!("cannot read registry metadata"))?;
    ensure!(
        bytes.len() <= 4 * 1024 * 1024,
        "registry metadata exceeds limit"
    );
    let digest = format!("sha256:{:x}", Sha256::digest(&bytes));
    let value = serde_json::from_slice(&bytes).map_err(|_| anyhow!("invalid registry metadata"))?;
    Ok(Some((value, digest)))
}
