//! Strict, operator-enrolled destinations; user requests cannot choose an upstream.
use crate::policy::lower_hex;
use anyhow::{Context, ensure};
use serde::Deserialize;
use std::{collections::HashMap, path::Path, sync::Arc};
use url::Url;
use uuid::Uuid;

#[derive(Clone, Copy, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum DeploymentProfile {
    #[default]
    Hosted,
    Standalone,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    schema_version: u32,
    #[serde(default)]
    deployment_profile: DeploymentProfile,
    #[serde(default)]
    instance_id: Option<String>,
    domain: String,
    #[serde(default = "default_preview_host_prefix")]
    preview_host_prefix: String,
    /// Set only by the tenant-env source; a file config previews on `domain`.
    #[serde(skip)]
    tenant_preview_domain: Option<String>,
    access_origin: String,
    access_ca_pem: String,
    #[serde(default)]
    snapshot_registry: Option<String>,
    tenants: Vec<TenantInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TenantInput {
    tenant_id: String,
    origin: String,
    studio_origin: String,
    studio_ca_pem: String,
    service_identity_file: String,
    workspace_id: String,
    sandbox_image: String,
    workload_template: String,
    workload_template_version: String,
    #[serde(default)]
    docker_sandbox_image: Option<String>,
    #[serde(default)]
    docker_workload_template: Option<String>,
    #[serde(default)]
    docker_workload_template_version: Option<String>,
    #[serde(default)]
    owner_workloads: Vec<OwnerWorkloadInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerWorkloadInput {
    sandbox_image: String,
    workload_template: String,
    workload_template_version: String,
}

/// Validated platform destinations with independently enrolled tenant credentials.
pub struct Config {
    pub(crate) deployment_profile: DeploymentProfile,
    /// The domain of the per-preview `<prefix>-<32 hex>` hosts that serve app
    /// traffic. Tenant origins, which serve the control API and open page, stay
    /// on the enrolled tenant domain.
    pub(crate) preview_domain: String,
    pub(crate) preview_host_prefix: String,
    pub(crate) access_origin: String,
    pub(crate) access_ca: String,
    pub(crate) tenants: HashMap<String, Arc<Tenant>>,
}

/// Hosted tenant previews live on their own site, so app code never shares a
/// site with a tenant origin.
const TENANT_PREVIEW_DOMAIN: &str = "tryhamster.io";

fn default_preview_host_prefix() -> String {
    "pv".into()
}

/// Tenant-env preview traffic must remain cross-site from trusted tenant traffic.
fn validate_tenant_domains(tenant: &str, preview: &str) -> anyhow::Result<()> {
    for domain in [tenant, preview] {
        let parsed = origin(&format!("https://{domain}"))?;
        ensure!(
            parsed.host_str() == Some(domain)
                && matches!(parsed.host(), Some(url::Host::Domain(_)))
                && domain.len() <= 253
                && domain.split('.').all(crate::policy::sandbox_name),
            "invalid tenant or preview domain"
        );
    }
    let tenant_site = psl::domain_str(tenant).context("invalid tenant domain")?;
    let preview_site = psl::domain_str(preview).context("invalid preview domain")?;
    ensure!(
        tenant_site != preview_site,
        "tenant and preview domains must belong to different registrable sites"
    );
    Ok(())
}

/// One private tenant target; credentials are deliberately excluded from diagnostics.
pub(crate) struct Tenant {
    pub id: String,
    pub origin: String,
    pub studio_origin: String,
    pub http: reqwest::Client,
    pub identity: system_identity::ServiceClient,
    pub workspace: String,
    pub image: String,
    pub template: String,
    pub version: u64,
    pub docker: Option<Workload>,
    pub owner_workloads: Vec<Workload>,
    pub snapshot_prefixes: Vec<String>,
}

#[derive(PartialEq, Eq)]
pub(crate) struct Workload {
    image: String,
    template: String,
    version: u64,
}

impl Tenant {
    pub(crate) fn workload_matches(&self, image: &str, template: &str, version: &str) -> bool {
        (self.image == image && self.template == template && self.version.to_string() == version)
            || self.docker.as_ref().is_some_and(|docker| {
                docker.image == image
                    && docker.template == template
                    && docker.version.to_string() == version
            })
            || self.owner_workloads.iter().any(|owner| {
                owner.image == image
                    && owner.template == template
                    && owner.version.to_string() == version
            })
    }

    /// Whether any thread sandbox image can pass `project_image_matches`.
    pub(crate) fn runs_threads(&self) -> bool {
        !self.snapshot_prefixes.is_empty()
            || self
                .owner_workloads
                .iter()
                .any(|owner| owner.template == "thread-minion")
    }

    /// Whether `image` is digest-pinned in a repository that an enrolled
    /// `template` owner workload names. Access places owner sandboxes only from
    /// its own operator-configured templates, each build publishes new digests in
    /// the same repositories, and a retained owner sandbox keeps the image of the
    /// build that placed it.
    pub(crate) fn owner_image_matches(&self, template: &str, image: &str) -> bool {
        image
            .rsplit_once("@sha256:")
            .is_some_and(|(repository, hash)| {
                lower_hex(hash, 64)
                    && self.owner_workloads.iter().any(|owner| {
                        owner.template == template
                            && owner
                                .image
                                .rsplit_once("@sha256:")
                                .is_some_and(|(enrolled, _)| enrolled == repository)
                    })
            })
    }

    /// A thread sandbox placed from a project template runs either an image of an
    /// enrolled `thread-minion` repository or this project's recorded snapshot
    /// `<prefix>/<tenant>/<project>@sha256:<64 lowercase hex>`.
    pub(crate) fn project_image_matches(&self, image: &str, project: Uuid) -> bool {
        self.owner_image_matches("thread-minion", image)
            || self.snapshot_prefixes.iter().any(|prefix| {
                image
                    .strip_prefix(&format!(
                        "{prefix}/{}/{}@sha256:",
                        self.id,
                        project.hyphenated()
                    ))
                    .is_some_and(|hash| lower_hex(hash, 64))
            })
    }
}

fn owner_workload(value: OwnerWorkloadInput) -> anyhow::Result<Workload> {
    let (repository, hash) = value
        .sandbox_image
        .rsplit_once("@sha256:")
        .context("invalid owner image")?;
    let version = value
        .workload_template_version
        .parse::<u64>()
        .context("invalid owner template version")?;
    ensure!(
        !repository.is_empty()
            && !repository.chars().any(char::is_whitespace)
            && hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && matches!(
                value.workload_template.as_str(),
                "thread-minion" | "team-workspace"
            )
            && version > 0
            && version.to_string() == value.workload_template_version,
        "invalid owner workload"
    );
    Ok(Workload {
        image: value.sandbox_image,
        template: value.workload_template,
        version,
    })
}

pub(crate) fn private_file(path: &Path, max: u64) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let before = path
        .symlink_metadata()
        .context("private file unavailable")?;
    ensure!(
        path.is_absolute()
            && before.is_file()
            && before.permissions().mode() & 0o077 == 0
            && before.len() <= max,
        "private regular file required"
    );
    // Opening through /proc is unnecessary: O_NOFOLLOW and device/inode equality
    // bind the lstat result to the actual descriptor before any byte is trusted.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .context("private file unavailable")?;
    let actual = file.metadata().context("private file unavailable")?;
    ensure!(
        actual.is_file()
            && actual.dev() == before.dev()
            && actual.ino() == before.ino()
            && actual.permissions().mode() & 0o077 == 0
            && actual.len() <= max,
        "private file changed"
    );
    let mut payload = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut payload)
        .context("private file unavailable")?;
    ensure!(payload.len() as u64 == actual.len(), "private file changed");
    Ok(payload)
}

