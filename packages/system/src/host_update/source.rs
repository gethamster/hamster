//! Bounded object access using the installation's cloud identity.
use anyhow::{Context, Result, ensure};
use reqwest::{StatusCode, blocking::Client, redirect::Policy};
use serde::Deserialize;
use std::{
    io::{Read, Write},
    sync::Mutex,
    time::{Duration, Instant},
};
use url::Url;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

pub trait Storage {
    /// Signed private track selection; false means no bridge publication yet.
    fn fetch_tracks(&self, configured: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
        if super::model::public_object(configured).is_ok() {
            return public_tracks(self, configured, limit, output);
        }
        let (bucket, _) = super::model::object_uri(configured)?;
        self.fetch(bucket, "channels/tracks.json", limit, output)
    }
    fn channel_manifest_uri(&self, configured: &str) -> Result<String> {
        Ok(configured.into())
    }

    /// Resolve a verified artifact URI with the adapter's approved transport.
    fn fetch_uri(&self, uri: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
        let (bucket, key) = super::model::object_uri(uri)?;
        self.fetch(bucket, key, limit, output)
    }
    /// Resolve an immutable release identity within this adapter's release source.
    fn immutable_manifest_uri(&self, release: &str, configured: &str) -> Result<String> {
        super::compose::immutable_manifest(release, configured)
    }

