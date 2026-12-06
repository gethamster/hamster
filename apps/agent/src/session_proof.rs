//! Scoped proof keys and canonical signers supplied by the installation or owner.
use anyhow::{Context, Result};
use system_identity::{Principal, proof::SigningKey};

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
    let key = SigningKey::from_encoded(
        &std::env::var("SYSTEM_CALLBACK_SIGNING_KEY")
            .context("SYSTEM_CALLBACK_SIGNING_KEY is required")?,
    )?;
    let principal = match std::env::var("SYSTEM_AGENT_PRINCIPAL") {
        Ok(value) => serde_json::from_str(&value)?,
        Err(_) => crate::integration_config::service_identity()?
            .principal()
            .clone(),
    };
    Ok((key, principal))
}

pub(crate) fn receiver() -> Result<(String, Principal)> {
    let key = std::env::var("SYSTEM_SESSION_VERIFY_KEY")
        .context("SYSTEM_SESSION_VERIFY_KEY is required")?;
    let value = match std::env::var("SYSTEM_SESSION_PRINCIPAL") {
        Ok(value) => value,
        Err(_) => {
            let path = std::env::var_os("SYSTEM_SESSION_PRINCIPAL_FILE")
                .context("SYSTEM_SESSION_PRINCIPAL is required")?;
            system_identity::read_private_secret(std::path::Path::new(&path))?
        }
    };
    let principal = serde_json::from_str(&value)?;

    Ok((key, principal))
}

#[cfg(test)]
pub(crate) fn decode_callback(token: &str, secret: &str) -> serde_json::Value {
    let key = SigningKey::derive_p384(secret, "agent-to-system").unwrap();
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

#[cfg(test)]
pub(crate) fn test_environment(secret: &str) -> Vec<(&'static str, String)> {
    let system = SigningKey::derive_p384(secret, "system-to-agent").unwrap();
    let callback = SigningKey::derive_p384(secret, "agent-to-system").unwrap();
    vec![
        ("SYSTEM_SESSION_VERIFY_KEY", system.public_key()),
        ("SYSTEM_CALLBACK_SIGNING_KEY", callback.encoded_seed()),
        (
            "SYSTEM_SESSION_PRINCIPAL",
            serde_json::to_string(
                crate::integration_config::service_identity()
                    .unwrap()
                    .principal(),
            )
            .unwrap(),
        ),
    ]
}
