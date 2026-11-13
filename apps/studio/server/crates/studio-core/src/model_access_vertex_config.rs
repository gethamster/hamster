//! Native Vertex configuration: the VM's public model identity and finite policy.
//! Credentials belong to the VM metadata source, outside Studio.
use crate::error::{AppError, AppResult};
use crate::model_access_config as config;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const PROVIDER: &str = "google.vertex.chat";
pub const MODEL: &str = "gemini-4-hydrogen";
pub const MODELS: [&str; 3] = [MODEL, "gemini-4-carbon", "gemini-4-argon"];

pub fn supports_model(model: &str) -> bool {
    MODELS.contains(&model)
}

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
        // Match the native Agent's configured metadata source and supported model.
        let identifier = |value: &str, minimum, maximum| {
            (minimum..=maximum).contains(&value.len())
                && value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && value
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        };
        let suffix = format!("@{}.iam.gserviceaccount.com", self.project_id);
        let account = self.service_account.strip_suffix(&suffix);
        if !identifier(&self.project_id, 6, 30)
            || self.location != "global"
            || !supports_model(&self.model_id)
            || account.is_none_or(|account| !identifier(account, 6, 30))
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
    /// The broker serving this installation lists only the derived platform connection
    /// (`platform_connection: "derived"` in the binding). The hosted blueprint sets it; the
    /// self-hosted runtime never does, because its sync publishes every bound connection.
    pub derived_connection_only: bool,
}
/// The one accepted value of the binding's `platform_connection` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlatformConnection {
    /// The broker lists the derived platform connection and nothing else.
    Derived,
}
const PLATFORM_CONNECTION_VALUES: &str = "platform_connection accepts only \"derived\"";
impl<'de> Deserialize<'de> for PlatformConnection {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Any other value, `null` included, is refused with a message naming the field.
        match Value::deserialize(deserializer)? {
            Value::String(value) if value == "derived" => Ok(Self::Derived),
            _ => Err(serde::de::Error::custom(PLATFORM_CONNECTION_VALUES)),
        }
    }
}
/// A present `platform_connection` must hold its one value; only an absent field is `None`.
fn present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<PlatformConnection>, D::Error> {
    PlatformConnection::deserialize(deserializer).map(Some)
}
/// `STUDIO_VERTEX_BINDING_JSON`. A Studio from before `platform_connection` refuses that
/// field at start (`deny_unknown_fields`), so a blueprint that sets it never runs a server
/// that would add the connection under another id.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Installation {
    pub tenant_id: String,
    pub binding: Binding,
    #[serde(default, deserialize_with = "present")]
    pub platform_connection: Option<PlatformConnection>,
}
impl Installation {
    pub fn parse(json: &str) -> AppResult<Self> {
        serde_json::from_str(json).map_err(|error| {
            AppError::Invalid(
                if error.to_string().starts_with(PLATFORM_CONNECTION_VALUES) {
                    format!("Invalid native Vertex binding: {PLATFORM_CONNECTION_VALUES}.")
                } else {
                    "Invalid native Vertex binding.".into()
                },
            )
        })
    }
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
            derived_connection_only: false,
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
    let installation = Installation::parse(&binding)?;
    let policy = serde_json::from_str(&policy)
        .map_err(|_| AppError::Invalid("Invalid native Vertex budget policy.".into()))?;
    let mut config = Config::new(
        installation.tenant_id,
        installation.binding,
        authority,
        policy,
    )?;
    config.brokered = brokered;
    config.derived_connection_only =
        installation.platform_connection == Some(PlatformConnection::Derived);
    Ok(Some(config))
}
