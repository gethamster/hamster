//! S3 versions are opaque. No caller-supplied key or version crosses this boundary.
use super::*;
use object_store::{
    BackoffConfig, ClientOptions, GetOptions, ObjectStore, RetryConfig,
    aws::{AmazonS3, AmazonS3Builder, AwsCredential, AwsCredentialProvider},
    path::Path,
};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::Duration;

pub(crate) mod check;
mod copies;
#[cfg(test)]
pub(crate) mod restored;

const LARGE_PUT_THRESHOLD: usize = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct Storage {
    store: Arc<dyn ObjectStore>,
    stream_store: Arc<dyn ObjectStore>,
    identity: String,
    configuration: Arc<Configuration>,
    credentials: AwsCredentialProvider,
    copies: Arc<copies::Copies>,
}

#[derive(Clone, PartialEq, Eq)]
struct Configuration {
    endpoint: String,
    bucket: String,
    region: String,
    access_key: String,
    secret_key: String,
    session_token: Option<String>,
    credential_environment: Vec<(String, String)>,
    /// The store this workspace was restored from ([`copies`]).
    restored_from: Option<String>,
}

// Retain one installation configuration. All values, including credentials, must
// still match the environment before its connection pool can be reused.
type Store = Mutex<Option<(Configuration, Storage)>>;
static STORE: OnceLock<Store> = OnceLock::new();

/// Objects already read and checked, by store, key, version and digest. A published version
/// never changes, so a kept copy is the object: the thread page, polled every few seconds,
/// reads the same manifests and documents from memory.
#[derive(Default)]
struct Read {
    objects: std::collections::HashMap<(String, String, String, String), Arc<[u8]>>,
    bytes: usize,
}
static READ: OnceLock<Mutex<Read>> = OnceLock::new();
/// How many bytes `READ` keeps before it is cleared whole, and the largest object it keeps.
const READ_LIMIT: usize = 64 * 1024 * 1024;
const READ_OBJECT_LIMIT: usize = 2 * 1024 * 1024;