/// Public PEM bundles mounted from ConfigMaps (symlinked, world-readable), read
/// with a bound; `client` validates the content.
fn public_file(path: &str) -> anyhow::Result<String> {
    use std::io::Read;
    ensure!(
        Path::new(path).is_absolute(),
        "absolute trust file required"
    );
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(65_537).read_to_end(&mut bytes))
        .context("trust file unavailable")?;
    String::from_utf8(bytes).context("invalid trust file")
}

fn namespace(tenant_id: &str) -> String {
    if tenant_id.len() <= 55 {
        format!("team-{tenant_id}")
    } else {
        format!("team-{}", &crate::policy::digest(tenant_id)[..24])
    }
}

/// A snapshot repository prefix `<host>[:port]/<path>` without a scheme, tag,
/// digest or trailing slash; the same rule as sandbox-access.
fn validate_registry(registry: &str) -> anyhow::Result<()> {
    ensure!(
        !registry.is_empty()
            && registry.len() <= 255
            && !registry.contains("://")
            && !registry.contains('@')
            && !registry.starts_with('/')
            && !registry.ends_with('/')
            && !registry.contains("//")
            && registry
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._:/-".contains(&b)),
        "snapshot_registry must be a repository prefix such as registry.example/team/snapshots"
    );
    Ok(())
}

