//! Validated operator configuration; callers cannot select upstream destinations.
use anyhow::{Context, ensure};
use serde::Deserialize;
use std::{collections::BTreeSet, path::PathBuf};
use url::Url;

/// Operator-selected trust and tenant boundary; never derived from request data.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum DeploymentProfile {
    /// Existing multi-tenant hosted deployment.
    #[default]
    Hosted,
    /// One operator-named instance with fixed loopback TLS authorities.
    Standalone,
    /// One developer instance (`cargo dev`) whose services all listen on loopback.
    /// Authentication is unchanged; only loopback transports may omit TLS.
    Local,
}
impl DeploymentProfile {
    /// Validate an ID within the operator-selected deployment boundary.
    pub fn tenant_name(self, tenant: &str) -> anyhow::Result<String> {
        match self {
            Self::Hosted => tenant_name(tenant),
            Self::Standalone | Self::Local => instance_name(tenant),
        }
    }
    /// Whether the deployment serves exactly one operator-named instance.
    pub fn single_instance(self) -> bool {
        self != Self::Hosted
    }
}

/// The environments the lifecycle owner places: one per thread, one per project.
pub const OWNER_TEMPLATES: [&str; 2] = [THREAD_TEMPLATE, "team-workspace"];
/// The optional short-lived sandbox that builds a project snapshot from its recipe.
/// It runs only on the Docker runtime and has its own pinned policy.
pub const BUILDER_TEMPLATE: &str = "snapshot-builder";
/// The per-thread placement whose resources and policy project templates inherit.
pub const THREAD_TEMPLATE: &str = "thread-minion";

/// One operator-pinned workload template (image and resources) and the exact
/// native policy the lifecycle owner must place it with.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerPlacement {
    pub template: String,
    pub image: String,
    pub resources: SandboxResourceProfile,
    pub policy_file: PathBuf,
}

/// The retired operator snapshot key. Access ignores it with a warning, so a
/// deployment that still writes it keeps starting; Studio's records replace it.
const RETIRED_PROJECT_PLACEMENTS: &str = "project_placements";

/// A project's thread template: `snap-<first 14 lowercase hex digits of the
/// project ID>`. OpenShell limits template names to 19 characters, so the name
/// carries 56 bits of the ID. It has no resources or policy of its own: the
/// owner places it with the `thread-minion` resources and native policy.
pub fn project_template(project: uuid::Uuid) -> String {
    format!("snap-{}", &project.simple().to_string()[..14])
}

/// The template of a project's snapshot candidate under verification
/// (`sv-<first 14 hex>`): the candidate image with the thread placement.
pub fn verify_template(project: uuid::Uuid) -> String {
    format!("sv-{}", &project.simple().to_string()[..14])
}

