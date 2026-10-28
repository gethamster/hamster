use anyhow::{Context, Result, ensure};
use axum::Router;
use hyper_util::{
    rt::{TokioExecutor, TokioIo},
    service::TowerToHyperService,
};
use rustls::pki_types::pem::PemObject;
use std::{path::Path, sync::Arc};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;

pub(super) fn validate_operator_key(path: &Path) -> Result<()> {
    let bytes = std::fs::read(path).context("read operator TLS key")?;
    let key = rustls::pki_types::PrivateKeyDer::from_pem_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("operator TLS key must be valid unencrypted PEM"))?;
    rustls::crypto::ring::sign::any_supported_type(&key)
        .map_err(|_|anyhow::anyhow!("operator TLS key is unsupported by ring; use named-curve P-256 PKCS8 or a supported RSA key"))?;
    Ok(())
}

pub(super) fn serve(
    listener: TcpListener,
    certificate: &Path,
    key: &Path,
    router: Router,
    cancel: CancellationToken,
) -> Result<JoinHandle<()>> {
    let certs = rustls::pki_types::CertificateDer::pem_slice_iter(&std::fs::read(certificate)?)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ensure!(!certs.is_empty(), "fixture TLS certificate required");
    let key = rustls::pki_types::PrivateKeyDer::from_pem_slice(&std::fs::read(key)?)?;
    let mut config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    Ok(tokio::spawn(async move {
        let mut connections = tokio::task::JoinSet::new();
        loop {
            let accepted = tokio::select! {
                _=cancel.cancelled()=>break,
                accepted=listener.accept()=>accepted,
            };
            let Ok((socket, _)) = accepted else {
                break;
            };
            let acceptor = acceptor.clone();
            let router = router.clone();
            connections.spawn(async move {
                let Ok(socket) = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    acceptor.accept(socket),
                )
                .await
                else {
                    return;
                };
                let Ok(socket) = socket else {
                    return;
                };
                if socket.get_ref().1.alpn_protocol() == Some(b"h2") {
                    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                        .serve_connection(TokioIo::new(socket), TowerToHyperService::new(router))
                        .await;
                } else {
                    let _ = hyper::server::conn::http1::Builder::new()
                        .serve_connection(TokioIo::new(socket), TowerToHyperService::new(router))
                        .await;
                }
            });
            while connections.try_join_next().is_some() {}
        }
        connections.shutdown().await;
    }))
}

use crate::test_fixture::signer as test_signer;

pub(super) fn signer(root: &Path) -> Result<(std::path::PathBuf, std::path::PathBuf)> {
    let key = root.join("signing-key.pem");
    let public = test_signer::write(&key, "local-dogfood")?;
    let jwks = root.join("jwks.json");
    super::write_private(
        &jwks,
        &serde_json::to_vec(&serde_json::json!({"keys":[public]}))?,
    )?;
    Ok((key, jwks))
}

#[test]
fn operator_identity_requires_a_key_supported_by_the_actual_tls_provider() -> Result<()> {
    let root = tempfile::tempdir()?;
    for (encoding, supported) in [("named_curve", true), ("explicit", false)] {
        let key = root.path().join(format!("operator-{encoding}.pem"));
        if supported {
            test_signer::write(&key, "operator-fixture")?;
        } else {
            let output = std::process::Command::new("openssl")
                .args([
                    "genpkey",
                    "-algorithm",
                    "EC",
                    "-pkeyopt",
                    "ec_paramgen_curve:P-256",
                    "-pkeyopt",
                    &format!("ec_param_enc:{encoding}"),
                    "-out",
                ])
                .arg(&key)
                .output()?;
            ensure!(
                output.status.success(),
                "test unsupported key generation failed"
            );
        }
        assert_eq!(
            validate_operator_key(&key).is_ok(),
            supported,
            "operator key encoding {encoding}"
        );
    }
    Ok(())
}
