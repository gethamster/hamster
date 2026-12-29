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
use std::{sync::Arc, time::Duration};
use system_provider_library::codex_models::{self, Model};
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct CatalogRequest {
    provider: String,
    account_id: String,
}

enum Lookup {
    Export(Request),
    Codex(CatalogRequest),
}

const UNAVAILABLE: ApiError = ApiError(StatusCode::BAD_GATEWAY, "provider_credential_unavailable");

pub(crate) async fn export(
    State(app): State<App>,
    headers: HeaderMap,
    request: Result<Json<Request>, axum::extract::rejection::JsonRejection>,
) -> Response {
    // Refusals also cannot be cached. Error diagnostics never contain a gateway key.
    let mut response = match request {
        Ok(Json(request)) => resolve(&app, &headers, Lookup::Export(request))
            .await
            .into_response(),
        Err(error) => error.into_response(),
    };
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

/// The caller cannot choose the target or credential key. Only the picker leaves
/// sandbox access. The credential export route still rejects subscription tokens.
pub(crate) async fn codex_models(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<CatalogRequest>,
) -> Response {
    let mut response = resolve(&app, &headers, Lookup::Codex(input))
        .await
        .into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

async fn resolve(
    app: &App,
    headers: &HeaderMap,
    lookup: Lookup,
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
    let invalid = ApiError(
        StatusCode::BAD_REQUEST,
        "invalid_provider_credential_request",
    );
    let (provider, key) = match &lookup {
        Lookup::Export(request)
            if matches!(
                request.key.as_str(),
                "OPENROUTER_API_KEY" | "OPENAI_API_KEY" | "ANTHROPIC_API_KEY" | "TUARA_API_KEY"
            ) =>
        {
            (&request.provider, request.key.as_str())
        }
        Lookup::Codex(request)
            if !request.account_id.is_empty()
                && request.account_id.len() <= 256
                && request.account_id.bytes().all(|b| b.is_ascii_graphic()) =>
        {
            (&request.provider, "SYSTEM_CODEX_ACCESS_TOKEN")
        }
        _ => return Err(invalid),
    };
    if system_provider_library::connection_id(provider).is_none() {
        return Err(invalid);
    }
    let mut gateway = app
        .provider_credentials
        .0
        .get_or_try_init(|| crate::provision::admin_client(app))
        .await?
        .clone();
    let mut credentials = gateway
        .get_provider_credentials(GetProviderCredentialsRequest {
            name: provider.clone(),
            // Never accept a caller-selected workspace, even from a trusted Studio.
            workspace_scope: crate::provision::scope(&binding.workspace_id),
            credential_keys: vec![key.to_owned()],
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
        .remove(key)
        .filter(|v| !v.value.is_empty() && v.value.len() <= 8192)
        .ok_or(UNAVAILABLE)?;
    // Enrollment may have been removed while the gateway was answering.
    if app.store.caller(&principal).map_err(|_| UNAVAILABLE)?
        != Some((binding.clone(), Caller::Studio))
    {
        return Err(ApiError(StatusCode::FORBIDDEN, "studio_required"));
    }
    if let Lookup::Codex(request) = lookup {
        let models = fetch_models(
            "https://chatgpt.com/backend-api/codex/models",
            &value.value,
            &request.account_id,
        )
        .await?;
        if app.store.caller(&principal).map_err(|_| UNAVAILABLE)? != Some((binding, Caller::Studio))
        {
            return Err(ApiError(StatusCode::FORBIDDEN, "studio_required"));
        }
        return Ok(Json(serde_json::json!({"models": models})));
    }
    Ok(Json(serde_json::json!({"value": value.value})))
}

// The model catalog protocol used by Codex CLI 0.179.0. Model responses include
// full instructions, so bound the stream even without a Content-Length header.
async fn fetch_models(endpoint: &str, token: &str, account: &str) -> Result<Vec<Model>, ApiError> {
    let mut response = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| UNAVAILABLE)?
        .get(endpoint)
        .query(&[("client_version", "0.179.0")])
        .bearer_auth(token)
        .header("ChatGPT-Account-Id", account)
        .header("originator", "hamster")
        .send()
        .await
        .map_err(|_| UNAVAILABLE)?;
    if !response.status().is_success()
        || response
            .content_length()
            .is_some_and(|n| n > codex_models::MAX_BYTES as u64)
    {
        return Err(UNAVAILABLE);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| UNAVAILABLE)? {
        if chunk.len() > codex_models::MAX_BYTES - body.len() {
            return Err(UNAVAILABLE);
        }
        body.extend_from_slice(&chunk);
    }
    codex_models::visible(&body).ok_or(UNAVAILABLE)
}

#[cfg(test)]
#[path = "provider_credentials_tests.rs"]
mod tests;