    /// Return false for an absent object; never follow redirects or exceed the byte bound.
    fn fetch(&self, bucket: &str, key: &str, limit: u64, output: &mut dyn Write) -> Result<bool>;
    fn report(&self, bucket: &str, key: &str, bytes: &[u8]) -> Result<()>;
}
pub struct MetadataStorage {
    client: Client,
    s3: Option<super::source_s3::S3Storage>,
    credential: Mutex<Option<(String, Instant)>>,
    #[cfg(test)]
    endpoint: Option<Url>,
}
impl MetadataStorage {
    pub fn new() -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .redirect(Policy::none())
                .no_proxy()
                .connect_timeout(Duration::from_secs(5))
                .timeout(REQUEST_TIMEOUT)
                .build()?,
            credential: Mutex::new(None),
            s3: None,
            #[cfg(test)]
            endpoint: None,
        })
    }
    pub fn for_uri(uri: &str) -> Result<Self> {
        let mut source = Self::new()?;
        if uri.starts_with("s3://") {
            super::model::object_uri(uri)?;
            source.s3 = Some(super::source_s3::S3Storage::new()?);
        }
        Ok(source)
    }

    fn endpoint(&self, url: Url) -> Result<Url> {
        #[cfg(test)]
        if let Some(base) = &self.endpoint {
            let mut mock = base.clone();
            mock.set_path(url.path());
            mock.set_query(url.query());
            return Ok(mock);
        }
        Ok(url)
    }
    pub fn instance(&self) -> Result<(String, String)> {
        if let Some(source) = &self.s3 {
            return source.instance();
        }
        let read = |field: &str| -> Result<String> {
            let url =
                format!("http://metadata.google.internal/computeMetadata/v1/instance/{field}");
            let response = self
                .client
                .get(self.endpoint(Url::parse(&url)?)?)
                .header("Metadata-Flavor", "Google")
                .send()
                .context("instance metadata unavailable")?;
            ensure!(
                response.status().is_success(),
                "instance metadata unavailable"
            );
            let mut bytes = Vec::new();
            response.take(4097).read_to_end(&mut bytes)?;
            ensure!(bytes.len() <= 4096, "instance metadata too large");
            let value = String::from_utf8(bytes)?;
            ensure!(
                !value.is_empty() && !value.chars().any(char::is_control),
                "invalid instance metadata"
            );
            Ok(value)
        };
        let id = read("id")?;
        let image = read("image")?;
        let image = if image.starts_with("projects/") {
            format!("https://www.googleapis.com/compute/v1/{image}")
        } else {
            image
        };
        Ok((id, image))
    }
    fn token(&self, timeout: Duration) -> Result<String> {
        let mut cache = self
            .credential
            .lock()
            .map_err(|_| anyhow::anyhow!("metadata credential cache unavailable"))?;
        if let Some((token, until)) = cache.as_ref()
            && *until > Instant::now()
        {
            return Ok(token.clone());
        }
        #[derive(Deserialize)]
        struct Token {
            access_token: String,
            expires_in: u64,
        }
        let url = Url::parse(concat!(
            "http://metadata.google.internal/computeMetadata/v1/instance/",
            "service-accounts/default/token"
        ))?;
        let response = self
            .client
            .get(self.endpoint(url)?)
            .header("Metadata-Flavor", "Google")
            .timeout(timeout)
            .send()
            .context("metadata credential unavailable")?;
        ensure!(
            response.status().is_success(),
            "metadata credential unavailable"
        );
        let mut bytes = Vec::new();
        response.take(32769).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= 32768,
            "metadata credential response too large"
        );
        let token: Token =
            serde_json::from_slice(&bytes).context("invalid metadata credential response")?;
        ensure!(
            !token.access_token.is_empty()
                && token.access_token.len() <= 16384
                && token.access_token.bytes().all(|b| b.is_ascii_graphic()),
            "invalid metadata credential"
        );
        let until =
            Instant::now() + Duration::from_secs(token.expires_in.saturating_sub(60).min(3600));
        *cache = Some((token.access_token.clone(), until));
        Ok(token.access_token)
    }
    fn download(
        &self,
        bucket: &str,
        key: &str,
        limit: u64,
        timeout: Duration,
    ) -> Result<Option<reqwest::blocking::Response>> {
        let mut url = object_url(bucket, key, false)?;
        url.query_pairs_mut().append_pair("alt", "media");
        let response = self
            .client
            .get(self.endpoint(url)?)
            .bearer_auth(self.token(timeout)?)
            .timeout(timeout)
            .send()
            .context("storage download unavailable")?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        ensure!(
            response.status().is_success(),
            "storage download rejected ({})",
            response.status().as_u16()
        );
        ensure!(
            response.content_length().is_none_or(|n| n <= limit),
            "storage object exceeds declared limit"
        );
        Ok(Some(response))
    }

    pub(super) fn fetch_small(
        &self,
        bucket: &str,
        key: &str,
        limit: u64,
        timeout: Duration,
    ) -> Result<Option<Vec<u8>>> {
        if let Some(source) = &self.s3 {
            let mut bytes = Vec::new();
            return source
                .fetch_with_timeout(bucket, key, limit, timeout, &mut bytes)
                .map(|found| found.then_some(bytes));
        }
        let Some(response) = self.download(bucket, key, limit, timeout)? else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        response
            .take(limit.saturating_add(1))
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= limit,
            "storage object exceeds declared limit"
        );
        Ok(Some(bytes))
    }
}
pub(super) fn valid_object(bucket: &str, key: &str) -> Result<()> {
    ensure!(
        super::model::bucket_name(bucket),
        "storage bucket outside host scope"
    );
    ensure!(
        !key.is_empty()
            && key.len() <= 2048
            && !key.chars().any(char::is_control)
            && key
                .split('/')
                .all(|p| !p.is_empty() && p != "." && p != "..")
            && !key.contains('\\'),
        "invalid storage object"
    );
    Ok(())
}
fn object_url(bucket: &str, key: &str, upload: bool) -> Result<Url> {
    valid_object(bucket, key)?;
    let mut url = Url::parse(if upload {
        "https://storage.googleapis.com/upload/storage/v1/b/"
    } else {
        "https://storage.googleapis.com/storage/v1/b/"
    })?;
    url.path_segments_mut()
        .map_err(|_| anyhow::anyhow!("invalid storage endpoint"))?
        .pop_if_empty()
        .push(bucket)
        .push("o");
    if upload {
        url.query_pairs_mut()
            .append_pair("uploadType", "media")
            .append_pair("name", key);
    } else {
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid storage endpoint"))?
            .push(key);
    }
    Ok(url)
}
impl Storage for MetadataStorage {
    fn fetch_uri(&self, uri: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
        if super::model::public_object(uri).is_ok() {
            return download_public_at(
                &self.client,
                self.endpoint(Url::parse(uri)?)?,
                limit,
                output,
            );
        }
        if uri.starts_with("https://") {
            super::model::github_asset(uri)?;
            return super::portable_source::authenticated_asset(uri, limit, output);
        }
        ensure!(
            uri.starts_with("s3://") == self.s3.is_some(),
            "artifact cloud differs from configured release storage"
        );
        let (bucket, key) = super::model::object_uri(uri)?;
        self.fetch(bucket, key, limit, output)
    }
    fn fetch(&self, bucket: &str, key: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
        if let Some(source) = &self.s3 {
            return source.fetch_with_timeout(bucket, key, limit, REQUEST_TIMEOUT, output);
        }
        let Some(response) = self.download(bucket, key, limit, REQUEST_TIMEOUT)? else {
            return Ok(false);
        };
        let mut progress =
            crate::download_progress::DownloadProgress::new(output, key, response.content_length());
        let n = std::io::copy(&mut response.take(limit.saturating_add(1)), &mut progress)?;
        ensure!(n <= limit, "storage object exceeds declared limit");
        progress.finish()?;
        Ok(true)
    }
    fn report(&self, bucket: &str, key: &str, bytes: &[u8]) -> Result<()> {
        if let Some(source) = &self.s3 {
            return source.report(bucket, key, bytes);
        }
        ensure!(
            super::model::bucket_name(bucket)
                && key.starts_with("runtime-status/")
                && key.ends_with("/current.json")
                && bytes.len() <= 256 * 1024,
            "invalid host status destination"
        );
        let metadata_url = object_url(bucket, key, false)?;
        let response = self
            .client
            .get(self.endpoint(metadata_url)?)
            .bearer_auth(self.token(REQUEST_TIMEOUT)?)
            .send()?;
        let generation = if response.status() == StatusCode::NOT_FOUND {
            0
        } else {
            ensure!(
                response.status().is_success(),
                "status metadata unavailable"
            );
            #[derive(Deserialize)]
            struct Object {
                generation: String,
            }
            let mut metadata = Vec::new();
            response.take(8193).read_to_end(&mut metadata)?;
            ensure!(metadata.len() <= 8192, "status metadata oversized");
            serde_json::from_slice::<Object>(&metadata)?
                .generation
                .parse::<u64>()?
        };
        let mut url = object_url(bucket, key, true)?;
        url.query_pairs_mut()
            .append_pair("ifGenerationMatch", &generation.to_string());
        let response = self
            .client
            .post(self.endpoint(url)?)
            .bearer_auth(self.token(REQUEST_TIMEOUT)?)
            .header("Content-Type", "application/json")
            .body(bytes.to_vec())
            .send()?;
        ensure!(
            response.status().is_success(),
            "conditional host status write rejected ({})",
            response.status().as_u16()
        );
        Ok(())
    }
}

