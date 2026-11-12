//! Remove providers and profiles within a verified tenant workspace.
use super::{remote, scope};
use crate::{
    ApiError,
    proto::openshell::v1::{
        DeleteProviderProfileRequest, DeleteProviderRequest, ListProviderProfilesRequest,
        ListProvidersRequest, open_shell_client,
    },
    store::Binding,
};
use axum::http::StatusCode;
use std::collections::BTreeSet;
use tonic::{Code, transport::Channel};

type Client = open_shell_client::OpenShellClient<Channel>;

pub(super) async fn remove_providers(
    client: &mut Client,
    binding: &Binding,
) -> Result<(), ApiError> {
    // Read and validate every page before the first provider mutation.
    let providers = provider_names(client, binding).await?;
    let profiles = profile_ids(client, binding).await?;
    for name in providers {
        let result = client
            .delete_provider(DeleteProviderRequest {
                workspace_scope: scope(&binding.workspace_id),
                name,
                allow_missing: true,
                request_id: String::new(),
            })
            .await;
        if let Err(error) = result
            && error.code() != Code::NotFound
        {
            return Err(remote(error));
        }
    }
    for id in profiles {
        let result = client
            .delete_provider_profile(DeleteProviderProfileRequest {
                workspace_scope: scope(&binding.workspace_id),
                id,
                allow_missing: true,
                request_id: String::new(),
            })
            .await;
        if let Err(error) = result
            && error.code() != Code::NotFound
        {
            return Err(remote(error));
        }
    }
    Ok(())
}

async fn provider_names(
    client: &mut Client,
    binding: &Binding,
) -> Result<BTreeSet<String>, ApiError> {
    let mut names = BTreeSet::new();
    let mut page_token = String::new();
    let mut pages = BTreeSet::new();
    loop {
        let response = client
            .list_providers(ListProvidersRequest {
                workspace_scope: scope(&binding.workspace_id),
                page_size: 100,
                page_token,
                label_selector: String::new(),
            })
            .await;
        let response = match response {
            Ok(response) => response.into_inner(),
            Err(error) if error.code() == Code::NotFound => return Ok(names),
            Err(error) => return Err(remote(error)),
        };
        for provider in response.providers {
            let metadata = provider
                .metadata
                .ok_or(ApiError(StatusCode::CONFLICT, "provider_ownership_unknown"))?;
            if metadata.workspace != binding.workspace_id || metadata.name.is_empty() {
                return Err(ApiError(
                    StatusCode::CONFLICT,
                    "provider_ownership_mismatch",
                ));
            }
            names.insert(metadata.name);
        }
        page_token = response.next_page_token;
        if page_token.is_empty() {
            return Ok(names);
        }
        if !pages.insert(page_token.clone()) {
            return Err(ApiError(
                StatusCode::BAD_GATEWAY,
                "provider_pagination_repeated",
            ));
        }
    }
}

async fn profile_ids(client: &mut Client, binding: &Binding) -> Result<BTreeSet<String>, ApiError> {
    let mut ids = BTreeSet::new();
    let mut page_token = String::new();
    let mut pages = BTreeSet::new();
    loop {
        let response = client
            .list_provider_profiles(ListProviderProfilesRequest {
                workspace_scope: scope(&binding.workspace_id),
                page_size: 100,
                page_token,
            })
            .await;
        let response = match response {
            Ok(response) => response.into_inner(),
            Err(error) if error.code() == Code::NotFound => return Ok(ids),
            Err(error) => return Err(remote(error)),
        };
        for profile in response.profiles {
            if profile.scope == "workspace"
                && profile.source != "builtin"
                && !profile.source.starts_with("interceptor/")
            {
                if profile.id.is_empty() {
                    return Err(ApiError(
                        StatusCode::CONFLICT,
                        "provider_profile_identity_unknown",
                    ));
                }
                ids.insert(profile.id);
            }
        }
        page_token = response.next_page_token;
        if page_token.is_empty() {
            return Ok(ids);
        }
        if !pages.insert(page_token.clone()) {
            return Err(ApiError(
                StatusCode::BAD_GATEWAY,
                "provider_profile_pagination_repeated",
            ));
        }
    }
}
