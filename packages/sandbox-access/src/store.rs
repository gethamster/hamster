//! Atomic tenant bindings with a separately protected credential store.
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};
use subtle::ConstantTimeEq;
use tokio::sync::Mutex;

/// Non-secret immutable placement and credential fingerprint.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub tenant_id: String,
    pub workspace_id: String,
    pub team_namespace: String,
    pub sandbox_namespace: String,
    pub tenant_principal: String,
    pub token_sha256: String,
    #[serde(default)]
    pub foundry_ca_pem: Option<String>,
}
impl Binding {
    /// Derive placement from a validated tenant ID.
    pub fn for_tenant(tenant: &str, token: &str) -> anyhow::Result<Self> {
        Self::for_profile(tenant, token, crate::config::DeploymentProfile::Hosted)
    }
    pub(crate) fn for_profile(
        tenant: &str,
        token: &str,
        profile: crate::config::DeploymentProfile,
    ) -> anyhow::Result<Self> {
        let name = profile.tenant_name(tenant)?;
        Ok(Self {
            tenant_id: tenant.to_owned(),
            workspace_id: tenant.to_owned(),
            team_namespace: format!("team-{name}"),
            sandbox_namespace: format!("sandbox-{name}"),
            tenant_principal: format!("tenant:{tenant}"),
            token_sha256: hex::encode(Sha256::digest(token.as_bytes())),
            foundry_ca_pem: None,
        })
    }
}