/// Whether `name` has the shape of a candidate verification template, `sv-<14 lowercase hex>`.
pub fn is_verify_template(name: &str) -> bool {
    name.strip_prefix("sv-").is_some_and(|hex| {
        hex.len() == 14
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// A template whose image Studio's record decides: a project's snapshot or its
/// candidate under verification. Both use the thread-minion policy.
pub fn is_snapshot_template(name: &str) -> bool {
    is_project_template(name) || is_verify_template(name)
}

/// Whether `name` has the shape of a project template, `snap-<14 lowercase hex>`.
pub fn is_project_template(name: &str) -> bool {
    name.strip_prefix("snap-").is_some_and(|hex| {
        hex.len() == 14
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// One template the owner may place from, with its resolved image and resources.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Placement<'a> {
    pub template: &'a str,
    pub image: &'a str,
    pub resources: SandboxResourceProfile,
}

/// Operator-selected capacities; enrollment callers cannot select or enlarge them.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxResourceProfile {
    /// Existing hosted capacity, preserving the default enrollment contract.
    #[default]
    #[serde(rename = "hosted-2cpu-4gib")]
    Hosted2Cpu4Gib,
    /// Qualified lightweight local Kata capacity.
    #[serde(rename = "local-1cpu-2gib")]
    Local1Cpu2Gib,
    /// Native build capacity; requires the standalone deployment boundary.
    #[serde(rename = "standalone-32cpu-128gib")]
    Standalone32Cpu128Gib,
    /// One owner-placed thread or team environment.
    #[serde(rename = "owner-4cpu-8gib")]
    Owner4Cpu8Gib,
}
impl SandboxResourceProfile {
    pub(crate) fn resources(self) -> crate::proto::openshell::v1::SandboxResources {
        let (cpu, memory) = match self {
            Self::Hosted2Cpu4Gib => ("2", "4Gi"),
            Self::Local1Cpu2Gib => ("1", "2Gi"),
            Self::Standalone32Cpu128Gib => ("32", "128Gi"),
            Self::Owner4Cpu8Gib => ("4", "8Gi"),
        };
        crate::proto::openshell::v1::SandboxResources {
            cpu: cpu.into(),
            memory: memory.into(),
            gpu: None,
        }
    }
}

/// Deployment configuration containing references to privately mounted key material.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Defaults to the hosted tenant and destination boundary.
    #[serde(default)]
    pub deployment_profile: DeploymentProfile,
    /// Execution identity enforced by this installation's sandbox backend.
    #[serde(default)]
    pub provider_execution_scope: system_provider_library::ExecutionScope,
    /// The single tenant served by a standalone deployment, supplied by its operator.
    #[serde(default)]
    pub instance_id: Option<String>,
    pub listen: std::net::SocketAddr,
    pub issuer: String,
    pub audience: String,
    pub gateway_endpoint: String,
    /// Separately enrolled normal runtime; the original gateway retains Docker sessions.
    #[serde(default)]
    pub standard_runtime: Option<crate::runtime::StandardRuntime>,
    #[serde(skip)]
    pub selected_runtime: crate::runtime::Runtime,
    /// Qualified guest image selected by the operator, never by an enrollment caller.
    pub sandbox_image: String,
    /// Immutable operator capacity profile; existing deployments retain hosted defaults.
    #[serde(default)]
    pub sandbox_resource_profile: SandboxResourceProfile,
    /// Optional operator-owned exact public TCP ceiling; absent means deny-all.
    #[serde(default)]
    pub network_profile_file: Option<PathBuf>,
    /// Validated profile captured once at startup, never read from request data.
    #[serde(skip)]
    pub network_profile: Option<crate::network_profile::Profile>,
    /// The thread-minion and team-workspace templates with their exact policies.
    pub owner_placements: Vec<OwnerPlacement>,
    /// The repository prefix (`<registry host>/<path>`) whose digest-pinned images this
    /// runtime may serve as Studio-recorded project snapshots. Absent, access never
    /// serves a Studio record.
    #[serde(default)]
    pub snapshot_registry: Option<String>,
    /// How access authenticates its pushes of owner-built project snapshots to
    /// the snapshot repository. Absent, access accepts no snapshot uploads.
    #[serde(default)]
    pub snapshot_push: Option<crate::snapshot_push::PushAuth>,
    /// Canonical policy bytes per owner template name, loaded once at startup.
    /// Project templates are pinned to the thread-minion policy at admission.
    #[serde(skip)]
    pub owner_policies: Vec<(String, Vec<u8>)>,
    /// Installation providers the owner may attach to any placement (e.g. Vertex);
    /// empty when a model broker serves models.
    #[serde(default)]
    pub owner_installation_providers: BTreeSet<String>,
    pub studio_endpoint_template: String,
    /// Expected audience of the provisioner's Google ID token. May be empty when
    /// `local_provisioner_token_file` is set, which replaces the Google path.
    #[serde(default)]
    pub google_audience: String,
    /// Allowlisted Google service accounts. May be empty when
    /// `local_provisioner_token_file` is set.
    #[serde(default)]
    pub provisioner_emails: BTreeSet<String>,
    /// Absolute path of an owner-only file holding the single local provisioner
    /// bearer token, for one Mac installation with no Google identity. Allowed only
    /// in the local profile on a loopback listener; when set it is the only
    /// provisioner credential and Google ID tokens are refused.
    #[serde(default)]
    pub local_provisioner_token_file: Option<PathBuf>,
    pub state_dir: PathBuf,
    pub service_identity_file: PathBuf,
    pub policy_identity_file: PathBuf,
    pub private_ca_file: PathBuf,
    pub admin_client_cert_file: PathBuf,
    pub admin_client_key_file: PathBuf,
    #[serde(default = "default_recheck")]
    pub authorization_recheck_seconds: u64,
}
fn default_recheck() -> u64 {
    30
}
impl Config {
    /// Resolve a complete operator profile without accepting per-request overrides.
    pub fn for_runtime(&self, runtime: crate::runtime::Runtime) -> anyhow::Result<Self> {
        let mut config = self.clone();
        config.standard_runtime = None;
        config.selected_runtime = runtime;
        if runtime == crate::runtime::Runtime::Standard {
            let standard = self
                .standard_runtime
                .as_ref()
                .context("normal runtime not configured")?;
            config.gateway_endpoint = standard.gateway_endpoint.clone();
            config.sandbox_image = standard.sandbox_image.clone();
            config.sandbox_resource_profile = standard.sandbox_resource_profile;
            config.owner_placements = standard.owner_placements.clone();
            config.owner_policies = standard.owner_policies.clone();
            config.provider_execution_scope = system_provider_library::ExecutionScope::Process;
            config.snapshot_registry = standard.snapshot_registry.clone();
        }
        Ok(config)
    }

    pub fn runtimes(&self) -> impl Iterator<Item = crate::runtime::Runtime> {
        std::iter::once(crate::runtime::Runtime::Docker).chain(
            self.standard_runtime
                .as_ref()
                .map(|_| crate::runtime::Runtime::Standard),
        )
    }

    pub fn default_runtime(&self) -> crate::runtime::Runtime {
        if self.standard_runtime.is_some() {
            crate::runtime::Runtime::Standard
        } else {
            crate::runtime::Runtime::Docker
        }
    }

    pub fn gateway_for(&self, runtime: crate::runtime::Runtime) -> anyhow::Result<&str> {
        match runtime {
            crate::runtime::Runtime::Docker => Ok(&self.gateway_endpoint),
            crate::runtime::Runtime::Standard => self
                .standard_runtime
                .as_ref()
                .map(|profile| profile.gateway_endpoint.as_str())
                .ok_or_else(|| anyhow::anyhow!("standard runtime is not configured")),
        }
    }

    /// Validate and derive placement for a tenant within this deployment.
    pub fn tenant_name(&self, tenant: &str) -> anyhow::Result<String> {
        let name = self.deployment_profile.tenant_name(tenant)?;
        ensure!(
            self.deployment_profile != DeploymentProfile::Standalone
                || self.instance_id.as_deref() == Some(tenant),
            "tenant differs from the configured standalone instance"
        );
        Ok(name)
    }
    /// Load and validate operator configuration without logging its contents.
    pub fn load(path: &std::path::Path) -> anyhow::Result<Self> {
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).context("read configuration")?)?;
        let mut config: Self = serde_json::from_value(without_retired_keys(value))?;
        if let Some(runtime) = &mut config.standard_runtime {
            runtime.owner_policies = runtime
                .owner_placements
                .iter()
                .map(|placement| {
                    system_sandbox_placement_policy::SandboxPolicy::load(&placement.policy_file)
                        .map(|policy| (placement.template.clone(), policy.canonical()))
                })
                .collect::<anyhow::Result<_>>()?;
        }
        let network_profile = config
            .network_profile_file
            .as_deref()
            .map(crate::network_profile::Profile::load)
            .transpose()?;
        let owner_policies = config
            .owner_placements
            .iter()
            .map(|placement| {
                system_sandbox_placement_policy::SandboxPolicy::load(&placement.policy_file)
                    .map(|policy| (placement.template.clone(), policy.canonical()))
            })
            .collect::<anyhow::Result<_>>()?;
        let config = Self {
            network_profile,
            owner_policies,
            ..config
        };
        config.validate()?;
        Ok(config)
    }
    /// Every operator-pinned template the owner may place from.
    pub fn placements(&self) -> impl Iterator<Item = Placement<'_>> {
        self.owner_placements.iter().map(|placement| Placement {
            template: &placement.template,
            image: &placement.image,
            resources: placement.resources,
        })
    }
    /// The placement the owner may create from `template`. A project template
    /// (`snap-<14 hex>`) is the thread-minion placement under that name; at
    /// admission, [`Config::placement_with`] serves Studio's verified record instead.
    pub fn placement<'a>(&'a self, template: &'a str) -> Option<Placement<'a>> {
        self.placements()
            .find(|placement| placement.template == template)
            .or_else(|| {
                is_project_template(template)
                    .then(|| {
                        self.placements()
                            .find(|placement| placement.template == THREAD_TEMPLATE)
                    })
                    .flatten()
                    .map(|thread| Placement { template, ..thread })
            })
    }
    /// Reject insecure or ambiguous production endpoints.
    pub fn validate(&self) -> anyhow::Result<()> {
        match (self.deployment_profile, self.instance_id.as_deref()) {
            (DeploymentProfile::Hosted, None) => {}
            (DeploymentProfile::Standalone | DeploymentProfile::Local, Some(instance)) => {
                instance_name(instance)?;
            }
            _ => anyhow::bail!("single-instance deployments require an explicit instance_id"),
        }
        let local = self.deployment_profile == DeploymentProfile::Local;
        validate_image(&self.sandbox_image, local)?;
        if let Some(registry) = &self.snapshot_registry {
            crate::project_snapshot::validate_registry(registry)?;
        } else if self.snapshot_prefix().is_none() {
            tracing::info!(
                "project snapshots disabled: the thread-minion image derives no snapshot repository and snapshot_registry is not set"
            );
        }
        for (_, policy) in &self.owner_policies {
            crate::policy::validate_owner_policy(
                policy,
                self.provider_execution_scope,
                self.network_profile.as_ref(),
            )?;
        }
        let mut templates: Vec<&str> = self
            .owner_placements
            .iter()
            .map(|placement| placement.template.as_str())
            .collect();
        templates.sort_unstable();
        let builders = templates.len();
        templates.retain(|template| *template != BUILDER_TEMPLATE);
        ensure!(
            builders - templates.len() <= 1,
            "owner_placements define snapshot-builder at most once"
        );
        let mut required = OWNER_TEMPLATES.to_vec();
        required.sort_unstable();
        ensure!(
            templates == required,
            "owner_placements must define exactly the thread-minion and team-workspace templates, and optionally snapshot-builder"
        );
        ensure!(
            self.owner_placements.len() == self.owner_policies.len(),
            "owner placement policies must be loaded before startup"
        );
        for placement in &self.owner_placements {
            validate_image(&placement.image, local)?;
            // A standalone host sizes every Kata guest from its one operator VM profile.
            ensure!(
                placement.resources == SandboxResourceProfile::Owner4Cpu8Gib
                    || (placement.resources == SandboxResourceProfile::Hosted2Cpu4Gib
                        && self.deployment_profile == DeploymentProfile::Hosted
                        && self.selected_runtime == crate::runtime::Runtime::Docker)
                    || (placement.resources == SandboxResourceProfile::Standalone32Cpu128Gib
                        && self.deployment_profile == DeploymentProfile::Standalone),
                "owner placements require owner-4cpu-8gib, hosted-2cpu-4gib for hosted Docker, or standalone-32cpu-128gib on a standalone host"
            );
            ensure!(
                placement.policy_file.is_absolute(),
                "owner policy paths must be absolute"
            );
        }
        ensure!(
            self.sandbox_resource_profile != SandboxResourceProfile::Owner4Cpu8Gib,
            "the owner profile is only for owner placements"
        );
        for provider in &self.owner_installation_providers {
            ensure!(
                provider_name(provider)
                    && !["claude-sub-", "openrouter-", "tuara-", "system-provider-"]
                        .iter()
                        .any(|prefix| provider.starts_with(prefix)),
                "invalid installation provider"
            );
        }
        ensure!(
            self.sandbox_resource_profile != SandboxResourceProfile::Standalone32Cpu128Gib
                || self.deployment_profile == DeploymentProfile::Standalone,
            "native build capacity requires the standalone deployment profile"
        );
        ensure!(
            self.network_profile_file
                .as_ref()
                .is_none_or(|path| path.is_absolute()),
            "network profile path must be absolute"
        );
        ensure!(
            self.network_profile_file.is_some() == self.network_profile.is_some(),
            "network profile must be loaded before startup"
        );
        if let Some(profile) = &self.network_profile {
            profile.canonical()?;
        }
        ensure!(
            (1..=30).contains(&self.authorization_recheck_seconds),
            "authorization recheck must be within 30 seconds"
        );
        if local {
            ensure!(
                self.listen.ip().is_loopback(),
                "the local profile listens only on loopback"
            );
            for endpoint in [
                &self.issuer,
                &self.gateway_endpoint,
                &self.studio_endpoint_template,
            ] {
                loopback_url(endpoint)?;
            }
            ensure!(
                self.studio_endpoint_template
                    .ends_with("/internal/sandbox/authorize"),
                "fixed Studio authorization path required"
            );
        } else {
            for endpoint in [&self.issuer, &self.gateway_endpoint, &self.google_audience] {
                secure_url(endpoint)?;
            }
        }
        if let Some(runtime) = &self.standard_runtime {
            validate_image(&runtime.sandbox_image, local)?;
            ensure!(
                runtime.gateway_endpoint != self.gateway_endpoint,
                "normal and Docker runtimes require distinct gateways"
            );
            if local {
                loopback_url(&runtime.gateway_endpoint)?;
            } else {
                secure_url(&runtime.gateway_endpoint)?;
            }
            ensure!(
                matches!(
                    runtime.sandbox_resource_profile,
                    SandboxResourceProfile::Hosted2Cpu4Gib | SandboxResourceProfile::Local1Cpu2Gib
                ),
                "normal runtime requires a normal workload capacity profile"
            );
            // Reuse the owner catalog validation with the normal process policy.
            // Keep the existing endpoint here because Standalone validates its fixed port.
            let mut normal = self.for_runtime(crate::runtime::Runtime::Standard)?;
            normal.gateway_endpoint = self.gateway_endpoint.clone();
            normal.validate()?;
        }
        match self.deployment_profile {
            DeploymentProfile::Local => {}
            DeploymentProfile::Hosted => {
                ensure!(
                    self.studio_endpoint_template.matches("{tenant}").count()
                        + self
                            .studio_endpoint_template
                            .matches("{team_namespace}")
                            .count()
                        == 1,
                    "one tenant placeholder required"
                );
                let endpoint = self
                    .studio_endpoint_template
                    .replace("{tenant}", "example")
                    .replace("{team_namespace}", "team-example");
                secure_url(&endpoint)?;
                ensure!(
                    endpoint.ends_with("/internal/sandbox/authorize"),
                    "fixed Studio authorization path required"
                );
            }
            DeploymentProfile::Standalone => {
                ensure!(
                    self.listen == "127.0.0.1:17320".parse()?,
                    "fixed standalone listener required"
                );
                ensure!(
                    self.gateway_endpoint == "https://127.0.0.1:29670",
                    "fixed standalone gateway required"
                );
                ensure!(
                    self.studio_endpoint_template
                        == "https://127.0.0.1:17311/internal/sandbox/authorize",
                    "fixed standalone authorization endpoint required"
                );
            }
        }
        ensure!(
            !self.audience.is_empty() && self.audience.len() <= 256,
            "invalid gateway audience"
        );
        ensure!(
            self.service_identity_file.is_absolute() && self.policy_identity_file.is_absolute(),
            "private service identity files must be absolute"
        );
        if let Some(path) = &self.local_provisioner_token_file {
            ensure!(
                local && self.listen.ip().is_loopback(),
                "a local provisioner token requires the local profile on a loopback listener"
            );
            ensure!(
                path.is_absolute(),
                "local provisioner token path must be absolute"
            );
        } else {
            ensure!(
                !self.google_audience.is_empty(),
                "google_audience required without a local provisioner token"
            );
            ensure!(
                !self.provisioner_emails.is_empty(),
                "explicit provisioner identity required"
            );
            ensure!(
                self.provisioner_emails
                    .iter()
                    .all(|e| e.ends_with(".iam.gserviceaccount.com")),
                "only service-account provisioners accepted"
            );
        }
        Ok(())
    }
}
impl Config {
    /// The separate policy principal always holds Workspace Admin membership: it
    /// brokers member credential writes and, when profiled, network updates.
    pub fn policy_broker(&self) -> bool {
        true
    }
}

