//! Native Vertex configuration: the VM's public model identity and finite policy.
//! Credentials belong to the VM metadata source, outside Studio.
use crate::error::{AppError, AppResult};
use crate::model_access_config as config;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROVIDER: &str = "google.vertex.chat";
pub const MODEL: &str = "gemini-4-argon";
pub const SERVICE_ACCOUNT: &str = "foundry-vertex@oss-foundry.iam.gserviceaccount.com";

/// Public model identity; credentials belong to the VM metadata source, outside Studio.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub project_id: String,
    pub location: String,
    pub model_id: String,
    pub service_account: String,
}
impl Binding {
    pub fn validate(&self) -> AppResult<()> {
        // Match the native Agent's metadata source and pinned Vertex endpoint.
        if self.project_id != "oss-foundry"
            || self.location != "global"
            || self.model_id != MODEL
            || self.service_account != SERVICE_ACCOUNT
        {
            return Err(AppError::Invalid(
                "Invalid native Vertex model identity.".into(),
            ));
        }
        Ok(())
    }
    pub fn value(&self) -> AppResult<Value> {
        serde_json::to_value(self).map_err(|_| AppError::Forbidden)
    }
}
#[derive(Clone)]
pub struct Config {
    pub binding: Binding,
    pub admission: config::Config,
    pub brokered: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Installation {
    tenant_id: String,
    binding: Binding,
}
impl Config {
    /// Use the existing internal service authority; this creates no credential or enrollment ceremony.
    pub fn new(
        tenant: String,
        binding: Binding,
        authority: String,
        policy: config::Policy,
    ) -> AppResult<Self> {
        binding.validate()?;
        Ok(Self {
            binding,
            brokered: false,
            admission: config::Config::new(tenant, authority, policy)?,
        })
    }
}
/// Load only public model identity and finite policy, with the existing native service authority.
pub fn from_env() -> AppResult<Option<Config>> {
    let values = ["STUDIO_VERTEX_BINDING_JSON", "STUDIO_VERTEX_POLICY_JSON"]
        .map(|name| crate::env::var(name).ok());
    if values.iter().all(Option::is_none) {
        return Ok(None);
    }
    let [Some(binding), Some(policy)] = values else {
        return Err(AppError::Invalid(
            "Native Vertex configuration must be complete.".into(),
        ));
    };
    if crate::env::var_os("STUDIO_MODEL_BROKER_AUTHORITY").is_some() {
        return Err(AppError::Invalid(
            "Native Vertex cannot use a model credential broker.".into(),
        ));
    }
    let brokered = match crate::env::var("STUDIO_VERTEX_TRANSPORT").as_deref() {
        Err(_) | Ok("native") => false,
        Ok("broker") => true,
        Ok(_) => return Err(AppError::Invalid("Invalid Vertex transport.".into())),
    };
    let authority = crate::env::var(if brokered {
        "STUDIO_VERTEX_BROKER_AUTHORITY"
    } else {
        "STUDIO_HARNESS_SERVICE_SECRET"
    })
    .map_err(|_| AppError::Invalid("Vertex transport authority is required.".into()))?;
    if brokered
        && crate::env::var("STUDIO_HARNESS_SERVICE_SECRET")
            .ok()
            .as_ref()
            == Some(&authority)
    {
        return Err(AppError::Invalid(
            "Model broker authority must be separate from System authority.".into(),
        ));
    }
    let installation: Installation = serde_json::from_str(&binding)
        .map_err(|_| AppError::Invalid("Invalid native Vertex binding.".into()))?;
    let policy = serde_json::from_str(&policy)
        .map_err(|_| AppError::Invalid("Invalid native Vertex budget policy.".into()))?;
    let mut config = Config::new(
        installation.tenant_id,
        installation.binding,
        authority,
        policy,
    )?;
    config.brokered = brokered;
    Ok(Some(config))
}
