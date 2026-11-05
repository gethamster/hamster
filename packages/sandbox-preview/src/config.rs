//! Strict, operator-enrolled destinations; user requests cannot choose an upstream.
use anyhow::{Context, ensure};
use serde::Deserialize;
use std::{collections::HashMap, path::Path, sync::Arc};
use url::Url;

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
    access_origin: String,
    access_ca_pem: String,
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
    pub(crate) domain: String,
    pub(crate) preview_host_prefix: String,
    pub(crate) access_origin: String,
    pub(crate) access_ca: String,
    pub(crate) tenants: HashMap<String, Arc<Tenant>>,
}

fn default_preview_host_prefix() -> String {
    "pv".into()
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
        let standalone = input.deployment_profile == DeploymentProfile::Standalone;
        let domain = origin(&format!("https://{}", input.domain))?;
        ensure!(
            input.schema_version == 1
                && domain.host_str() == Some(input.domain.as_str())
                && matches!(domain.host(), Some(url::Host::Domain(_)))
                && input.domain.contains('.')
                && (standalone || input.domain == "tryhamster.dev")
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
        } else if let Some(cohort) = crate::policy::cohort_suffix(&input.preview_host_prefix) {
            format!("https://sandbox-access-r{cohort}.internal.tryhamster.dev")
        } else {
            "https://sandbox-access.internal.tryhamster.dev".to_owned()
        };
        ensure!(
            input.access_origin == access_origin,
            "invalid access origin"
        );
        ensure!(
            !standalone || input.tenants.len() == 1,
            "one standalone tenant required"
        );
        if crate::policy::cohort_suffix(&input.preview_host_prefix).is_none()
            && let Some(owner) = input.preview_host_prefix.strip_prefix("pv-")
        {
            ensure!(
                matches!(input.tenants.as_slice(), [only] if only.tenant_id == owner),
                "a tenant preview prefix serves exactly that one tenant"
            );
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
            let public_origin = if standalone {
                format!("https://{}", input.domain)
            } else {
                format!("https://{}.{}", value.tenant_id, input.domain)
            };
            ensure!(value.origin == public_origin, "invalid tenant origin");
            origin(&value.origin)?;
            let studio = origin(&value.studio_origin)?;
            let namespace = if value.tenant_id.len() <= 55 {
                format!("team-{}", value.tenant_id)
            } else {
                format!("team-{}", &crate::policy::digest(&value.tenant_id)[..24])
            };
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
            });
            ensure!(
                tenants.insert(tenant.origin.clone(), tenant).is_none(),
                "duplicate tenant placement"
            );
        }
        Ok(Self {
            deployment_profile: input.deployment_profile,
            domain: input.domain,
            preview_host_prefix: input.preview_host_prefix,
            access_origin: input.access_origin,
            access_ca: input.access_ca_pem,
            tenants,
        })
    }

    pub(crate) fn tenant(&self, host: &str) -> Option<Arc<Tenant>> {
        self.tenants.get(&format!("https://{host}")).cloned()
    }
}