/// Access's default snapshot repository for a runtime (sandbox-access
/// `project_snapshot::derived_registry`): the sibling `snapshots` repository of
/// the thread-minion image's parent, so `host/p1/dashboard/thread-minion@sha256:…`
/// trusts `host/p1/snapshots`. An image too shallow to stay inside the
/// operator's namespace derives none.
fn derived_registry(thread_image: &str) -> Option<String> {
    let (repository, _) = thread_image.rsplit_once("@sha256:")?;
    let (parent, name) = repository.rsplit_once('/')?;
    let (grandparent, _) = parent.rsplit_once('/')?;
    let (host, namespace) = grandparent.split_once('/')?;
    if name.is_empty() || host.is_empty() || namespace.is_empty() || namespace.ends_with('/') {
        return None;
    }
    Some(format!("{grandparent}/snapshots"))
}

fn origin(value: &str) -> anyhow::Result<Url> {
    let parsed = Url::parse(value).context("invalid enrolled origin")?;
    ensure!(
        parsed.scheme() == "https"
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.path() == "/"
            && parsed.query().is_none()
            && parsed.fragment().is_none(),
        "invalid enrolled origin"
    );
    Ok(parsed)
}

pub(crate) fn client(pem: &str) -> anyhow::Result<reqwest::Client> {
    ensure!(
        !pem.is_empty() && pem.len() <= 65536 && !pem.contains("PRIVATE KEY"),
        "invalid enrolled trust"
    );
    let certs =
        reqwest::Certificate::from_pem_bundle(pem.as_bytes()).context("invalid enrolled trust")?;
    ensure!(
        !certs.is_empty() && certs.len() <= 16,
        "invalid enrolled trust"
    );
    let builder = certs.into_iter().fold(
        reqwest::Client::builder()
            .tls_built_in_root_certs(false)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(3))
            .timeout(std::time::Duration::from_secs(5)),
        |builder, cert| builder.add_root_certificate(cert),
    );
    builder.build().context("enrolled transport unavailable")
}

impl Config {
    /// Validate native listener boundaries before opening either socket.
    ///
    /// # Errors
    /// Rejects noncanonical standalone listener placement.
    pub fn validate_listeners(&self, control: &str, public: &str) -> anyhow::Result<()> {
        if self.deployment_profile == DeploymentProfile::Standalone {
            ensure!(
                control == "127.0.0.1:17322" && public == "127.0.0.1:17323",
                "fixed standalone preview listeners required"
            );
        }
        Ok(())
    }