/// Private durable store. Mutation serialization spans gateway enrollment as well.
#[derive(Clone)]
pub struct Store {
    root: Arc<PathBuf>,
    profile: crate::config::DeploymentProfile,
    pub mutation: Arc<Mutex<()>>,
}
impl Store {
    /// Open a dedicated private volume and reject unsafe existing permissions.
    pub fn open(root: &Path) -> anyhow::Result<Self> {
        Self::open_for_profile(root, crate::config::DeploymentProfile::Hosted)
    }
    /// Open state under an explicit operator-selected tenant boundary.
    pub fn open_for_profile(
        root: &Path,
        profile: crate::config::DeploymentProfile,
    ) -> anyhow::Result<Self> {
        fs::create_dir_all(root)?;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
        let credentials = root.join("credentials");
        fs::create_dir_all(&credentials)?;
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o700))?;
        fs::create_dir_all(root.join("deleted"))?;
        let store = Self {
            root: Arc::new(root.to_owned()),
            profile,
            mutation: Arc::new(Mutex::new(())),
        };
        for binding in store.bindings()?.values() {
            store.validate_binding(binding)?;
            let token = store.credential(&binding.tenant_id)?;
            ensure!(
                hex::encode(Sha256::digest(token.as_bytes())) == binding.token_sha256,
                "credential and binding disagree"
            );
        }
        Ok(store)
    }
    fn validate_binding(&self, binding: &Binding) -> anyhow::Result<()> {
        let expected = Binding::for_profile(&binding.tenant_id, "", self.profile)?;
        ensure!(
            binding.workspace_id == expected.workspace_id
                && binding.team_namespace == expected.team_namespace
                && binding.sandbox_namespace == expected.sandbox_namespace
                && binding.tenant_principal == expected.tenant_principal,
            "invalid tenant placement"
        );
        Ok(())
    }
    fn bindings(&self) -> anyhow::Result<BTreeMap<String, Binding>> {
        match fs::read(self.root.join("bindings.json")) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e.into()),
        }
    }
    /// Resolve a tenant without changing registration.
    pub fn binding(&self, tenant: &str) -> anyhow::Result<Option<Binding>> {
        if self.deleted(tenant) {
            return Ok(None);
        }
        Ok(self.bindings()?.remove(tenant))
    }
    pub(crate) fn credential_path(&self, tenant: &str) -> PathBuf {
        self.root.join("credentials").join(format!(
            "{}.token",
            hex::encode(Sha256::digest(tenant.as_bytes()))
        ))
    }
    /// Read a private credential; never include the returned value in diagnostics.
    pub fn credential(&self, tenant: &str) -> anyhow::Result<String> {
        let path = self.credential_path(tenant);
        let metadata = fs::symlink_metadata(&path)?;
        ensure!(
            metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
            "unsafe credential permissions"
        );
        let value = fs::read_to_string(path)?;
        ensure!(
            value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid stored credential"
        );
        Ok(value)
    }
    /// Prepare a stable credential before any upstream side effect; retries reuse it.
    pub fn prepare(&self, tenant: &str) -> anyhow::Result<Binding> {
        self.profile.tenant_name(tenant)?;
        ensure!(!self.deleted(tenant), "deleted tenant cannot be reenrolled");
        let records = self.bindings()?;
        let placement = Binding::for_profile(tenant, "", self.profile)?;
        ensure!(
            records.values().all(|record| record.tenant_id == tenant
                || record.team_namespace != placement.team_namespace),
            "tenant namespace collision"
        );
        ensure!(
            records.contains_key(tenant) || records.len() < 1000,
            "tenant capacity reached"
        );
        if let Some(binding) = records.get(tenant) {
            self.credential(tenant)?;
            return Ok(binding.clone());
        }
        let token = match self.credential(tenant) {
            Ok(token) => token,
            Err(error) if !self.credential_path(tenant).exists() => {
                let _ = error;
                let token = hex::encode(rand::random::<[u8; 32]>());
                atomic_write(&self.credential_path(tenant), token.as_bytes())?;
                token
            }
            Err(error) => return Err(error),
        };
        Binding::for_profile(tenant, &token, self.profile)
    }
    /// Publish a verified binding after the gateway acknowledges workspace membership.
    pub fn publish(&self, binding: Binding) -> anyhow::Result<()> {
        self.validate_binding(&binding)?;
        let mut records = self.bindings()?;
        if let Some(existing) = records.get(&binding.tenant_id) {
            ensure!(existing == &binding, "conflicting binding");
            return Ok(());
        }
        ensure!(records.len() < 1000, "tenant capacity reached");
        records.insert(binding.tenant_id.clone(), binding);
        atomic_write(
            &self.root.join("bindings.json"),
            &serde_json::to_vec(&records)?,
        )
    }
    /// Match a bearer credential to exactly one enrolled tenant in constant time.
    pub fn authenticate(&self, token: &str) -> anyhow::Result<Option<Binding>> {
        if token.len() != 64 {
            return Ok(None);
        }
        let hash = hex::encode(Sha256::digest(token.as_bytes()));
        Ok(self.bindings()?.into_values().find(|b| {
            !self.deleted(&b.tenant_id)
                && bool::from(b.token_sha256.as_bytes().ct_eq(hash.as_bytes()))
        }))
    }
    /// Remove registration only after the gateway confirms deletion.
    pub fn remove(&self, tenant: &str) -> anyhow::Result<()> {
        atomic_write(
            &self
                .root
                .join("deleted")
                .join(hex::encode(Sha256::digest(tenant.as_bytes()))),
            b"deleted",
        )?;
        let mut records = self.bindings()?;
        records.remove(tenant);
        atomic_write(
            &self.root.join("bindings.json"),
            &serde_json::to_vec(&records)?,
        )?;
        match fs::remove_file(self.credential_path(tenant)) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        };
        fs::File::open(self.root.join("credentials"))?.sync_all()?;
        Ok(())
    }
    fn deleted(&self, tenant: &str) -> bool {
        self.root
            .join("deleted")
            .join(hex::encode(Sha256::digest(tenant.as_bytes())))
            .exists()
    }
}
fn atomic_write(path: &Path, data: &[u8]) -> anyhow::Result<()> {
    let parent = path.parent().context("missing parent")?;
    let temporary = parent.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        fs::File::open(parent)?.sync_all()
    })(); // sync rename before acknowledgement
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(Into::into)
}
