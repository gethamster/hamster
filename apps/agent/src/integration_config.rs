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
    let identity = load_service_identity(std::path::Path::new(&path))?;
    Ok(IDENTITY.get_or_init(|| identity))
}

/// Load the service identity at `path`, reaching the issuer through the origin the
/// deployment names in `SYSTEM_ISSUER_TRANSPORT_ORIGIN`, with the CA file in
/// `SYSTEM_ISSUER_TRANSPORT_CA_FILE` ([`system_identity::ServiceClient::load_for_deployment`]).
pub(crate) fn load_service_identity(
    path: &std::path::Path,
) -> Result<system_identity::ServiceClient, system_identity::Error> {
    system_identity::ServiceClient::load_for_deployment(path)
}