#[cfg(test)]
static TEST_READ_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(test)]
static TEST_STORE_READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Milliseconds each read from the store waits first, to stand in for slow object storage.
#[cfg(test)]
pub(super) static TEST_READ_DELAY_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[cfg(test)]
pub(super) fn test_reset_read_counts() {
    TEST_READ_CALLS.store(0, std::sync::atomic::Ordering::SeqCst);
    TEST_STORE_READS.store(0, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(test)]
pub(super) fn test_read_counts() -> (usize, usize) {
    (
        TEST_READ_CALLS.load(std::sync::atomic::Ordering::SeqCst),
        TEST_STORE_READS.load(std::sync::atomic::Ordering::SeqCst),
    )
}

#[cfg(test)]
pub(super) fn test_clear_read_cache() {
    if let Some(Ok(mut read)) = READ.get().map(Mutex::lock) {
        *read = Read::default();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectRef {
    store: String,
    key: String,
    version: String,
    sha256: String,
}

impl ObjectRef {
    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    pub(super) fn cache_key(&self) -> (String, String, String, String) {
        (
            self.store.clone(),
            self.key.clone(),
            self.version.clone(),
            self.sha256.clone(),
        )
    }
}

impl Storage {
    pub(super) fn identity(&self) -> &str {
        &self.identity
    }
    #[cfg(test)]
    pub(crate) fn in_memory(identity: &str) -> Self {
        let store: Arc<dyn ObjectStore> = Arc::new(object_store::memory::InMemory::new());
        Self {
            stream_store: store.clone(),
            store,
            identity: identity.to_owned(),
            configuration: Arc::new(Configuration {
                endpoint: format!("memory://{identity}"),
                bucket: identity.to_owned(),
                region: "test".to_owned(),
                access_key: String::new(),
                secret_key: String::new(),
                session_token: None,
                credential_environment: Vec::new(),
                restored_from: None,
            }),
            copies: Arc::default(),
            credentials: Arc::new(object_store::StaticCredentialProvider::new(AwsCredential {
                key_id: String::new(),
                secret_key: String::new(),
                token: None,
            })),
        }
    }
    #[cfg(test)]
    pub(crate) fn seed_in_memory(&self, key: &str, bytes: Vec<u8>) -> ObjectRef {
        let reference = ObjectRef {
            store: self.identity.clone(),
            key: key.to_owned(),
            version: "v1".into(),
            sha256: digest(&bytes),
        };
        let cache_key = reference.cache_key();
        let read = READ.get_or_init(Default::default);
        if let Ok(mut guard) = read.lock() {
            guard.bytes = guard.bytes.saturating_add(bytes.len());
            guard.objects.insert(cache_key, Arc::from(bytes));
        }
        reference
    }

    /// Configure the owning service, never the agent workload, with S3 credentials.
    pub fn configured() -> AppResult<Self> {
        let env = |key| {
            std::env::var(key).map_err(|_| {
                AppError::Unavailable(format!("Configure {key} on the knowledge service."))
            })
        };
        let region = std::env::var("SYSTEM_KNOWLEDGE_S3_REGION")
            .or_else(|_| std::env::var("AWS_REGION"))
            .or_else(|_| std::env::var("AWS_DEFAULT_REGION"))
            .unwrap_or_else(|_| "us-east-1".into());
        let access_key = std::env::var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY").unwrap_or_default();
        let secret_key = std::env::var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY").unwrap_or_default();
        if access_key.is_empty() != secret_key.is_empty() {
            return Err(AppError::Invalid(
                "Configure both knowledge storage credentials or neither.".into(),
            ));
        }
        let configuration = Configuration {
            endpoint: std::env::var("SYSTEM_KNOWLEDGE_S3_ENDPOINT")
                .unwrap_or_else(|_| format!("https://s3.{region}.amazonaws.com")),
            bucket: env("SYSTEM_KNOWLEDGE_S3_BUCKET")?,
            region,
            access_key,
            secret_key,
            session_token: std::env::var("SYSTEM_KNOWLEDGE_S3_SESSION_TOKEN").ok(),
            credential_environment: [
                "AWS_ACCESS_KEY_ID",
                "AWS_SECRET_ACCESS_KEY",
                "AWS_SESSION_TOKEN",
                "AWS_ROLE_ARN",
                "AWS_WEB_IDENTITY_TOKEN_FILE",
                "AWS_ROLE_SESSION_NAME",
                "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
                "AWS_CONTAINER_CREDENTIALS_FULL_URI",
                "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
            ]
            .into_iter()
            .filter_map(|key| std::env::var(key).ok().map(|value| (key.into(), value)))
            .collect(),
            restored_from: std::env::var(copies::SETTING)
                .ok()
                .map(|store| store.trim_end_matches('/').to_owned())
                .filter(|store| !store.is_empty()),
        };
        Self::from_configuration(STORE.get_or_init(Default::default), configuration)
    }

    fn from_configuration(store: &Store, configuration: Configuration) -> AppResult<Self> {
        if let Some(storage) = store.lock().ok().and_then(|cached| {
            cached
                .as_ref()
                .filter(|(saved, _)| saved == &configuration)
                .map(|(_, storage)| storage.clone())
        }) {
            return Ok(storage);
        }
        let storage = configuration.build()?;
        if let Ok(mut cached) = store.lock() {
            // A concurrent request may have finished building this configuration.
            if let Some((saved, existing)) = cached.as_ref()
                && saved == &configuration
            {
                return Ok(existing.clone());
            }
            *cached = Some((configuration, storage.clone()));
        }
        Ok(storage)
    }

    pub async fn put(&self, key: &str, bytes: Vec<u8>) -> AppResult<ObjectRef> {
        let sha256 = digest(&bytes);
        let target = if bytes.len() > LARGE_PUT_THRESHOLD {
            &self.stream_store
        } else {
            &self.store
        };
        let result = target
            .put(&Path::from(key), bytes.into())
            .await
            .map_err(|error| {
                tracing::warn!(
                    operation = "put",
                    error = %redact_store_error(&error),
                    "Knowledge object store request failed"
                );
                AppError::Unavailable(
                    "Hamster could not save the knowledge file. Try again.".into(),
                )
            })?;
        let version = result
            .version
            .filter(|v| !v.is_empty() && v != "null")
            .ok_or_else(|| {
                AppError::Unavailable("Knowledge bucket must return immutable version IDs.".into())
            })?;
        Ok(ObjectRef {
            store: self.identity.clone(),
            key: key.into(),
            version,
            sha256,
        })
    }
    /// Removes an object's current version; exact earlier versions stay readable. A file of
    /// the store this workspace was restored from stays.
    pub async fn delete(&self, reference: &ObjectRef) -> AppResult<()> {
        if reference.store != self.identity {
            return Ok(());
        }
        self.store
            .delete(&Path::from(reference.key.as_str()))
            .await
            .map_err(|error| {
                tracing::warn!(
                    operation = "delete",
                    error = %redact_store_error(&error),
                    "Knowledge object store request failed"
                );
                AppError::Unavailable(
                    "Hamster could not delete the knowledge file. Try again.".into(),
                )
            })
    }
    /// Deletes the exact version `reference` pins, so nothing of it stays readable. A version
    /// already gone counts as deleted. `delete` only hides the current version behind a delete
    /// marker; media retention needs the bytes gone, which object_store cannot ask for, so
    /// this signs the S3 `DeleteObject` request with its `versionId` itself.
    ///
    /// For a file of a restored workspace this is its one copy, found by key, old version
    /// number and SHA-256. The caller makes sure that nothing else names the file.
    pub async fn purge(&self, reference: &ObjectRef) -> AppResult<()> {
        let restored = self.restored(reference);
        if reference.store != self.identity && !restored {
            return Err(AppError::Unavailable(
                "Hamster could not delete a stored file: it belongs to another store.".into(),
            ));
        }
        if restored && self.find_copy(reference).await? == copies::Found::Missing {
            return Ok(());
        }
        let reference = self.held(reference).await?;
        let failed =
            || AppError::Unavailable("Hamster could not delete a stored file. Try again.".into());
        let response = self
            .send(
                reqwest::Method::DELETE,
                &reference.key,
                &[("versionId", reference.version.as_str())],
                false,
            )
            .await?
            .map_err(|_| failed())?;
        if restored {
            self.forget_copies(&reference.key);
        }
        match response.status().as_u16() {
            200 | 204 | 404 => {
                // A purged version is not readable from the read cache either.
                if let Some(Ok(mut read)) = READ.get().map(Mutex::lock) {
                    let Read { objects, bytes } = &mut *read;
                    objects.retain(|(store, key, version, _), kept| {
                        let purged = *store == reference.store
                            && *key == reference.key
                            && *version == reference.version;
                        if purged {
                            *bytes = bytes.saturating_sub(kept.len());
                        }
                        !purged
                    });
                }
                Ok(())
            }
            status => {
                tracing::warn!(status, "The object store refused a version delete");
                Err(failed())
            }
        }
    }
    /// One signed request to the store itself, for what `object_store` cannot ask. The outer
    /// error is a fault of the configuration, the inner one of the connection.
    async fn send(
        &self,
        method: reqwest::Method,
        key: &str,
        query: &[(&str, &str)],
        checksum: bool,
    ) -> AppResult<Result<reqwest::Response, reqwest::Error>> {
        let credentials = self.credentials.get_credential().await.map_err(|_| {
            AppError::Unavailable("Knowledge storage credentials are unavailable.".into())
        })?;
        let signed = self.configuration.signed(
            method.as_str(),
            key,
            query,
            checksum,
            chrono::Utc::now(),
            &credentials,
        )?;
        let mut request = signing_client().request(method, signed.url);
        for (name, value) in signed.headers {
            request = request.header(name, value);
        }
        Ok(request.send().await)
    }
    pub async fn read(&self, reference: &ObjectRef) -> AppResult<Vec<u8>> {
        #[cfg(test)]
        TEST_READ_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let held = self.held(reference).await?;
        let reference = held.as_ref();
        let key = (
            reference.store.clone(),
            reference.key.clone(),
            reference.version.clone(),
            reference.sha256.clone(),
        );
        let read = READ.get_or_init(Default::default);
        if let Some(bytes) = read
            .lock()
            .ok()
            .and_then(|read| read.objects.get(&key).cloned())
        {
            return Ok(bytes.to_vec());
        }
        let bytes = self.read_stored(reference).await?;
        if bytes.len() <= READ_OBJECT_LIMIT
            && let Ok(mut read) = read.lock()
        {
            // ponytail: cleared whole when full, as the live branch keep is.
            if read.bytes + bytes.len() > READ_LIMIT {
                *read = Read::default();
            }
            read.bytes += bytes.len();
            read.objects.insert(key, Arc::from(bytes.as_slice()));
        }
        Ok(bytes)
    }

    /// Streams the exact pinned object version without buffering it in memory.
    pub async fn read_stream(
        &self,
        reference: &ObjectRef,
    ) -> AppResult<(
        usize,
        futures::stream::BoxStream<'static, Result<axum::body::Bytes, std::io::Error>>,
    )> {
        let held = self.held(reference).await?;
        let reference = held.as_ref();
        let result = self
            .stream_store
            .get_opts(
                &Path::from(reference.key.as_str()),
                GetOptions {
                    version: Some(reference.version.clone()),
                    ..Default::default()
                },
            )
            .await
            .map_err(|error| {
                tracing::warn!(
                    operation = "read_stream",
                    error = %redact_store_error(&error),
                    "Knowledge object store request failed"
                );
                AppError::Unavailable("Published knowledge version is unavailable.".into())
            })?;
        let size = usize::try_from(result.meta.size)
            .map_err(|_| AppError::Unavailable("Knowledge file is too large to stream.".into()))?;
        let stream = futures::TryStreamExt::map_err(result.into_stream(), std::io::Error::other);
        Ok((size, Box::pin(stream)))
    }

    /// `read` from the store itself, checked against the reference's digest.
    async fn read_stored(&self, reference: &ObjectRef) -> AppResult<Vec<u8>> {
        #[cfg(test)]
        TEST_STORE_READS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        #[cfg(test)]
        tokio::time::sleep(Duration::from_millis(
            TEST_READ_DELAY_MS.load(std::sync::atomic::Ordering::SeqCst),
        ))
        .await;
        let result = self
            .store
            .get_opts(
                &Path::from(reference.key.as_str()),
                GetOptions {
                    version: Some(reference.version.clone()),
                    ..Default::default()
                },
            )
            .await
            .map_err(|error| {
                tracing::warn!(
                    operation = "read",
                    error = %redact_store_error(&error),
                    "Knowledge object store request failed"
                );
                AppError::Unavailable("Published knowledge version is unavailable.".into())
            })?;
        let bytes = result.bytes().await.map_err(|error| {
            tracing::warn!(
                operation = "read",
                error = %redact_store_error(&error),
                "Knowledge object store body read failed"
            );
            AppError::Unavailable("Hamster could not read published knowledge. Try again.".into())
        })?;
        if digest(&bytes) != reference.sha256 {
            return Err(AppError::Unavailable(
                "Published knowledge changed unexpectedly. Reload the page and try again.".into(),
            ));
        }
        Ok(bytes.to_vec())
    }
}

/// The SHA-256 of an empty request body.
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn redact_store_error(error: &object_store::Error) -> String {
    static URL: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)https?://[^\s\)\]\}\x22\x27,]+").expect("valid regex")
    });
    let text = error.to_string();
    let text = URL.replace_all(&text, "[redacted-url]");
    system_secret_redact::redact_secrets(&text).into_owned()
}