pub(super) fn track_asset(metadata: &[u8]) -> Result<Option<String>> {
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
    }
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
        draft: bool,
        prerelease: bool,
        published_at: Option<String>,
        assets: Vec<Asset>,
    }
    let releases: Vec<Release> = serde_json::from_slice(metadata)?;
    ensure!(
        releases.len() <= 100,
        "track discovery exceeds one bounded page"
    );
    let mut selected = None;
    for release in releases {
        if release.draft || release.prerelease {
            continue;
        }
        let Some(published) = release.published_at else {
            continue;
        };
        let published = chrono::DateTime::parse_from_rfc3339(&published)?;
        for asset in release
            .assets
            .into_iter()
            .filter(|asset| asset.name == "tracks.json")
        {
            let (tag, _) = super::model::github_asset(&asset.browser_download_url)?;
            ensure!(
                tag == release.tag_name,
                "track asset release identity differs"
            );
            if selected.as_ref().is_none_or(|(time, _)| published > *time) {
                selected = Some((published, asset.browser_download_url));
            }
        }
    }
    Ok(selected.map(|(_, uri)| uri))
}

#[cfg(test)]
mod track_discovery_tests {
    use super::*;
    #[test]
    fn unrelated_latest_release_does_not_hide_the_track_publication() -> Result<()> {
        let metadata = serde_json::json!([
            {"tag_name":"binary-new","draft":false,"prerelease":false,"published_at":"2026-11-01T02:00:00Z","assets":[]},
            {"tag_name":"tracks-a","draft":false,"prerelease":false,"published_at":"2026-11-01T01:00:00Z","assets":[{"name":"tracks.json","browser_download_url":"https://github.com/gethamster/oss-system/releases/download/tracks-a/tracks.json"}]},
            {"tag_name":"draft","draft":true,"prerelease":false,"published_at":"2026-11-01T03:00:00Z","assets":[{"name":"tracks.json","browser_download_url":"https://github.com/gethamster/oss-system/releases/download/draft/tracks.json"}]}
        ]);
        assert_eq!(
            track_asset(&serde_json::to_vec(&metadata)?)?.as_deref(),
            Some("https://github.com/gethamster/oss-system/releases/download/tracks-a/tracks.json")
        );
        Ok(())
    }
}

