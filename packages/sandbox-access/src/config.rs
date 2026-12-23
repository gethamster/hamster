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

/// What this build's configuration accepts beyond the first release, one name a line
/// for `sandbox-access --capabilities`: `owner-sizes` is an owner placement's `sizes`,
/// `local-images` is [`Config::local_images`].
pub const CAPABILITIES: &[&str] = &["owner-sizes", "local-images", "hosted-provisioner-token"];

/// The environments the lifecycle owner places: one per thread, one per project.
pub const OWNER_TEMPLATES: [&str; 2] = [THREAD_TEMPLATE, "team-workspace"];
/// The per-thread placement whose resources and policy project placements inherit.
pub const THREAD_TEMPLATE: &str = "thread-minion";

/// The reason a tenant owner policy is refused when it does not parse or
/// validate, so its caller can tell it from a record of the wrong shape.
#[derive(Debug)]
pub struct UnreadableOwnerPolicy;
impl std::fmt::Display for UnreadableOwnerPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("tenant owner policy does not parse or validate")
    }
}

/// One operator-pinned workload template (image and resources) and the exact
/// native policy the lifecycle owner must place it with.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerPlacement {
    pub template: String,
    pub image: String,
    pub resources: SandboxResourceProfile,
    pub policy_file: PathBuf,
    /// Named sizes besides the base one that the lifecycle owner may place from this
    /// template, each as its own template `<template>-<size>` with the same image and
    /// policy. Empty keeps the single base size.
    #[serde(default)]
    pub sizes: Vec<crate::sizes::SandboxSize>,
}

/// One template the owner may place from, with its resolved image and resources.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Placement<'a> {
    pub template: &'a str,
    pub image: &'a str,
    pub resources: SandboxResourceProfile,
}

impl OwnerPlacement {
    /// The sized templates the operator declared for this placement.
    pub fn sized_templates(&self) -> impl Iterator<Item = String> + '_ {
        self.sizes.iter().map(|size| size.template(&self.template))
    }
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
    /// One owner-placed thread or team environment: the Standard size.
    #[serde(rename = "owner-4cpu-8gib")]
    Owner4Cpu8Gib,
    /// The Standard size on shared hosted servers: it may use 4 vCPU and 8 GiB, but
    /// reserves only 1 vCPU and 4 GiB, so that more sandboxes fit on one server.
    #[serde(rename = "owner-4cpu-8gib-reserve-1cpu-4gib")]
    Owner4Cpu8GibReserve1Cpu4Gib,
    /// The Small size of an owner placement, declared through its `sizes`.
    #[serde(rename = "owner-2cpu-4gib")]
    Owner2Cpu4Gib,
    /// The Large size of an owner placement, declared through its `sizes`.
    #[serde(rename = "owner-8cpu-16gib")]
    Owner8Cpu16Gib,
    /// The Extra large size of an owner placement, declared through its `sizes`.
    #[serde(rename = "owner-8cpu-32gib")]
    Owner8Cpu32Gib,
}
impl SandboxResourceProfile {
    pub(crate) fn resources(self) -> crate::proto::openshell::v1::SandboxResources {
        let (cpu, memory) = match self {
            Self::Hosted2Cpu4Gib => ("2", "4Gi"),
            Self::Local1Cpu2Gib => ("1", "2Gi"),
            Self::Standalone32Cpu128Gib => ("32", "128Gi"),
            Self::Owner4Cpu8Gib | Self::Owner4Cpu8GibReserve1Cpu4Gib => ("4", "8Gi"),
            Self::Owner2Cpu4Gib => ("2", "4Gi"),
            Self::Owner8Cpu16Gib => ("8", "16Gi"),
            Self::Owner8Cpu32Gib => ("8", "32Gi"),
        };
        crate::proto::openshell::v1::SandboxResources {
            cpu: cpu.into(),
            memory: memory.into(),
            gpu: None,
        }
    }

