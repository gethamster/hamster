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

/// Where this process reaches its identity service when that is not the public issuer
/// address: the tenant's in-cluster HTTPS listener, such as
/// `https://studio-internal.<namespace>.svc.cluster.local`. Requests still name the
/// public issuer host, and tokens are verified against the public issuer.
pub(crate) const ISSUER_TRANSPORT_ORIGIN: &str = "SYSTEM_ISSUER_TRANSPORT_ORIGIN";
/// The PEM CA certificate that signs [`ISSUER_TRANSPORT_ORIGIN`]'s TLS certificate.
pub(crate) const ISSUER_TRANSPORT_CA_FILE: &str = "SYSTEM_ISSUER_TRANSPORT_CA_FILE";

/// Load the service identity at `path`, reaching the issuer through
/// [`ISSUER_TRANSPORT_ORIGIN`] when it is set. The settings are environment variables,
/// not keys of the identity file, because an earlier release refuses a file with a key
/// it does not know, and ignores an environment variable it does not know.
pub(crate) fn load_service_identity(
    path: &std::path::Path,
) -> Result<system_identity::ServiceClient, system_identity::Error> {
    let set = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    let origin = set(ISSUER_TRANSPORT_ORIGIN).map(|value| value.to_string_lossy().into_owned());
    let ca = set(ISSUER_TRANSPORT_CA_FILE).map(std::path::PathBuf::from);
    system_identity::ServiceClient::load_with_transport(
        path,
        origin.as_deref(),
        origin.as_ref().and(ca.as_deref()),
    )
}