pub fn json_object<T: serde::de::DeserializeOwned>(
    source: &dyn Storage,
    bucket: &str,
    key: &str,
    limit: u64,
) -> Result<Option<T>> {
    let mut bytes = Vec::new();
    if !source.fetch(bucket, key, limit, &mut bytes)? {
        return Ok(None);
    }
    ensure!(bytes.len() as u64 <= limit, "storage response too large");
    Ok(Some(
        serde_json::from_slice(&bytes).context("invalid stored host metadata")?,
    ))
}
#[cfg(test)]
mod tests;

/// Read the public signed track channel as one envelope.
///
/// The public origin serves the catalog payload with a detached DER signature
/// (`tracks.json.sig`), the form `install.sh` verifies. Verification still
/// happens once, against the baked release key, on the assembled envelope.
pub(super) fn public_tracks<S: Storage + ?Sized>(
    source: &S,
    configured: &str,
    limit: u64,
    output: &mut dyn Write,
) -> Result<bool> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let uri = super::model::channel_object(configured, "tracks")?;
    let mut payload = Vec::new();
    if !source.fetch_uri(&uri, limit, &mut payload)? {
        return Ok(false);
    }
    if serde_json::from_slice::<super::model::SignedEnvelope>(&payload).is_ok() {
        output.write_all(&payload)?;
        return Ok(true);
    }
    let mut signature = Vec::new();
    ensure!(
        source.fetch_uri(&format!("{uri}.sig"), 128, &mut signature)?,
        "public track signature is unavailable"
    );
    let envelope = serde_json::to_vec(&super::model::SignedEnvelope {
        schema_version: 1,
        key_id: super::model::RELEASE_KEY_ID.into(),
        payload: STANDARD.encode(&payload),
        signature: STANDARD.encode(&signature),
    })?;
    ensure!(
        envelope.len() as u64 <= limit,
        "public track envelope exceeds its limit"
    );
    output.write_all(&envelope)?;
    Ok(true)
}

/// Public artifacts never receive metadata, GitHub, or publication credentials.
pub(super) fn public_client() -> Result<Client> {
    Ok(Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .build()?)
}
pub(super) fn public_download(uri: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
    super::model::public_object(uri)?;
    let client = public_client()?;
    download_public_at(&client, Url::parse(uri)?, limit, output)
}

fn download_public_at(
    client: &Client,
    uri: Url,
    limit: u64,
    output: &mut dyn Write,
) -> Result<bool> {
    let timeout = Duration::from_secs(300u64.saturating_add(limit.div_ceil(1024 * 1024)).min(3600));
    let response = client
        .get(uri.clone())
        .header(reqwest::header::USER_AGENT, "hamster-releases/1")
        .timeout(timeout)
        .send()
        .with_context(|| {
            format!(
                "public release download unavailable: cannot reach {uri}; this download does not use a proxy, so a host whose only route is a proxy cannot install or update from the public origin"
            )
        })?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(false);
    }
    ensure!(
        response.status().is_success(),
        "public release download rejected ({})",
        response.status().as_u16()
    );
    ensure!(
        response
            .content_length()
            .is_none_or(|length| length <= limit),
        "public release object exceeds its limit"
    );
    let mut progress = crate::download_progress::DownloadProgress::new(
        output,
        response.url().path(),
        response.content_length(),
    );
    let count = std::io::copy(&mut response.take(limit.saturating_add(1)), &mut progress)?;
    ensure!(count <= limit, "public release object exceeds its limit");
    progress.finish()?;
    Ok(true)
}
