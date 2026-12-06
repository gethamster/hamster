//! Per-connection TLS for enrolled private peers. Public clients keep their own policy.
use crate::Error;
use rustls::pki_types::{CertificateDer, pem::PemObject};
use rustls::{CipherSuite, ClientConfig, NamedGroup, RootCertStore, crypto::CryptoProvider};
use std::sync::Arc;

fn restricted(mut provider: CryptoProvider) -> Result<Arc<CryptoProvider>, Error> {
    provider.kx_groups = [NamedGroup::X25519MLKEM768, NamedGroup::secp384r1]
        .into_iter()
        .filter_map(|name| {
            provider
                .kx_groups
                .iter()
                .find(|group| group.name() == name)
                .copied()
        })
        .collect();
    provider.cipher_suites.retain(|suite| {
        matches!(
            suite.suite(),
            CipherSuite::TLS13_AES_256_GCM_SHA384
                | CipherSuite::TLS13_CHACHA20_POLY1305_SHA256
                | CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384
                | CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256
                | CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384
                | CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256
        )
    });
    if provider.kx_groups.is_empty() || provider.cipher_suites.is_empty() {
        return Err(Error::InvalidTrust);
    }
    Ok(Arc::new(provider))
}

/// Build TLS for a private peer using only its enrolled CA bundle.
///
/// Preserves a selected provider's supported hybrid exchange, with P384 as the
/// classical fallback. It neither installs a process-wide provider nor changes
/// external HTTP clients. The caller selects its application protocol.
///
/// # Errors
/// Rejects invalid or empty trust bundles and providers without a supported suite.
pub fn client_config(ca: &[u8]) -> Result<ClientConfig, Error> {
    let base = CryptoProvider::get_default()
        .map_or_else(rustls::crypto::ring::default_provider, |provider| {
            (**provider).clone()
        });
    let provider = restricted(base)?;
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(ca) {
        roots
            .add(cert.map_err(|_| Error::InvalidTrust)?)
            .map_err(|_| Error::InvalidTrust)?;
    }
    if roots.is_empty() {
        return Err(Error::InvalidTrust);
    }
    Ok(ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| Error::InvalidTrust)?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

#[cfg(test)]
#[path = "private_tls_tests.rs"]
mod tests;
