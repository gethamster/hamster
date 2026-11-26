//! Short-lived Vertex access. Inference goes directly through OpenShell.
use crate::{config::Tenant, proxy::Broker};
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
        Err(status) => (status, Json(json!({"error":"model_session_unavailable"}))).into_response(),
    }
}

/// The billing authority's read-only credit check for `tenant`, before any platform-funded
/// model call: a refusal (no credits) is `402`; no billing authority, or one that does not
/// answer, is `503`.
pub(crate) async fn credits(tenant: &Tenant) -> Result<(), StatusCode> {
    billing(tenant)?
        .post::<_, Value>(
            "/api/internal/billing/model-session",
            &json!({"resourceId":tenant.binding.id}),
        )
        .await
        .map(drop)
        .map_err(|error| {
            if crate::authority::is_refusal(&error) {
                StatusCode::PAYMENT_REQUIRED
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            }
        })
}

async fn credential(broker: &Broker, headers: &HeaderMap) -> Result<Value, StatusCode> {
    let tenant = tenant(broker, headers)?;
    credits(&tenant).await?;
    let source = tenant
        .sources
        .iter()
        .find_map(|source| match source.as_ref() {
            crate::config::CredentialSource::Google(source) => Some(source),
            _ => None,
        })
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let (token, expires) = source
        .issue(&CancellationToken::new())
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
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
