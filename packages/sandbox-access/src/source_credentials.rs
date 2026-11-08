//! Rekey legacy Our Git tokens at the gateway. Values never cross the Access proxy.
use crate::{
    ApiError, App,
    proto::openshell::{
        datamodel::v1::{ObjectMeta, Provider},
        v1::{
            GetProviderCredentialsRequest, GetProviderProfileRequest, GetProviderRequest,
            UpdateProviderRequest,
        },
    },
    provision::{admin_client_for, scope},
    runtime::Runtime,
    store::Binding,
};
use axum::http::StatusCode;
use prost::Message;
use std::collections::HashMap;
use system_provider_library::{
    OUR_GIT_TOKEN_KEY, connection_id, our_git_token_alias, profile_name, wire,
};

const UNAVAILABLE: ApiError = ApiError(StatusCode::BAD_GATEWAY, "source_credential_upgrade_failed");

/// Only the verified Studio system actor reaches this after a live enrollment check.
pub(crate) async fn rekey(
    app: &App,
    binding: &Binding,
    runtime: Runtime,
    name: &str,
) -> Result<(), ApiError> {
    let Some(id) = connection_id(name) else {
        return Ok(());
    };
    let profile_name = profile_name(id);
    let mut gateway = admin_client_for(app, runtime).await?;
    let workspace = scope(&binding.workspace_id);
    let mut profile = gateway
        .get_provider_profile(GetProviderProfileRequest {
            id: profile_name.clone(),
            workspace_scope: workspace.clone(),
        })
        .await
        .map_err(|_| UNAVAILABLE)?
        .into_inner()
        .profile
        .ok_or(UNAVAILABLE)?;
    if profile
        .annotations
        .get("system.library")
        .map(String::as_str)
        != Some("our-git")
    {
        return Ok(());
    }
    profile.resource_version = 0;
    profile.source.clear();
    profile.scope.clear();
    let config = app.config.for_runtime(runtime).map_err(|_| UNAVAILABLE)?;
    let recipe = profile.encode_to_vec();
    if wire::is_previous_profile(&recipe, config.provider_execution_scope)
        .map_err(|_| UNAVAILABLE)?
    {
        // Studio uses the profile version to add the alias first.
        return Ok(());
    }
    wire::validate_profile_for_scope(&recipe, config.provider_execution_scope)
        .map_err(|_| UNAVAILABLE)?;
    let provider = gateway
        .get_provider(GetProviderRequest {
            name: name.to_owned(),
            workspace_scope: workspace.clone(),
        })
        .await
        .map_err(|_| UNAVAILABLE)?
        .into_inner()
        .provider
        .ok_or(UNAVAILABLE)?;
    if provider.r#type != profile_name || provider.profile_workspace != binding.workspace_id {
        return Err(UNAVAILABLE);
    }
    let exists = |key| {
        provider.credentials.contains_key(key) || provider.credential_handles.contains_key(key)
    };
    if !exists(OUR_GIT_TOKEN_KEY) {
        return Ok(());
    }
    let alias = our_git_token_alias(id);
    let mut credentials = HashMap::from([(OUR_GIT_TOKEN_KEY.to_owned(), String::new())]);
    let mut expirations = HashMap::new();
    let resource_version = provider
        .metadata
        .as_ref()
        .ok_or(UNAVAILABLE)?
        .resource_version;
    if !exists(&alias) {
        let token = if runtime == Runtime::Standard && app.config.standard_runtime.is_some() {
            // The primary is migrated first. The normal gateway uses its shared credential driver.
            "openshell:shared-credential".to_owned()
        } else {
            let mut result = gateway
                .get_provider_credentials(GetProviderCredentialsRequest {
                    name: name.to_owned(),
                    workspace_scope: workspace.clone(),
                    credential_keys: vec![OUR_GIT_TOKEN_KEY.into()],
                    minimum_remaining_lifetime: None,
                })
                .await
                .map_err(|_| UNAVAILABLE)?
                .into_inner()
                .credentials;
            let value = result.remove(OUR_GIT_TOKEN_KEY).ok_or(UNAVAILABLE)?;
            if let Some(expiry) = value.expiration_time {
                expirations.insert(alias.clone(), expiry);
            }
            value.value
        };
        credentials.insert(alias, token);
    }
    gateway
        .update_provider(UpdateProviderRequest {
            provider: Some(Provider {
                metadata: Some(ObjectMeta {
                    name: name.to_owned(),
                    resource_version,
                    ..Default::default()
                }),
                credentials,
                ..Default::default()
            }),
            workspace_scope: workspace,
            clear_credential_expiration_keys: vec![OUR_GIT_TOKEN_KEY.into()],
            credential_expiration_times: expirations,
            request_id: uuid::Uuid::new_v4().to_string(),
        })
        .await
        .map_err(|error| {
            tracing::warn!(provider_id=id, status=?error.code(), "Our Git credential rekey failed");
            UNAVAILABLE
        })?;
    Ok(())
}
