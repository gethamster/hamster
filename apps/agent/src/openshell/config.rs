use super::network_profile::Profile;
use super::runtime::Runtime;
use adam::SandboxSessionContext;
use adam_protocol::AuthAttributeValue;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{env, path::PathBuf};
use url::Url;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Workload {
    #[serde(rename = "workload_template")]
    pub template: String,
    #[serde(rename = "template_version")]
    pub version: String,
    pub image: String,
}

#[derive(Clone)]
pub struct Config {
    pub runtime: Runtime,
    pub docker: Option<Workload>,
    pub endpoint: String,
    pub workspace: String,
    pub workload_template: String,
    pub template_version: String,
    pub image: String,
    pub identity_file: PathBuf,
    pub ca_file: Option<PathBuf>,
    pub state: PathBuf,
    pub network_profile: Option<Profile>,
}
impl Config {
    pub fn from_env() -> Result<Self> {
        let docker = match env::var("SYSTEM_AGENT_OPENSHELL_DOCKER_IMAGE") {
            Ok(image) => Some(Workload {
                image,
                template: env::var("SYSTEM_AGENT_OPENSHELL_DOCKER_WORKLOAD_TEMPLATE")?,
                version: env::var("SYSTEM_AGENT_OPENSHELL_DOCKER_WORKLOAD_TEMPLATE_VERSION")?,
            }),
            Err(env::VarError::NotPresent) => None,
            Err(error) => return Err(error.into()),
        };
        let value = Self {
            runtime: if docker.is_some() {
                Runtime::Standard
            } else {
                Runtime::Docker
            },
            docker,
            endpoint: env::var("SYSTEM_AGENT_OPENSHELL_ENDPOINT")?,
            workspace: env::var("SYSTEM_AGENT_OPENSHELL_WORKSPACE")?,
            workload_template: env::var("SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE")?,
            template_version: env::var("SYSTEM_AGENT_OPENSHELL_WORKLOAD_TEMPLATE_VERSION")?,
            image: env::var("SYSTEM_AGENT_OPENSHELL_IMAGE")?,
            identity_file: PathBuf::from(env::var("SYSTEM_SERVICE_IDENTITY_FILE")?),
            ca_file: env::var("SYSTEM_AGENT_OPENSHELL_CA_FILE")
                .ok()
                .map(PathBuf::from),
            state: PathBuf::from(env::var("SYSTEM_AGENT_STATE_DIR")?).join("openshell"),
            network_profile: configured_network_profile()?,
        };
        value.validate()?;
        if value.docker.is_some() {
            value.for_runtime(Runtime::Docker)?.validate()?;
        }
        Ok(value)
    }
    pub fn for_runtime(&self, runtime: Runtime) -> Result<Self> {
        let mut value = self.clone();
        if runtime != self.runtime {
            ensure!(runtime == Runtime::Docker, "cannot demote a Docker session");
            let workload = self
                .docker
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Docker runtime is not configured"))?;
            value.image.clone_from(&workload.image);
            value.workload_template.clone_from(&workload.template);
            value.template_version.clone_from(&workload.version);
        }
        value.runtime = runtime;
        Ok(value)
    }
    pub(super) fn workload(&self) -> Workload {
        Workload {
            template: self.workload_template.clone(),
            version: self.template_version.clone(),
            image: self.image.clone(),
        }
    }

    pub(super) fn with_workload(&self, runtime: Runtime, workload: &Workload) -> Result<Self> {
        let mut restored = self.clone();
        restored.runtime = runtime;
        restored.workload_template.clone_from(&workload.template);
        restored.template_version.clone_from(&workload.version);
        restored.image.clone_from(&workload.image);
        restored.validate()?;
        Ok(restored)
    }

    /// Reattach with the recorded immutable workload; transport and authority stay operator-owned.
    pub(super) fn restore_workload(&self, metadata: &Map<String, Value>) -> Result<Self> {
        let runtime = metadata
            .get("runtime")
            .map(|value| serde_json::from_value(value.clone()))
            .transpose()?
            .unwrap_or_default();
        let workload: Workload = serde_json::from_value(Value::Object(metadata.clone()))?;
        self.with_workload(runtime, &workload)
    }

