use crate::{Error, Result};
use serde::Deserialize;

/// Billing ownership is assigned by the trusted provisioner, not by a request.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    content = "tenant",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Owner {
    Platform,
    Tenant(String),
}

/// Provider IDs are public configuration, not access credentials.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Provider {
    #[serde(rename = "openai")]
    OpenAi {
        identity_provider_id: String,
        service_account_id: String,
    },
    Anthropic {
        organization_id: String,
        federation_rule_id: String,
        service_account_id: String,
        workspace_id: String,
    },
}
impl Provider {
    pub fn audience(&self) -> &'static str {
        match self {
            Self::OpenAi { .. } => "https://api.openai.com/v1",
            Self::Anthropic { .. } => "https://api.anthropic.com",
        }
    }
    pub(crate) fn endpoint(&self) -> &'static str {
        match self {
            Self::OpenAi { .. } => "https://auth.openai.com/oauth/token",
            Self::Anthropic { .. } => "https://api.anthropic.com/v1/oauth/token",
        }
    }
    pub(crate) fn max_lifetime(&self) -> u64 {
        match self {
            Self::OpenAi { .. } => 3600,
            Self::Anthropic { .. } => 600,
        }
    }
    pub(crate) fn validate(&self) -> Result<()> {
        let valid = match self {
            Self::OpenAi {
                identity_provider_id,
                service_account_id,
            } => identifier(identity_provider_id) && identifier(service_account_id),
            Self::Anthropic {
                organization_id,
                federation_rule_id,
                service_account_id,
                workspace_id,
            } => {
                uuid::Uuid::parse_str(organization_id).is_ok()
                    && tagged(federation_rule_id, "fdrl_")
                    && tagged(service_account_id, "svac_")
                    && tagged(workspace_id, "wrkspc_")
            }
        };
        if valid {
            Ok(())
        } else {
            Err(Error::Configuration)
        }
    }
}
/// One immutable connection assigned to exactly one runtime tenant.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub tenant: String,
    pub owner: Owner,
    pub google_subject: String,
    pub google_email: String,
    pub provider: Provider,
}
impl Config {
    pub fn from_json(value: &str, runtime_tenant: &str) -> Result<Self> {
        if value.len() > 16_384 {
            return Err(Error::Configuration);
        }
        let config: Self = serde_json::from_str(value).map_err(|_| Error::Configuration)?;
        config.validate_for(runtime_tenant)?;
        Ok(config)
    }
    pub fn validate_for(&self, runtime_tenant: &str) -> Result<()> {
        if !tenant_name(&self.tenant)
            || self.tenant != runtime_tenant
            || matches!(&self.owner,Owner::Tenant(owner) if owner!=runtime_tenant)
            || !(15..=30).contains(&self.google_subject.len())
            || !self.google_subject.bytes().all(|c| c.is_ascii_digit())
            || self.google_email.len() > 254
            || !self.google_email.ends_with(".iam.gserviceaccount.com")
            || !self
                .google_email
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._@".contains(&c))
        {
            return Err(Error::Configuration);
        }
        self.provider.validate()
    }
}
fn identifier(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
}
fn tagged(s: &str, prefix: &str) -> bool {
    s.strip_prefix(prefix).is_some_and(identifier)
}
fn tenant_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}
