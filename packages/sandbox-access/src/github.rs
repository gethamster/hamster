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
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use system_github_authority::{
    self as authority,
    wire::{self, Refusal},
};
use uuid::Uuid;

#[cfg(test)]
#[path = "github_tests.rs"]
mod tests;

fn refused(refusal: Refusal) -> ApiError {
    ApiError(refusal.status(), refusal.code())
}

/// A refusal or an outage is logged here once; Studio sees only the fixed code.
fn github_error(error: authority::Error) -> ApiError {
    github_refusal(Refusal::of(&error))
}

fn github_refusal(refusal: Refusal) -> ApiError {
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

/// Each tenant's own App, loaded from the store at its first use; none for a
/// tenant on the platform App. Setting or removing a tenant's App drops its entry.
#[derive(Clone, Default)]
pub struct TenantApps(Arc<Mutex<HashMap<String, Option<Arc<authority::App>>>>>);

impl TenantApps {
    /// The tenant's own App. The store is read under the lock, so an entry
    /// dropped after a write is never filled from the record it replaced.
    fn get(&self, app: &App, tenant: &str) -> Result<Option<Arc<authority::App>>, ApiError> {
        let mut held = self.0.lock().map_err(store_error)?;
        if let Some(found) = held.get(tenant) {
            return Ok(found.clone());
        }
        let loaded = match app.store.tenant_app(tenant).map_err(store_error)? {
            Some(own) => Some(Arc::new(tenant_github(app, own).map_err(store_error)?)),
            None => None,
        };
        held.insert(tenant.to_owned(), loaded.clone());
        Ok(loaded)
    }

    fn forget(&self, tenant: &str) {
        if let Ok(mut held) = self.0.lock() {
            held.remove(tenant);
        }
    }
}

/// The GitHub the platform App uses, which tenants' own Apps use too.
fn github_hosts(app: &App) -> (&str, &str) {
    app.config.github.as_ref().map_or(
        (authority::DEFAULT_API, authority::DEFAULT_WEB),
        |platform| platform.hosts(),
    )
}

/// A tenant's own App.
fn tenant_github(app: &App, own: store::TenantApp) -> authority::Result<authority::App> {
    let (api, web) = github_hosts(app);
    authority::App::new(authority::Config {
        app_id: own.app_id,
        client_id: own.client_id,
        slug: own.slug,
        callback_url: None,
        client_secret: own.client_secret,
        private_key_pem: own.private_key_pem,
        api: api.to_owned(),
        web: web.to_owned(),
        user_agent: crate::config::GITHUB_USER_AGENT.into(),
    })
}

/// A tenant's Studio, admitted under its own GitHub window.
struct Studio {
    binding: store::Binding,
    github: Arc<authority::App>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

/// The calling tenant's Studio, or why not.
async fn caller(app: &App, headers: &HeaderMap) -> Result<store::Binding, ApiError> {
    let principal = app.identity.authenticate(&app.store, headers).await?;
    let (binding, caller) = app
        .store
        .caller(&principal)
        .map_err(|_| ApiError(StatusCode::SERVICE_UNAVAILABLE, "identity_unavailable"))?
        .ok_or(ApiError(StatusCode::UNAUTHORIZED, "invalid_identity"))?;
    if caller != Caller::Studio {
        return Err(ApiError(StatusCode::FORBIDDEN, "studio_required"));
    }
    Ok(binding)
}

/// Admit one call in the tenant's own GitHub window ([`crate::limits::github_budget`]).
async fn admit(
    app: &App,
    binding: &store::Binding,
) -> Result<tokio::sync::OwnedSemaphorePermit, ApiError> {
    let (window, limit) = crate::limits::github_budget(&binding.tenant_id);
    app.limits.admit(&window, limit).await
}

/// The App the tenant uses and whether it is its own; else the platform App.
fn held(app: &App, tenant: &str) -> Result<(Arc<authority::App>, bool), ApiError> {
    match app.github_apps.get(app, tenant)? {
        Some(own) => Ok((own, true)),
        None => Ok((
            app.config
                .github
                .clone()
                .ok_or(refused(Refusal::GitHubNotConfigured))?,
            false,
        )),
    }
}

/// The calling tenant's Studio and its App (its own, else the platform App), or
/// why not, admitted in the tenant's own GitHub window.
async fn studio(app: &App, headers: &HeaderMap) -> Result<Studio, ApiError> {
    let binding = caller(app, headers).await?;
    let (github, _) = held(app, &binding.tenant_id)?;
    let permit = admit(app, &binding).await?;
    Ok(Studio {
        binding,
        github,
        _permit: permit,
    })
}

/// `GET /v1/github/app`: the App this service holds for the tenant, which a
/// Studio with no App settings of its own learns and uses. It makes no GitHub
/// request, so it is outside the tenant's GitHub window: Studio asks whenever
/// it shows the App.
pub async fn identity(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<Json<wire::AppIdentity>, ApiError> {
    let binding = caller(&app, &headers).await?;
    let (github, own) = held(&app, &binding.tenant_id)?;
    Ok(Json(wire::AppIdentity {
        own: Some(own),
        ..github.identity()
    }))
}

/// How sandbox access answers a GitHub error about the tenant's own App: an
/// outage is unavailable, anything else GitHub did not accept. Why is logged
/// here: Studio is told only that the App was refused.
fn app_refused(tenant: &str, error: authority::Error) -> ApiError {
    match error {
        authority::Error::Unavailable => github_refusal(Refusal::GitHubUnavailable),
        reason => {
            tracing::warn!(%tenant, %reason, "GitHub did not accept a tenant's own App");
            refused(Refusal::AppRefused)
        }
    }
}

/// `PUT /v1/github/app`: the tenant's own App in place of the platform App,
/// from the code GitHub gave for an App created from its manifest, or from an
/// App's credentials. GitHub must accept the App's key and client secret
/// before anything changes. A different App starts the tenant's GitHub record
/// over.
pub async fn set_app(
    State(app): State<App>,
    headers: HeaderMap,
    Json(request): Json<wire::OwnApp>,
) -> Result<Json<wire::AppIdentity>, ApiError> {
    let binding = caller(&app, &headers).await?;
    let _permit = admit(&app, &binding).await?;
    let tenant = &binding.tenant_id;
    let refuse = |error| app_refused(tenant, error);
    let own = store::TenantApp::from(match request {
        wire::OwnApp::Manifest { code } => authority::convert_manifest(
            &code,
            github_hosts(&app).0,
            crate::config::GITHUB_USER_AGENT,
        )
        .await
        .map_err(refuse)?,
        wire::OwnApp::Credentials(credentials) => credentials,
    });
    if !authority::valid_slug(&own.slug) {
        return Err(refuse(authority::Error::Invalid(
            "the App's slug is not a URL name",
        )));
    }
    let github = tenant_github(&app, own.clone()).map_err(refuse)?;
    github.verify().await.map_err(refuse)?;
    let changed = app.store.set_tenant_app(tenant, Some(&own)).await;
    // Whatever the store did, the next call reads it again.
    app.github_apps.forget(tenant);
    let changed = changed.map_err(store_error)?;
    tracing::info!(%tenant, changed, "the tenant holds its own GitHub App");
    Ok(Json(wire::AppIdentity {
        own: Some(true),
        ..github.identity()
    }))
}

/// `DELETE /v1/github/app`: return the tenant to the platform App, starting
/// its GitHub record over when it held its own.
pub async fn remove_app(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let binding = caller(&app, &headers).await?;
    let _permit = admit(&app, &binding).await?;
    let tenant = &binding.tenant_id;
    let changed = app.store.set_tenant_app(tenant, None).await;
    app.github_apps.forget(tenant);
    let changed = changed.map_err(store_error)?;
    tracing::info!(%tenant, changed, "the tenant uses the platform GitHub App");
    Ok(StatusCode::NO_CONTENT)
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
    // A workspace enrolled before enrollment imported the GitHub provider
    // profiles gets them here, on every gateway, before the first provider of
    // their types: the gateway refuses a provider whose profile is missing.
    // Before the code exchange, so a gateway failure leaves the member's
    // single-use code unspent.
    for runtime in app.config.runtimes() {
        let mut gateway = admin_client(&app.for_runtime(runtime)?).await?;
        crate::fixed_profiles::ensure(&mut gateway, &studio.binding).await?;
    }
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
    Ok(Json(tenant(&app, &studio)?.links()))
}

/// The calling tenant's GitHub record.
fn tenant(app: &App, studio: &Studio) -> Result<store::GitHubTenant, ApiError> {
    app.store
        .github_tenant(&studio.binding.tenant_id)
        .map_err(store_error)
}

/// `GET /v1/github/installations/{id}`.
pub async fn installation(
    State(app): State<App>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> Result<Json<authority::Installation>, ApiError> {
    let studio = studio(&app, &headers).await?;
    tenant(&app, &studio)?
        .installation(&studio.github, id)
        .await
        .map(Json)
        .map_err(github_refusal)
}

/// `GET /v1/github/links/{member}/installations/{id}/repositories`: the
/// repositories of the installation that this linked member reaches.
pub async fn repositories(
    State(app): State<App>,
    headers: HeaderMap,
    Path((member, id)): Path<(Uuid, u64)>,
) -> Result<Json<wire::Repositories>, ApiError> {
    let studio = studio(&app, &headers).await?;
    let repositories = tenant(&app, &studio)?
        .repositories(&studio.github, member, id)
        .await
        .map_err(github_refusal)?;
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
    tenant(app, &studio)?
        .decide(&studio.github, installation, binders, ask)
        .await
        .map_err(github_refusal)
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
