//! The platform GitHub App on behalf of each tenant's Studio. This service alone
//! holds the App's private key and client secret. It records only what it saw
//! first-hand per tenant: the GitHub account each member linked through its own
//! code exchange, and what GitHub listed that member reaching. A tenant sees and
//! binds only what one of its members linked now reaches, and an installation is
//! connected for it only while one of them does. Every token or check request
//! names the binders it stands on; each must be linked in the calling tenant and
//! hold write on its repository now. Requests never change that record. Tokens,
//! codes and secrets never appear in logs or errors.
use crate::{
    ApiError, App,
    proto::openshell::{
        datamodel::v1::{ObjectMeta, Provider},
        v1::{
            ConfigureProviderRefreshRequest, CreateProviderRequest,
            ProviderCredentialRefreshStrategy, UpdateProviderRequest,
        },
    },
    provision::{admin_client, scope},
    store::{self, Caller},
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use std::sync::Arc;
use system_github_authority::{
    self as authority,
    wire::{self, Refusal},
};
use uuid::Uuid;

#[cfg(test)]
#[path = "github_tests.rs"]
mod tests;

/// More binders than any one project names.
const MAX_BINDERS: usize = 100;

fn refused(refusal: Refusal) -> ApiError {
    ApiError(refusal.status(), refusal.code())
}

/// A refusal or an outage is logged here once; Studio sees only the fixed code.
fn github_error(error: authority::Error) -> ApiError {
    let refusal = Refusal::of(&error);
    if matches!(refusal, Refusal::GitHubRefused | Refusal::GitHubUnavailable) {
        tracing::warn!(
            code = refusal.code(),
            "GitHub did not answer a tenant's request"
        );
    }
    refused(refusal)
}

fn store_error<E>(_: E) -> ApiError {
    refused(Refusal::StoreUnavailable)
}

/// A tenant's Studio, admitted under its own GitHub window.
struct Studio {
    binding: store::Binding,
    github: Arc<authority::App>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

/// The calling tenant's Studio and the App, or why not, admitted in the tenant's
/// own GitHub window ([`crate::limits::github_budget`]).
async fn studio(app: &App, headers: &HeaderMap) -> Result<Studio, ApiError> {
    let principal = app.identity.authenticate(&app.store, headers).await?;
    let (binding, caller) = app
        .store
        .caller(&principal)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
    if caller != Caller::Studio {
        return Err(ApiError(StatusCode::FORBIDDEN, "studio_required"));
    }
    let github = app
        .config
        .github
        .clone()
        .ok_or(refused(Refusal::GitHubNotConfigured))?;
    let (window, limit) = crate::limits::github_budget(&binding.tenant_id);
    let permit = app.limits.admit(&window, limit).await?;
    Ok(Studio {
        binding,
        github,
        _permit: permit,
    })
}

/// `GET /v1/github/app`: the App this service holds, for Studio to agree on.
pub async fn identity(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<wire::AppIdentity>, ApiError> {
    Ok(Json(studio(&app, &headers).await?.github.identity()))
}

/// `POST /v1/github/link`: exchange a member's authorization code, read what
/// GitHub lists them reaching, store their token in the tenant's gateway, then
/// record what was seen. A relink replaces the member's reach.
pub async fn link(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<wire::LinkRequest>,
) -> Result<Json<wire::Linked>, ApiError> {
    let studio = studio(&app, &headers).await?;
    let tenant = &studio.binding.tenant_id;
    // Decided before anything is stored, so a GitHub failure here stores nothing.
    let (token, linked) = studio.github.link(&input).await.map_err(github_error)?;
    save_member(&app, &studio, input.member, &token).await?;
    let link = store::GitHubLink {
        account: linked.account.clone(),
        reach: linked.reach.clone(),
    };
    app.store
        .update_github_tenant(tenant, |record| record.links.insert(input.member, link))
        .await
        .map_err(store_error)?;
    tracing::info!(%tenant, reached = linked.reach.len(), "linked a member's GitHub account");
    Ok(Json(linked))
}

/// The member's user token as their provider in the tenant's primary gateway, which
/// refreshes it itself.
async fn save_member(
    app: &App,
    studio: &Studio,
    member: Uuid,
    token: &authority::UserToken,
) -> Result<(), ApiError> {
    let (binding, github) = (&studio.binding, &studio.github);
    let workspace = scope(&binding.workspace_id);
    let name = authority::user_provider(member);
    let mut gateway = admin_client(app).await?;
    let provider = Provider {
        metadata: Some(ObjectMeta {
            name: name.clone(),
            ..Default::default()
        }),
        r#type: authority::USER_PROVIDER_TYPE.into(),
        credentials: [(
            authority::USER_CREDENTIAL.to_owned(),
            token.access_token.clone(),
        )]
        .into(),
        profile_workspace: binding.workspace_id.clone(),
        ..Default::default()
    };
    let refresh = github.refresh(token);
    let created = gateway
        .create_provider(CreateProviderRequest {
            provider: Some(provider.clone()),
            workspace_scope: workspace.clone(),
            request_id: Uuid::new_v4().to_string(),
        })
        .await;
    let saved = match created {
        // An existing provider is replaced in place; its type never changes.
        Err(status) if status.code() == tonic::Code::AlreadyExists => gateway
            .update_provider(UpdateProviderRequest {
                provider: Some(Provider {
                    r#type: String::new(),
                    ..provider
                }),
                workspace_scope: workspace.clone(),
                ..Default::default()
            })
            .await
            .map(|_| ()),
        other => other.map(|_| ()),
    };
    match saved {
        Ok(()) => {}
        // A credential the gateway already refreshes refuses an overwrite; the
        // new grant below re-arms its refresh.
        Err(status) if status.code() == tonic::Code::FailedPrecondition && refresh.is_some() => {}
        Err(status) => {
            tracing::warn!(code = ?status.code(), "storing a member's GitHub credential failed");
            return Err(refused(Refusal::CredentialStoreFailed));
        }
    }
    if let Some(refresh) = refresh {
        gateway
            .configure_provider_refresh(ConfigureProviderRefreshRequest {
                provider: name,
                credential_key: authority::USER_CREDENTIAL.into(),
                strategy: ProviderCredentialRefreshStrategy::Oauth2RefreshToken as i32,
                material: refresh.material.into_iter().collect(),
                secret_material_keys: refresh
                    .secret_keys
                    .iter()
                    .map(|key| (*key).to_owned())
                    .collect(),
                workspace_scope: workspace,
                request_id: Uuid::new_v4().to_string(),
                expiration_time: Some(prost_types::Timestamp {
                    seconds: refresh.expires_at.timestamp(),
                    nanos: 0,
                }),
            })
            .await
            .map_err(|status| {
                tracing::warn!(code = ?status.code(), "arming a member's GitHub refresh failed");
                refused(Refusal::CredentialStoreFailed)
            })?;
    }
    Ok(())
}

/// `DELETE /v1/github/links/{member}`: forget a member's GitHub account and all
/// they reached, so an installation only they reached is no longer connected.
pub async fn unlink(
    State(app): State<App>,
    headers: HeaderMap,
    Path(member): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let studio = studio(&app, &headers).await?;
    app.store
        .update_github_tenant(&studio.binding.tenant_id, |record| {
            record.links.remove(&member)
        })
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /v1/github/links`: the linked members, and the installations they reach.
pub async fn links(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<wire::Links>, ApiError> {
    let studio = studio(&app, &headers).await?;
    let record = app
        .store
        .github_tenant(&studio.binding.tenant_id)
        .map_err(store_error)?;
    Ok(Json(wire::Links {
        installations: record.installations().into_iter().collect(),
        members: record.links.into_keys().collect(),
    }))
}

/// The tenant's record and the live installation, only while a linked member
/// reaches it; [`authority::App::installation`] answers only this App's own.
async fn connected_installation(
    app: &App,
    studio: &Studio,
    id: u64,
) -> Result<(store::GitHubTenant, authority::Installation), ApiError> {
    let record = app
        .store
        .github_tenant(&studio.binding.tenant_id)
        .map_err(store_error)?;
    if !record.installations().contains(&id) {
        return Err(refused(Refusal::InstallationNotConnected));
    }
    match studio.github.installation(id).await {
        Ok(found) => Ok((record, found)),
        Err(authority::Error::NotFound) => Err(refused(Refusal::InstallationNotConnected)),
        Err(error) => Err(github_error(error)),
    }
}

/// `GET /v1/github/installations/{id}`.
pub async fn installation(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Result<Json<authority::Installation>, ApiError> {
    let studio = studio(&app, &headers).await?;
    Ok(Json(connected_installation(&app, &studio, id).await?.1))
}

/// `GET /v1/github/links/{member}/installations/{id}/repositories`: the
/// repositories of the installation that this linked member reaches.
pub async fn repositories(
    State(app): State<App>,
    headers: HeaderMap,
    Path((member, id)): Path<(Uuid, u64)>,
) -> Result<Json<wire::Repositories>, ApiError> {
    let studio = studio(&app, &headers).await?;
    let (record, _) = connected_installation(&app, &studio, id).await?;
    let link = record
        .links
        .get(&member)
        .ok_or(refused(Refusal::MemberNotLinked))?;
    let reach = link.reach.get(&id).cloned().unwrap_or_default();
    let repositories = studio
        .github
        .repositories(id, &reach)
        .await
        .map_err(github_error)?;
    Ok(Json(wire::Repositories { repositories }))
}

/// `DELETE /v1/github/installations/{id}`: disconnect it from the tenant, so no
/// linked member's reach stands on it until they link again.
pub async fn disconnect(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Result<StatusCode, ApiError> {
    let studio = studio(&app, &headers).await?;
    app.store
        .update_github_tenant(&studio.binding.tenant_id, |record| {
            for link in record.links.values_mut() {
                link.reach.remove(&id);
            }
        })
        .await
        .map_err(store_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Every named binder's outcome, and with [`authority::Ask::Mint`] a token for
/// exactly the repositories that kept one with write, decided by the crate's one
/// rule on the members this tenant linked here.
async fn decide(
    app: &App,
    headers: &HeaderMap,
    installation: u64,
    binders: &[wire::Standing],
    ask: authority::Ask<'_>,
) -> Result<wire::Decided, ApiError> {
    let studio = studio(app, headers).await?;
    if binders.is_empty() || binders.len() > MAX_BINDERS {
        return Err(refused(Refusal::InvalidRequest));
    }
    let (record, found) = connected_installation(app, &studio, installation).await?;
    // Key-mode Studio asks only for its own fixed sets; a tenant may ask anything.
    if let authority::Ask::Mint(Some(permissions)) = ask
        && !authority::within(permissions, &found.permissions)
    {
        return Err(refused(Refusal::PermissionsExceedInstallation));
    }
    studio
        .github
        .decide(installation, binders, &record.accounts(), ask)
        .await
        .map_err(github_error)
}

/// `POST /v1/github/tokens`: a one-hour token standing on the named binders.
pub async fn token(
    State(app): State<App>,
    headers: HeaderMap,
    Json(request): Json<wire::TokensRequest>,
) -> Result<Json<wire::Decided>, ApiError> {
    let ask = authority::Ask::Mint(request.permissions.as_ref());
    Ok(Json(
        decide(&app, &headers, request.installation, &request.binders, ask).await?,
    ))
}

/// `POST /v1/github/checks`: the named binders' outcomes, with no token.
pub async fn checks(
    State(app): State<App>,
    headers: HeaderMap,
    Json(request): Json<wire::ChecksRequest>,
) -> Result<Json<wire::Decided>, ApiError> {
    let ask = authority::Ask::Check;
    Ok(Json(
        decide(&app, &headers, request.installation, &request.binders, ask).await?,
    ))
}
