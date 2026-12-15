//! Select the installation-owned credential authority; never cache provider keys.
use crate::sandbox_access::SandboxAccess;
use std::collections::HashMap;
use system_sandbox_credential_relay::{
    Config, Primary, Source, proto::openshell::v1::ProviderCredentialValue,
};

fn hosted() -> bool {
    studio_core::env::var("STUDIO_PROVIDER_CREDENTIALS_SOURCE").as_deref() == Ok("sandbox-access")
}

pub(super) fn available() -> bool {
    if hosted() {
        SandboxAccess::from_env().is_some()
    } else {
        studio_core::env::var_os("STUDIO_PROVIDER_CREDENTIALS_CONFIG").is_some()
    }
}

pub(super) async fn configured() -> anyhow::Result<(Box<dyn Source>, u64)> {
    if hosted() {
        let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")?;
        let access = SandboxAccess::from_env()
            .ok_or_else(|| anyhow::anyhow!("credential authority is not configured"))?;
        return Ok((Box::new(Hosted { access, tenant }), 300));
    }
    // Standalone keeps its existing operator-owned relay configuration.
    let path = studio_core::env::var("STUDIO_PROVIDER_CREDENTIALS_CONFIG")?;
    let config: Config = serde_json::from_slice(&tokio::fs::read(path).await?)?;
    Ok((
        Box::new(Primary::connect(&config).await?),
        config.minimum_remaining_lifetime_seconds,
    ))
}

struct Hosted {
    access: SandboxAccess,
    tenant: String,
}

#[async_trait::async_trait]
impl Source for Hosted {
    async fn resolve(
        &self,
        workspace: &str,
        provider: &str,
        keys: &[String],
        lifetime: u64,
    ) -> Result<HashMap<String, ProviderCredentialValue>, tonic::Status> {
        if workspace != self.tenant || keys.len() != 1 || lifetime > 300 {
            return Err(tonic::Status::permission_denied(
                "credential request outside this Studio",
            ));
        }
        let value = self
            .access
            .model_credential(provider, &keys[0])
            .await
            .map_err(|_| tonic::Status::unavailable("credential authority refused resolution"))?;
        Ok(HashMap::from([(
            keys[0].clone(),
            ProviderCredentialValue {
                value,
                expiration_time: None,
            },
        )]))
    }
}