/// Provider-safe names: lowercase letters, digits and '-'.
pub fn provider_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn validate_image(value: &str, local: bool) -> anyhow::Result<()> {
    // A developer machine places locally built images by their immutable image ID.
    if local && let Some(id) = value.strip_prefix("sha256:") {
        ensure!(
            id.len() == 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid local image ID"
        );
        return Ok(());
    }
    let (image, digest) = value
        .rsplit_once("@sha256:")
        .context("sandbox image must be pinned by digest")?;
    ensure!(
        !image.is_empty()
            && image.len() <= 512
            && !image.contains("://")
            && image
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._:/-".contains(&b))
            && digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid sandbox image digest"
    );
    Ok(())
}
/// Valid thread and team placements with real policy files, for configuration fixtures.
#[doc(hidden)]
pub fn test_owner_placements() -> (Vec<OwnerPlacement>, Vec<(String, Vec<u8>)>) {
    let directory = std::env::temp_dir().join(format!(
        "sandbox-access-test-owner-policies-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&directory).expect("policy fixture directory");
    let mut placements = Vec::new();
    let mut policies = Vec::new();
    for (template, digest) in OWNER_TEMPLATES.iter().zip(['c', 'd']) {
        let policy_file = directory.join(format!("{template}.yaml"));
        std::fs::write(&policy_file, "version: 1\n").expect("policy fixture");
        let policy = system_sandbox_placement_policy::SandboxPolicy::load(&policy_file)
            .expect("policy fixture");
        policies.push(((*template).to_owned(), policy.canonical()));
        placements.push(OwnerPlacement {
            template: (*template).to_owned(),
            image: format!(
                "registry.example/team/dashboard/{template}@sha256:{}",
                digest.to_string().repeat(64)
            ),
            resources: SandboxResourceProfile::Owner4Cpu8Gib,
            policy_file,
        });
    }
    (placements, policies)
}

/// The configuration without the retired operator snapshot key, at the top
/// level and in `standard_runtime`. Each one dropped is logged as a warning:
/// the projects it named get Studio's recorded snapshot or the thread image.
fn without_retired_keys(mut value: serde_json::Value) -> serde_json::Value {
    let retired = |object: Option<&mut serde_json::Map<String, serde_json::Value>>, at: &str| {
        if object
            .and_then(|object| object.remove(RETIRED_PROJECT_PLACEMENTS))
            .is_some()
        {
            tracing::warn!(
                "ignoring retired `{at}{RETIRED_PROJECT_PLACEMENTS}`: project snapshots come only from Studio's records"
            );
        }
    };
    retired(value.as_object_mut(), "");
    retired(
        value
            .get_mut("standard_runtime")
            .and_then(serde_json::Value::as_object_mut),
        "standard_runtime.",
    );
    value
}

fn loopback_url(value: &str) -> anyhow::Result<()> {
    let url = Url::parse(value)?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "loopback endpoint without credentials required"
    );
    Ok(())
}
fn secure_url(value: &str) -> anyhow::Result<()> {
    let url = Url::parse(value)?;
    ensure!(
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "HTTPS endpoint without credentials required"
    );
    Ok(())
}

/// Stable tenant names accepted by the platform catalog.
pub fn tenant_name(tenant: &str) -> anyhow::Result<String> {
    let name = instance_name(tenant)?;
    ensure!(
        ![
            "master",
            "network",
            "dashboard",
            "studio",
            "platform",
            "default",
            "kube-system"
        ]
        .contains(&tenant),
        "reserved tenant ID"
    );
    Ok(name)
}

fn instance_name(tenant: &str) -> anyhow::Result<String> {
    ensure!(
        !tenant.is_empty() && tenant.len() <= 63,
        "invalid tenant ID"
    );
    ensure!(
        tenant
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !tenant.starts_with('-')
            && !tenant.ends_with('-'),
        "invalid tenant ID"
    );
    if tenant.len() <= 55 {
        Ok(tenant.to_owned())
    } else {
        use sha2::{Digest, Sha256};
        Ok(hex::encode(Sha256::digest(tenant.as_bytes()))[..24].to_owned())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn project_templates_fit_the_gateway_name_limit() {
        // OpenShell rejects template names longer than 19 characters.
        for project in [uuid::Uuid::max(), uuid::Uuid::new_v4()] {
            assert!(super::project_template(project).len() <= 19);
        }
    }

    use super::validate_image;
    #[test]
    fn guest_images_require_an_immutable_oci_digest() {
        assert!(
            validate_image(
                &format!("registry.example/guest@sha256:{}", "a".repeat(64)),
                false
            )
            .is_ok()
        );
        for image in [
            "registry.example/guest:latest",
            "@sha256:abc",
            "https://registry.example/guest@sha256:abc",
            "registry.example/guest@sha256:ABC",
        ] {
            assert!(validate_image(image, false).is_err(), "reject {image}");
        }
        let id = format!("sha256:{}", "b".repeat(64));
        assert!(
            validate_image(&id, false).is_err(),
            "hosted guests need a registry digest"
        );
        assert!(
            validate_image(&id, true).is_ok(),
            "local guests use their image ID"
        );
    }

    #[test]
    fn resource_profiles_are_closed_and_default_to_the_existing_hosted_shape() {
        use super::SandboxResourceProfile;
        assert_eq!(
            SandboxResourceProfile::default(),
            SandboxResourceProfile::Hosted2Cpu4Gib
        );
        assert_eq!(
            serde_json::from_str::<SandboxResourceProfile>("\"local-1cpu-2gib\"")
                .expect("valid test fixture"),
            SandboxResourceProfile::Local1Cpu2Gib
        );
        assert!(serde_json::from_str::<SandboxResourceProfile>("\"custom-8cpu\"").is_err());
        assert!(
            serde_json::from_str::<super::Config>(r#"{"sandbox_resource_profile":"custom-8cpu"}"#)
                .is_err()
        );
        let value = serde_json::json!({
            "listen":"127.0.0.1:8080", "issuer":"https://localhost",
            "audience":"openshell-cli", "gateway_endpoint":"https://localhost:29670",
            "sandbox_image":format!("registry.example/guest@sha256:{}", "a".repeat(64)),
            "studio_endpoint_template":"https://localhost/tenant/{tenant}/internal/sandbox/authorize",
            "google_audience":"https://localhost", "provisioner_emails":["manager@example.iam.gserviceaccount.com"],
            "state_dir":"/tmp/state", "service_identity_file":"/tmp/service-identity",
            "policy_identity_file":"/tmp/policy-identity", "private_ca_file":"/tmp/ca",
            "admin_client_cert_file":"/tmp/cert", "admin_client_key_file":"/tmp/key",
            "owner_placements": []
        });
        let default: super::Config =
            serde_json::from_value(value.clone()).expect("valid operator configuration");
        assert_eq!(
            default.sandbox_resource_profile,
            SandboxResourceProfile::Hosted2Cpu4Gib
        );
        let mut local = value;
        local["sandbox_resource_profile"] = "local-1cpu-2gib".into();
        let local: super::Config =
            serde_json::from_value(local).expect("valid local operator configuration");
        assert_eq!(
            local.sandbox_resource_profile,
            SandboxResourceProfile::Local1Cpu2Gib
        );
    }

    #[tokio::test]
    async fn hosted_docker_owners_may_use_the_existing_two_cpu_vm_profile() {
        let fixture = crate::test_fixture::fixture().await;
        let mut config = fixture.app.config.as_ref().clone();
        for owner in &mut config.owner_placements {
            owner.resources = super::SandboxResourceProfile::Hosted2Cpu4Gib;
        }
        config.validate().expect("fixed hosted Docker profile");
        config.selected_runtime = crate::runtime::Runtime::Standard;
        assert!(
            config
                .validate()
                .expect_err("normal owners retain four CPUs")
                .to_string()
                .contains("owner placements require")
        );
    }

    #[test]
    fn operator_network_profile_is_loaded_once_and_caller_inline_data_is_rejected() {
        let root = tempfile::tempdir().expect("private profile directory");
        let profile = root.path().join("network.json");
        let config = root.path().join("config.json");
        std::fs::write(
            &profile,
            br#"{"version":1,"tcp_allow":[{"host":"example.com","port":443}]}"#,
        )
        .expect("profile");
        let mut value = serde_json::json!({
            "listen":"127.0.0.1:8080", "issuer":"https://localhost", "audience":"openshell-cli",
            "gateway_endpoint":"https://localhost:29670", "sandbox_image":format!("registry.example/guest@sha256:{}", "a".repeat(64)),
            "studio_endpoint_template":"https://localhost/tenant/{tenant}/internal/sandbox/authorize",
            "google_audience":"https://localhost", "provisioner_emails":["manager@example.iam.gserviceaccount.com"],
            "state_dir":"/tmp/state", "service_identity_file":"/tmp/service-identity", "policy_identity_file":"/tmp/policy-identity", "private_ca_file":"/tmp/ca", "admin_client_cert_file":"/tmp/cert",
            "admin_client_key_file":"/tmp/key", "network_profile_file":profile,
            "owner_placements": super::test_owner_placements().0.iter().map(|placement| serde_json::json!({
                "template": placement.template, "image": placement.image,
                "resources": "owner-4cpu-8gib", "policy_file": placement.policy_file,
            })).collect::<Vec<_>>(),
            "project_placements": [{
                "project": "0123456789ab4def8123456789abcdef",
                "template": "snap-0123456789ab4d",
                "image": format!("registry.example/project@sha256:{}", "e".repeat(64)),
            }]
        });
        std::fs::write(&config, serde_json::to_vec(&value).expect("configuration"))
            .expect("config");
        // The retired operator snapshot key is ignored, so a deployment that still
        // writes it keeps starting; it adds no template, image or policy.
        let loaded = super::Config::load(&config).expect("operator configuration");
        assert_eq!(loaded.placements().count(), loaded.owner_placements.len());
        assert_eq!(loaded.owner_policies.len(), loaded.owner_placements.len());
        assert!(
            loaded
                .placements()
                .all(|placement| !placement.image.starts_with("registry.example/project"))
        );
        // Any other unknown key is still refused.
        let mut unknown = value.clone();
        unknown["project_overrides"] = serde_json::json!([]);
        std::fs::write(
            &config,
            serde_json::to_vec(&unknown).expect("configuration"),
        )
        .expect("config");
        assert!(super::Config::load(&config).is_err());
        std::fs::write(&config, serde_json::to_vec(&value).expect("configuration"))
            .expect("config");
        let digest = loaded
            .network_profile
            .as_ref()
            .expect("captured profile")
            .digest()
            .expect("digest");
        std::fs::write(&profile, br#"{"version":1,"tcp_allow":[]}"#).expect("replace profile");
        assert_eq!(
            loaded
                .network_profile
                .as_ref()
                .expect("captured profile")
                .digest()
                .expect("digest"),
            digest,
            "an active process does not reload mutable file contents"
        );
        value["network_profile_file"] = "relative.json".into();
        std::fs::write(&config, serde_json::to_vec(&value).expect("configuration"))
            .expect("config");
        assert!(super::Config::load(&config).is_err());
        value
            .as_object_mut()
            .expect("object")
            .remove("network_profile_file");
        value["network_profile"] = serde_json::json!({"version":1,"tcp_allow":[]});
        assert!(
            serde_json::from_value::<super::Config>(value).is_err(),
            "the loaded capability cannot be supplied as raw request/config data"
        );
    }
}

#[cfg(test)]
mod standalone_tests {
    use super::*;

    #[tokio::test]
    async fn explicit_profile_pins_listeners_authorities_and_identity_destinations() {
        let fixture = crate::test_fixture::fixture().await;
        let config = Config {
            deployment_profile: DeploymentProfile::Standalone,
            provider_execution_scope: Default::default(),
            instance_id: Some("studio".into()),
            listen: "127.0.0.1:17320".parse().expect("loopback address"),
            issuer: "https://127.0.0.1:17321".into(),
            google_audience: "https://127.0.0.1:17321".into(),
            gateway_endpoint: "https://127.0.0.1:29670".into(),
            standard_runtime: None,
            selected_runtime: Default::default(),
            studio_endpoint_template: "https://127.0.0.1:17311/internal/sandbox/authorize".into(),
            ..fixture.app.config.as_ref().clone()
        };
        config
            .validate()
            .expect("explicit standalone operator config");
        assert_eq!(config.tenant_name("studio").expect("own tenant"), "studio");
        assert!(config.tenant_name("tenant-a").is_err());
        let mut native = config.clone();
        for placement in &mut native.owner_placements {
            placement.resources = SandboxResourceProfile::Standalone32Cpu128Gib;
        }
        native
            .validate()
            .expect("standalone hosts size owner guests from the operator VM profile");
        assert!(
            Config {
                deployment_profile: DeploymentProfile::Hosted,
                provider_execution_scope: Default::default(),
                instance_id: None,
                ..native.clone()
            }
            .validate()
            .is_err(),
            "only a standalone host may place owner guests at native build capacity"
        );
        assert!(
            tenant_name("studio").is_err(),
            "hosted reserved ID guard is unchanged"
        );
        assert!(
            Config {
                deployment_profile: DeploymentProfile::Hosted,
                provider_execution_scope: Default::default(),
                ..config.clone()
            }
            .validate()
            .is_err()
        );
        for endpoint in [
            "http://127.0.0.1:17311/internal/sandbox/authorize",
            "https://localhost:17311/internal/sandbox/authorize",
            "https://127.0.0.1:17312/internal/sandbox/authorize",
            "https://127.0.0.1:17311/internal/sandbox/authorize?tenant=other-instance",
            "https://attacker.test/{tenant}/internal/sandbox/authorize",
        ] {
            assert!(
                Config {
                    studio_endpoint_template: endpoint.into(),
                    ..config.clone()
                }
                .validate()
                .is_err(),
                "{endpoint}"
            );
        }
        assert!(
            Config {
                listen: "0.0.0.0:17320".parse().expect("address"),
                ..config.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            Config {
                gateway_endpoint: "https://localhost:29670".into(),
                standard_runtime: None,
                selected_runtime: Default::default(),
                ..config.clone()
            }
            .validate()
            .is_err()
        );
        assert!(serde_json::from_str::<DeploymentProfile>("\"caller-selected\"").is_err());
    }
}

#[cfg(test)]
mod standalone_resource_tests {
    use super::*;

    #[tokio::test]
    async fn build_capacity_requires_the_operator_standalone_profile() {
        let profile = serde_json::from_str::<SandboxResourceProfile>("\"standalone-32cpu-128gib\"")
            .expect("closed standalone build profile");
        let resources = profile.resources();
        assert_eq!(resources.cpu, "32");
        assert_eq!(resources.memory, "128Gi");
        assert!(resources.gpu.is_none());
        let fixture = crate::test_fixture::fixture().await;
        let hosted = Config {
            sandbox_resource_profile: profile,
            ..fixture.app.config.as_ref().clone()
        };
        assert!(
            hosted.validate().is_err(),
            "a hosted deployment cannot select standalone capacity"
        );
        let standalone = Config {
            deployment_profile: DeploymentProfile::Standalone,
            provider_execution_scope: Default::default(),
            instance_id: Some("studio".into()),
            listen: "127.0.0.1:17320".parse().expect("loopback"),
            issuer: "https://127.0.0.1:17321".into(),
            google_audience: "https://127.0.0.1:17321".into(),
            gateway_endpoint: "https://127.0.0.1:29670".into(),
            standard_runtime: None,
            selected_runtime: Default::default(),
            studio_endpoint_template: "https://127.0.0.1:17311/internal/sandbox/authorize".into(),
            ..hosted
        };
        standalone
            .validate()
            .expect("explicit operator standalone capacity");
        assert!(serde_json::from_str::<SandboxResourceProfile>("\"studio-64cpu-256gib\"").is_err());
        assert!(
            serde_json::from_value::<crate::provision::Enrollment>(
                serde_json::json!({"sandbox_resource_profile":"standalone-32cpu-128gib"})
            )
            .is_err(),
            "enrollment callers cannot raise capacity"
        );
    }
}

#[cfg(test)]
mod project_template_tests {
    use super::*;

    /// New sandboxes default to the normal runtime, which has its own thread image
    /// and policy: each runtime resolves a project template to its own
    /// thread-minion placement, never the other's.
    #[tokio::test]
    async fn each_runtime_resolves_project_templates_from_its_own_profile() {
        let fixture = crate::test_fixture::fixture().await;
        let mut config = fixture.app.config.as_ref().clone();
        let docker_thread = config.owner_placements[0].clone();
        let docker_policy = config.owner_policies[0].1.clone();
        let normal_thread = OwnerPlacement {
            image: format!("registry.example/normal-thread@sha256:{}", "7".repeat(64)),
            ..docker_thread.clone()
        };
        let normal_policy = b"normal-thread-policy".to_vec();
        config.standard_runtime = Some(crate::runtime::StandardRuntime {
            gateway_endpoint: "https://normal.example".into(),
            sandbox_image: config.sandbox_image.clone(),
            sandbox_resource_profile: config.sandbox_resource_profile,
            owner_placements: vec![normal_thread.clone()],
            owner_policies: vec![(THREAD_TEMPLATE.into(), normal_policy.clone())],
            snapshot_registry: None,
        });
        let snap = project_template(uuid::Uuid::new_v4());

        let normal = config
            .for_runtime(crate::runtime::Runtime::Standard)
            .expect("test fixture");
        let placement = normal.placement(&snap).expect("test fixture");
        assert_eq!(
            (placement.template, placement.image, placement.resources),
            (
                snap.as_str(),
                normal_thread.image.as_str(),
                normal_thread.resources
            )
        );
        let rules = crate::policy::OwnerRules::from_config(&normal);
        assert!(
            rules
                .policies
                .contains(&(THREAD_TEMPLATE.into(), normal_policy.clone()))
        );
        assert!(
            !rules
                .policies
                .iter()
                .any(|(_, bytes)| *bytes == docker_policy)
        );

        let docker = config
            .for_runtime(crate::runtime::Runtime::Docker)
            .expect("test fixture");
        assert_eq!(
            docker.placement(&snap).expect("test fixture").image,
            docker_thread.image
        );
        assert!(docker.placement("not-a-template").is_none());
        assert!(
            docker
                .placement(&project_template(uuid::Uuid::new_v4()).to_uppercase())
                .is_none()
        );
    }

    #[test]
    fn the_retired_operator_snapshot_key_is_dropped_at_both_levels() {
        let value = serde_json::json!({
            "listen": "127.0.0.1:1",
            "project_placements": [{"project": "x"}],
            "standard_runtime": {"gateway_endpoint": "https://n", "project_placements": []},
        });
        assert_eq!(
            without_retired_keys(value),
            serde_json::json!({
                "listen": "127.0.0.1:1",
                "standard_runtime": {"gateway_endpoint": "https://n"},
            })
        );
    }
}

#[cfg(test)]
mod local_provisioner_tests {
    use super::*;

    /// A Mac installation: no Google identity, no Vertex, no snapshot registry.
    async fn local() -> Config {
        let fixture = crate::test_fixture::fixture().await;
        Config {
            deployment_profile: DeploymentProfile::Local,
            instance_id: Some("local".into()),
            listen: "127.0.0.1:17320".parse().expect("loopback"),
            issuer: "http://127.0.0.1:17321".into(),
            gateway_endpoint: "https://127.0.0.1:29670".into(),
            studio_endpoint_template: "http://127.0.0.1:17311/internal/sandbox/authorize".into(),
            google_audience: String::new(),
            provisioner_emails: BTreeSet::new(),
            local_provisioner_token_file: Some("/var/lib/system/provisioner-token".into()),
            owner_installation_providers: BTreeSet::new(),
            snapshot_registry: None,
            snapshot_push: None,
            ..fixture.app.config.as_ref().clone()
        }
    }

    #[tokio::test]
    async fn local_profile_needs_no_google_cloud_settings() {
        local()
            .await
            .validate()
            .expect("a local token replaces the Google provisioner, audience and registry");
        let parsed: Config = serde_json::from_value(serde_json::json!({
            "deployment_profile":"local","instance_id":"local","listen":"127.0.0.1:17320",
            "issuer":"http://127.0.0.1:17321","audience":"a",
            "gateway_endpoint":"https://127.0.0.1:29670",
            "sandbox_image":format!("sha256:{}", "a".repeat(64)),
            "owner_placements":[],
            "studio_endpoint_template":"http://127.0.0.1:17311/internal/sandbox/authorize",
            "state_dir":"/s","service_identity_file":"/a","policy_identity_file":"/b",
            "private_ca_file":"/c","admin_client_cert_file":"/d","admin_client_key_file":"/e",
            "local_provisioner_token_file":"/var/lib/system/provisioner-token"
        }))
        .expect("google_audience and provisioner_emails may be omitted");
        assert!(parsed.provisioner_emails.is_empty() && parsed.google_audience.is_empty());
    }

    #[tokio::test]
    async fn without_the_token_the_google_provisioner_is_still_required() {
        let config = Config {
            local_provisioner_token_file: None,
            ..local().await
        };
        assert!(config.validate().is_err(), "empty allowlist");
        assert!(
            Config {
                google_audience: String::new(),
                provisioner_emails: ["manager@example.iam.gserviceaccount.com".into()].into(),
                ..config.clone()
            }
            .validate()
            .is_err(),
            "empty audience"
        );
        assert!(
            Config {
                provisioner_emails: ["person@example.com".into()].into(),
                ..config
            }
            .validate()
            .is_err(),
            "only service accounts"
        );
    }

    #[tokio::test]
    async fn the_token_is_refused_outside_a_loopback_local_profile() {
        let local = local().await;
        let fixture = crate::test_fixture::fixture().await;
        let hosted = Config {
            local_provisioner_token_file: Some("/run/token".into()),
            ..fixture.app.config.as_ref().clone()
        };
        assert!(hosted.validate().is_err(), "hosted");
        let standalone = Config {
            deployment_profile: DeploymentProfile::Standalone,
            instance_id: Some("studio".into()),
            issuer: "https://127.0.0.1:17321".into(),
            google_audience: "https://127.0.0.1:17321".into(),
            provisioner_emails: ["manager@example.iam.gserviceaccount.com".into()].into(),
            studio_endpoint_template: "https://127.0.0.1:17311/internal/sandbox/authorize".into(),
            ..local.clone()
        };
        Config {
            local_provisioner_token_file: None,
            ..standalone.clone()
        }
        .validate()
        .expect("the standalone control is valid without the token");
        assert!(standalone.validate().is_err(), "standalone");
        assert!(
            Config {
                listen: "0.0.0.0:17320".parse().expect("address"),
                ..local.clone()
            }
            .validate()
            .is_err(),
            "non-loopback listener"
        );
        assert!(
            Config {
                local_provisioner_token_file: Some("token".into()),
                ..local
            }
            .validate()
            .is_err(),
            "relative path"
        );
    }
}
