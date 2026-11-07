//! S3 versions are opaque. No caller-supplied key or version crosses this boundary.
use super::*;
use object_store::{GetOptions, ObjectStore, aws::AmazonS3Builder, path::Path};
use std::sync::Arc;

#[derive(Clone)]
pub struct Storage {
    store: Arc<dyn ObjectStore>,
    identity: String,
}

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
        let endpoint = env("SYSTEM_KNOWLEDGE_S3_ENDPOINT")?;
        let bucket = env("SYSTEM_KNOWLEDGE_S3_BUCKET")?;
        let url = url::Url::parse(&endpoint)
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
            .with_endpoint(&endpoint)
            .with_bucket_name(&bucket)
            .with_region(
                std::env::var("SYSTEM_KNOWLEDGE_S3_REGION").unwrap_or_else(|_| "us-east-1".into()),
            )
            .with_access_key_id(env("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY")?)
            .with_secret_access_key(env("SYSTEM_KNOWLEDGE_S3_SECRET_KEY")?)
            .with_allow_http(local)
            .with_virtual_hosted_style_request(false)
            .build()
            .map_err(|_| {
                AppError::Unavailable("Knowledge object storage configuration failed.".into())
            })?;
        Ok(Self {
            store: Arc::new(store),
            identity: format!("{}/{bucket}", endpoint.trim_end_matches('/')),
        })
    }
    pub async fn put(&self, key: &str, bytes: Vec<u8>) -> AppResult<ObjectRef> {
        let sha256 = digest(&bytes);
        let result = self
            .store
            .put(&Path::from(key), bytes.into())
            .await
            .map_err(|_| {
                AppError::Unavailable("Knowledge upload failed; retry the same operation.".into())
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
            .map_err(|_| AppError::Unavailable("Object deletion failed.".into()))
    }
    pub async fn read(&self, reference: &ObjectRef) -> AppResult<Vec<u8>> {
        if reference.store != self.identity {
            return Err(AppError::Unavailable(
                "Published storage identity differs from configured store.".into(),
            ));
        }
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
        let bytes = result
            .bytes()
            .await
            .map_err(|_| AppError::Unavailable("Knowledge read failed.".into()))?;
        if digest(&bytes) != reference.sha256 {
            return Err(AppError::Unavailable(
                "Knowledge content digest mismatch.".into(),
            ));
        }
        Ok(bytes.to_vec())
    }
}