    /// The vCPU and memory to reserve when that is less than the limit.
    pub(crate) fn reservation(self) -> Option<(&'static str, &'static str)> {
        (self == Self::Owner4Cpu8GibReserve1Cpu4Gib).then_some(("1", "4Gi"))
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
    /// Hosted operator ceiling for tenant owner images: a registry repository
    /// (`host/project/repository`). With it, the provisioner may give an enrolled
    /// tenant its own digest-pinned owner images from that repository (its release
    /// track's delivery thread images); templates and sizes stay the operator's,
    /// and a tenant's release may add its standard policies
    /// ([`Config::with_owner_policies`]). Absent, every tenant uses the configured
    /// owner images.
    #[serde(default)]
    pub owner_image_repository: Option<String>,
    /// Authentication for read-only export of the pinned thread image.
    #[serde(default)]
    pub image_read: Option<crate::image_registry::ReadAuth>,
    /// Canonical policy bytes per template name: the operator's, loaded at startup,
    /// and in a tenant's view its accepted policies beside them
    /// ([`Config::with_owner_policies`]).
    #[serde(skip)]
    pub owner_policies: Vec<(String, Vec<u8>)>,
    /// Installation providers the owner may attach to any placement (e.g. Vertex);
    /// empty when a model broker serves models.
    #[serde(default)]
    pub owner_installation_providers: BTreeSet<String>,
    pub studio_endpoint_template: String,
    /// Where this service reaches a tenant's identity service instead of the tenant's
    /// public issuer address: an HTTPS origin with one `{team_namespace}`, such as
    /// `https://studio-internal.{team_namespace}.svc.cluster.local`. TLS to it trusts
    /// the tenant's enrolled Studio CA, as the Studio authorization call does; requests
    /// still name the public issuer host, and tokens are verified against the public
    /// issuer. A tenant without an enrolled Studio CA, or whose in-cluster route fails,
    /// uses the public address. Absent, the public address is used.
    #[serde(default)]
    pub tenant_issuer_transport_origin_template: Option<String>,
    /// When set, only these team namespaces use
    /// `tenant_issuer_transport_origin_template`; the rest keep the public address.
    /// Absent, every tenant uses it.
    #[serde(default)]
    pub tenant_issuer_transport_namespaces: Option<BTreeSet<String>>,
    /// Local installs only: owner images kept as archives and loaded into Docker by
    /// the first sandbox created from them ([`crate::local_image`]). Absent, every
    /// owner image must already be in the runtime.
    #[serde(default)]
    pub local_images: Option<crate::local_image::LocalImages>,
    /// Expected audience of the provisioner's Google ID token. May be empty when
    /// `local_provisioner_token_file` or `provisioner_token_file` replaces the Google path.
    #[serde(default)]
    pub google_audience: String,
    /// Allowlisted Google service accounts. May be empty when
    /// a provisioner token file is set.
    #[serde(default)]
    pub provisioner_emails: BTreeSet<String>,
    /// Absolute path of an owner-only file holding the single local provisioner
    /// bearer token, for one Mac installation with no Google identity. Allowed only
    /// in the local profile on a loopback listener; when set it is the only
    /// provisioner credential and Google ID tokens are refused.
    #[serde(default)]
    pub local_provisioner_token_file: Option<PathBuf>,
    /// Dedicated control-plane bearer token for a hosted installation behind
    /// its private TLS boundary. Replaces Google provisioner authentication.
    /// The file must be absolute, owner-only, and separate from tenant credentials.
    #[serde(default)]
    pub provisioner_token_file: Option<PathBuf>,
    pub state_dir: PathBuf,
    pub service_identity_file: PathBuf,
    pub policy_identity_file: PathBuf,
    pub private_ca_file: PathBuf,
    pub admin_client_cert_file: PathBuf,
    pub admin_client_key_file: PathBuf,
    #[serde(default = "default_recheck")]
    pub authorization_recheck_seconds: u64,
    /// The platform GitHub App this service alone holds the key of, for every
    /// tenant's Studio. Absent, the GitHub routes answer `github_not_configured`.
    #[serde(default)]
    pub github_app: Option<GitHubAppConfig>,
    /// The App loaded from `github_app` at startup.
    #[serde(skip)]
    pub github: Option<std::sync::Arc<system_github_authority::App>>,
    /// Test-only GitHub API host override for key-mode tests where `github` is `None`.
    /// Never read from configuration and read only by test builds. It is present in
    /// every build because the shared fixture (`tests/proxy.rs`) builds a `Config` both
    /// inside this crate's tests and as an integration test against the plain library.
    #[serde(skip)]
    #[doc(hidden)]
    pub github_api_override: Option<String>,
}
fn default_recheck() -> u64 {
    30
}

/// Who GitHub sees calling for every App this service holds.
pub(crate) const GITHUB_USER_AGENT: &str = "hamster-system-sandbox-access";

/// The App's public identity and its privately mounted secrets.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitHubAppConfig {
    pub app_id: u64,
    pub client_id: String,
    /// The App's URL name, which Studios link to for installing it.
    pub slug: String,
    /// The one `https://<host>/api/v1/github/callback` every Studio's GitHub
    /// authorization returns through. Absent, each Studio uses its own.
    #[serde(default)]
    pub callback_url: Option<String>,
    /// Absolute path of an owner-only file holding the App's RSA private key PEM.
    pub private_key_file: PathBuf,
    /// Absolute path of an owner-only file holding the App's OAuth client secret.
    pub client_secret_file: PathBuf,
    #[serde(default = "default_github_api")]
    pub api_url: String,
    #[serde(default = "default_github_web")]
    pub web_url: String,
}
fn default_github_api() -> String {
    system_github_authority::DEFAULT_API.into()
}
fn default_github_web() -> String {
    system_github_authority::DEFAULT_WEB.into()
}
impl GitHubAppConfig {
    pub fn load(&self) -> anyhow::Result<system_github_authority::App> {
        ensure!(
            system_github_authority::valid_slug(&self.slug),
            "GitHub App slug must be the App's URL name"
        );
        if let Some(callback) = &self.callback_url {
            system_github_authority::check_shared_callback(callback)
                .map_err(|why| anyhow::anyhow!("GitHub App callback URL {why}"))?;
        }
        let private = |path: &std::path::Path, name: &str| -> anyhow::Result<String> {
            ensure!(
                path.is_absolute(),
                "GitHub App {name} path must be absolute"
            );
            let metadata =
                std::fs::metadata(path).with_context(|| format!("read GitHub App {name}"))?;
            {
                use std::os::unix::fs::PermissionsExt;
                ensure!(
                    metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
                    "GitHub App {name} must be an owner-only file"
                );
            }
            Ok(std::fs::read_to_string(path)
                .with_context(|| format!("read GitHub App {name}"))?
                .trim()
                .to_owned())
        };
        system_github_authority::App::new(system_github_authority::Config {
            app_id: self.app_id,
            client_id: self.client_id.clone(),
            slug: self.slug.clone(),
            callback_url: self.callback_url.clone(),
            client_secret: private(&self.client_secret_file, "client secret")?,
            private_key_pem: private(&self.private_key_file, "private key")?,
            api: self.api_url.clone(),
            web: self.web_url.clone(),
            user_agent: GITHUB_USER_AGENT.into(),
        })
        .map_err(|error| anyhow::anyhow!("invalid GitHub App: {error}"))
    }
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
        let mut config: Self =
            serde_json::from_slice(&std::fs::read(path).context("read configuration")?)?;
        if let Some(path) = std::env::var_os("PLATFORM_ACCESS_TOKEN_FILE") {
            let path = PathBuf::from(path);
            ensure!(
                config
                    .provisioner_token_file
                    .as_ref()
                    .is_none_or(|configured| configured == &path),
                "provisioner token file is configured inconsistently"
            );
            config.provisioner_token_file = Some(path);
        }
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
        let github = config
            .github_app
            .as_ref()
            .map(|app| app.load().map(std::sync::Arc::new))
            .transpose()?;
        let loaded = Self {
            network_profile,
            owner_policies,
            github,
            ..config
        };
        let config = loaded;
        config.validate()?;
        Ok(config)
    }
    /// This configuration with one tenant's own owner images in place of the
    /// operator images, on every runtime. Refused unless the operator set a
    /// repository ceiling, every image is digest-pinned inside it, and the images
    /// name exactly the owner templates of each configured runtime.
    pub fn with_owner_images(&self, images: &crate::store::OwnerImages) -> anyhow::Result<Self> {
        let repository = self
            .owner_image_repository
            .as_deref()
            .context("tenant owner images are not enabled")?;
        let mut required = OWNER_TEMPLATES.map(str::to_owned).to_vec();
        required.sort_unstable();
        let check = |selected: &std::collections::BTreeMap<String, String>| -> anyhow::Result<()> {
            ensure!(
                selected.keys().cloned().collect::<Vec<_>>() == required,
                "tenant owner images must name exactly the owner templates"
            );
            for image in selected.values() {
                validate_image(image, false)?;
                let name = image.split_once("@sha256:").map_or("", |(name, _)| name);
                ensure!(
                    name.strip_prefix(repository)
                        .and_then(|rest| rest.strip_prefix('/'))
                        .is_some_and(|rest| !rest.is_empty()
                            && !rest.contains('/')
                            && !rest.contains(':')),
                    "tenant owner image is outside the operator repository"
                );
            }
            Ok(())
        };
        check(&images.docker)?;
        let mut config = self.clone();
        for placement in &mut config.owner_placements {
            placement.image = images.docker[&placement.template].clone();
        }
        match (config.standard_runtime.as_mut(), images.standard.as_ref()) {
            (None, None) => {}
            (Some(runtime), Some(standard)) => {
                check(standard)?;
                for placement in &mut runtime.owner_placements {
                    placement.image = standard[&placement.template].clone();
                }
            }
            _ => anyhow::bail!("tenant owner images must match the configured runtimes"),
        }
        Ok(config)
    }
    /// This configuration with one tenant's own standard owner policies accepted
    /// beside the operator's, never in their place. Refused unless the normal
    /// runtime is configured and the policies name exactly the owner templates,
    /// one or two each; a policy that does not parse or validate is refused as
    /// [`UnreadableOwnerPolicy`].
    pub fn with_owner_policies(
        &self,
        policies: &crate::store::OwnerPolicies,
    ) -> anyhow::Result<Self> {
        let mut config = self.clone();
        let runtime = config
            .standard_runtime
            .as_mut()
            .context("tenant owner policies need the normal runtime")?;
        let mut required = OWNER_TEMPLATES.map(str::to_owned).to_vec();
        required.sort_unstable();
        ensure!(
            policies.standard.keys().cloned().collect::<Vec<_>>() == required,
            "tenant owner policies must name exactly the owner templates"
        );
        for (template, texts) in &policies.standard {
            ensure!(
                (1..=2).contains(&texts.len()),
                "tenant owner policies hold one or two policies per template"
            );
            for text in texts {
                let bytes = system_sandbox_placement_policy::SandboxPolicy::parse(text)
                    .context(UnreadableOwnerPolicy)?
                    .canonical();
                crate::policy::validate_owner_policy(
                    &bytes,
                    system_provider_library::ExecutionScope::Process,
                    None,
                )
                .context(UnreadableOwnerPolicy)?;
                runtime.owner_policies.push((template.clone(), bytes));
            }
        }
        Ok(config)
    }
    /// The installation-owned templates the lifecycle owner may place.
    pub fn placements(&self) -> impl Iterator<Item = Placement<'_>> {
        self.owner_placements.iter().map(|placement| Placement {
            template: &placement.template,
            image: &placement.image,
            resources: placement.resources,
        })
    }
    /// Resolve an explicitly configured placement, or a size the operator declared
    /// for one (`<template>-<size>`), which keeps the base image and takes the size's
    /// CPU and memory.
    pub fn placement<'a>(&'a self, template: &'a str) -> Option<Placement<'a>> {
        if let Some(placement) = self
            .placements()
            .find(|placement| placement.template == template)
        {
            return Some(placement);
        }
        let (base, size) = crate::sizes::SandboxSize::split(template)?;
        let owner = self
            .owner_placements
            .iter()
            .find(|owner| owner.template == base && owner.sizes.contains(&size))?;
        Some(Placement {
            template,
            image: &owner.image,
            resources: size.profile(),
        })
    }
    /// Every sized template the operator declared, for removal with the base ones.
    pub fn sized_templates(&self) -> impl Iterator<Item = String> + '_ {
        self.owner_placements
            .iter()
            .flat_map(OwnerPlacement::sized_templates)
    }
    /// The standard image used by Delivery threads on this runtime.
    pub(crate) fn thread_image(&self) -> Option<&str> {
        self.placement(THREAD_TEMPLATE)
            .map(|placement| placement.image)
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
        if let Some(images) = &self.local_images {
            ensure!(
                local
                    && images.docker_cli.is_absolute()
                    && images.docker_socket.is_absolute()
                    && images.archives.iter().all(|(image, archive)| {
                        archive.is_absolute()
                            && self.placements().any(|placement| placement.image == image)
                    }),
                "local_images needs the local profile, absolute paths and an owner placement image for each archive"
            );
        }
        if let Some(repository) = &self.owner_image_repository {
            ensure!(
                self.deployment_profile == DeploymentProfile::Hosted
                    && repository.split('/').count() == 3
                    && repository.len() <= 256
                    && repository.split('/').all(|part| {
                        !part.is_empty()
                            && part.bytes().all(|b| {
                                b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)
                            })
                    }),
                "owner_image_repository must be one hosted host/project/repository"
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
        let mut required = OWNER_TEMPLATES.to_vec();
        required.sort_unstable();
        ensure!(
            templates == required,
            "owner_placements must define exactly the thread-minion and team-workspace templates"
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
                    || (placement.resources.reservation().is_some()
                        && self.deployment_profile == DeploymentProfile::Hosted
                        && self.selected_runtime == crate::runtime::Runtime::Standard)
                    || (placement.resources == SandboxResourceProfile::Hosted2Cpu4Gib
                        && self.deployment_profile == DeploymentProfile::Hosted
                        && self.selected_runtime == crate::runtime::Runtime::Docker)
                    || (placement.resources == SandboxResourceProfile::Standalone32Cpu128Gib
                        && self.deployment_profile == DeploymentProfile::Standalone),
                "owner placements require owner-4cpu-8gib, owner-4cpu-8gib-reserve-1cpu-4gib for the hosted normal runtime, hosted-2cpu-4gib for hosted Docker, or standalone-32cpu-128gib on a standalone host"
            );
            ensure!(
                placement.policy_file.is_absolute(),
                "owner policy paths must be absolute"
            );
            // Sizes step from the Standard base. A standalone Docker guest already has
            // the host's whole VM profile as its ceiling, so it declares none.
            let mut sizes = placement.sizes.clone();
            sizes.sort_unstable();
            sizes.dedup();
            ensure!(
                placement.sizes.is_empty()
                    || ((placement.resources == SandboxResourceProfile::Owner4Cpu8Gib
                        || placement.resources.reservation().is_some())
                        && sizes.len() == placement.sizes.len()
                        && !sizes.contains(&crate::sizes::SandboxSize::Standard)),
                "owner sizes need an owner-4cpu-8gib base and distinct sizes other than standard"
            );
        }
        for profile in [
            SandboxResourceProfile::Owner2Cpu4Gib,
            SandboxResourceProfile::Owner8Cpu16Gib,
            SandboxResourceProfile::Owner8Cpu32Gib,
        ] {
            ensure!(
                self.sandbox_resource_profile != profile
                    && self
                        .owner_placements
                        .iter()
                        .all(|placement| placement.resources != profile),
                "sized owner profiles are declared through an owner placement's sizes"
            );
        }
        ensure!(
            self.sandbox_resource_profile != SandboxResourceProfile::Owner4Cpu8Gib
                && self.sandbox_resource_profile.reservation().is_none(),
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
            self.github_app.is_some() == self.github.is_some(),
            "the GitHub App must be loaded before startup"
        );
        ensure!(
            (1..=30).contains(&self.authorization_recheck_seconds),
            "authorization recheck must be within 30 seconds"
        );
        if local {
            ensure!(
                self.listen.ip().is_loopback(),
                "the local profile listens only on loopback"
            );
            local_issuer_url(&self.issuer)?;
            for endpoint in [&self.gateway_endpoint, &self.studio_endpoint_template] {
                loopback_url(endpoint)?;
            }
            ensure!(
                self.studio_endpoint_template
                    .ends_with("/internal/sandbox/authorize"),
                "fixed Studio authorization path required"
            );
        } else {
            for endpoint in [&self.issuer, &self.gateway_endpoint] {
                secure_url(endpoint)?;
            }
            if !self.google_audience.is_empty() {
                secure_url(&self.google_audience)?;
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
        if let Some(template) = &self.tenant_issuer_transport_origin_template {
            ensure!(
                template.matches("{team_namespace}").count() == 1 && !template.contains("{tenant}"),
                "the tenant issuer transport origin needs one {{team_namespace}} placeholder"
            );
            system_identity::Authority::new("https://identity.example", None)?
                .with_transport_origin(
                    &tenant_issuer_transport_origin(template, "team-example"),
                    None,
                )
                .context(
                    "the tenant issuer transport origin must be an HTTPS .svc.cluster.local origin",
                )?;
        }
        ensure!(
            !self.audience.is_empty() && self.audience.len() <= 256,
            "invalid gateway audience"
        );
        ensure!(
            self.service_identity_file.is_absolute() && self.policy_identity_file.is_absolute(),
            "private service identity files must be absolute"
        );
        if let Some(path) = &self.provisioner_token_file {
            ensure!(
                self.deployment_profile == DeploymentProfile::Hosted
                    && self.local_provisioner_token_file.is_none()
                    && self.google_audience.is_empty()
                    && self.provisioner_emails.is_empty(),
                "a hosted provisioner token must be the installation's only provisioner credential"
            );
            ensure!(
                path.is_absolute(),
                "hosted provisioner token path must be absolute"
            );
            ensure!(
                ![
                    &self.service_identity_file,
                    &self.policy_identity_file,
                    &self.admin_client_cert_file,
                    &self.admin_client_key_file,
                    &self.private_ca_file
                ]
                .contains(&path),
                "hosted provisioner token must use a dedicated private file"
            );
        } else if let Some(path) = &self.local_provisioner_token_file {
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
            sizes: Vec::new(),
        });
    }
    (placements, policies)
}

