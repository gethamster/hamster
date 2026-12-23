//! Short-lived Vertex access. Inference goes directly through OpenShell.
use crate::{authority::BillingDenied, config::Tenant, proxy::Broker};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::sync::{Arc, OnceLock};

pub(crate) fn billing(tenant: &Tenant) -> Result<&crate::authority::Authority, StatusCode> {
    if let Some(billing) = &tenant.billing {
        return Ok(&billing.authority);
    }
    shared_billing()
}

pub(crate) fn shared_billing() -> Result<&'static crate::authority::Authority, StatusCode> {
    static SHARED: OnceLock<Option<crate::authority::Authority>> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            let url = url::Url::parse(&std::env::var("MODEL_SESSION_BILLING_URL").ok()?).ok()?;
            if url.scheme() != "https"
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return None;
            }
            let token = std::env::var("MODEL_SESSION_BILLING_TOKEN").ok()?;
            if !(32..=256).contains(&token.len()) || !token.bytes().all(|b| b.is_ascii_graphic()) {
                return None;
            }
            if let Some(path) = std::env::var_os("MODEL_SESSION_BILLING_CA_FILE") {
                let ca = billing_ca(std::path::Path::new(&path)).ok()?;
                let binding = crate::authority::Binding::new(url.as_str(), &ca, &token).ok()?;
                return crate::authority::Authority::new(&binding).ok();
            }
            Some(crate::authority::Authority {
                client: reqwest::Client::builder()
                    .no_proxy()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(std::time::Duration::from_secs(10))
                    .build()
                    .ok()?,
                base: url.as_str().trim_end_matches('/').to_owned(),
                token: zeroize::Zeroizing::new(token),
            })
        })
        .as_ref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)
}

/// An explicitly configured private trust bundle; invalid input never falls back to public roots.
fn billing_ca(path: &std::path::Path) -> anyhow::Result<String> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    anyhow::ensure!(path.is_absolute(), "billing CA path must be absolute");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    anyhow::ensure!(
        metadata.is_file() && metadata.len() <= 256 * 1024,
        "invalid billing CA file"
    );
    let mut pem = String::new();
    file.take(256 * 1024 + 1).read_to_string(&mut pem)?;
    anyhow::ensure!(
        pem.len() <= 256 * 1024
            && !reqwest::Certificate::from_pem_bundle(pem.as_bytes())?.is_empty(),
        "invalid billing CA bundle"
    );
    Ok(pem)
}

use subtle::ConstantTimeEq;
use tokio_util::sync::CancellationToken;

pub(crate) fn tenant(broker: &Broker, headers: &HeaderMap) -> Result<Arc<Tenant>, StatusCode> {
    let token = crate::proxy::bearer(headers, "authorization")?;
    broker
        .table()
        .tenants
        .iter()
        .find(|tenant| bool::from(tenant.authority.token.as_bytes().ct_eq(token.as_bytes())))
        .cloned()
        .ok_or(StatusCode::UNAUTHORIZED)
}

pub(crate) async fn issue(State(broker): State<Broker>, headers: HeaderMap) -> Response {
    match credential(&broker, &headers).await {
        Ok(value) => ([("cache-control", "no-store")], Json(value)).into_response(),
        Err((status, error)) => (status, Json(json!({ "error": error }))).into_response(),
    }
}

/// The billing authority's read-only credit check for `tenant`, before any platform-funded
/// model call. No billing authority is [`BillingDenied::Unavailable`].
pub(crate) async fn credits(tenant: &Tenant) -> Result<(), BillingDenied> {
    billing(tenant)
        .map_err(|_| BillingDenied::Unavailable)?
        .post::<_, Value>(
            "/api/internal/billing/model-session",
            &json!({"resourceId":tenant.binding.id}),
        )
        .await
        .map(drop)
        .map_err(|error| BillingDenied::of(&error, tenant.limits.holding()))
}

async fn credential(
    broker: &Broker,
    headers: &HeaderMap,
) -> Result<Value, (StatusCode, &'static str)> {
    let unavailable = |status| (status, "model_session_unavailable");
    let tenant = tenant(broker, headers).map_err(unavailable)?;
    credits(&tenant).await.map_err(|denied| match denied {
        BillingDenied::Ended => (denied.status(), crate::contract::CLASS_BILLING_ENDED),
        _ => unavailable(denied.status()),
    })?;
    let source = tenant
        .sources
        .iter()
        .find_map(|source| match source.as_ref() {
            crate::config::CredentialSource::Google(source) => Some(source),
            _ => None,
        })
        .ok_or(unavailable(StatusCode::SERVICE_UNAVAILABLE))?;
    let (token, expires) = source
        .issue(&CancellationToken::new())
        .await
        .map_err(|_| unavailable(StatusCode::SERVICE_UNAVAILABLE))?;
    Ok(json!({"access_token":token.as_str(),"token_type":"Bearer","expires_in":expires}))
}

/// Best-effort usage from Studio's authenticated native telemetry callback.
pub(crate) async fn usage(
    State(broker): State<Broker>,
    headers: HeaderMap,
    Json(mut value): Json<Value>,
) -> StatusCode {
    let Ok(tenant) = tenant(&broker, &headers) else {
        return StatusCode::UNAUTHORIZED;
    };
    let Ok(billing) = billing(&tenant) else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    value["resourceId"] = json!(tenant.binding.id);
    value["meter"] = json!("inference");
    value["connectionOwnership"] = json!("platform");
    match billing
        .post::<_, Value>("/api/internal/billing/usage", &value)
        .await
    {
        Ok(_) => StatusCode::NO_CONTENT,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

#[cfg(test)]
mod billing_tests {
    use super::*;
    #[test]
    fn private_billing_requires_a_bounded_real_ca_bundle() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), crate::tests::TEST_CA).unwrap();
        let ca = billing_ca(file.path()).unwrap();
        let binding =
            crate::authority::Binding::new("https://billing.internal/", &ca, &"b".repeat(64))
                .unwrap();
        assert!(crate::authority::Authority::new(&binding).is_ok());
        for invalid in ["", "not a certificate"] {
            std::fs::write(file.path(), invalid).unwrap();
            assert!(billing_ca(file.path()).is_err());
        }
        assert!(billing_ca(std::path::Path::new("relative.pem")).is_err());
    }
}
