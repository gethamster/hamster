//! Bounded streaming GCS access using the attached VM identity.
use anyhow::{Context, Result, ensure};
use reqwest::{StatusCode, blocking::Client, redirect::Policy};
use serde::Deserialize;
use std::{
    io::{Read, Write},
    sync::Mutex,
    time::{Duration, Instant},
};
use url::Url;

pub trait Storage {
    /// Signed public track selection; false means no bridge publication yet.
    fn fetch_tracks(&self, limit: u64, output: &mut dyn Write) -> Result<bool> {
        self.fetch(
            "oss-foundry-system-artifacts",
            "channels/tracks.json",
            limit,
            output,
        )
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
    fn immutable_manifest_uri(&self, release: &str) -> Result<String> {
        super::compose::immutable_manifest(release)
    }

    /// Return false for an absent object; never follow redirects or exceed the byte bound.
    fn fetch(&self, bucket: &str, key: &str, limit: u64, output: &mut dyn Write) -> Result<bool>;
    fn report(&self, bucket: &str, key: &str, bytes: &[u8]) -> Result<()>;
}
pub struct MetadataStorage {
    client: Client,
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
                .timeout(Duration::from_secs(120))
                .build()?,
            credential: Mutex::new(None),
            #[cfg(test)]
            endpoint: None,
        })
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
    fn token(&self) -> Result<String> {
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
        let response=self.client.get(self.endpoint(Url::parse("http://metadata.google.internal/computeMetadata/v1/instance/service-accounts/default/token")?)?).header("Metadata-Flavor","Google").send().context("metadata credential unavailable")?;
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
}
fn valid_object(bucket: &str, key: &str) -> Result<()> {
    ensure!(
        matches!(
            bucket,
            "oss-foundry-system-artifacts" | "oss-foundry-tenant-state"
        ),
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
    fn fetch_tracks(&self, limit: u64, output: &mut dyn Write) -> Result<bool> {
        public_tracks(limit, output)
    }
    fn fetch_uri(&self, uri: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
        if uri.starts_with("https://") {
            super::model::github_asset(uri)?;
            return public_download(uri, limit, output);
        }
        let (bucket, key) = super::model::object_uri(uri)?;
        self.fetch(bucket, key, limit, output)
    }
    fn fetch(&self, bucket: &str, key: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
        let mut url = object_url(bucket, key, false)?;
        url.query_pairs_mut().append_pair("alt", "media");
        let response = self
            .client
            .get(self.endpoint(url)?)
            .bearer_auth(self.token()?)
            .send()
            .context("storage download unavailable")?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(false);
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
        let n = std::io::copy(&mut response.take(limit.saturating_add(1)), output)?;
        ensure!(n <= limit, "storage object exceeds declared limit");
        Ok(true)
    }
    fn report(&self, bucket: &str, key: &str, bytes: &[u8]) -> Result<()> {
        ensure!(
            bucket == "oss-foundry-tenant-state"
                && key.starts_with("runtime-status/")
                && key.ends_with("/current.json")
                && bytes.len() <= 256 * 1024,
            "invalid host status destination"
        );
        let metadata_url = object_url(bucket, key, false)?;
        let response = self
            .client
            .get(self.endpoint(metadata_url)?)
            .bearer_auth(self.token()?)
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
            .bearer_auth(self.token()?)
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

pub(super) fn public_tracks(limit: u64, output: &mut dyn Write) -> Result<bool> {
    if public_download(
        "https://github.com/gethamster/oss-system/releases/latest/download/tracks.json",
        limit,
        output,
    )? {
        return Ok(true);
    }
    // Another component release may own GitHub's global Latest designation.
    // Discover the newest actual track publication rather than changing policy.
    let mut metadata = Vec::new();
    if !public_download(
        "https://api.github.com/repos/gethamster/oss-system/releases?per_page=100",
        2 * 1024 * 1024,
        &mut metadata,
    )? {
        return Ok(false);
    }
    match track_asset(&metadata)? {
        Some(uri) => public_download(&uri, limit, output),
        None => Ok(false),
    }
}

fn track_asset(metadata: &[u8]) -> Result<Option<String>> {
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

pub(super) fn public_download(uri: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
    // Public artifacts carry no ambient/cloud credentials. Redirects are bounded
    // to GitHub's release hosts; signatures remain the content trust boundary.
    let client = Client::builder()
        .user_agent("hamster-system-release-tracks")
        .redirect(Policy::custom(|attempt| {
            let trusted = attempt.url().scheme() == "https"
                && matches!(
                    attempt.url().host_str(),
                    Some(
                        "github.com"
                            | "release-assets.githubusercontent.com"
                            | "objects.githubusercontent.com"
                    )
                );
            if trusted && attempt.previous().len() < 5 {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(120))
        .build()?;
    let response = client
        .get(uri)
        .send()
        .context("public track manifest unavailable")?;
    if response.status() == StatusCode::NOT_FOUND {
        return Ok(false);
    }
    ensure!(
        response.status().is_success(),
        "public track manifest download rejected ({})",
        response.status().as_u16()
    );
    ensure!(
        response.content_length().is_none_or(|n| n <= limit),
        "track manifest exceeds byte limit"
    );
    let count = std::io::copy(&mut response.take(limit.saturating_add(1)), output)?;
    ensure!(count <= limit, "track manifest exceeds byte limit");
    Ok(true)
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
