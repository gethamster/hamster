//! Canonical installation-owned configuration.
use std::env::VarError;

pub(crate) fn var(name: &str) -> Result<String, VarError> {
    std::env::var(name)
}

/// The immutable process identity; bearer credentials renew within the client.
pub(crate) fn service_identity() -> anyhow::Result<&'static system_identity::ServiceClient> {
    static IDENTITY: std::sync::OnceLock<system_identity::ServiceClient> =
        std::sync::OnceLock::new();
    anyhow::ensure!(
        !crate::minion::active(),
        "Service credentials do not belong in a sandbox"
    );
    if let Some(identity) = IDENTITY.get() {
        return Ok(identity);
    }
    let path = std::env::var_os("SYSTEM_SERVICE_IDENTITY_FILE")
        .ok_or_else(|| anyhow::anyhow!("SYSTEM_SERVICE_IDENTITY_FILE is required"))?;
    let identity = system_identity::ServiceClient::load(std::path::Path::new(&path))?;
    Ok(IDENTITY.get_or_init(|| identity))
}

// Model descriptors name an environment key, never a credential value.
pub(crate) fn tuara_key_name() -> &'static str {
    "STUDIO_TUARA_API_KEY"
}
