//! S3 versions are opaque. No caller-supplied key or version crosses this boundary.
use super::*;
use object_store::{GetOptions, ObjectStore, aws::AmazonS3Builder, path::Path};
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone)]
pub struct Storage {
    store: Arc<dyn ObjectStore>,
    identity: String,
}

#[derive(Clone, PartialEq, Eq)]
struct Configuration {
    endpoint: String,
    bucket: String,
    region: String,
    access_key: String,
    secret_key: String,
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

#[derive(Clone, Debug, Serialize, Deserialize)]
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
}

impl Storage {
    pub(super) fn identity(&self) -> &str {
        &self.identity
    }

    /// Configure the owning service, never the agent workload, with S3 credentials.
    pub fn configured() -> AppResult<Self> {
        let env = |key| {
            std::env::var(key).map_err(|_| {
                AppError::Unavailable(format!("Configure {key} on the knowledge service."))
            })
        };
        Self::from_configuration(Configuration {
            endpoint: env("SYSTEM_KNOWLEDGE_S3_ENDPOINT")?,
            bucket: env("SYSTEM_KNOWLEDGE_S3_BUCKET")?,
            region: std::env::var("SYSTEM_KNOWLEDGE_S3_REGION")
                .unwrap_or_else(|_| "us-east-1".into()),
            access_key: env("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY")?,
            secret_key: env("SYSTEM_KNOWLEDGE_S3_SECRET_KEY")?,
        })
    }

    fn from_configuration(configuration: Configuration) -> AppResult<Self> {
        let store = STORE.get_or_init(Default::default);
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
        let result = self
            .store
            .put(&Path::from(key), bytes.into())
            .await
            .map_err(|_| {
                AppError::Unavailable("Studio could not save the knowledge file. Try again.".into())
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
    /// Removes an object's current version; exact earlier versions stay readable.
    pub async fn delete(&self, reference: &ObjectRef) -> AppResult<()> {
        if reference.store != self.identity {
            return Ok(());
        }
        self.store
            .delete(&Path::from(reference.key.as_str()))
            .await
            .map_err(|_| {
                AppError::Unavailable(
                    "Studio could not delete the knowledge file. Try again.".into(),
                )
            })
    }
    pub async fn read(&self, reference: &ObjectRef) -> AppResult<Vec<u8>> {
        if reference.store != self.identity {
            return Err(AppError::Unavailable(
                "Published storage identity differs from configured store.".into(),
            ));
        }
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

    /// `read` from the store itself, checked against the reference's digest.
    async fn read_stored(&self, reference: &ObjectRef) -> AppResult<Vec<u8>> {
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
            .map_err(|_| {
                AppError::Unavailable("Published knowledge version is unavailable.".into())
            })?;
        let bytes = result.bytes().await.map_err(|_| {
            AppError::Unavailable("Studio could not read published knowledge. Try again.".into())
        })?;
        if digest(&bytes) != reference.sha256 {
            return Err(AppError::Unavailable(
                "Published knowledge changed unexpectedly. Reload the page and try again.".into(),
            ));
        }
        Ok(bytes.to_vec())
    }
}

impl Configuration {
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
        let store = AmazonS3Builder::new()
            .with_endpoint(&self.endpoint)
            .with_bucket_name(&self.bucket)
            .with_region(&self.region)
            .with_access_key_id(&self.access_key)
            .with_secret_access_key(&self.secret_key)
            .with_allow_http(local)
            .with_virtual_hosted_style_request(false)
            .build()
            .map_err(|_| {
                AppError::Unavailable("Knowledge object storage configuration failed.".into())
            })?;
        Ok(Storage {
            store: Arc::new(store),
            identity: format!("{}/{}", self.endpoint.trim_end_matches('/'), self.bucket),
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
        }
    }

    #[tokio::test]
    async fn stores_reuse_only_the_complete_configuration() {
        let original = configuration();
        let first = Storage::from_configuration(original.clone()).unwrap();
        let again = Storage::from_configuration(original.clone()).unwrap();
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
        ];
        for changed in changes {
            let storage = Storage::from_configuration(changed.clone()).unwrap();
            assert!(!Arc::ptr_eq(&first.store, &storage.store));
            let again = Storage::from_configuration(changed).unwrap();
            assert!(Arc::ptr_eq(&storage.store, &again.store));
        }
        let invalid = Configuration {
            endpoint: "http://storage.example".into(),
            ..original
        };
        assert!(matches!(
            Storage::from_configuration(invalid),
            Err(AppError::Invalid(_))
        ));
    }
}
