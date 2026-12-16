//! Private S3 artifacts and status records, using refreshable AWS role credentials.
use super::source::{Storage, valid_object};
use anyhow::{Context, Result, ensure};
use object_store::{
    aws::{AmazonS3, AmazonS3Builder},
    path::Path,
    signer::Signer,
};
use reqwest::{Method, StatusCode, blocking::Client, redirect::Policy};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    sync::{Mutex, OnceLock},
    time::Duration,
};
use url::Url;

pub(super) struct S3Storage {
    client: Client,
    builder: AmazonS3Builder,
    stores: Mutex<BTreeMap<String, AmazonS3>>,
}

impl S3Storage {
    pub(super) fn new() -> Result<Self> {
        let region = std::env::var("AWS_REGION")
            .or_else(|_| std::env::var("AWS_DEFAULT_REGION"))
            .context("configure AWS_REGION for private S3 releases")?;
        ensure!(
            !region.is_empty(),
            "configure AWS_REGION for private S3 releases"
        );
        Self::with_builder(
            AmazonS3Builder::from_env()
                .with_region(region)
                .with_skip_signature(false),
        )
    }

    fn with_builder(builder: AmazonS3Builder) -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .redirect(Policy::none())
                .no_proxy()
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(120))
                .build()?,
            builder,
            stores: Mutex::new(BTreeMap::new()),
        })
    }

    /// Only the credential provider is asynchronous. Keep the object bytes streaming
    /// through the blocking client, so a large archive never becomes an in-memory buffer.
    fn signed_url(&self, bucket: &str, key: &str, method: Method) -> Result<Url> {
        valid_object(bucket, key)?;
        let store = {
            let mut stores = self
                .stores
                .lock()
                .map_err(|_| anyhow::anyhow!("S3 client unavailable"))?;
            if !stores.contains_key(bucket) {
                stores.insert(
                    bucket.into(),
                    self.builder
                        .clone()
                        .with_bucket_name(bucket)
                        .build()
                        .map_err(|_| anyhow::anyhow!("invalid S3 release storage configuration"))?,
                );
            }
            stores.get(bucket).context("S3 client unavailable")?.clone()
        };
        let path = Path::from(key);
        // A caller can already be on a Tokio runtime. Resolve credentials on a separate
        // thread in that case instead of nesting Runtime::block_on.
        let sign = move || -> Result<Url> {
            static RUNTIME: OnceLock<std::io::Result<tokio::runtime::Runtime>> = OnceLock::new();
            let runtime = RUNTIME
                .get_or_init(|| {
                    tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(1)
                        .enable_all()
                        .thread_name("system-s3")
                        .build()
                })
                .as_ref()
                .map_err(|_| anyhow::anyhow!("S3 credential runtime unavailable"))?;
            runtime
                .block_on(store.signed_url(method, &path, Duration::from_secs(300)))
                .map_err(|_| anyhow::anyhow!("S3 release credentials unavailable"))
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            std::thread::spawn(sign)
                .join()
                .map_err(|_| anyhow::anyhow!("S3 credential lookup failed"))?
        } else {
            sign()
        }
    }

    pub(super) fn fetch_with_timeout(
        &self,
        bucket: &str,
        key: &str,
        limit: u64,
        timeout: Duration,
        output: &mut dyn Write,
    ) -> Result<bool> {
        let url = self.signed_url(bucket, key, Method::GET)?;
        // Never include the URL in an error: its temporary query signature is a credential.
        let response = self
            .client
            .get(url)
            .timeout(timeout)
            .send()
            .map_err(|_| anyhow::anyhow!("S3 artifact download unavailable"))?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        ensure!(
            response.status().is_success(),
            "S3 artifact download rejected ({})",
            response.status().as_u16()
        );
        ensure!(
            response.content_length().is_none_or(|size| size <= limit),
            "storage object exceeds declared limit"
        );
        let mut progress =
            crate::download_progress::DownloadProgress::new(output, key, response.content_length());
        let length = std::io::copy(&mut response.take(limit.saturating_add(1)), &mut progress)?;
        ensure!(length <= limit, "storage object exceeds declared limit");
        progress.finish()?;
        Ok(true)
    }

    pub(super) fn instance(&self) -> Result<(String, String)> {
        let endpoint = "http://169.254.169.254";
        let token = self
            .client
            .put(format!("{endpoint}/latest/api/token"))
            .header("X-aws-ec2-metadata-token-ttl-seconds", "60")
            .timeout(Duration::from_secs(3))
            .send()
            .map_err(|_| anyhow::anyhow!("EC2 instance identity unavailable"))?;
        ensure!(token.status().is_success(), "EC2 metadata token rejected");
        let mut value = String::new();
        token.take(4097).read_to_string(&mut value)?;
        ensure!(
            !value.is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control),
            "invalid EC2 metadata token"
        );
        let read = |field: &str, prefix: &str| -> Result<String> {
            let response = self
                .client
                .get(format!("{endpoint}/latest/meta-data/{field}"))
                .header("X-aws-ec2-metadata-token", &value)
                .timeout(Duration::from_secs(3))
                .send()
                .map_err(|_| anyhow::anyhow!("EC2 instance identity unavailable"))?;
            ensure!(
                response.status().is_success(),
                "EC2 instance identity rejected"
            );
            let mut identity = String::new();
            response.take(65).read_to_string(&mut identity)?;
            ensure!(
                identity.len() <= 64
                    && identity.strip_prefix(prefix).is_some_and(
                        |id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit())
                    ),
                "invalid EC2 instance identity"
            );
            Ok(identity)
        };
        Ok((read("instance-id", "i-")?, read("ami-id", "ami-")?))
    }
}

impl Storage for S3Storage {
    fn fetch(&self, bucket: &str, key: &str, limit: u64, output: &mut dyn Write) -> Result<bool> {
        self.fetch_with_timeout(bucket, key, limit, Duration::from_secs(120), output)
    }

    fn report(&self, bucket: &str, key: &str, bytes: &[u8]) -> Result<()> {
        ensure!(
            key.starts_with("runtime-status/")
                && key.ends_with("/current.json")
                && bytes.len() <= 256 * 1024,
            "invalid host status destination"
        );
        let observed = self
            .client
            .head(self.signed_url(bucket, key, Method::HEAD)?)
            .send()
            .map_err(|_| anyhow::anyhow!("S3 status metadata unavailable"))?;
        let previous = if observed.status() == StatusCode::NOT_FOUND {
            None
        } else {
            ensure!(
                observed.status().is_success(),
                "S3 status metadata rejected ({})",
                observed.status().as_u16()
            );
            Some(
                observed
                    .headers()
                    .get(reqwest::header::ETAG)
                    .context("S3 status metadata has no entity tag")?
                    .clone(),
            )
        };
        let mut request = self
            .client
            .put(self.signed_url(bucket, key, Method::PUT)?)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(bytes.to_vec());
        request = match previous {
            Some(etag) => request.header(reqwest::header::IF_MATCH, etag),
            None => request.header(reqwest::header::IF_NONE_MATCH, "*"),
        };
        let response = request
            .send()
            .map_err(|_| anyhow::anyhow!("S3 status write unavailable"))?;
        ensure!(
            response.status().is_success(),
            "conditional S3 status write rejected ({})",
            response.status().as_u16()
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests;