    pub fn validate(&self) -> Result<()> {
        if let Some(profile) = &self.network_profile {
            profile.canonical()?;
        }
        let endpoint = Url::parse(&self.endpoint)?;
        ensure!(
            endpoint.scheme() == "https"
                || (endpoint.scheme() == "http"
                    && endpoint
                        .host_str()
                        .is_some_and(|host| matches!(host, "localhost" | "127.0.0.1" | "[::1]"))),
            "OpenShell access requires TLS outside loopback"
        );
        ensure!(
            endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.path() == "/"
                && endpoint.query().is_none()
                && endpoint.fragment().is_none(),
            "OpenShell access endpoint must be an origin"
        );
        for name in [&self.workspace, &self.workload_template] {
            ensure!(
                !name.is_empty()
                    && name.len() <= 63
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    && !name.starts_with('-')
                    && !name.ends_with('-'),
                "invalid OpenShell workspace or template"
            );
        }
        ensure!(
            !self.template_version.is_empty()
                && self.template_version.len() <= 128
                && !self.template_version.chars().any(char::is_control),
            "invalid OpenShell template version"
        );
        let (image, digest) = self
            .image
            .rsplit_once("@sha256:")
            .ok_or_else(|| anyhow::anyhow!("OpenShell guest image must be pinned"))?;
        ensure!(
            !image.is_empty()
                && digest.len() == 64
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid OpenShell image digest"
        );
        ensure!(
            self.identity_file.is_absolute(),
            "OpenShell service identity path must be absolute"
        );
        ensure!(
            self.state.is_absolute(),
            "OpenShell state path must be absolute"
        );
        ensure!(
            self.ca_file.as_ref().is_none_or(|path| path.is_absolute()),
            "OpenShell CA path must be absolute"
        );
        Ok(())
    }
    /// Transport to sandbox-access for a caller that places whole environments
    /// (the lifecycle owner); it never creates from the runtime workload template.
    pub fn transport(
        endpoint: String,
        workspace: String,
        identity_file: PathBuf,
        ca_file: Option<PathBuf>,
    ) -> Result<Self> {
        let value = Self {
            runtime: Runtime::Standard,
            docker: None,
            endpoint,
            workspace,
            workload_template: String::new(),
            template_version: String::new(),
            image: String::new(),
            identity_file,
            ca_file,
            state: PathBuf::from("/"),
            network_profile: None,
        };
        let endpoint = Url::parse(&value.endpoint)?;
        ensure!(
            endpoint.scheme() == "https"
                || (endpoint.scheme() == "http"
                    && endpoint
                        .host_str()
                        .is_some_and(|host| matches!(host, "localhost" | "127.0.0.1" | "[::1]"))),
            "OpenShell access requires TLS outside loopback"
        );
        ensure!(
            !value.workspace.is_empty() && value.identity_file.is_absolute(),
            "sandbox-access workspace and absolute identity are required"
        );
        Ok(value)
    }
    #[cfg(test)]
    pub fn fixture() -> Self {
        Self {
            runtime: Runtime::Docker,
            docker: None,
            endpoint: "http://127.0.0.1:8080".into(),
            workspace: "test".into(),
            workload_template: "system-agent".into(),
            template_version: "1".into(),
            image: format!("registry.invalid/guest@sha256:{}", "a".repeat(64)),
            identity_file: "/synthetic/identity.json".into(),
            ca_file: None,
            state: "/tmp/system-openshell-tests".into(),
            network_profile: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub actor_id: String,
    pub organization_id: String,
    pub conversation_id: String,
    pub project_id: String,
    pub external_grant_id: Option<String>,
}
impl Context {
    pub fn parse(value: &Value) -> Result<Self> {
        ensure!(
            matches!(
                value.get("networkPolicy").and_then(Value::as_str),
                Some("deny-all" | super::network::MANAGED)
            ) || value.get("networkPolicy").is_some_and(Value::is_object),
            "OpenShell requires an explicit supported network profile"
        );
        let context: Self = serde_json::from_value(
            value
                .get("identity")
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("authenticated sandbox identity is required"))?,
        )?;
        for id in [
            &context.actor_id,
            &context.organization_id,
            &context.conversation_id,
        ] {
            ensure!(
                uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == *id),
                "invalid authenticated sandbox identity"
            );
        }
        ensure!(
            context.external_grant_id.as_ref().is_none_or(
                |id| uuid::Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == *id)
            ),
            "invalid external sandbox grant"
        );
        ensure!(
            !context.project_id.is_empty()
                && context.project_id.len() <= 128
                && !context.project_id.chars().any(char::is_control),
            "invalid sandbox project identity"
        );
        Ok(context)
    }
}

