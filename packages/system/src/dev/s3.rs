//! Minimal SigV4 calls to create the local knowledge bucket with versioning.
//! Publication relies on exact object versions (ADR 0003), so versioning is required.
use super::secrets::Secrets;
use anyhow::{Result, bail};
use hmac::{Hmac, Mac};
use reqwest::blocking::Client;
use sha2::{Digest, Sha256};

const REGION: &str = "us-east-1";
const VERSIONING: &str = r#"<VersioningConfiguration xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Status>Enabled</Status></VersioningConfiguration>"#;

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn send(
    endpoint: &str,
    secrets: &Secrets,
    method: &str,
    path: &str,
    query: &str,
    body: &str,
) -> Result<(u16, String)> {
    let now = chrono::Utc::now();
    let (stamp, day) = (
        now.format("%Y%m%dT%H%M%SZ").to_string(),
        now.format("%Y%m%d").to_string(),
    );
    let host = endpoint.trim_start_matches("http://");
    let digest = hex(&Sha256::digest(body.as_bytes()));
    let headers = format!("host:{host}\nx-amz-content-sha256:{digest}\nx-amz-date:{stamp}\n");
    let signed = "host;x-amz-content-sha256;x-amz-date";
    let canonical = format!("{method}\n{path}\n{query}\n{headers}\n{signed}\n{digest}");
    let scope = format!("{day}/{REGION}/s3/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let mut key = format!("AWS4{}", secrets.s3_secret_key).into_bytes();
    for part in [day.as_str(), REGION, "s3", "aws4_request"] {
        key = hmac(&key, part);
    }
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={}",
        secrets.s3_access_key,
        hex(&hmac(&key, &to_sign))
    );
    let url = if query.is_empty() {
        format!("{endpoint}{path}")
    } else {
        format!("{endpoint}{path}?{query}")
    };
    let response = Client::builder()
        .no_proxy()
        .build()?
        .request(method.parse()?, url)
        .header("x-amz-content-sha256", digest)
        .header("x-amz-date", stamp)
        .header("authorization", authorization)
        .body(body.to_owned())
        .send()?;
    Ok((response.status().as_u16(), response.text()?))
}

/// Create `bucket` when it does not exist yet.
pub fn ensure_bucket(endpoint: &str, secrets: &Secrets, bucket: &str) -> Result<()> {
    let (status, body) = send(endpoint, secrets, "PUT", &format!("/{bucket}"), "", "")?;
    if status != 200 && !body.contains("BucketAlreadyOwnedByYou") {
        bail!("creating the bucket {bucket} returned {status}");
    }
    Ok(())
}

pub fn ensure_versioned_bucket(endpoint: &str, secrets: &Secrets) -> Result<()> {
    let path = format!("/{}", secrets.bucket);
    ensure_bucket(endpoint, secrets, &secrets.bucket)?;
    let (status, _) = send(endpoint, secrets, "PUT", &path, "versioning=", VERSIONING)?;
    if status != 200 {
        bail!("enabling bucket versioning returned {status}");
    }
    let (_, configured) = send(endpoint, secrets, "GET", &path, "versioning=", "")?;
    if !configured.contains("<Status>Enabled</Status>") {
        bail!("knowledge bucket versioning is not enabled");
    }
    Ok(())
}
