//! Scoped proof keys and canonical signers supplied by the installation or owner.
use anyhow::{Context, Result};
use system_identity::{Principal, ServiceClient, proof::SigningKey};

/// Validate the canonical representation of a context already authenticated at ingress.
pub(crate) fn authenticated_principal(
    auth: &adam_protocol::SessionAuthContext,
) -> Result<Principal> {
    anyhow::ensure!(
        auth.authenticator == "studio-service" && auth.principal_type == "service",
        "verified System context is required"
    );
    let principal = Principal::new(
        auth.issuer.as_deref().context("missing issuer")?,
        auth.subject.as_deref().context("missing subject")?,
    )?;
    anyhow::ensure!(
        auth.principal_id == principal.gateway_subject(),
        "noncanonical System principal"
    );
    Ok(principal)
}

pub(crate) fn sender() -> Result<(SigningKey, Principal)> {
    let key = match std::env::var("SYSTEM_CALLBACK_SIGNING_KEY") {
        Ok(seed) => SigningKey::from_encoded(&seed)?,
        Err(_) => {
            anyhow::ensure!(!crate::minion::active(), "sandbox callback key is required");
            SigningKey::derive(
                &crate::integration_config::var("ADAM_STUDIO_SERVICE_SECRET")?,
                "agent-to-system",
            )?
        }
    };
    let principal = match std::env::var("SYSTEM_AGENT_PRINCIPAL") {
        Ok(value) => serde_json::from_str(&value)?,
        Err(_) => crate::integration_config::service_identity()?
            .principal()
            .clone(),
    };
    Ok((key, principal))
}

pub(crate) fn receiver() -> Result<(String, Principal)> {
    let key = match std::env::var("SYSTEM_SESSION_VERIFY_KEY") {
        Ok(key) => key,
        Err(_) => {
            anyhow::ensure!(
                !crate::minion::active(),
                "sandbox session verification key is required"
            );
            SigningKey::derive(
                &crate::integration_config::var("ADAM_STUDIO_SERVICE_SECRET")?,
                "system-to-agent",
            )?
            .public_key()
        }
    };
    let principal = match std::env::var("SYSTEM_SESSION_PRINCIPAL") {
        Ok(value) => serde_json::from_str(&value)?,
        Err(_) => {
            anyhow::ensure!(
                !crate::minion::active(),
                "sandbox session principal is required"
            );
            let path = std::env::var_os("SYSTEM_STUDIO_IDENTITY_FILE")
                .context("SYSTEM_SESSION_PRINCIPAL is required")?;
            ServiceClient::load(std::path::Path::new(&path))?
                .principal()
                .clone()
        }
    };
    Ok((key, principal))
}

#[cfg(test)]
pub(crate) fn decode_callback(token: &str, secret: &str) -> serde_json::Value {
    let key = SigningKey::derive(secret, "agent-to-system").unwrap();
    let (_, principal) = sender().unwrap();
    system_identity::proof::verify(
        token,
        &key.public_key(),
        &principal,
        "studio-broker",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}