fn signing_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_default()
    })
}

/// A path-style request without a body, signed with AWS Signature V4.
struct Signed {
    url: url::Url,
    headers: Vec<(&'static str, String)>,
}

/// AWS URI encoding: every byte but the unreserved ones, and `/` when `slash` keeps it.
fn aws_encode(value: &str, slash: bool) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) || (slash && byte == b'/') {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn hmac_sha256(key: &[u8], data: &str) -> Vec<u8> {
    use hmac::{Hmac, Mac};
    let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key).expect("HMAC takes any key length");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

impl Configuration {
    /// `key` is empty for a request about the bucket. With `checksum` the store also answers
    /// the checksum it keeps.
    fn signed(
        &self,
        method: &str,
        key: &str,
        query: &[(&str, &str)],
        checksum: bool,
        now: chrono::DateTime<chrono::Utc>,
        credentials: &AwsCredential,
    ) -> AppResult<Signed> {
        use sha2::{Digest, Sha256};
        let invalid = || AppError::Invalid("Invalid storage endpoint.".into());
        let mut url = url::Url::parse(&self.endpoint).map_err(|_| invalid())?;
        let host = match (url.host_str(), url.port()) {
            (Some(host), Some(port)) => format!("{host}:{port}"),
            (Some(host), None) => host.to_owned(),
            (None, _) => return Err(invalid()),
        };
        let mut path = format!(
            "{}/{}",
            url.path().trim_end_matches('/'),
            aws_encode(&self.bucket, false)
        );
        if !key.is_empty() {
            path = format!("{path}/{}", aws_encode(key, true));
        }
        let mut query: Vec<String> = query
            .iter()
            .map(|(name, value)| {
                format!("{}={}", aws_encode(name, false), aws_encode(value, false))
            })
            .collect();
        query.sort();
        let query = query.join("&");
        url.set_path(&path);
        url.set_query(Some(&query));
        let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
        let date = &amz_date[..8];
        // In the order of their names, as the signature needs them.
        let mut headers = Vec::new();
        if checksum {
            headers.push(("x-amz-checksum-mode", "ENABLED".to_owned()));
        }
        headers.push(("x-amz-content-sha256", EMPTY_SHA256.to_owned()));
        headers.push(("x-amz-date", amz_date.clone()));
        if let Some(token) = &credentials.token {
            if token.is_empty()
                || token
                    .bytes()
                    .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
            {
                return Err(AppError::Invalid("Invalid storage session token.".into()));
            }
            headers.push(("x-amz-security-token", token.clone()));
        }
        let mut canonical_headers = format!("host:{host}\n");
        let mut signed_headers = "host".to_owned();
        for (name, value) in &headers {
            canonical_headers.push_str(&format!("{name}:{value}\n"));
            signed_headers.push_str(&format!(";{name}"));
        }
        let canonical = format!(
            "{method}\n{path}\n{query}\n{canonical_headers}\n{signed_headers}\n{EMPTY_SHA256}"
        );
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
            hex::encode(Sha256::digest(canonical.as_bytes()))
        );
        let mut signing = hmac_sha256(format!("AWS4{}", credentials.secret_key).as_bytes(), date);
        for part in [self.region.as_str(), "s3", "aws4_request"] {
            signing = hmac_sha256(&signing, part);
        }
        let signature = hex::encode(hmac_sha256(&signing, &to_sign));
        headers.push((
            "authorization",
            format!(
                "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
                credentials.key_id
            ),
        ));
        Ok(Signed { url, headers })
    }

    fn build_client(
        &self,
        client_options: ClientOptions,
        retry: RetryConfig,
    ) -> AppResult<Arc<AmazonS3>> {
        let builder = if self.access_key.is_empty() {
            AmazonS3Builder::from_env()
        } else {
            // Explicit object-store credentials must not inherit an unrelated AWS session token.
            AmazonS3Builder::new()
        };
        let mut builder = builder
            .with_endpoint(&self.endpoint)
            .with_bucket_name(&self.bucket)
            .with_region(&self.region)
            .with_client_options(client_options)
            .with_retry(retry)
            .with_skip_signature(false)
            .with_virtual_hosted_style_request(false);
        if !self.access_key.is_empty() {
            builder = builder
                .with_access_key_id(&self.access_key)
                .with_secret_access_key(&self.secret_key);
            if let Some(token) = &self.session_token {
                builder = builder.with_token(token);
            }
        }
        let store = builder.build().map_err(|_| {
            AppError::Unavailable("Knowledge object storage configuration failed.".into())
        })?;
        Ok(Arc::new(store))
    }

    fn build(&self) -> AppResult<Storage> {
        let url = url::Url::parse(&self.endpoint)
            .map_err(|_| AppError::Invalid("Invalid storage endpoint.".into()))?;
        let local =
            url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "localhost"));
        if (!local && url.scheme() != "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(AppError::Invalid(
                "Storage requires HTTPS or explicit local loopback.".into(),
            ));
        }
        let backoff = BackoffConfig {
            init_backoff: Duration::from_millis(200),
            max_backoff: Duration::from_secs(3),
            base: 2.0,
        };
        let store = self.build_client(
            ClientOptions::new()
                .with_connect_timeout(Duration::from_secs(5))
                .with_timeout(Duration::from_secs(15))
                .with_pool_idle_timeout(Duration::from_secs(30))
                .with_allow_http(local),
            RetryConfig {
                max_retries: 3,
                retry_timeout: Duration::from_secs(30),
                backoff: backoff.clone(),
            },
        )?;
        let stream_store = self.build_client(
            ClientOptions::new()
                .with_connect_timeout(Duration::from_secs(5))
                .with_timeout(Duration::from_secs(120))
                .with_pool_idle_timeout(Duration::from_secs(30))
                .with_allow_http(local),
            RetryConfig {
                max_retries: 2,
                retry_timeout: Duration::from_secs(120),
                backoff,
            },
        )?;
        Ok(Storage {
            credentials: Arc::clone(store.credentials()),
            store,
            stream_store,
            identity: format!("{}/{}", self.endpoint.trim_end_matches('/'), self.bucket),
            configuration: Arc::new(self.clone()),
            copies: Arc::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configuration() -> Configuration {
        Configuration {
            endpoint: "http://127.0.0.1:19000".into(),
            bucket: format!("cache-fixture-{}", Uuid::new_v4()),
            region: "us-east-1".into(),
            access_key: "fixture-access".into(),
            secret_key: "fixture-secret".into(),
            session_token: None,
            credential_environment: Vec::new(),
            restored_from: None,
        }
    }

    #[test]
    fn version_delete_signs_temporary_credentials_and_opaque_version() {
        let configured = configuration();
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-05T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let credentials = AwsCredential {
            key_id: "temporary-access".into(),
            secret_key: "temporary-secret".into(),
            token: Some("session/token+value=".into()),
        };
        let signed = configured
            .signed(
                "DELETE",
                "media/a b.png",
                &[("versionId", "opaque/+==")],
                false,
                now,
                &credentials,
            )
            .unwrap();
        assert_eq!(signed.url.query(), Some("versionId=opaque%2F%2B%3D%3D"));
        assert!(signed.url.path().ends_with("/media/a%20b.png"));
        let header = |signed: &Signed, wanted: &str| {
            signed
                .headers
                .iter()
                .find(|(name, _)| *name == wanted)
                .map(|(_, value)| value.clone())
                .unwrap_or_default()
        };
        assert_eq!(
            header(&signed, "x-amz-security-token"),
            "session/token+value="
        );
        let authorization = header(&signed, "authorization");
        assert!(authorization.contains("Credential=temporary-access/"));
        assert!(
            authorization.contains(
                "SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token,"
            )
        );
        let rotated = AwsCredential {
            token: Some("rotated-session".into()),
            ..credentials
        };
        let rotated = configured
            .signed(
                "DELETE",
                "media/a b.png",
                &[("versionId", "opaque/+==")],
                false,
                now,
                &rotated,
            )
            .unwrap();
        assert_ne!(authorization, header(&rotated, "authorization"));
    }

    #[test]
    fn role_credentials_do_not_require_static_keys() {
        let configured = Configuration {
            access_key: String::new(),
            secret_key: String::new(),
            ..configuration()
        };
        assert!(configured.build().is_ok());
    }

    #[tokio::test]
    async fn stores_reuse_only_the_complete_configuration() {
        let store = Store::default();
        let original = configuration();
        let first = Storage::from_configuration(&store, original.clone()).unwrap();
        let again = Storage::from_configuration(&store, original.clone()).unwrap();
        assert!(Arc::ptr_eq(&first.store, &again.store));

        let changes = [
            Configuration {
                endpoint: "http://localhost:19000".into(),
                ..original.clone()
            },
            Configuration {
                bucket: "another-bucket".into(),
                ..original.clone()
            },
            Configuration {
                region: "us-west-2".into(),
                ..original.clone()
            },
            Configuration {
                access_key: "rotated-access".into(),
                ..original.clone()
            },
            Configuration {
                secret_key: "rotated-secret".into(),
                ..original.clone()
            },
            Configuration {
                session_token: Some("rotated-token".into()),
                ..original.clone()
            },
            Configuration {
                restored_from: Some("https://old.example/bucket".into()),
                ..original.clone()
            },
        ];
        for changed in changes {
            let storage = Storage::from_configuration(&store, changed.clone()).unwrap();
            assert!(!Arc::ptr_eq(&first.store, &storage.store));
            let again = Storage::from_configuration(&store, changed).unwrap();
            assert!(Arc::ptr_eq(&storage.store, &again.store));
        }
        let invalid = Configuration {
            endpoint: "http://storage.example".into(),
            ..original
        };
        assert!(matches!(
            Storage::from_configuration(&store, invalid),
            Err(AppError::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn read_stream_yields_exact_bytes_and_checks_store_identity() {
        use futures::TryStreamExt;
        use object_store::memory::InMemory;

        let store: Arc<dyn ObjectStore> = Arc::new(InMemory::new());
        let payload = b"streaming-video-bytes-0123456789".to_vec();
        let put = store
            .put(&Path::from("media/test/video.mp4"), payload.clone().into())
            .await
            .unwrap();
        let storage = Storage {
            stream_store: store.clone(),
            store,
            identity: "http://127.0.0.1:19000/test-bucket".into(),
            credentials: configuration().build().unwrap().credentials,
            configuration: Arc::new(configuration()),
            copies: Arc::default(),
        };
        let reference = ObjectRef {
            store: storage.identity.clone(),
            key: "media/test/video.mp4".into(),
            version: put.version.unwrap_or_default(),
            sha256: digest(&payload),
        };
        let (size, stream) = storage.read_stream(&reference).await.unwrap();
        assert_eq!(size, payload.len());
        let chunks: Vec<axum::body::Bytes> = stream.try_collect().await.unwrap();
        let collected: Vec<u8> = chunks.into_iter().flat_map(|c| c.to_vec()).collect();
        assert_eq!(collected, payload);

        let wrong_store = ObjectRef {
            store: "http://127.0.0.1:19000/other-bucket".into(),
            ..reference
        };
        assert!(matches!(
            storage.read_stream(&wrong_store).await,
            Err(AppError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn stream_store_is_distinct_and_reuses_config_cache() {
        let store = Store::default();
        let config = configuration();
        let first = Storage::from_configuration(&store, config.clone()).unwrap();
        let again = Storage::from_configuration(&store, config).unwrap();
        assert!(!Arc::ptr_eq(&first.store, &first.stream_store));
        assert!(Arc::ptr_eq(&first.store, &again.store));
        assert!(Arc::ptr_eq(&first.stream_store, &again.stream_store));
    }

    #[tokio::test]
    async fn hanging_endpoint_times_out_boundedly() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });
        let config = Configuration {
            endpoint: format!("http://{addr}"),
            ..configuration()
        };
        let storage = Storage::from_configuration(&Store::default(), config).unwrap();
        let reference = ObjectRef {
            store: storage.identity.clone(),
            key: "docs/hanging.md".into(),
            version: "v1".into(),
            sha256: digest(b""),
        };
        let started = std::time::Instant::now();
        let result = storage.read(&reference).await;
        let elapsed = started.elapsed();
        server.abort();
        assert!(matches!(result, Err(AppError::Unavailable(_))));
        assert!(
            elapsed < Duration::from_secs(45),
            "expected bounded timeout well below 180s, took {elapsed:?}"
        );
    }
}