    /// Load private files and pin the complete operator-enrolled configuration at startup.
    ///
    /// # Errors
    /// Rejects unknown fields, unsafe files, broad destinations and credential overlap.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let input: Input = serde_json::from_slice(&private_file(path, 1_048_576)?)
            .map_err(|_| anyhow::anyhow!("invalid preview configuration"))?;
        Self::build(input)
    }

    /// Build the one-tenant configuration from the tenant namespace's own
    /// runtime env and mounted identity, with preview prefix `pv-<tenant id>`
    /// on a separate preview domain. `SANDBOX_PREVIEW_TENANT_DOMAIN` defaults to
    /// `tryhamster.dev`; `SANDBOX_PREVIEW_DOMAIN` defaults to `tryhamster.io`.
    /// The runtime identity's issuer must be exactly one host label beneath the
    /// tenant domain. Both domains must belong to different registrable sites.
    ///
    /// A tenant with neither a `thread-minion` owner workload nor a snapshot
    /// registry still starts; its thread previews are refused at launch.
    ///
    /// # Errors
    /// Rejects missing inputs, a release-cohort-shaped tenant id, an issuer on
    /// the preview domain, and everything `load` rejects.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let optional = |key: &str| env(key).filter(|value| !value.is_empty());
        let required = |key: &str| optional(key).with_context(|| format!("{key} is required"));
        let tenant_id = required("SYSTEM_AGENT_OPENSHELL_WORKSPACE")?;
        let preview_host_prefix = format!("pv-{tenant_id}");
        ensure!(
            tenant_id.len() <= 27,
            "tenant id exceeds 27 bytes; its preview host label would exceed 63"
        );
        ensure!(
            crate::policy::cohort_suffix(&preview_host_prefix).is_none(),
            "tenant id is reserved for release cohorts"
        );
        let service_identity_file = required("SYSTEM_SERVICE_IDENTITY_FILE")?;
        let origin = system_identity::ServiceClient::load(Path::new(&service_identity_file))
            .context("invalid tenant identity")?
            .principal()
            .issuer()
            .to_owned();
        let owner_workloads: Vec<OwnerWorkloadInput> =
            optional("SYSTEM_AGENT_OPENSHELL_OWNER_WORKLOADS")
                .map(|raw| serde_json::from_str(&raw))
                .transpose()
                .map_err(|_| anyhow::anyhow!("invalid owner workloads"))?
                .unwrap_or_default();
        let config = Self::build(Input {
            schema_version: 1,
            deployment_profile: DeploymentProfile::Hosted,
            instance_id: None,
            domain: optional("SANDBOX_PREVIEW_TENANT_DOMAIN")
                .unwrap_or_else(|| "tryhamster.dev".into()),
            preview_host_prefix,
            tenant_preview_domain: Some(
                optional("SANDBOX_PREVIEW_DOMAIN").unwrap_or_else(|| TENANT_PREVIEW_DOMAIN.into()),
            ),
            access_origin: required("SYSTEM_AGENT_OPENSHELL_ENDPOINT")?,
            access_ca_pem: public_file(&required("SYSTEM_AGENT_OPENSHELL_CA_FILE")?)?,
            snapshot_registry: optional("SANDBOX_PREVIEW_SNAPSHOT_REGISTRY"),
            tenants: vec![TenantInput {
                studio_origin: format!(
                    "https://studio-internal.{}.svc.cluster.local",
                    namespace(&tenant_id)
                ),
                studio_ca_pem: public_file(&required("SANDBOX_PREVIEW_STUDIO_CA_FILE")?)?,
                service_identity_file,
                workspace_id: tenant_id.clone(),
                tenant_id,
                origin,
                sandbox_image: required("SYSTEM_AGENT_OPENSHELL_IMAGE")?,
                workload_template: required("SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE")?,
                workload_template_version: required(
                    "SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE_VERSION",
                )?,
                docker_sandbox_image: optional("SYSTEM_AGENT_OPENSHELL_DOCKER_IMAGE"),
                docker_workload_template: optional(
                    "SYSTEM_AGENT_OPENSHELL_DOCKER_WORKLOAD_TEMPLATE",
                ),
                docker_workload_template_version: optional(
                    "SYSTEM_AGENT_OPENSHELL_DOCKER_WORKLOAD_TEMPLATE_VERSION",
                ),
                owner_workloads,
            }],
        })?;
        if !config.tenants.values().any(|tenant| tenant.runs_threads()) {
            tracing::warn!(
                "no thread-minion owner workload or snapshot registry is enrolled; thread previews will be refused"
            );
        }
        Ok(config)
    }

    fn build(input: Input) -> anyhow::Result<Self> {
        let standalone = input.deployment_profile == DeploymentProfile::Standalone;
        let domain = origin(&format!("https://{}", input.domain))?;
        ensure!(
            input.schema_version == 1
                && domain.host_str() == Some(input.domain.as_str())
                && matches!(domain.host(), Some(url::Host::Domain(_)))
                && input.domain.contains('.')
                && (standalone
                    || input.tenant_preview_domain.is_some()
                    || input.domain == "tryhamster.dev")
                && crate::policy::preview_prefix(&input.preview_host_prefix)
                && (!standalone || input.preview_host_prefix == "pv")
                && input.tenants.len() <= 128,
            "invalid preview configuration"
        );
        ensure!(
            if standalone {
                input
                    .instance_id
                    .as_deref()
                    .is_some_and(crate::policy::sandbox_name)
            } else {
                input.instance_id.is_none()
            },
            "standalone deployments require an explicit instance_id"
        );
        let access_origin = if standalone {
            "https://127.0.0.1:17321".to_owned()
        } else {
            // Hosted access is the private host under the deployment's internal zone.
            let cohort = crate::policy::cohort_suffix(&input.preview_host_prefix)
                .map(|cohort| format!("-r{cohort}"))
                .unwrap_or_default();
            format!("https://sandbox-access{cohort}.internal.{}", input.domain)
        };
        ensure!(
            input.access_origin == access_origin,
            "invalid access origin"
        );
        ensure!(
            !standalone || input.tenants.len() == 1,
            "one standalone tenant required"
        );
        let preview_domain = if let Some(preview_domain) = input.tenant_preview_domain {
            validate_tenant_domains(&input.domain, &preview_domain)?;
            preview_domain
        } else {
            input.domain.clone()
        };
        if let Some(owner) = crate::policy::prefix_tenant(&input.preview_host_prefix) {
            ensure!(
                matches!(input.tenants.as_slice(), [only] if only.tenant_id == owner),
                "a tenant preview prefix serves exactly that one tenant"
            );
        }
        if let Some(registry) = &input.snapshot_registry {
            validate_registry(registry)?;
        }
        client(&input.access_ca_pem)?;
        let mut tenants = HashMap::new();
        let mut credentials = std::collections::HashSet::new();
        for value in input.tenants {
            ensure!(
                crate::policy::sandbox_name(&value.tenant_id)
                    && value.workspace_id == value.tenant_id
                    && (!standalone
                        || Some(value.tenant_id.as_str()) == input.instance_id.as_deref()),
                "invalid tenant placement"
            );
            let host = value.origin.strip_prefix("https://").unwrap_or_default();
            ensure!(
                preview_domain == input.domain
                    || (host != preview_domain && !host.ends_with(&format!(".{preview_domain}"))),
                "a tenant origin cannot sit on the preview domain"
            );
            let placed = if standalone {
                value.origin == format!("https://{}", input.domain)
            } else {
                // The origin's host label is the team's public slug, not its tenant id.
                host.strip_suffix(&format!(".{}", input.domain))
                    .is_some_and(|label| {
                        crate::policy::sandbox_name(label) && !crate::policy::preview_prefix(label)
                    })
            };
            ensure!(placed, "invalid tenant origin");
            origin(&value.origin)?;
            let studio = origin(&value.studio_origin)?;
            let namespace = namespace(&value.tenant_id);
            let valid_studio = if standalone {
                value.studio_origin == "https://127.0.0.1:17311"
            } else {
                studio.host_str()
                    == Some(format!("studio-internal.{namespace}.svc.cluster.local").as_str())
                    && matches!(studio.port_or_known_default(), Some(443 | 8443))
            };
            ensure!(valid_studio, "invalid studio origin");
            let (image, hash) = value
                .sandbox_image
                .rsplit_once("@sha256:")
                .context("invalid guest image")?;
            ensure!(
                !image.is_empty()
                    && !image.chars().any(char::is_whitespace)
                    && hash.len() == 64
                    && hash
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "invalid guest image"
            );
            let version = value
                .workload_template_version
                .parse::<u64>()
                .ok()
                .filter(|v| *v > 0)
                .context("invalid template version")?;
            ensure!(
                value.workload_template == "system-agent"
                    && version.to_string() == value.workload_template_version,
                "invalid workload template"
            );
            let docker = match (
                value.docker_sandbox_image,
                value.docker_workload_template,
                value.docker_workload_template_version,
            ) {
                (None, None, None) => None,
                (Some(image), Some(template), Some(version)) => {
                    let (repository, hash) = image
                        .rsplit_once("@sha256:")
                        .context("invalid Docker image")?;
                    let revision = version
                        .parse::<u64>()
                        .context("invalid Docker template version")?;
                    ensure!(
                        !repository.is_empty()
                            && !repository.chars().any(char::is_whitespace)
                            && hash.len() == 64
                            && hash
                                .bytes()
                                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                            && template == "system-agent"
                            && revision > 0
                            && revision.to_string() == version,
                        "invalid Docker workload"
                    );
                    Some(Workload {
                        image,
                        template,
                        version: revision,
                    })
                }
                _ => anyhow::bail!("incomplete Docker workload"),
            };
            ensure!(value.owner_workloads.len() <= 4, "too many owner workloads");
            let mut owner_workloads = Vec::new();
            for workload in value.owner_workloads {
                let workload = owner_workload(workload)?;
                ensure!(
                    !owner_workloads.contains(&workload),
                    "duplicate owner workload"
                );
                owner_workloads.push(workload);
            }
            let snapshot_prefixes = match &input.snapshot_registry {
                Some(registry) => vec![registry.clone()],
                None => owner_workloads
                    .iter()
                    .filter(|owner| owner.template == "thread-minion")
                    .filter_map(|owner| derived_registry(&owner.image))
                    .fold(Vec::new(), |mut prefixes, prefix| {
                        if !prefixes.contains(&prefix) {
                            prefixes.push(prefix);
                        }
                        prefixes
                    }),
            };
            let identity =
                system_identity::ServiceClient::load(Path::new(&value.service_identity_file))
                    .context("invalid tenant identity")?;
            ensure!(
                credentials.insert(identity.principal().clone()),
                "overlapping tenant principal"
            );
            let tenant = Arc::new(Tenant {
                id: value.tenant_id,
                origin: value.origin,
                studio_origin: value.studio_origin,
                http: client(&value.studio_ca_pem)?,
                identity,
                workspace: value.workspace_id,
                image: value.sandbox_image,
                template: value.workload_template,
                version,
                docker,
                owner_workloads,
                snapshot_prefixes,
            });
            ensure!(
                tenants.insert(tenant.origin.clone(), tenant).is_none(),
                "duplicate tenant placement"
            );
        }
        Ok(Self {
            deployment_profile: input.deployment_profile,
            preview_domain,
            preview_host_prefix: input.preview_host_prefix,
            access_origin: input.access_origin,
            access_ca: input.access_ca_pem,
            tenants,
        })
    }

    pub(crate) fn tenant(&self, host: &str) -> Option<Arc<Tenant>> {
        self.tenants.get(&format!("https://{host}")).cloned()
    }

    /// The tenant that this service's `pv-<tenant id>` preview hosts serve. A `pv` or
    /// release cohort host names no tenant.
    pub(crate) fn preview_tenant(&self) -> Option<&Tenant> {
        let id = crate::policy::prefix_tenant(&self.preview_host_prefix)?;
        self.tenants
            .values()
            .find(|tenant| tenant.id == id)
            .map(AsRef::as_ref)
    }
}
