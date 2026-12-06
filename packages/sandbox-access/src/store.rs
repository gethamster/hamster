//! Atomic tenant placement and canonical principal registration.
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Mutex;

/// Non-secret immutable placement and registered subjects.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub tenant_id: String,
    pub workspace_id: String,
    pub team_namespace: String,
    pub sandbox_namespace: String,
    pub tenant_principal: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_principal: Option<String>,
    #[serde(default)]
    pub policy_principal: String,
    #[serde(default)]
    pub studio_ca_pem: Option<String>,
}
impl Binding {
    /// Derive placement from a validated tenant ID.
    pub fn for_tenant(tenant: &str) -> anyhow::Result<Self> {
        Self::for_profile(tenant, crate::config::DeploymentProfile::Hosted)
    }
    pub(crate) fn for_profile(
        tenant: &str,
        profile: crate::config::DeploymentProfile,
    ) -> anyhow::Result<Self> {
        let name = profile.tenant_name(tenant)?;
        Ok(Self {
            tenant_id: tenant.to_owned(),
            workspace_id: tenant.to_owned(),
            team_namespace: format!("team-{name}"),
            sandbox_namespace: format!("sandbox-{name}"),
            tenant_principal: format!("tenant:{tenant}"),
            owner_principal: None,
            policy_principal: String::new(),
            studio_ca_pem: None,
        })
    }
}

/// Operator-registered issuer trust and the runtime principal assigned to a tenant.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    pub principal: system_identity::Principal,
    pub audience: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_subject: Option<String>,
    /// Tenant Studio, which may only write its members' brokered provider credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer_ca_pem: Option<String>,
}

/// The registered role of a verified tenant principal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    /// Tenant runtime: per-session tool sandboxes created from the workload template.
    Runtime,
    /// System lifecycle owner: operator-pinned thread and team placements.
    Owner,
    /// Tenant Studio: brokered member provider credentials only.
    Studio,
}
impl Registration {
    pub fn owner(&self) -> Result<Option<system_identity::Principal>, system_identity::Error> {
        self.owner_subject
            .as_ref()
            .map(|subject| system_identity::Principal::new(self.principal.issuer(), subject))
            .transpose()
    }
    pub fn studio(&self) -> Result<Option<system_identity::Principal>, system_identity::Error> {
        self.studio_subject
            .as_ref()
            .map(|subject| system_identity::Principal::new(self.principal.issuer(), subject))
            .transpose()
    }
    fn subjects(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.principal.subject())
            .chain(self.owner_subject.as_deref())
            .chain(self.studio_subject.as_deref())
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            !self.audience.is_empty() && self.audience.len() <= 2048,
            "invalid audience"
        );
        let subjects: std::collections::BTreeSet<_> = self.subjects().collect();
        ensure!(
            subjects.len()
                == 1 + usize::from(self.owner_subject.is_some())
                    + usize::from(self.studio_subject.is_some()),
            "runtime, owner and Studio principals must differ"
        );
        self.owner()?;
        self.studio()?;
        if let Some(ca) = &self.issuer_ca_pem {
            ensure!(
                ca.len() <= 65536 && !ca.contains("PRIVATE KEY"),
                "public issuer trust required"
            );
        }
        system_identity::Authority::new(
            self.principal.issuer(),
            self.issuer_ca_pem.as_deref().map(str::as_bytes),
        )?;
        Ok(())
    }
}

/// What sandbox access saw first-hand for one tenant's Studio.
pub use system_github_authority::{GitHubLink, GitHubTenant};

/// A member is linked, so the tenant's App did not change ([`Store::set_tenant_app`]).
pub struct StillLinked;

/// A tenant's own GitHub App, which serves only that tenant in place of the
/// platform App. Its private key and client secret live only here, so it has
/// no `Debug`.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TenantApp {
    pub app_id: u64,
    pub client_id: String,
    pub slug: String,
    pub client_secret: String,
    pub private_key_pem: String,
}
impl From<system_github_authority::wire::AppCredentials> for TenantApp {
    fn from(given: system_github_authority::wire::AppCredentials) -> Self {
        Self {
            app_id: given.app_id,
            client_id: given.client_id,
            slug: given.slug,
            client_secret: given.client_secret,
            private_key_pem: given.private_key,
        }
    }
}

/// A tenant's own owner placement images: its release track's delivery thread
/// images, set by the provisioner. Absent, the tenant uses the operator images.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OwnerImages {
    /// Image per owner template on the Docker (Kata) runtime.
    pub docker: BTreeMap<String, String>,
    /// Image per owner template on the normal runtime, when it is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standard: Option<BTreeMap<String, String>>,
}

/// A tenant's own standard-runtime owner policies: its release's policy per owner
/// template, set by the provisioner. Access accepts them for that tenant in
/// addition to the operator's; absent, only the operator's are accepted.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct OwnerPolicies {
    /// One or two policy documents (YAML) per owner template: the release's, and
    /// the one the owner runs until it rolls to it.
    pub standard: BTreeMap<String, Vec<String>>,
}

