//! What a restore from another store leaves behind, for tests: the old references in the
//! database and in the lists, and the copies with the metadata the importer writes.
use super::*;
use object_store::{Attribute, Attributes, PutOptions, aws::Checksum};
use sqlx::PgPool;

/// The store every test workspace came from.
pub(crate) const OLD: &str = "https://storage.googleapis.com/workspace-before-restore";

impl ObjectRef {
    pub(crate) fn json(&self) -> Value {
        serde_json::to_value(self).expect("a reference is JSON")
    }

    /// The same file under another version number.
    pub(crate) fn at(&self, version: &str) -> Self {
        Self {
            version: version.into(),
            ..self.clone()
        }
    }
}

impl Storage {
    /// The configured store under the name the workspace knew it by before the restore.
    pub(crate) fn before_restore() -> AppResult<Self> {
        Ok(Self {
            identity: OLD.into(),
            ..Self::configured()?
        })
    }

    /// A Studio started after the restore, with or without the manager's mark.
    pub(crate) fn after_restore(marked: bool) -> AppResult<Self> {
        Configuration {
            restored_from: marked.then(|| OLD.to_owned()),
            ..(*Self::configured()?.configuration).clone()
        }
        .build()
    }

    /// Writes one copy of an old file the way the importer does.
    pub(crate) async fn write_copy(
        &self,
        reference: &ObjectRef,
        bytes: Vec<u8>,
    ) -> anyhow::Result<()> {
        let c = &self.configuration;
        let store = AmazonS3Builder::new()
            .with_endpoint(&c.endpoint)
            .with_bucket_name(&c.bucket)
            .with_region(&c.region)
            .with_access_key_id(&c.access_key)
            .with_secret_access_key(&c.secret_key)
            .with_allow_http(true)
            .with_checksum_algorithm(Checksum::SHA256)
            .build()?;
        let attributes: Attributes = [
            (Attribute::Metadata("recovery".into()), "d".repeat(64)),
            (
                Attribute::Metadata("generation".into()),
                reference.version.clone(),
            ),
        ]
        .into_iter()
        .collect();
        store
            .put_opts(
                &Path::from(reference.key.as_str()),
                bytes.into(),
                PutOptions {
                    attributes,
                    ..PutOptions::default()
                },
            )
            .await?;
        Ok(())
    }

    /// The restore of every file the workspace names: a copy of each, and the old one gone.
    pub(crate) async fn restore(&self, pool: &PgPool) -> anyhow::Result<usize> {
        let files = check::every_reference(pool, self).await?;
        for file in &files {
            self.write_copy(file, self.read(file).await?).await?;
            self.purge(file).await?;
        }
        Ok(files.len())
    }
}