fn local_issuer_url(value: &str) -> anyhow::Result<()> {
    if loopback_url(value).is_ok() || secure_url(value).is_ok() {
        return Ok(());
    }
    anyhow::bail!("loopback or HTTPS issuer without credentials required");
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
/// The origin of one tenant's identity service under `template`
/// ([`Config::tenant_issuer_transport_origin_template`]).
pub(crate) fn tenant_issuer_transport_origin(template: &str, team_namespace: &str) -> String {
    template.replace("{team_namespace}", team_namespace)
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
    async fn tenant_issuer_transport_is_an_in_cluster_https_origin_per_team_namespace() {
        let fixture = crate::test_fixture::fixture().await;
        let with = |template: &str| super::Config {
            tenant_issuer_transport_origin_template: Some(template.into()),
            ..fixture.app.config.as_ref().clone()
        };
        let template = "https://studio-internal.{team_namespace}.svc.cluster.local";
        with(template).validate().expect("in-cluster tenant origin");
        assert_eq!(
            super::tenant_issuer_transport_origin(template, "team-a"),
            "https://studio-internal.team-a.svc.cluster.local"
        );
        for template in [
            "https://studio-internal.team-a.svc.cluster.local",
            "https://studio-internal.{tenant}.svc.cluster.local",
            "https://{team_namespace}.{team_namespace}.svc.cluster.local",
            "http://studio-internal.{team_namespace}.svc.cluster.local",
            "https://studio-internal.{team_namespace}.svc.cluster.local/path",
            "https://studio-internal.{team_namespace}.example",
        ] {
            assert!(with(template).validate().is_err(), "{template}");
        }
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

    #[tokio::test]
    async fn only_the_hosted_normal_runtime_may_reserve_less_than_the_limit() {
        let fixture = crate::test_fixture::fixture().await;
        let mut config = fixture.app.config.as_ref().clone();
        let shared: super::SandboxResourceProfile =
            serde_json::from_str("\"owner-4cpu-8gib-reserve-1cpu-4gib\"").expect("profile");
        for owner in &mut config.owner_placements {
            owner.resources = shared;
        }
        let refusal = |config: &super::Config| {
            config
                .validate()
                .expect_err("whole reservation required")
                .to_string()
        };
        assert!(refusal(&config).contains("owner placements require"));
        config.selected_runtime = crate::runtime::Runtime::Standard;
        config.validate().expect("hosted normal runtime");
        // Declared sizes stay valid on this base and reserve their whole limit.
        config.owner_placements[0].sizes = vec![crate::sizes::SandboxSize::Large];
        config.validate().expect("declared sizes");
        let large = format!("{}-large", config.owner_placements[0].template);
        let large = config.placement(&large).expect("declared size").resources;
        assert_eq!(large, super::SandboxResourceProfile::Owner8Cpu16Gib);
        assert_eq!(large.reservation(), None);
        config.sandbox_resource_profile = shared;
        assert!(refusal(&config).contains("only for owner placements"));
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
        });
        std::fs::write(&config, serde_json::to_vec(&value).expect("configuration"))
            .expect("config");
        let loaded = super::Config::load(&config).expect("operator configuration");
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
mod github_app_tests {
    use super::GitHubAppConfig;

    fn config(slug: &str, callback_url: Option<&str>) -> GitHubAppConfig {
        serde_json::from_value(serde_json::json!({
            "app_id": 7,
            "client_id": "Iv1.hamster",
            "slug": slug,
            "callback_url": callback_url,
            "private_key_file": "/nonexistent/github/private-key",
            "client_secret_file": "/nonexistent/github/client-secret",
        }))
        .expect("github_app")
    }

    fn refusal(config: &GitHubAppConfig) -> String {
        match config.load() {
            Ok(_) => panic!("loaded an App from missing files"),
            Err(error) => error.to_string(),
        }
    }

    #[test]
    fn the_slug_is_required_and_must_be_a_url_name() {
        let missing = serde_json::from_value::<GitHubAppConfig>(serde_json::json!({
            "app_id": 7,
            "client_id": "Iv1.hamster",
            "private_key_file": "/k",
            "client_secret_file": "/s",
        }));
        assert!(missing.is_err());
        for slug in ["", "hamster app", "hamster/app", "hamster?"] {
            assert!(refusal(&config(slug, None)).contains("slug"), "{slug:?}");
        }
        // A valid slug and no callback pass on to the App's private files.
        assert!(refusal(&config("hamster-system-dev", None)).starts_with("read GitHub App"));
    }

    #[test]
    fn the_callback_is_an_exact_https_github_callback() {
        let shared = "https://tryhamster.dev/api/v1/github/callback";
        assert!(refusal(&config("hamster", Some(shared))).starts_with("read GitHub App"));
        for callback in [
            "tryhamster.dev/api/v1/github/callback",
            "http://tryhamster.dev/api/v1/github/callback",
            "https://tryhamster.dev/api/v1/github/other",
            "https://tryhamster.dev/api/v1/github/callback?next=x",
            "https://tryhamster.dev/api/v1/github/callback#x",
            "https://user@tryhamster.dev/api/v1/github/callback",
        ] {
            assert!(
                refusal(&config("hamster", Some(callback))).contains("callback URL"),
                "{callback}"
            );
        }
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
mod owner_policy_tests {
    use super::*;
    use crate::store::OwnerPolicies;

    const RELEASE: &str = "version: 1\nnetwork_policies:\n  npm_registry:\n    name: npm_registry\n    binaries:\n      - path: /usr/local/bin/node\n    endpoints:\n      - host: registry.npmjs.org\n        port: 443\n        protocol: rest\n        access: read-only\n        enforcement: enforce\n";

    fn policies(thread: &[&str]) -> OwnerPolicies {
        OwnerPolicies {
            standard: [
                ("thread-minion", thread),
                ("team-workspace", [RELEASE].as_slice()),
            ]
            .into_iter()
            .map(|(template, texts)| {
                (
                    template.to_owned(),
                    texts.iter().map(|text| (*text).to_owned()).collect(),
                )
            })
            .collect(),
        }
    }

    fn canonical(text: &str) -> Vec<u8> {
        system_sandbox_placement_policy::SandboxPolicy::parse(text)
            .expect("policy")
            .canonical()
    }

    #[tokio::test]
    async fn tenant_policies_are_appended_to_the_operators_never_in_their_place() {
        let fixture = crate::test_fixture::fixture().await;
        let mut config = fixture.app.config.as_ref().clone();
        // Without the normal runtime there is nothing to add them to.
        assert!(config.with_owner_policies(&policies(&[RELEASE])).is_err());
        config.standard_runtime = Some(crate::runtime::StandardRuntime {
            gateway_endpoint: fixture.standard_endpoint.clone(),
            sandbox_image: config.sandbox_image.clone(),
            sandbox_resource_profile: config.sandbox_resource_profile,
            owner_placements: config.owner_placements.clone(),
            owner_policies: config.owner_policies.clone(),
        });
        let operator = config.owner_policies.clone();
        let applied = RELEASE.replace("registry.npmjs.org", "registry.yarnpkg.com");
        let tenant = config
            .with_owner_policies(&policies(&[RELEASE, applied.as_str()]))
            .expect("tenant policies");
        let mut expected = operator.clone();
        expected.extend([
            ("team-workspace".to_owned(), canonical(RELEASE)),
            ("thread-minion".to_owned(), canonical(RELEASE)),
            ("thread-minion".to_owned(), canonical(&applied)),
        ]);
        assert_eq!(
            tenant
                .standard_runtime
                .as_ref()
                .expect("normal runtime")
                .owner_policies,
            expected
        );
        // The Docker runtime and the configuration it came from are unchanged.
        assert_eq!(tenant.owner_policies, operator);
        assert_eq!(
            config
                .standard_runtime
                .as_ref()
                .expect("normal runtime")
                .owner_policies,
            operator
        );
        let unreadable = config
            .with_owner_policies(&policies(&["version: 1\nnetwork_middlewares: {}\n"]))
            .expect_err("unknown policy field");
        assert!(unreadable.downcast_ref::<UnreadableOwnerPolicy>().is_some());
        let shape = config
            .with_owner_policies(&policies(&[RELEASE, RELEASE, RELEASE]))
            .expect_err("three policies");
        assert!(shape.downcast_ref::<UnreadableOwnerPolicy>().is_none());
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
            owner_image_repository: None,
            image_read: None,
            ..fixture.app.config.as_ref().clone()
        }
    }

    #[tokio::test]
    async fn only_a_local_install_loads_placement_images_on_first_use() {
        let mut config = local().await;
        let image = config.thread_image().expect("thread placement").to_owned();
        let images = |image: &str| crate::local_image::LocalImages {
            docker_cli: "/usr/bin/docker".into(),
            docker_socket: "/var/run/docker.sock".into(),
            archives: [(image.to_owned(), "/state/thread-minion.tar.gz".into())].into(),
        };
        config.local_images = Some(images(&image));
        config.validate().expect("a local placement image");
        config.local_images = Some(images("sha256:not-a-placement"));
        assert!(config.validate().is_err(), "an archive for no placement");
        config.local_images = Some(images(&image));
        config.deployment_profile = DeploymentProfile::Standalone;
        assert!(config.validate().is_err(), "a Standalone deployment");
    }

    #[tokio::test]
    async fn owner_placements_declare_named_sizes_from_the_standard_base() {
        use crate::sizes::SandboxSize;
        let mut config = local().await;
        let thread = config
            .owner_placements
            .iter_mut()
            .find(|placement| placement.template == THREAD_TEMPLATE)
            .expect("thread placement");
        thread.sizes = vec![SandboxSize::Large, SandboxSize::ExtraLarge];
        let image = thread.image.clone();
        config.validate().expect("declared sizes");
        let large = config
            .placement("thread-minion-large")
            .expect("declared size");
        assert_eq!(
            (large.template, large.image, large.resources),
            (
                "thread-minion-large",
                image.as_str(),
                SandboxResourceProfile::Owner8Cpu16Gib
            )
        );
        assert!(config.placement("thread-minion-small").is_none());
        assert!(config.placement("team-workspace-large").is_none());
        assert_eq!(
            config.sized_templates().collect::<Vec<_>>(),
            ["thread-minion-large", "thread-minion-extra-large"]
        );
        // Admission takes a sized template with exactly its base policy.
        let rules = crate::policy::OwnerRules::from_config(&config);
        let base = rules
            .policies
            .iter()
            .find(|(template, _)| template == THREAD_TEMPLATE)
            .map(|(_, bytes)| bytes.clone());
        assert!(base.is_some());
        assert!(
            rules
                .policies
                .iter()
                .any(|(template, bytes)| template == "thread-minion-large"
                    && Some(bytes) == base.as_ref())
        );
        for refused in [
            vec![SandboxSize::Standard],
            vec![SandboxSize::Large, SandboxSize::Large],
        ] {
            let mut bad = config.clone();
            bad.owner_placements[0].sizes = refused;
            assert!(bad.validate().is_err());
        }
        let mut bad = config.clone();
        bad.owner_placements[0].resources = SandboxResourceProfile::Owner8Cpu16Gib;
        bad.owner_placements[0].sizes.clear();
        assert!(
            bad.validate().is_err(),
            "sized profiles come only from sizes"
        );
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

    #[tokio::test]
    async fn local_profile_accepts_loopback_or_https_custom_domain_issuer() {
        let base = local().await;
        for valid_issuer in [
            "http://127.0.0.1:17481",
            "http://localhost:17481",
            "https://hamster.example.com",
            "https://team.trycloudflare.com",
        ] {
            Config {
                issuer: valid_issuer.into(),
                ..base.clone()
            }
            .validate()
            .unwrap_or_else(|err| panic!("expected {valid_issuer} to be valid: {err}"));
        }
        for invalid_issuer in [
            "http://hamster.example.com",
            "https://user:pass@hamster.example.com",
            "https://hamster.example.com?foo=bar",
            "https://hamster.example.com#frag",
            "ftp://hamster.example.com",
        ] {
            assert!(
                Config {
                    issuer: invalid_issuer.into(),
                    ..base.clone()
                }
                .validate()
                .is_err(),
                "expected {invalid_issuer} to be rejected"
            );
        }
        assert!(
            Config {
                gateway_endpoint: "https://gateway.example.com".into(),
                ..base.clone()
            }
            .validate()
            .is_err(),
            "local gateway_endpoint must remain loopback"
        );
        assert!(
            Config {
                studio_endpoint_template: "https://hamster.example.com/internal/sandbox/authorize"
                    .into(),
                ..base
            }
            .validate()
            .is_err(),
            "local studio_endpoint_template must remain loopback"
        );
    }
}
