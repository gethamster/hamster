use serde::{Deserialize, Serialize};
use std::env;
use uuid::Uuid;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Off,
    Dashboard,
    Tenant,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub issuer: String,
    pub client_id: String,
    /// Omit for a registered public PKCE client; otherwise name its secret variable.
    #[serde(default)]
    pub client_secret_env: Option<String>,
}

#[derive(Clone, Default)]
pub struct FederationConfig {
    pub mode: Mode,
    pub providers: Vec<Provider>,
    pub platform_token: Option<String>,
    pub dashboard_origin: Option<String>,
    pub dashboard_api_origin: Option<String>,
    pub root_certificate: Option<reqwest::Certificate>,
    pub tenant_id: Option<String>,
    pub tenant_token: Option<String>,
    pub organization_id: Option<Uuid>,
    pub bootstrap_provider: String,
    pub allow_loopback: bool,
}

impl FederationConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        // A dedicated Zitadel installation owns sign-in and service identities.
        // Retained bridge variables must never reactivate the retired token path.
        if super::super::identity::IdentityConfig::from_env()?.is_some() {
            return Ok(Self::default());
        }
        let mode = match studio_core::env::var("STUDIO_FEDERATION_MODE").as_deref() {
            Err(env::VarError::NotPresent) | Ok("") | Ok("off") => Mode::Off,
            Ok("dashboard") => Mode::Dashboard,
            Ok("tenant") => Mode::Tenant,
            _ => anyhow::bail!("Invalid federation mode"),
        };
        let config = Self {
            mode,
            providers: serde_json::from_str(
                &studio_core::env::var("STUDIO_OIDC_PROVIDERS_JSON")
                    .unwrap_or_else(|_| "[]".into()),
            )?,
            platform_token: studio_core::env::var("STUDIO_FEDERATION_PLATFORM_TOKEN").ok(),
            dashboard_origin: studio_core::env::var("STUDIO_FEDERATION_DASHBOARD_ORIGIN").ok(),
            dashboard_api_origin: studio_core::env::var("STUDIO_FEDERATION_DASHBOARD_API_ORIGIN")
                .ok(),
            root_certificate: studio_core::env::var_os("STUDIO_FEDERATION_CA_FILE")
                .map(|path| -> anyhow::Result<_> {
                    let pem = std::fs::read(path)?;
                    anyhow::ensure!(
                        pem.len() <= 1024 * 1024,
                        "Federation trust bundle is too large"
                    );
                    Ok(reqwest::Certificate::from_pem(&pem)?)
                })
                .transpose()?,
            tenant_id: studio_core::env::var("STUDIO_FEDERATION_TENANT_ID").ok(),
            tenant_token: studio_core::env::var("STUDIO_FEDERATION_TENANT_TOKEN").ok(),
            organization_id: studio_core::env::var("STUDIO_FEDERATION_ORGANIZATION_ID")
                .ok()
                .map(|id| id.parse())
                .transpose()?,
            bootstrap_provider: studio_core::env::var("STUDIO_BOOTSTRAP_PROVIDER")
                .unwrap_or_else(|_| "google".into()),
            allow_loopback: studio_core::env::var("STUDIO_FEDERATION_LOOPBACK_TEST").as_deref()
                == Ok("true"),
        };
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        let mut ids = std::collections::BTreeSet::new();
        for p in &self.providers {
            anyhow::ensure!(
                identifier(&p.id) && ids.insert(&p.id),
                "OIDC provider IDs must be unique identifiers"
            );
            anyhow::ensure!(
                !p.name.trim().is_empty() && p.name.len() <= 100 && !p.client_id.trim().is_empty(),
                "OIDC provider name and client ID required"
            );
            endpoint(&p.issuer, self.allow_loopback)?;
            if let Some(secret_env) = &p.client_secret_env {
                anyhow::ensure!(
                    !secret_env.is_empty()
                        && secret_env
                            .bytes()
                            .all(|v| v.is_ascii_uppercase() || v.is_ascii_digit() || v == b'_'),
                    "OIDC secret must name an environment variable"
                );
            }
        }
        if self.mode == Mode::Dashboard {
            anyhow::ensure!(
                self.platform_token.as_ref().is_some_and(|v| v.len() >= 32),
                "Dashboard federation requires a platform token"
            );
        }
        if self.mode == Mode::Tenant {
            origin(
                self.dashboard_origin.as_deref().unwrap_or(""),
                self.allow_loopback,
            )?;
            if let Some(api) = &self.dashboard_api_origin {
                origin(api, self.allow_loopback)?;
            }
            anyhow::ensure!(
                self.tenant_id.as_deref().is_some_and(identifier) && self.organization_id.is_some(),
                "Tenant federation requires its registered tenant and organization"
            );
            anyhow::ensure!(
                self.tenant_token.as_ref().is_some_and(|v| v.len() >= 32),
                "Tenant federation requires a service token"
            );
        }
        Ok(())
    }
}

pub fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.as_bytes()[value.len() - 1].is_ascii_alphanumeric()
}

pub fn endpoint(value: &str, allow_loopback: bool) -> anyhow::Result<url::Url> {
    let url = url::Url::parse(value)?;
    let local = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    anyhow::ensure!(
        url.scheme() == "https" || (allow_loopback && local && url.scheme() == "http"),
        "Federation requires HTTPS"
    );
    anyhow::ensure!(
        url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.query().is_none(),
        "Invalid federation endpoint"
    );
    Ok(url)
}

pub fn origin(value: &str, allow_loopback: bool) -> anyhow::Result<url::Url> {
    let url = endpoint(value, allow_loopback)?;
    anyhow::ensure!(
        url.origin().ascii_serialization() == value,
        "Federation origin must be canonical"
    );
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn public_pkce_clients_omit_secrets_and_confidential_clients_name_them() {
        for (secret, valid) in [
            (None, true),
            (Some("OIDC_SECRET"), true),
            (Some(""), false),
            (Some("secret-value"), false),
        ] {
            let provider: Provider = serde_json::from_value(serde_json::json!({
                "id":"zitadel", "name":"Zitadel", "issuer":"https://identity.example", "client_id":"public-client", "client_secret_env":secret
            })).expect("provider configuration");
            let config = FederationConfig {
                providers: vec![provider],
                ..Default::default()
            };
            assert_eq!(
                config.validate().is_ok(),
                valid,
                "secret reference {secret:?}"
            );
        }
    }
    #[test]
    fn transport_rejects_credentials_redirects_and_nonlocal_plaintext() {
        for value in [
            "http://example.com",
            "https://user:secret@example.com",
            "https://example.com?a=1",
            "https://example.com/#x",
        ] {
            assert!(endpoint(value, true).is_err(), "{value}");
        }
        assert!(endpoint("http://127.0.0.1:1234", false).is_err());
        assert!(endpoint("http://127.0.0.1:1234", true).is_ok());
        assert!(origin("https://example.com/path", false).is_err());
    }
    #[test]
    fn tenant_identity_is_mandatory() {
        let config = FederationConfig {
            mode: Mode::Tenant,
            ..Default::default()
        };
        assert!(config.validate().is_err());
        assert!(!identifier("../other"));
        assert!(!identifier("tenant\n"));
    }
}
