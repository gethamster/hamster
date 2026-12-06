//! Provisioner-owned rotation of an enrolled Studio's TLS trust.
use crate::{ApiError, App};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use rustls::pki_types::{CertificateDer, pem::PemObject};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Replacement {
    expected_sha256: String,
    studio_ca_pem: String,
}

pub(crate) fn fingerprint(pem: &str) -> String {
    hex::encode(Sha256::digest(pem.as_bytes()))
}

/// Accept only bounded certificate blocks, with no keys or surrounding content.
pub(crate) fn certificates(pem: &str) -> anyhow::Result<Vec<reqwest::Certificate>> {
    anyhow::ensure!(pem.len() <= 65536, "Studio trust exceeds its size limit");
    let mut remainder = pem.trim();
    let mut roots = rustls::RootCertStore::empty();
    let mut certificates = Vec::new();
    while !remainder.is_empty() {
        anyhow::ensure!(
            remainder.starts_with("-----BEGIN CERTIFICATE-----") && certificates.len() < 16,
            "Studio trust must contain only certificate blocks"
        );
        let end = remainder
            .find("-----END CERTIFICATE-----")
            .ok_or_else(|| anyhow::anyhow!("Studio certificate is incomplete"))?
            + "-----END CERTIFICATE-----".len();
        let block = &remainder.as_bytes()[..end];
        roots.add(CertificateDer::from_pem_slice(block)?)?;
        certificates.push(reqwest::Certificate::from_pem(block)?);
        remainder = remainder[end..].trim_start();
    }
    anyhow::ensure!(!certificates.is_empty(), "Studio trust is empty");
    Ok(certificates)
}

pub(crate) async fn replace(
    State(app): State<App>,
    Path(tenant): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Replacement>,
) -> Result<Json<Value>, ApiError> {
    let _permit = app
        .limits
        .admit("platform-provisioner", crate::limits::LIFECYCLE_LIMIT)
        .await?;
    app.identity
        .provisioner(&app.config, &app.http, &headers)
        .await?;
    app.config
        .tenant_name(&tenant)
        .map_err(|_| ApiError(StatusCode::BAD_REQUEST, "invalid_tenant"))?;
    if input.expected_sha256.len() != 64
        || !input
            .expected_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        || certificates(&input.studio_ca_pem).is_err()
    {
        return Err(ApiError(StatusCode::BAD_REQUEST, "invalid_studio_trust"));
    }
    let app = app.for_tenant(&tenant)?;
    let _guard = app.store.mutation.lock().await;
    let current = app
        .store
        .binding(&tenant)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?
        .ok_or(ApiError(StatusCode::NOT_FOUND, "tenant_not_enrolled"))?;
    if current.studio_ca_pem.is_none() {
        return Err(ApiError(StatusCode::CONFLICT, "studio_trust_not_enrolled"));
    }
    let digest = fingerprint(&input.studio_ca_pem);
    app.store
        .replace_studio_trust(&tenant, &input.expected_sha256, input.studio_ca_pem)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "store_unavailable"))?
        .ok_or(ApiError(StatusCode::CONFLICT, "studio_trust_changed"))?;
    Ok(Json(json!({"tenant_id":tenant,"studio_ca_sha256":digest})))
}

#[cfg(test)]
#[path = "studio_trust_tests.rs"]
mod tests;
