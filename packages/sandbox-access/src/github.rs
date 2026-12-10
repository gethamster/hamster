//! The platform GitHub App on behalf of each tenant's Studio. This service alone
//! holds the App's private key and client secret. It records only what it saw
//! first-hand per tenant: the GitHub account each member linked through its own
//! code exchange, and what GitHub listed that member reaching. A tenant sees and
//! binds only what one of its members linked now reaches, or what was added to a
//! reached installation since and GitHub says they can push to; an installation is
//! connected for it only while one of them does. Every token or check request
//! names the binders it stands on; each must be linked in the calling tenant and
//! hold write on its repository now. Requests never change that record. Tokens,
//! codes and secrets never appear in logs or errors.
use crate::{
    ApiError, App,
    proto::openshell::{
        datamodel::v1::{ObjectMeta, Provider},
        v1::{
            ConfigureProviderRefreshRequest, CreateProviderRequest, DeleteProviderRequest,
            GetProviderCredentialsRequest, GetProviderRequest, ProviderCredentialRefreshStrategy,
            UpdateProviderRequest,
        },
    },
    provision::{admin_client, scope},
    store::{self, Caller},
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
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
    #[cfg(test)]
    if let Some(api) = app.config.github_api_override.as_deref() {
        return (api, authority::DEFAULT_WEB);
    }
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
    /// Whether `github` is the tenant's own App.
    own: bool,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

/// The calling tenant's Studio, or why not.
async fn caller(app: &App, headers: &HeaderMap) -> Result<store::Binding, ApiError> {
    let principal = app
        .identity
        .authenticate(&app.store, headers, "github")
        .await?;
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
    let (github, own) = held(app, &binding.tenant_id)?;
    let permit = admit(app, &binding).await?;
    Ok(Studio {
        binding,
        github,
        own,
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

/// Refuse a change of the tenant's App while a member is linked. `to` is the
/// App asked for; none for one GitHub is about to create, which is always
/// another App. Asked before anything is spent at GitHub. The store decides
/// again, under its lock, when it writes.
fn changeable(app: &App, tenant: &str, to: Option<u64>) -> Result<(), ApiError> {
    let held = app.store.tenant_app(tenant).map_err(store_error)?;
    if to.is_some() && held.map(|held| held.app_id) == to {
        return Ok(());
    }
    let record = app.store.github_tenant(tenant).map_err(store_error)?;
    if record.links.is_empty() {
        Ok(())
    } else {
        Err(refused(Refusal::AppConnected))
    }
}

/// `PUT /v1/github/app`: the tenant's own App in place of the platform App,
/// from the code GitHub gave for an App created from its manifest, or from an
/// App's credentials. GitHub must accept the App's key and client secret
/// before anything changes. The App changes only while no member is linked;
/// the same App again, with a new key or client secret, is always taken. A
/// manifest code is not spent while a link is already recorded. A link that
/// is recorded while GitHub converts the code still refuses the change, and
/// that code is spent.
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
        wire::OwnApp::Manifest { code } => {
            changeable(&app, tenant, None)?;
            authority::convert_manifest(
                &code,
                github_hosts(&app).0,
                crate::config::GITHUB_USER_AGENT,
            )
            .await
            .map_err(refuse)?
        }
        wire::OwnApp::Credentials(credentials) => {
            changeable(&app, tenant, Some(credentials.app_id))?;
            credentials
        }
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
    let changed = changed
        .map_err(store_error)?
        .map_err(|store::StillLinked| refused(Refusal::AppConnected))?;
    tracing::info!(%tenant, changed, "the tenant holds its own GitHub App");
    Ok(Json(wire::AppIdentity {
        own: Some(true),
        ..github.identity()
    }))
}

/// `DELETE /v1/github/app`: return the tenant to the platform App. From its
/// own App, only while no member is linked.
pub async fn remove_app(
    State(app): State<App>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let binding = caller(&app, &headers).await?;
    let _permit = admit(&app, &binding).await?;
    let tenant = &binding.tenant_id;
    let changed = app.store.set_tenant_app(tenant, None).await;
    app.github_apps.forget(tenant);
    let changed = changed
        .map_err(store_error)?
        .map_err(|store::StillLinked| refused(Refusal::AppConnected))?;
    tracing::info!(%tenant, changed, "the tenant uses the platform GitHub App");
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /v1/github/link`: exchange a member's authorization code, read what
/// GitHub lists them reaching, record what was seen, then store their token in
/// the tenant's gateway. A relink replaces the member's reach.
pub async fn link(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<wire::LinkRequest>,
) -> Result<Json<wire::Linked>, ApiError> {
    let studio = studio(&app, &headers).await?;
    // A workspace enrolled before enrollment imported the GitHub provider
    // profiles gets them here, on every gateway, before the first provider of
    // their types: the gateway refuses a provider whose profile is missing.
    // Before the code exchange, so a gateway failure leaves the member's
    // single-use code unspent.
    ensure_profiles(&app, &studio).await?;
    // Decided before anything is stored, so a GitHub failure here stores nothing.
    let (token, linked) = studio.github.link(&input).await.map_err(github_error)?;
    record_link(&app, &studio, input.member, token, linked).await
}

/// Ensure every gateway has the GitHub provider profiles, as a link needs.
async fn ensure_profiles(app: &App, studio: &Studio) -> Result<(), ApiError> {
    for runtime in app.config.runtimes() {
        let mut gateway = admin_client(&app.for_runtime(runtime)?).await?;
        crate::fixed_profiles::ensure(&mut gateway, &studio.binding).await?;
    }
    Ok(())
}

/// `POST /v1/github/device`: start a member's device authorization. The device
/// code stays here; Studio gets what the member enters, where, and a handle.
pub async fn device(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<wire::DeviceRequest>,
) -> Result<Json<wire::DeviceStarted>, ApiError> {
    let studio = studio(&app, &headers).await?;
    // The profiles first, as a link needs them: the approved device code is
    // answered once, so nothing may fail between it and storing the token.
    ensure_profiles(&app, &studio).await?;
    let code = studio.github.device_start().await.map_err(github_error)?;
    let handle = app.device_flows.hold(
        &studio.binding.tenant_id,
        input.member,
        studio.github.identity().app_id,
        &code,
    );
    Ok(Json(wire::DeviceStarted {
        handle,
        user_code: code.user_code,
        verification_uri: code.verification_uri,
        expires_in: code.expires_in,
        interval: code.interval,
    }))
}

/// `POST /v1/github/device/link`: ask GitHub once whether the member approved
/// their device authorization; once they did, link them as `POST /v1/github/link`.
#[allow(clippy::result_large_err)] // Pending authorization intentionally returns Axum's concrete response.
pub async fn device_link(
    State(app): State<App>,
    headers: HeaderMap,
    Json(input): Json<wire::DeviceLinkRequest>,
) -> Result<Json<wire::Linked>, Response> {
    let studio = studio(&app, &headers)
        .await
        .map_err(IntoResponse::into_response)?;
    let (token, linked) = match app.device_flows.link(
        &studio.github, &input.handle, &studio.binding.tenant_id, input.member,
    ).await {
        Ok(authority::DeviceLink::NotHeld) => return Err((
            Refusal::DevicePending.status(), Json(serde_json::json!({
                "error": {"code": Refusal::DevicePending.code(), "deviceState": wire::DeviceState::NotHeld}
            })),
        ).into_response()),
        Ok(authority::DeviceLink::Pending { state, interval }) => return Err((
            Refusal::DevicePending.status(), Json(serde_json::json!({
                "error": {"code": Refusal::DevicePending.code(), "deviceState": state, "interval": interval}
            })),
        ).into_response()),
        Ok(authority::DeviceLink::Linked(token, linked)) => {
            app.device_flows.forget(&input.handle);
            (token, linked)
        }
        Err(authority::Error::Unavailable) => {
            return Err(github_error(authority::Error::Unavailable).into_response());
        }
        Err(authority::Error::Reauthenticate) => {
            app.device_flows.forget(&input.handle);
            let refusal = Refusal::CodeRefused;
            return Err((refusal.status(), Json(serde_json::json!({
                "error": {"code": refusal.code(), "deviceState": wire::DeviceState::Refused}
            }))).into_response());
        }
        Err(error) => {
            app.device_flows.forget(&input.handle);
            return Err(github_error(error).into_response());
        }
    };
    record_link(&app, &studio, input.member, token, linked)
        .await
        .map_err(IntoResponse::into_response)
}

/// Record a member's link and store their user token, as GitHub just gave it.
async fn record_link(
    app: &App,
    studio: &Studio,
    member: Uuid,
    token: authority::UserToken,
    linked: wire::Linked,
) -> Result<Json<wire::Linked>, ApiError> {
    let tenant = &studio.binding.tenant_id;
    let link = store::GitHubLink {
        account: linked.account.clone(),
        reach: linked.reach.clone(),
    };
    // The record and the credential are written under the store's lock, which
    // a change of App and an unlink take too. GitHub was asked before it: one
    // slow answer must not hold every tenant's change.
    let _held = app.store.mutation.lock().await;
    // The token is from the App this link started with. If the tenant's App
    // changed since, nothing is written and the member authorizes again.
    // An App replaced and then restored meanwhile is the App in use and the one the member authorized, so its link is written.
    let now = app.store.tenant_app(tenant).map_err(store_error)?;
    if now.map(|own| own.app_id) != studio.own.then(|| studio.github.identity().app_id) {
        return Err(refused(Refusal::CodeRefused));
    }
    // The link first: a credential whose save fails, or whose answer is lost,
    // then belongs to a link that can be disconnected.
    app.store
        .update_github_tenant_locked(tenant, |record| record.links.insert(member, link))
        .map_err(store_error)?;
    save_member(app, studio, member, &token).await?;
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

/// `DELETE /v1/github/links/{member}`: remove the member's credential from
/// the tenant's gateways, then forget their GitHub account and all they
/// reached, so an installation only they reached is no longer connected. Both
/// under the store's lock, which a link is written under: no credential is
/// left without its link. While the credential cannot be removed, the member
/// stays linked and the answer says why.
pub async fn unlink(
    State(app): State<App>,
    headers: HeaderMap,
    Path(member): Path<Uuid>,
) -> Result<StatusCode, ApiError> {
    let studio = studio(&app, &headers).await?;
    let tenant = &studio.binding.tenant_id;
    let mut attempts = 0;
    loop {
        let held = app.store.mutation.lock().await;
        match delete_member(&app, &studio.binding, member).await {
            Ok(()) => {
                app.store
                    .update_github_tenant_locked(tenant, |record| record.links.remove(&member))
                    .map_err(store_error)?;
                return Ok(StatusCode::NO_CONTENT);
            }
            // The gateway's refresh worker can hold the credential for one attempt.
            Err(status) if status.code() == tonic::Code::Aborted && attempts < 2 => {
                attempts += 1;
                drop(held);
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            // A running sandbox still lists the provider.
            Err(status) if status.code() == tonic::Code::FailedPrecondition => {
                return Err(refused(Refusal::CredentialAttached));
            }
            Err(status) => {
                tracing::warn!(code = ?status.code(), "removing a member's GitHub credential failed");
                return Err(refused(Refusal::CredentialStoreFailed));
            }
        }
    }
}

/// Remove the member's provider from each of the tenant's gateways; a missing
/// one is removed. The normal gateway holds only a reference to the primary's
/// secret, so it goes first.
async fn delete_member(
    app: &App,
    binding: &store::Binding,
    member: Uuid,
) -> Result<(), tonic::Status> {
    let mut runtimes: Vec<_> = app.config.runtimes().collect();
    runtimes.reverse();
    for runtime in runtimes {
        let unreachable = |_| tonic::Status::unavailable("the gateway is unreachable");
        let app = app.for_runtime(runtime).map_err(unreachable)?;
        let mut gateway = admin_client(&app).await.map_err(unreachable)?;
        gateway
            .delete_provider(DeleteProviderRequest {
                name: authority::user_provider(member),
                workspace_scope: scope(&binding.workspace_id),
                allow_missing: true,
                request_id: Uuid::new_v4().to_string(),
            })
            .await?;
    }
    Ok(())
}

/// `POST /v1/github/links/{member}/sync`: re-read what a linked member's stored
/// user token reaches across all installations of the tenant's App, updating the
/// stored reach so newly granted organizations or repositories appear without
/// another OAuth popup (interface level 4).
pub async fn sync(
    State(app): State<App>,
    headers: HeaderMap,
    Path(member): Path<Uuid>,
) -> Result<Json<wire::Linked>, ApiError> {
    let studio = studio(&app, &headers).await?;
    let tenant = &studio.binding.tenant_id;
    let token = member_user_token(&app, &studio.binding, member).await?;
    let linked = studio.github.sync(&token).await;
    drop(token);
    let linked = match linked {
        Ok(linked) => linked,
        Err(authority::Error::Reauthenticate) => {
            return Err(refused(Refusal::MemberCredentialUnusable));
        }
        Err(error) => return Err(github_error(error)),
    };
    let link = store::GitHubLink {
        account: linked.account.clone(),
        reach: linked.reach.clone(),
    };
    let _held = app.store.mutation.lock().await;
    let now = app.store.tenant_app(tenant).map_err(store_error)?;
    if now.map(|own| own.app_id) != studio.own.then(|| studio.github.identity().app_id) {
        return Err(refused(Refusal::CodeRefused));
    }
    let updated = app
        .store
        .update_github_tenant_locked(tenant, |record| {
            if !record.links.contains_key(&member) {
                return false;
            }
            record.links.insert(member, link);
            true
        })
        .map_err(store_error)?;
    if !updated {
        return Err(refused(Refusal::MemberNotLinked));
    }
    tracing::info!(
        %tenant,
        reached = linked.reach.len(),
        "synced a member's GitHub installations and reach"
    );
    Ok(Json(linked))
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
/// repositories of the installation that this linked member reaches, plus
/// ones added since that GitHub says their account can push to.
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

/// Optional query parameters on `POST /v1/github/checks`.
#[derive(serde::Deserialize, Default)]
pub struct ChecksQuery {
    #[serde(default)]
    levels: Option<String>,
}

/// `POST /v1/github/tokens`: a one-hour token standing on the named binders.
pub async fn token(
    State(app): State<App>,
    headers: HeaderMap,
    Json(request): Json<wire::TokensRequest>,
) -> Result<Json<wire::Decided>, ApiError> {
    let ask = authority::Ask::Mint(request.permissions.as_ref());
    let mut decided = decide(&app, &headers, request.installation, &request.binders, ask).await?;
    // Omit additive levels on /tokens so level-1 Studio callers (deny_unknown_fields) keep working.
    decided.levels.clear();
    Ok(Json(decided))
}

/// `POST /v1/github/checks`: the named binders' outcomes, with no token.
///
/// Includes additive `levels` when the caller opts in with `?levels=1` (interface level 2);
/// omits `levels` otherwise so level-1 Studio callers with `deny_unknown_fields` keep working.
pub async fn checks(
    State(app): State<App>,
    headers: HeaderMap,
    Query(query): Query<ChecksQuery>,
    Json(request): Json<wire::ChecksRequest>,
) -> Result<Json<wire::Decided>, ApiError> {
    let ask = authority::Ask::Check;
    let mut decided = decide(&app, &headers, request.installation, &request.binders, ask).await?;
    if !matches!(query.levels.as_deref(), Some("1" | "true")) {
        decided.levels.clear();
    }
    Ok(Json(decided))
}

/// Minimum remaining lifetime requested from the gateway for a single pull
/// request creation call (60 s is ample for one 20 s GitHub POST).
const PULL_CREDENTIAL_MIN_LIFETIME_SECONDS: i64 = 60;

fn same_api_host(requested: &str, configured: &str) -> bool {
    let requested = requested.trim_end_matches('/');
    let configured = configured.trim_end_matches('/');
    !requested.is_empty() && requested == configured
}

/// Read the member's current GitHub user token from the calling tenant's
/// primary gateway workspace. Never reads refresh material and never logs the
/// token or gateway error text.
async fn member_user_token(
    app: &App,
    binding: &store::Binding,
    member: Uuid,
) -> Result<String, ApiError> {
    let name = authority::user_provider(member);
    let workspace = scope(&binding.workspace_id);
    let mut gateway = admin_client(app)
        .await
        .map_err(|_| refused(Refusal::GitHubUnavailable))?;
    let provider = match gateway
        .get_provider(GetProviderRequest {
            name: name.clone(),
            workspace_scope: workspace.clone(),
        })
        .await
    {
        Ok(response) => response
            .into_inner()
            .provider
            .ok_or_else(|| refused(Refusal::MemberNotLinked))?,
        Err(status) if status.code() == tonic::Code::NotFound => {
            return Err(refused(Refusal::MemberNotLinked));
        }
        Err(status) if status.code() == tonic::Code::FailedPrecondition => {
            return Err(refused(Refusal::MemberCredentialUnusable));
        }
        Err(status) => {
            tracing::warn!(
                tenant = %binding.tenant_id,
                code = ?status.code(),
                "reading a member's GitHub provider failed"
            );
            return Err(refused(Refusal::GitHubUnavailable));
        }
    };
    if provider.r#type != authority::USER_PROVIDER_TYPE
        || provider.profile_workspace != binding.workspace_id
    {
        return Err(refused(Refusal::MemberNotLinked));
    }
    let mut credentials = match gateway
        .get_provider_credentials(GetProviderCredentialsRequest {
            name,
            workspace_scope: workspace,
            credential_keys: vec![authority::USER_CREDENTIAL.into()],
            minimum_remaining_lifetime: Some(prost_types::Duration {
                seconds: PULL_CREDENTIAL_MIN_LIFETIME_SECONDS,
                nanos: 0,
            }),
        })
        .await
    {
        Ok(response) => response.into_inner().credentials,
        Err(status) if status.code() == tonic::Code::NotFound => {
            return Err(refused(Refusal::MemberNotLinked));
        }
        Err(status) if status.code() == tonic::Code::FailedPrecondition => {
            return Err(refused(Refusal::MemberCredentialUnusable));
        }
        Err(status) => {
            tracing::warn!(
                tenant = %binding.tenant_id,
                code = ?status.code(),
                "reading a member's GitHub credential failed"
            );
            return Err(refused(Refusal::GitHubUnavailable));
        }
    };
    let Some(value) = credentials
        .remove(authority::USER_CREDENTIAL)
        .filter(|credential| !credential.value.is_empty())
    else {
        return Err(refused(Refusal::MemberCredentialUnusable));
    };
    Ok(value.value)
}

/// `POST /v1/github/pulls`: open a pull request on GitHub as the calling
/// member using their stored user token. Does not call `held()`, so key mode
/// and access mode share one path.
pub async fn open_pull_request(
    State(app): State<App>,
    headers: HeaderMap,
    Json(request): Json<wire::OpenPullRequest>,
) -> Result<Json<wire::OpenedPullRequest>, ApiError> {
    let binding = caller(&app, &headers).await?;
    let _permit = admit(&app, &binding).await?;
    authority::pulls::validate(&request).map_err(refused)?;
    let (api_host, _) = github_hosts(&app);
    if !same_api_host(&request.api, api_host) {
        return Err(refused(Refusal::InvalidRequest));
    }
    let token = member_user_token(&app, &binding, request.member).await?;
    let opened =
        authority::pulls::open(api_host, crate::config::GITHUB_USER_AGENT, &token, &request).await;
    drop(token);
    let opened = match opened {
        Ok(opened) => opened,
        Err(refusal) => {
            if matches!(refusal, Refusal::GitHubRefused | Refusal::GitHubUnavailable) {
                tracing::warn!(
                    tenant = %binding.tenant_id,
                    repository_id = request.repository_id,
                    code = refusal.code(),
                    "opening a GitHub pull request failed"
                );
            }
            return Err(refused(refusal));
        }
    };
    tracing::info!(
        tenant = %binding.tenant_id,
        repository_id = request.repository_id,
        number = opened.number,
        "opened a GitHub pull request as a member"
    );
    Ok(Json(opened))
}
