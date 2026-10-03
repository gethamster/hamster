//! Byte-preserving copy into a fixture registry; source is read-only.
use super::*;
use reqwest::blocking::{Body, Client, Response};
use std::io::{Seek, SeekFrom};
const MEDIA: &str = "application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";
fn body(response: Response) -> Result<Vec<u8>> {
    ensure!(
        response.status().is_success(),
        "fixture registry request rejected"
    );
    let mut bytes = Vec::new();
    response.take(4 * LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= 4 * LIMIT,
        "fixture registry metadata too large"
    );
    Ok(bytes)
}
fn digest(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}
pub(super) fn copy(target: &str, image: &str, commit: &str, tree: &str) -> Result<Value> {
    pinned_image(image)?;
    let (source_ref, expected) = image.split_once('@').unwrap();
    let (registry, repository) = source_ref
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("fixture source repository absent"))?;
    ensure!(
        registry == "registry:5000"
            && repository.starts_with("local/")
            && !repository.contains(".."),
        "fixture only copies Local app registry artifacts"
    );
    let source = "http://127.0.0.1:17450";
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(120))
        .build()?;
    let response = client
        .get(format!("{source}/v2/{repository}/manifests/{expected}"))
        .header("Accept", MEDIA)
        .send()?;
    let media = response
        .headers()
        .get("Content-Type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .to_owned();
    ensure!(
        MEDIA.split(", ").any(|m| m == media),
        "fixture artifact must be single platform"
    );
    let bytes = body(response)?;
    ensure!(
        digest(&bytes) == expected,
        "fixture source manifest digest mismatch"
    );
    let manifest: Value = serde_json::from_slice(&bytes)?;
    let hash = manifest["config"]["digest"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("config digest absent"))?;
    let config_bytes = body(
        client
            .get(format!("{source}/v2/{repository}/blobs/{hash}"))
            .send()?,
    )?;
    ensure!(
        digest(&config_bytes) == hash,
        "fixture config digest mismatch"
    );
    let config: Value = serde_json::from_slice(&config_bytes)?;
    let labels = &config["config"]["Labels"];
    ensure!(
        labels["org.opencontainers.image.revision"] == commit && labels["sh.horde.tree"] == tree,
        "fixture artifact source identity mismatch"
    );
    let layers = manifest["layers"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("fixture layers absent"))?;
    ensure!(layers.len() <= 32, "fixture has too many layers");
    for descriptor in std::iter::once(&manifest["config"]).chain(layers) {
        copy_blob(&client, source, target, repository, descriptor)?;
    }
    ensure!(
        client
            .put(format!("{target}/v2/{repository}/manifests/{expected}"))
            .header("Content-Type", &media)
            .body(bytes.clone())
            .send()?
            .status()
            .is_success(),
        "fixture manifest upload rejected"
    );
    let verify = body(
        client
            .get(format!("{target}/v2/{repository}/manifests/{expected}"))
            .header("Accept", MEDIA)
            .send()?,
    )?;
    ensure!(
        digest(&verify) == expected,
        "fixture copied manifest changed"
    );
    Ok(
        json!({"image":image,"built_commit":commit,"tree_sha":tree,"manifest_digest":expected,"copy_verified":true}),
    )
}
fn copy_blob(
    client: &Client,
    source: &str,
    target: &str,
    repository: &str,
    descriptor: &Value,
) -> Result<()> {
    let hash = descriptor["digest"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("fixture blob digest absent"))?;
    let size = descriptor["size"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("fixture blob size absent"))?;
    ensure!(
        hash.len() == 71
            && hash.starts_with("sha256:")
            && hash[7..].bytes().all(|b| b.is_ascii_hexdigit())
            && size <= 512 * LIMIT,
        "invalid fixture blob"
    );
    if client
        .head(format!("{target}/v2/{repository}/blobs/{hash}"))
        .send()?
        .status()
        .is_success()
    {
        return Ok(());
    }
    let mut source = client
        .get(format!("{source}/v2/{repository}/blobs/{hash}"))
        .send()?;
    ensure!(source.status().is_success(), "fixture blob unavailable");
    let mut file = tempfile::tempfile()?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        let n = source.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        ensure!(total <= size, "fixture blob exceeds size");
        hasher.update(&buffer[..n]);
        file.write_all(&buffer[..n])?;
    }
    ensure!(
        total == size && format!("sha256:{:x}", hasher.finalize()) == hash,
        "fixture blob checksum changed"
    );
    let upload = client
        .post(format!("{target}/v2/{repository}/blobs/uploads/"))
        .body("")
        .send()?;
    ensure!(upload.status().is_success(), "fixture upload rejected");
    let target = url::Url::parse(target)?;
    let location = upload
        .headers()
        .get("Location")
        .ok_or_else(|| anyhow::anyhow!("fixture upload location absent"))?
        .to_str()?;
    let mut url = target.join(location)?;
    ensure!(
        url.origin() == target.origin()
            && url
                .path()
                .starts_with(&format!("/v2/{repository}/blobs/uploads/"))
            && url.username().is_empty()
            && url.password().is_none(),
        "fixture upload escaped target"
    );
    url.query_pairs_mut().append_pair("digest", hash);
    file.seek(SeekFrom::Start(0))?;
    ensure!(
        client
            .put(url)
            .header("Content-Type", "application/octet-stream")
            .body(Body::sized(file, size))
            .send()?
            .status()
            .is_success(),
        "fixture blob upload rejected"
    );
    Ok(())
}