/// The lock that every change of the durable store holds.
///
/// Inside one process it is a mutex. Across processes it is an exclusive lock on
/// the file `mutation.lock` in the state directory. So a new instance of this
/// service can start and serve beside the instance it replaces: each change is
/// still made by one of them at a time, and each reads the files again under the
/// lock. Reads take no lock, because every file is published by a rename.
pub struct Mutation {
    local: Mutex<()>,
    path: PathBuf,
}

/// Proof that the caller holds the store's mutation lock, in this process and
/// against any other instance on the same state directory.
pub struct MutationGuard<'a> {
    // Released first: another instance may go on as soon as the files are settled.
    _file: fs::File,
    _local: tokio::sync::MutexGuard<'a, ()>,
}

impl Mutation {
    fn new(root: &Path) -> Self {
        Self {
            local: Mutex::new(()),
            path: root.join("mutation.lock"),
        }
    }

    /// Wait for the lock. The wait for another instance is a timer, not a blocked
    /// thread, so a caller that goes away stops waiting. While the lock file cannot
    /// be opened or locked, the state directory itself is failing: no change is
    /// made, the failure is logged, and the caller goes on waiting.
    pub async fn lock(&self) -> MutationGuard<'_> {
        let local = self.local.lock().await;
        let mut failures = 0_u32;
        let file = loop {
            match self.attempt() {
                Ok(Some(file)) => break file,
                Ok(None) => tokio::time::sleep(Self::POLL).await,
                Err(error) => {
                    if failures.is_multiple_of(30) {
                        tracing::error!(%error, "the store's lock file is unavailable; changes of the store wait");
                    }
                    failures = failures.saturating_add(1);
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
            }
        };
        MutationGuard {
            _file: file,
            _local: local,
        }
    }

    const POLL: std::time::Duration = std::time::Duration::from_millis(20);

    /// The lock file with its exclusive lock, or `None` while another instance has it.
    fn attempt(&self) -> std::io::Result<Option<fs::File>> {
        let file = open_lock_file(&self.path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(file)),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(error)) => Err(error),
        }
    }
}

fn open_lock_file(path: &Path) -> std::io::Result<fs::File> {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
}

/// Open the lock file and wait for its exclusive lock. Closing the file, which
/// dropping it does, releases the lock, also when the process dies.
fn exclusive(path: &Path) -> std::io::Result<fs::File> {
    let file = open_lock_file(path)?;
    file.lock()?;
    Ok(file)
}

/// Private durable store. Mutation serialization spans gateway enrollment as well.
#[derive(Clone)]
pub struct Store {
    root: Arc<PathBuf>,
    profile: crate::config::DeploymentProfile,
    instance_id: Option<String>,
    pub mutation: Arc<Mutation>,
    /// Tenants whose stored owner policies are refused and were reported since they last loaded.
    refused_owner_policies: Arc<std::sync::Mutex<BTreeSet<String>>>,
}
impl Store {
    fn route_path(&self, tenant: &str, sandbox: &str) -> anyhow::Result<PathBuf> {
        self.validate_tenant(tenant)?;
        ensure!(
            !sandbox.is_empty() && sandbox.len() <= 128,
            "invalid sandbox reference"
        );
        let key = serde_json::to_vec(&(tenant, sandbox))?;
        Ok(self
            .root
            .join("routes")
            .join(hex::encode(Sha256::digest(key))))
    }