/// Carries verified Studio session identity into the lazy sandbox admission step.
///
/// # Errors
/// Rejects anonymous sessions and sessions not authenticated by Studio.
pub fn session_options(context: &SandboxSessionContext) -> Result<Value> {
    let auth =
        context.session.auth.current.as_ref().ok_or_else(|| {
            anyhow::anyhow!("authenticated Studio session required for OpenShell")
        })?;
    ensure!(
        crate::session_proof::authenticated_principal(auth).is_ok(),
        "Studio authentication required for OpenShell"
    );
    let read = |key: &str| -> Result<&str> {
        match auth.attributes.get(key) {
            Some(AuthAttributeValue::One(value)) => Ok(value),
            _ => anyhow::bail!("missing authenticated OpenShell identity: {key}"),
        }
    };
    if auth.attributes.contains_key("studio_automation_grant_id") {
        anyhow::bail!("OpenShell automation grants are not yet supported by the access service");
    }
    let external_grant_id = match auth.attributes.get("studio_external_grant_id") {
        Some(AuthAttributeValue::One(value)) => Some(value.as_str()),
        None => None,
        _ => anyhow::bail!("invalid external sandbox grant"),
    };
    let mut value = json!({"networkPolicy":"deny-all", "identity": {
        "actor_id":read("studio_actor_id")?,
        "organization_id":read("studio_organization_id")?,
        "conversation_id":read("studio_conversation_id")?,
        "project_id":read("browser_project_id")?,
        "external_grant_id":external_grant_id
    }});
    if let Some(profile) = configured_network_profile()? {
        value["networkPolicy"] = super::network::MANAGED.into();
        value["networkProfileSha256"] = profile.digest()?.into();
    }
    Context::parse(&value)?;
    Ok(value)
}

fn configured_network_profile() -> Result<Option<Profile>> {
    static PROFILE: std::sync::OnceLock<Result<Option<Profile>, String>> =
        std::sync::OnceLock::new();
    PROFILE
        .get_or_init(
            || match env::var("SYSTEM_AGENT_OPENSHELL_NETWORK_PROFILE_FILE") {
                Ok(path) => Profile::load(std::path::Path::new(&path))
                    .map(Some)
                    .map_err(|error| error.to_string()),
                Err(env::VarError::NotPresent) => Ok(None),
                Err(_) => Err("invalid network profile path".into()),
            },
        )
        .clone()
        .map_err(anyhow::Error::msg)
}

pub fn confined_path(path: &str) -> Result<String> {
    ensure!(
        !path.is_empty()
            && path.len() <= 4096
            && !path.chars().any(char::is_control)
            && !path.contains('\\'),
        "invalid sandbox path"
    );
    let resolved = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/sandbox/{path}")
    };
    ensure!(
        (resolved == "/sandbox" || resolved.starts_with("/sandbox/"))
            && resolved.split('/').all(|part| !matches!(part, "." | "..")),
        "sandbox path is outside the workspace"
    );
    Ok(resolved)
}

#[cfg(test)]
mod restore_tests {
    use super::*;

    #[test]
    fn restore_retains_recorded_workload_and_operator_transport() {
        let old = Config::fixture();
        let mut metadata = serde_json::to_value(old.workload())
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        metadata.insert("endpoint".into(), json!("https://untrusted.invalid"));
        let mut current = old.clone();
        current.runtime = Runtime::Standard;
        current.image = format!("registry.invalid/new@sha256:{}", "b".repeat(64));
        current.workload_template = "new-template".into();
        current.template_version = "2".into();
        let restored = current.restore_workload(&metadata).unwrap();
        assert_eq!(restored.runtime, Runtime::Docker);
        assert_eq!(restored.workload(), old.workload());
        assert_eq!(restored.endpoint, current.endpoint);
        assert_eq!(restored.identity_file, current.identity_file);
        assert_eq!(restored.workspace, current.workspace);
        // Restoring does not change the catalog used to create a new session.
        assert_eq!(current.template_version, "2");
        metadata.insert("runtime".into(), json!("standard"));
        assert_eq!(
            current.restore_workload(&metadata).unwrap().runtime,
            Runtime::Standard
        );
    }

    #[test]
    fn restore_rejects_unpinned_or_incomplete_workloads() {
        let current = Config::fixture();
        let mut metadata = serde_json::to_value(current.workload())
            .unwrap()
            .as_object()
            .unwrap()
            .clone();
        metadata.insert("image".into(), json!("registry.invalid/guest:latest"));
        assert!(current.restore_workload(&metadata).is_err());
        metadata.insert("image".into(), json!(current.image));
        metadata.remove("template_version");
        assert!(current.restore_workload(&metadata).is_err());
    }
}
