use super::validation::{digest, image_parts, text};
use anyhow::{Context, Result, ensure};
use reqwest::{
    StatusCode,
    blocking::{Body, Client, Response},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Seek, Write},
    time::Duration,
};
const LIMIT: u64 = 4 * 1024 * 1024;
const MANIFEST_TYPES: &str = "application/vnd.oci.image.manifest.v1+json, application/vnd.docker.distribution.manifest.v2+json";
pub(super) fn client() -> Result<Client> {
    Ok(Client::builder()
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?)
}
pub(super) fn metadata(response: Response) -> Result<Vec<u8>> {
    ensure!(
        response.status().is_success(),
        "registry or release request rejected"
    );
    let mut body = Vec::new();
    response.take(LIMIT + 1).read_to_end(&mut body)?;
    ensure!(body.len() as u64 <= LIMIT, "metadata exceeds limit");
    Ok(body)
}
fn hash(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}
fn verify_config(config: &Value, build: &Value) -> Result<()> {
    let labels = &config["config"]["Labels"];
    ensure!(
        config["architecture"] == "arm64"
            && config["os"] == "linux"
            && labels["org.opencontainers.image.revision"] == build["built_commit"]
            && labels["sh.horde.tree"] == build["tree_sha"]
            && labels["sh.horde.recipe"] == build["recipe_hash"]
            && labels["sh.horde.component"] == build["component"],
        "registry artifact provenance does not match build receipt"
    );
    Ok(())
}
pub(super) fn copy_artifact(build: &Value) -> Result<String> {
    let (source, repository, digest) = image_parts(text(build, "image")?)?;
    ensure!(
        ["localhost:17350", "127.0.0.1:17350"].contains(&source),
        "copy source must be Foundry registry"
    );
    copy_with(
        &client()?,
        &format!("http://{source}"),
        "http://127.0.0.1:17450",
        repository,
        digest,
        build,
    )?;
    Ok(format!("127.0.0.1:17450/{repository}@{digest}"))
}
fn copy_with(
    client: &Client,
    source: &str,
    target: &str,
    repository: &str,
    expected: &str,
    build: &Value,
) -> Result<()> {
    let response = client
        .get(format!("{source}/v2/{repository}/manifests/{expected}"))
        .header("Accept", MANIFEST_TYPES)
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
        MANIFEST_TYPES.split(", ").any(|v| v == media),
        "artifact must be single-platform manifest"
    );
    let body = metadata(response)?;
    ensure!(hash(&body) == expected, "source manifest digest mismatch");
    let manifest: Value = serde_json::from_slice(&body)?;
    let config_hash = text(&manifest["config"], "digest")?;
    ensure!(digest(config_hash), "invalid config digest");
    let config_body = metadata(
        client
            .get(format!("{source}/v2/{repository}/blobs/{config_hash}"))
            .send()?,
    )?;
    ensure!(hash(&config_body) == config_hash, "config digest mismatch");
    verify_config(&serde_json::from_slice(&config_body)?, build)?;
    let layers = manifest["layers"]
        .as_array()
        .context("manifest layers missing")?;
    for descriptor in std::iter::once(&manifest["config"]).chain(layers.iter()) {
        copy_blob(client, source, target, repository, descriptor)?;
    }
    let put = client
        .put(format!("{target}/v2/{repository}/manifests/{expected}"))
        .header("Content-Type", media)
        .body(body)
        .send()?;
    ensure!(put.status().is_success(), "manifest upload rejected");
    let copied = metadata(
        client
            .get(format!("{target}/v2/{repository}/manifests/{expected}"))
            .header("Accept", MANIFEST_TYPES)
            .send()?,
    )?;
    ensure!(hash(&copied) == expected, "copied manifest changed");
    Ok(())
}
fn upload_url(target: &str, repository: &str, location: &str, blob: &str) -> Result<url::Url> {
    let origin = url::Url::parse(target)?;
    let mut upload = origin.join(location)?;
    ensure!(
        upload.origin() == origin.origin()
            && upload.username().is_empty()
            && upload.password().is_none()
            && upload.fragment().is_none()
            && upload
                .path()
                .starts_with(&format!("/v2/{repository}/blobs/uploads/")),
        "upload redirected outside Local"
    );
    upload.query_pairs_mut().append_pair("digest", blob);
    Ok(upload)
}
fn copy_blob(
    client: &Client,
    source: &str,
    target: &str,
    repository: &str,
    descriptor: &Value,
) -> Result<()> {
    let blob = text(descriptor, "digest")?;
    let size = descriptor["size"].as_u64().context("invalid blob size")?;
    ensure!(
        digest(blob) && size <= 1024 * 1024 * 1024,
        "invalid artifact blob"
    );
    let head = client
        .head(format!("{target}/v2/{repository}/blobs/{blob}"))
        .send()?;
    if head.status().is_success() {
        return Ok(());
    }
    ensure!(
        head.status() == StatusCode::NOT_FOUND,
        "target blob lookup rejected"
    );
    let mut source = client
        .get(format!("{source}/v2/{repository}/blobs/{blob}"))
        .send()?;
    ensure!(source.status().is_success(), "source blob unavailable");
    let mut file = tempfile::tempfile()?;
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = source.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        total = total.checked_add(n as u64).context("blob size overflow")?;
        ensure!(total <= size, "blob exceeds declared size");
        hasher.update(&buffer[..n]);
        file.write_all(&buffer[..n])?;
    }
    ensure!(
        total == size && format!("sha256:{:x}", hasher.finalize()) == blob,
        "blob digest mismatch"
    );
    let upload = client
        .post(format!("{target}/v2/{repository}/blobs/uploads/"))
        .body("")
        .send()?;
    ensure!(upload.status().is_success(), "blob upload rejected");
    let url = upload_url(
        target,
        repository,
        upload
            .headers()
            .get("Location")
            .context("upload location missing")?
            .to_str()?,
        blob,
    )?;
    file.rewind()?;
    ensure!(
        client
            .put(url)
            .header("Content-Type", "application/octet-stream")
            .body(Body::sized(file, size))
            .send()?
            .status()
            .is_success(),
        "blob upload rejected"
    );
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn upload_location_cannot_escape() {
        let hash = format!("sha256:{}", "a".repeat(64));
        for location in [
            "http://evil.example/v2/repo/blobs/uploads/id",
            "//evil.example/v2/repo/blobs/uploads/id",
            "/v2/other/blobs/uploads/id",
            "/v2/repo/blobs/uploads/../../../evil",
        ] {
            assert!(upload_url("http://127.0.0.1:17450", "repo", location, &hash).is_err());
        }
        assert!(
            upload_url(
                "http://127.0.0.1:17450",
                "repo",
                "/v2/repo/blobs/uploads/id?state=x",
                &hash
            )
            .is_ok()
        );
    }
    #[test]
    fn registry_config_requires_exact_component_and_source() {
        let build = serde_json::json!({"built_commit":"a","tree_sha":"b","recipe_hash":"c","component":"signals"});
        let mut config = serde_json::json!({"architecture":"arm64","os":"linux","config":{"Labels":{"org.opencontainers.image.revision":"a","sh.horde.tree":"b","sh.horde.recipe":"c","sh.horde.component":"signals"}}});
        assert!(verify_config(&config, &build).is_ok());
        config["config"]["Labels"]["sh.horde.component"] = serde_json::json!("discover");
        assert!(verify_config(&config, &build).is_err());
    }
    #[test]
    fn registry_copy_preserves_manifest_and_blob_bytes() {
        use std::{
            collections::BTreeMap,
            io::{BufRead, BufReader},
            net::TcpListener,
        };
        let build = serde_json::json!({"built_commit":"a","tree_sha":"b","recipe_hash":"c","component":"signals"});
        let config=serde_json::to_vec(&serde_json::json!({"architecture":"arm64","os":"linux","config":{"Labels":{"org.opencontainers.image.revision":"a","sh.horde.tree":"b","sh.horde.recipe":"c","sh.horde.component":"signals"}}})).unwrap();
        let layer = b"precompiled image bytes".to_vec();
        let ch = hash(&config);
        let lh = hash(&layer);
        let manifest=serde_json::to_vec(&serde_json::json!({"schemaVersion":2,"config":{"digest":ch,"size":config.len()},"layers":[{"digest":lh,"size":layer.len()}]})).unwrap();
        let expected = hash(&manifest);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let response_manifest = manifest.clone();
        let blobs = BTreeMap::from([(ch, config), (lh, layer)]);
        let server = std::thread::spawn(move || {
            let mut uploads = BTreeMap::new();
            let mut manifests = Vec::new();
            for _ in 0..12 {
                let (stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(stream);
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let words = first.split_whitespace().collect::<Vec<_>>();
                let method = words[0].to_owned();
                let path = words[1].to_owned();
                let mut size = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':')
                        && name.eq_ignore_ascii_case("content-length")
                    {
                        size = value.trim().parse::<usize>().unwrap();
                    }
                }
                let mut body = vec![0; size];
                reader.read_exact(&mut body).unwrap();
                let mut stream = reader.into_inner();
                let (status, bytes, extra) = if method == "HEAD" {
                    ("404 Not Found", Vec::new(), String::new())
                } else if method == "POST" {
                    (
                        "202 Accepted",
                        Vec::new(),
                        "Location: /v2/repo/blobs/uploads/upload\r\n".into(),
                    )
                } else if method == "PUT" {
                    if path.contains("/uploads/") {
                        let url = url::Url::parse(&format!("http://localhost{path}")).unwrap();
                        let digest = url
                            .query_pairs()
                            .find(|(k, _)| k == "digest")
                            .unwrap()
                            .1
                            .into_owned();
                        assert_eq!(hash(&body), digest);
                        uploads.insert(digest, body);
                    } else {
                        manifests.push(body);
                    }
                    ("201 Created", Vec::new(), String::new())
                } else if path.contains("/manifests/") {
                    (
                        "200 OK",
                        response_manifest.clone(),
                        "Content-Type: application/vnd.oci.image.manifest.v1+json\r\n".into(),
                    )
                } else {
                    let digest = path.rsplit('/').next().unwrap();
                    ("200 OK", blobs[digest].clone(), String::new())
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
                    bytes.len()
                )
                .unwrap();
                stream.write_all(&bytes).unwrap();
            }
            assert_eq!(uploads, blobs);
            assert_eq!(manifests, vec![response_manifest]);
        });
        copy_with(
            &client().unwrap(),
            &origin,
            &origin,
            "repo",
            &expected,
            &build,
        )
        .unwrap();
        server.join().unwrap();
    }
}