    pub(crate) fn route(
        &self,
        tenant: &str,
        sandbox: &str,
    ) -> anyhow::Result<Option<crate::runtime::Route>> {
        match fs::read(self.route_path(tenant, sandbox)?) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Forget the create intent of a sandbox its gateway confirmed absent, so a new
    /// create may pin its own. The caller holds the sandbox write fence.
    pub(crate) fn release_route(&self, tenant: &str, sandbox: &str) -> anyhow::Result<()> {
        match fs::remove_file(self.route_path(tenant, sandbox)?) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// The caller holds the sandbox write fence through the upstream request.
    pub(crate) fn pin_route(
        &self,
        tenant: &str,
        sandbox: &str,
        route: &crate::runtime::Route,
    ) -> anyhow::Result<()> {
        if let Some(existing) = self.route(tenant, sandbox)? {
            ensure!(existing == *route, "sandbox create intent changed");
            return Ok(());
        }
        let path = self.route_path(tenant, sandbox)?;
        fs::create_dir_all(path.parent().context("route directory")?)?;
        atomic_write(&path, &serde_json::to_vec(route)?)
    }

    fn validate_tenant(&self, tenant: &str) -> anyhow::Result<()> {
        self.profile.tenant_name(tenant)?;
        ensure!(
            self.instance_id
                .as_deref()
                .is_none_or(|instance| instance == tenant),
            "tenant differs from the configured standalone instance"
        );
        Ok(())
    }
    /// Register the exact issuer/subject authorized to operate this tenant workspace.
    /// The runtime principal, audience and issuer trust cannot be reassigned by
    /// retrying enrollment; the same authenticated enrollment may add or replace
    /// the tenant's owner and Studio subjects under that unchanged issuer.
    pub fn register_identity(
        &self,
        tenant: &str,
        registration: &Registration,
    ) -> anyhow::Result<()> {
        self.validate_tenant(tenant)?;
        registration.validate()?;
        let mut principals = self.principals()?;
        if let Some(existing) = principals.remove(tenant) {
            if &existing == registration {
                return Ok(());
            }
            ensure!(
                existing.principal == registration.principal
                    && existing.audience == registration.audience
                    && existing.issuer_ca_pem == registration.issuer_ca_pem,
                "tenant identity changed"
            );
        }
        ensure!(
            principals
                .values()
                .all(|existing| existing.principal != registration.principal),
            "principal already belongs to another tenant"
        );
        ensure!(
            principals
                .iter()
                .filter(|(tenant, _)| !self.deleted(tenant))
                .all(|(_, existing)| {
                    existing.principal.issuer() != registration.principal.issuer()
                        || existing.audience == registration.audience
                }),
            "issuer audience changed"
        );
        for existing in principals.values() {
            if existing.principal.issuer() == registration.principal.issuer() {
                let subjects: Vec<_> = registration.subjects().collect();
                ensure!(
                    existing
                        .subjects()
                        .all(|subject| !subjects.contains(&subject)),
                    "service principal already belongs to another tenant"
                );
            }
        }
        principals.insert(tenant.to_owned(), registration.clone());
        atomic_write(
            &self.root.join("principals.json"),
            &serde_json::to_vec(&principals)?,
        )
    }

    /// The host of this tenant's registered issuer, when it is an exact HTTPS origin
    /// that no other operable tenant and not `platform_issuer` uses: the tenant's own
    /// Studio host. A tenant is operable while it is not deleted and holds a binding
    /// for that registration, since only then can its principals act here
    /// ([`Store::caller`]). A replaced instance's tombstoned or never-bound
    /// registration under the same issuer therefore takes nothing from the live one,
    /// and two operable tenants under one issuer both get nothing.
    pub(crate) fn own_issuer_host(
        &self,
        tenant: &str,
        platform_issuer: &str,
    ) -> anyhow::Result<Option<String>> {
        self.validate_tenant(tenant)?;
        let principals = self.principals()?;
        let Some(own) = principals.get(tenant) else {
            return Ok(None);
        };
        let issuer = own.principal.issuer();
        let mut shared = issuer == platform_issuer;
        for (other, registration) in &principals {
            if shared {
                break;
            }
            shared = other != tenant
                && registration.principal.issuer() == issuer
                && self.binding(other)?.is_some_and(|binding| {
                    binding.tenant_principal == registration.principal.gateway_subject()
                });
        }
        Ok((!shared)
            .then(|| crate::own_origin::issuer_host(issuer))
            .flatten())
    }

    pub(crate) fn principals(&self) -> anyhow::Result<BTreeMap<String, Registration>> {
        match fs::read(self.root.join("principals.json")) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn registration(&self, tenant: &str) -> anyhow::Result<Option<Registration>> {
        self.validate_tenant(tenant)?;
        Ok(self.principals()?.remove(tenant))
    }

    pub fn registration_for(
        &self,
        principal: &system_identity::Principal,
    ) -> anyhow::Result<Option<(Registration, Binding)>> {
        let Some((binding, _)) = self.caller(principal)? else {
            return Ok(None);
        };
        Ok(self
            .registration(&binding.tenant_id)?
            .map(|registration| (registration, binding)))
    }

    /// Resolve a verified principal to its live tenant and registered role.
    pub fn caller(
        &self,
        principal: &system_identity::Principal,
    ) -> anyhow::Result<Option<(Binding, Caller)>> {
        for (tenant, registration) in self.principals()? {
            let role = if registration.principal == *principal {
                Caller::Runtime
            } else if registration.owner()?.as_ref() == Some(principal) {
                Caller::Owner
            } else if registration.studio()?.as_ref() == Some(principal) {
                Caller::Studio
            } else {
                continue;
            };
            let binding = self.binding(&tenant)?.filter(|binding| {
                binding.tenant_principal == registration.principal.gateway_subject()
                    && (role != Caller::Owner
                        || binding.owner_principal.as_deref()
                            == Some(principal.gateway_subject().as_str()))
            });
            return Ok(binding.map(|binding| (binding, role)));
        }
        Ok(None)
    }

    /// Resolve a verified principal; an old tenant credential grants no identity here.
    pub fn for_principal(
        &self,
        principal: &system_identity::Principal,
    ) -> anyhow::Result<Option<Binding>> {
        let tenant = self
            .principals()?
            .into_iter()
            .find_map(|(tenant, stored)| (stored.principal == *principal).then_some(tenant));
        tenant
            .map(|tenant| self.binding(&tenant))
            .transpose()
            .map(|binding| {
                binding
                    .flatten()
                    .filter(|binding| binding.tenant_principal == principal.gateway_subject())
            })
    }

    /// Open a dedicated private volume and reject unsafe existing permissions.
    pub fn open(root: &Path) -> anyhow::Result<Self> {
        Self::open_for_profile(root, crate::config::DeploymentProfile::Hosted, None)
    }
    /// Open state under an explicit operator-selected tenant boundary.
    pub fn open_for_profile(
        root: &Path,
        profile: crate::config::DeploymentProfile,
        instance_id: Option<&str>,
    ) -> anyhow::Result<Self> {
        ensure!(
            profile.single_instance() == instance_id.is_some(),
            "standalone state requires its configured instance_id"
        );
        if let Some(instance) = instance_id {
            profile.tenant_name(instance)?;
        }
        fs::create_dir_all(root)?;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))?;
        fs::create_dir_all(root.join("deleted"))?;
        let store = Self {
            root: Arc::new(root.to_owned()),
            profile,
            instance_id: instance_id.map(str::to_owned),
            mutation: Arc::new(Mutation::new(root)),
            refused_owner_policies: Default::default(),
        };
        // Another instance may serve from this directory while this one starts; the
        // rewrite below is a change of the store like any other.
        let _held =
            exclusive(&store.mutation.path).context("lock the state directory (mutation.lock)")?;
        for binding in store.bindings()?.values() {
            store.validate_binding(binding)?;
        }
        for tenant in store.principals()?.keys() {
            store.validate_tenant(tenant)?;
        }
        let path = store.root.join("bindings.json");
        if let Ok(bytes) = fs::read(&path) {
            let current: serde_json::Value = serde_json::from_slice(&bytes)?;
            let canonical = serde_json::to_value(store.bindings()?)?;
            if current != canonical {
                atomic_write(&path, &serde_json::to_vec(&canonical)?)?;
            }
        }
        Ok(store)
    }
    fn validate_binding(&self, binding: &Binding) -> anyhow::Result<()> {
        self.validate_tenant(&binding.tenant_id)?;
        let expected = Binding::for_profile(&binding.tenant_id, self.profile)?;
        ensure!(
            binding.workspace_id == expected.workspace_id
                && binding.team_namespace == expected.team_namespace
                && binding.sandbox_namespace == expected.sandbox_namespace
                && !binding.tenant_principal.is_empty(),
            "invalid tenant placement"
        );
        Ok(())
    }
    fn bindings(&self) -> anyhow::Result<BTreeMap<String, Binding>> {
        match fs::read(self.root.join("bindings.json")) {
            Ok(bytes) => {
                // One-way migration: retired bearer fingerprints never confer authority.
                let mut records: serde_json::Value = serde_json::from_slice(&bytes)?;
                for binding in records
                    .as_object_mut()
                    .context("invalid bindings")?
                    .values_mut()
                {
                    let fields = binding.as_object_mut().context("invalid binding")?;
                    fields.remove("token_sha256");
                    let retired: Vec<_> = fields
                        .keys()
                        .filter(|name| {
                            name.ends_with("_ca_pem") && name.as_str() != "studio_ca_pem"
                        })
                        .cloned()
                        .collect();
                    ensure!(
                        retired.len() <= 1
                            && (retired.is_empty() || !fields.contains_key("studio_ca_pem")),
                        "ambiguous authority trust in stored binding"
                    );
                    if let Some(name) = retired.first() {
                        let value = fields.remove(name).context("missing authority trust")?;
                        fields.insert("studio_ca_pem".into(), value);
                    }
                }
                Ok(serde_json::from_value(records)?)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e.into()),
        }
    }
    /// Resolve a tenant without changing registration.
    pub fn binding(&self, tenant: &str) -> anyhow::Result<Option<Binding>> {
        self.validate_tenant(tenant)?;
        if self.deleted(tenant) {
            return Ok(None);
        }
        Ok(self.bindings()?.remove(tenant))
    }
    /// Prepare stable placement before any upstream side effect; retries reuse it.
    pub fn prepare(&self, tenant: &str) -> anyhow::Result<Binding> {
        self.validate_tenant(tenant)?;
        ensure!(!self.deleted(tenant), "deleted tenant cannot be reenrolled");
        let records = self.bindings()?;
        let placement = Binding::for_profile(tenant, self.profile)?;
        ensure!(
            records.values().all(|record| record.tenant_id == tenant
                || record.team_namespace != placement.team_namespace),
            "tenant namespace collision"
        );
        ensure!(
            records.contains_key(tenant) || records.len() < 1000 || self.live(&records) < 1000,
            "tenant capacity reached"
        );
        if let Some(binding) = records.get(tenant) {
            return Ok(binding.clone());
        }
        Ok(placement)
    }
    /// Publish a verified binding after the gateway acknowledges workspace membership.
    pub fn publish(&self, binding: Binding) -> anyhow::Result<()> {
        self.validate_binding(&binding)?;
        let mut records = self.bindings()?;
        if let Some(existing) = records.get(&binding.tenant_id) {
            if existing == &binding {
                return Ok(());
            }
            // Re-enrollment may add or replace only the lifecycle owner.
            let reowned = Binding {
                owner_principal: binding.owner_principal.clone(),
                ..existing.clone()
            };
            ensure!(
                reowned == binding
                    || (existing.tenant_principal == format!("tenant:{}", existing.tenant_id)
                        && existing.policy_principal.is_empty()
                        && existing.workspace_id == binding.workspace_id
                        && existing.team_namespace == binding.team_namespace
                        && existing.sandbox_namespace == binding.sandbox_namespace
                        && existing.studio_ca_pem == binding.studio_ca_pem),
                "conflicting binding"
            );
        }
        ensure!(
            records.len() < 1000 || self.live(&records) < 1000,
            "tenant capacity reached"
        );
        records.insert(binding.tenant_id.clone(), binding);
        atomic_write(
            &self.root.join("bindings.json"),
            &serde_json::to_vec(&records)?,
        )
    }
    /// Replace only Studio trust after the caller holds the shared mutation lock.
    pub(crate) fn replace_studio_trust(
        &self,
        tenant: &str,
        expected_sha256: &str,
        pem: String,
    ) -> anyhow::Result<Option<Binding>> {
        let mut records = self.bindings()?;
        let existing = records.get(tenant).context("tenant is not enrolled")?;
        let current = existing
            .studio_ca_pem
            .as_deref()
            .context("Studio trust is not enrolled")?;
        if current == pem {
            return Ok(Some(existing.clone()));
        }
        if crate::studio_trust::fingerprint(current) != expected_sha256 {
            return Ok(None);
        }
        let replacement = Binding {
            studio_ca_pem: Some(pem),
            ..existing.clone()
        };
        self.validate_binding(&replacement)?;
        records.insert(tenant.to_owned(), replacement.clone());
        atomic_write(
            &self.root.join("bindings.json"),
            &serde_json::to_vec(&records)?,
        )?;
        Ok(Some(replacement))
    }
    /// Persist the admission gate independently of workspace enrollment.
    pub fn set_compute_suspended(&self, tenant: &str, suspended: bool) -> anyhow::Result<()> {
        ensure!(self.binding(tenant)?.is_some(), "workspace is not enrolled");
        atomic_write(
            &self.root.join(format!(
                "compute-{}.json",
                hex::encode(Sha256::digest(tenant.as_bytes()))
            )),
            &serde_json::to_vec(&suspended)?,
        )
    }
    /// Missing gates are allowed; corrupt gates fail closed at callers.
    pub fn compute_suspended(&self, tenant: &str) -> anyhow::Result<bool> {
        let path = self.root.join(format!(
            "compute-{}.json",
            hex::encode(Sha256::digest(tenant.as_bytes()))
        ));
        match fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
    fn owner_images_path(&self, tenant: &str) -> anyhow::Result<PathBuf> {
        self.validate_tenant(tenant)?;
        Ok(self.root.join(format!(
            "owner-images-{}.json",
            hex::encode(Sha256::digest(tenant.as_bytes()))
        )))
    }
    /// The tenant's own owner images; None means the operator images apply.
    pub fn owner_images(&self, tenant: &str) -> anyhow::Result<Option<OwnerImages>> {
        match fs::read(self.owner_images_path(tenant)?) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
    /// Persist an enrolled tenant's owner images. The caller validated them against
    /// the operator ceiling and holds the mutation lock.
    pub fn set_owner_images(&self, tenant: &str, images: &OwnerImages) -> anyhow::Result<()> {
        ensure!(self.binding(tenant)?.is_some(), "workspace is not enrolled");
        atomic_write(
            &self.owner_images_path(tenant)?,
            &serde_json::to_vec(images)?,
        )
    }
    fn owner_policies_path(&self, tenant: &str) -> anyhow::Result<PathBuf> {
        self.validate_tenant(tenant)?;
        Ok(self.root.join(format!(
            "owner-policies-{}.json",
            hex::encode(Sha256::digest(tenant.as_bytes()))
        )))
    }
    /// The tenant's own owner policies; None means only the operator's apply.
    pub fn owner_policies(&self, tenant: &str) -> anyhow::Result<Option<OwnerPolicies>> {
        match fs::read(self.owner_policies_path(tenant)?) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
    /// Persist an enrolled tenant's owner policies. The caller validated them and
    /// holds the mutation lock.
    pub fn set_owner_policies(&self, tenant: &str, policies: &OwnerPolicies) -> anyhow::Result<()> {
        ensure!(self.binding(tenant)?.is_some(), "workspace is not enrolled");
        atomic_write(
            &self.owner_policies_path(tenant)?,
            &serde_json::to_vec(policies)?,
        )
    }
    /// Whether this is the first refusal of the tenant's stored owner policies since they
    /// last loaded, so it is reported once.
    pub(crate) fn first_owner_policies_refusal(&self, tenant: &str) -> bool {
        self.refused_owner_policies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(tenant.to_owned())
    }
    /// The tenant's stored owner policies loaded, so their next refusal is reported again.
    pub(crate) fn clear_owner_policies_refusal(&self, tenant: &str) {
        self.refused_owner_policies
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(tenant);
    }
    fn github_path(&self, tenant: &str) -> anyhow::Result<PathBuf> {
        self.validate_tenant(tenant)?;
        Ok(self.root.join(format!(
            "github-{}.json",
            hex::encode(Sha256::digest(tenant.as_bytes()))
        )))
    }
    /// The tenant's GitHub record; empty until its Studio links an account.
    pub fn github_tenant(&self, tenant: &str) -> anyhow::Result<GitHubTenant> {
        match fs::read(self.github_path(tenant)?) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
            Err(error) => Err(error.into()),
        }
    }
    /// Change the tenant's GitHub record, re-read under the mutation lock that
    /// tenant removal also holds, so a change cannot outlive a purge.
    pub async fn update_github_tenant<T>(
        &self,
        tenant: &str,
        change: impl FnOnce(&mut GitHubTenant) -> T,
    ) -> anyhow::Result<T> {
        let _held = self.mutation.lock().await;
        self.update_github_tenant_locked(tenant, change)
    }
    /// [`Self::update_github_tenant`] for a caller that holds the mutation lock.
    pub fn update_github_tenant_locked<T>(
        &self,
        tenant: &str,
        change: impl FnOnce(&mut GitHubTenant) -> T,
    ) -> anyhow::Result<T> {
        ensure!(self.binding(tenant)?.is_some(), "workspace is not enrolled");
        let mut record = self.github_tenant(tenant)?;
        let result = change(&mut record);
        atomic_write(&self.github_path(tenant)?, &serde_json::to_vec(&record)?)?;
        Ok(result)
    }
    fn tenant_app_path(&self, tenant: &str) -> anyhow::Result<PathBuf> {
        self.validate_tenant(tenant)?;
        Ok(self.root.join(format!(
            "github-app-{}.json",
            hex::encode(Sha256::digest(tenant.as_bytes()))
        )))
    }
    /// The tenant's own GitHub App; none while it uses the platform App.
    pub fn tenant_app(&self, tenant: &str) -> anyhow::Result<Option<TenantApp>> {
        match fs::read(self.tenant_app_path(tenant)?) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
    /// Hold `app` as the tenant's own App, or none to return the tenant to the
    /// platform App. Links and reach are seen through one App, so the App
    /// changes only while the tenant's record holds no link: [`StillLinked`]
    /// says a member is linked and nothing changed. The same App again, with
    /// a new key or client secret, is always taken. Otherwise answers whether
    /// the App changed. Decided and written under the mutation lock, which a
    /// link is recorded under too, so neither can pass the other.
    pub async fn set_tenant_app(
        &self,
        tenant: &str,
        app: Option<&TenantApp>,
    ) -> anyhow::Result<Result<bool, StillLinked>> {
        let _held = self.mutation.lock().await;
        ensure!(self.binding(tenant)?.is_some(), "workspace is not enrolled");
        let changed = self.tenant_app(tenant)?.map(|held| held.app_id) != app.map(|app| app.app_id);
        if changed && !self.github_tenant(tenant)?.links.is_empty() {
            return Ok(Err(StillLinked));
        }
        let path = self.tenant_app_path(tenant)?;
        match app {
            Some(app) => atomic_write(&path, &serde_json::to_vec(app)?)?,
            None => remove_if_present(&path)?,
        }
        Ok(Ok(changed))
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
        self.purge_deleted(tenant)
    }
    /// Finish a removal whose bindings rewrite failed after the tombstone landed.
    pub fn purge_deleted(&self, tenant: &str) -> anyhow::Result<()> {
        self.validate_tenant(tenant)?;
        if !self.deleted(tenant) {
            return Ok(());
        }
        for path in [
            self.owner_images_path(tenant)?,
            self.owner_policies_path(tenant)?,
            self.github_path(tenant)?,
            self.tenant_app_path(tenant)?,
        ] {
            remove_if_present(&path)?;
        }
        let mut records = self.bindings()?;
        if records.remove(tenant).is_some() {
            atomic_write(
                &self.root.join("bindings.json"),
                &serde_json::to_vec(&records)?,
            )?;
        }
        Ok(())
    }
    fn live(&self, records: &BTreeMap<String, Binding>) -> usize {
        records
            .keys()
            .filter(|tenant| !self.deleted(tenant))
            .count()
    }
    fn deleted(&self, tenant: &str) -> bool {
        self.root
            .join("deleted")
            .join(hex::encode(Sha256::digest(tenant.as_bytes())))
            .exists()
    }
}
fn remove_if_present(path: &Path) -> anyhow::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Two instances of the service on one state directory, as during a release
    /// that starts the new instance beside the one it replaces.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_second_instance_waits_for_the_first_instances_change() {
        let directory = tempfile::tempdir().expect("state");
        let first = Store::open(directory.path()).expect("first instance");
        let second = Store::open(directory.path()).expect("second instance");
        let held = first.mutation.lock().await;
        let waiting = tokio::spawn(async move {
            let _held = second.mutation.lock().await;
            std::time::Instant::now()
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(
            !waiting.is_finished(),
            "the second instance must not change the store while the first one does"
        );
        let released = std::time::Instant::now();
        drop(held);
        let acquired = tokio::time::timeout(std::time::Duration::from_secs(5), waiting)
            .await
            .expect("the second instance goes on after the first one finished")
            .expect("task");
        assert!(acquired >= released);
        // The lock is a private file of the state directory.
        let mode = fs::metadata(directory.path().join("mutation.lock"))
            .expect("lock file")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// A starting instance rewrites `bindings.json` into its canonical form. It
    /// must not do that in the middle of another instance's change.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_instance_does_not_start_in_the_middle_of_another_instances_change() {
        let directory = tempfile::tempdir().expect("state");
        let first = Store::open(directory.path()).expect("first instance");
        let held = first.mutation.lock().await;
        let root = directory.path().to_owned();
        let starting = tokio::task::spawn_blocking(move || Store::open(&root).map(|_| ()));
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!starting.is_finished());
        drop(held);
        tokio::time::timeout(std::time::Duration::from_secs(5), starting)
            .await
            .expect("starts after the change")
            .expect("task")
            .expect("opened");
    }

    #[tokio::test]
    async fn one_instance_takes_the_lock_again_after_each_change() {
        let directory = tempfile::tempdir().expect("state");
        let store = Store::open(directory.path()).expect("store");
        for _ in 0..3 {
            let _held = store.mutation.lock().await;
        }
    }

    const ISSUER: &str = "https://issuer.example";

    fn registration(runtime: &str, owner: Option<&str>, studio: Option<&str>) -> Registration {
        Registration {
            principal: system_identity::Principal::new(ISSUER, runtime).expect("test principal"),
            audience: "openshell".into(),
            owner_subject: owner.map(Into::into),
            studio_subject: studio.map(Into::into),
            issuer_ca_pem: None,
        }
    }

    #[test]
    fn reenrollment_updates_role_subjects_but_never_the_runtime_identity() {
        let root = tempfile::tempdir().expect("private state");
        let store = Store::open(root.path()).expect("store");
        // A tenant enrolled before lifecycle owners and Studio had roles.
        store
            .register_identity("tenant-a", &registration("runtime-a", None, None))
            .expect("initial enrollment");
        store
            .register_identity(
                "tenant-b",
                &registration("runtime-b", Some("owner-b"), None),
            )
            .expect("other tenant");

        let added = registration("runtime-a", Some("owner-a"), Some("studio-a"));
        store
            .register_identity("tenant-a", &added)
            .expect("roles are added");
        let replaced = registration("runtime-a", Some("owner-a2"), Some("studio-a2"));
        store
            .register_identity("tenant-a", &replaced)
            .expect("roles are replaced");
        store
            .register_identity("tenant-a", &replaced)
            .expect("idempotent retry");
        let reopened = Store::open(root.path()).expect("reopened store");
        assert_eq!(
            reopened.registration("tenant-a").expect("read"),
            Some(replaced.clone()),
            "persisted durably"
        );

        let mut changed = vec![
            registration("runtime-other", Some("owner-a2"), Some("studio-a2")),
            Registration {
                audience: "other-audience".into(),
                ..replaced.clone()
            },
            // Another tenant's role subject under the same issuer.
            registration("runtime-a", Some("owner-b"), Some("studio-a2")),
        ];
        let mut other_issuer = replaced.clone();
        other_issuer.principal =
            system_identity::Principal::new("https://other.example", "runtime-a").expect("test");
        changed.push(other_issuer);
        for registration in changed {
            assert!(store.register_identity("tenant-a", &registration).is_err());
        }
        assert_eq!(
            store.registration("tenant-a").expect("read"),
            Some(replaced)
        );
    }

    #[test]
    fn a_tenant_owns_its_issuer_host_only_when_no_operable_tenant_or_the_platform_shares_it() {
        let root = tempfile::tempdir().expect("private state");
        let store = Store::open(root.path()).expect("store");
        let own = |issuer: &str, subject: &str| Registration {
            principal: system_identity::Principal::new(issuer, subject).expect("principal"),
            ..registration("unused", None, None)
        };
        let a = "https://team-a.tryhamster.dev";
        let platform = "https://platform.tryhamster.dev";
        let registration_a = own(a, "runtime-a");
        store
            .register_identity("tenant-a", &registration_a)
            .expect("tenant a");
        let binding_a = Binding {
            tenant_principal: registration_a.principal.gateway_subject(),
            ..store.prepare("tenant-a").expect("placement")
        };
        store.publish(binding_a).expect("binding a");
        assert_eq!(
            store
                .own_issuer_host("tenant-a", platform)
                .expect("read")
                .as_deref(),
            Some("team-a.tryhamster.dev")
        );
        assert_eq!(store.own_issuer_host("tenant-a", a).expect("read"), None);
        assert_eq!(
            store.own_issuer_host("tenant-c", platform).expect("read"),
            None
        );
        // A second registration under the same issuer that never got a binding (an
        // abandoned or replaced enrollment) cannot act, so it takes nothing.
        let registration_b = own(a, "runtime-b");
        store
            .register_identity("tenant-b", &registration_b)
            .expect("tenant b");
        assert_eq!(
            store
                .own_issuer_host("tenant-a", platform)
                .expect("read")
                .as_deref(),
            Some("team-a.tryhamster.dev")
        );
        // Once it is bound, both are operable under one issuer: neither owns the host.
        let binding_b = Binding {
            tenant_principal: registration_b.principal.gateway_subject(),
            ..store.prepare("tenant-b").expect("placement")
        };
        store.publish(binding_b).expect("binding b");
        assert_eq!(
            store.own_issuer_host("tenant-a", platform).expect("read"),
            None
        );
        assert_eq!(
            store.own_issuer_host("tenant-b", platform).expect("read"),
            None
        );
        // Once tenant b is deleted, tenant a owns its host again.
        store.remove("tenant-b").expect("removed");
        assert_eq!(
            store
                .own_issuer_host("tenant-a", platform)
                .expect("read")
                .as_deref(),
            Some("team-a.tryhamster.dev")
        );
    }

    #[test]
    fn a_deleted_tenant_releases_its_issuer_for_a_new_audience() {
        let root = tempfile::tempdir().expect("private state");
        let store = Store::open(root.path()).expect("store");
        let old = registration("runtime-a", Some("owner-a"), Some("studio-a"));
        store
            .register_identity("tenant-a", &old)
            .expect("old identity");
        let binding = Binding {
            tenant_principal: old.principal.gateway_subject(),
            ..store.prepare("tenant-a").expect("old placement")
        };
        store.publish(binding).expect("old binding");
        store.remove("tenant-a").expect("old tenant removed");
        let replacement = Registration {
            audience: "new-audience".into(),
            ..registration("runtime-b", Some("owner-b"), Some("studio-b"))
        };
        store
            .register_identity("tenant-b", &replacement)
            .expect("the released issuer accepts the new tenant's audience");
        let binding = Binding {
            tenant_principal: replacement.principal.gateway_subject(),
            ..store.prepare("tenant-b").expect("new placement")
        };
        store.publish(binding).expect("new binding");
        let reopened = Store::open(root.path()).expect("reopened store");
        assert_eq!(
            reopened.registration("tenant-a").expect("old record"),
            Some(old.clone())
        );
        assert!(
            reopened.prepare("tenant-a").is_err(),
            "the old tenant stays deleted"
        );
        for subject in old.subjects() {
            let principal =
                system_identity::Principal::new(ISSUER, subject).expect("old principal");
            assert!(reopened.caller(&principal).expect("old caller").is_none());
            assert!(
                reopened
                    .for_principal(&principal)
                    .expect("old runtime")
                    .is_none()
            );
        }
        assert!(
            reopened
                .caller(&replacement.principal)
                .expect("new caller")
                .is_some()
        );
    }

    #[test]
    fn issuer_reuse_preserves_live_audiences_and_historical_subject_uniqueness() {
        let root = tempfile::tempdir().expect("private state");
        let store = Store::open(root.path()).expect("store");
        let old = registration("runtime-a", Some("owner-a"), Some("studio-a"));
        store
            .register_identity("tenant-a", &old)
            .expect("old identity");
        let replacement = Registration {
            audience: "new-audience".into(),
            ..registration("runtime-b", Some("owner-b"), Some("studio-b"))
        };
        assert!(
            store.register_identity("tenant-b", &replacement).is_err(),
            "a live issuer keeps its audience"
        );
        store.remove("tenant-a").expect("old tenant removed");
        assert!(
            store.register_identity("tenant-b", &old).is_err(),
            "an old runtime principal cannot be reassigned"
        );
        let reused_owner = Registration {
            owner_subject: old.owner_subject.clone(),
            ..replacement.clone()
        };
        assert!(
            store.register_identity("tenant-b", &reused_owner).is_err(),
            "an old role subject cannot be reassigned"
        );
        assert!(
            store
                .registration("tenant-b")
                .expect("no partial registration")
                .is_none()
        );
    }

    #[test]
    fn republishing_a_binding_may_change_only_its_lifecycle_owner() {
        let root = tempfile::tempdir().expect("private state");
        let store = Store::open(root.path()).expect("store");
        let mut binding = store.prepare("tenant-a").expect("placement");
        binding.tenant_principal = "issuer|runtime-a".into();
        binding.policy_principal = "issuer|policy".into();
        store.publish(binding.clone()).expect("initial binding");
        let owned = Binding {
            owner_principal: Some("issuer|owner-a".into()),
            ..binding.clone()
        };
        store.publish(owned.clone()).expect("owner added");
        let reowned = Binding {
            owner_principal: Some("issuer|owner-b".into()),
            ..binding.clone()
        };
        store.publish(reowned.clone()).expect("owner replaced");
        assert!(
            store
                .publish(Binding {
                    tenant_principal: "issuer|runtime-b".into(),
                    ..reowned.clone()
                })
                .is_err()
        );
        assert_eq!(store.binding("tenant-a").expect("read"), Some(reowned));
    }
}
