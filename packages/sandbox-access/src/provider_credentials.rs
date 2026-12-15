//! Host-only model keys from the authenticated Studio's own workspace.
use crate::proto::openshell::v1::{
    GetProviderCredentialsRequest, open_shell_client::OpenShellClient,
};
use crate::{ApiError, App, store::Caller};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::OnceCell;
use tonic::transport::Channel;

/// Reuse the primary gateway connection, never credential values.
#[derive(Clone, Default)]
pub struct Gateway(Arc<OnceCell<OpenShellClient<Channel>>>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    provider: String,
    key: String,
}

const UNAVAILABLE: ApiError = ApiError(StatusCode::BAD_GATEWAY, "provider_credential_unavailable");

pub(crate) async fn export(
    State(app): State<App>,
    headers: HeaderMap,
    request: Result<Json<Request>, axum::extract::rejection::JsonRejection>,
) -> Response {
    // Refusals also cannot be cached. Error diagnostics never contain a gateway key.
    let mut response = match request {
        Ok(Json(request)) => resolve(&app, &headers, request).await.into_response(),
        Err(error) => error.into_response(),
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

async fn resolve(
    app: &App,
    headers: &HeaderMap,
    request: Request,
) -> Result<Json<serde_json::Value>, ApiError> {
    let principal = app
        .identity
        .authenticate(&app.store, headers, "provider-credentials")
        .await?;
    let (binding, caller) = app
        .store
        .caller(&principal)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
    if caller != Caller::Studio {
        return Err(ApiError(StatusCode::FORBIDDEN, "studio_required"));
    }
    if system_provider_library::connection_id(&request.provider).is_none()
        || !matches!(
            request.key.as_str(),
            "OPENROUTER_API_KEY" | "OPENAI_API_KEY" | "ANTHROPIC_API_KEY" | "TUARA_API_KEY"
        )
    {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "invalid_provider_credential_request",
        ));
    }
    let mut gateway = app
        .provider_credentials
        .0
        .get_or_try_init(|| crate::provision::admin_client(app))
        .await?
        .clone();
    let mut credentials = gateway
        .get_provider_credentials(GetProviderCredentialsRequest {
            name: request.provider,
            // Never accept a caller-selected workspace, even from a trusted Studio.
            workspace_scope: crate::provision::scope(&binding.workspace_id),
            credential_keys: vec![request.key.clone()],
            minimum_remaining_lifetime: Some(prost_types::Duration {
                seconds: 300,
                nanos: 0,
            }),
        })
        .await
        .map_err(|_| UNAVAILABLE)?
        .into_inner()
        .credentials;
    let value = credentials
        .remove(&request.key)
        .filter(|v| !v.value.is_empty() && v.value.len() <= 8192)
        .ok_or(UNAVAILABLE)?;
    // Enrollment may have been removed while the gateway was answering.
    if app.store.caller(&principal).map_err(|_| UNAVAILABLE)? != Some((binding, Caller::Studio)) {
        return Err(ApiError(StatusCode::FORBIDDEN, "studio_required"));
    }
    Ok(Json(serde_json::json!({"value": value.value})))
}

#[cfg(test)]
#[path = "provider_credentials_tests.rs"]
mod tests;
