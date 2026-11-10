//! The tenant's own GitHub App, in place of the platform App sandbox access
//! holds for every tenant. An installation administrator creates it from
//! System's manifest on GitHub, or gives an App the tenant already has. Its
//! secrets are held by sandbox access alone: given credentials pass through
//! Studio once, and a created App's never do. GitHub returns to this Studio's
//! own callback.
//!
//! Members, installations and tokens belong to one App. So the App changes
//! only while nothing is connected: an administrator first disconnects GitHub
//! for everyone, which is its own action, and the change is then a plain swap
//! that leaves nothing to clean up.
use super::{
    access::Client,
    app::{GitHub, GitHubApp},
    authority::Authority,
    flows::{self, random_state},
    repositories, tokens,
};
use crate::{
    AppState,
    auth::{
        CurrentUser,
        identity::{IdentityConfig, installation_admin, require_recent_authentication},
    },
    error::{AppError, AppResult},
    sandbox_access::SandboxAccess,
};
use axum::{
    Json,
    extract::{FromRequestParts, Query, State},
    http::request::Parts,
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use system_github_authority::{self as authority, wire};
use uuid::Uuid;

#[cfg(test)]
#[path = "own_app_tests.rs"]
mod tests;

/// Where GitHub returns the code for an App created from the manifest.
const CREATED: &str = "/api/v1/admin/github/app/created";

/// What a change of App is refused with while anything is connected.
const CONNECTED: &str = "Disconnect GitHub for everyone before you change the App.";

/// The members a change of App would leave linked to the previous one, each
/// with the organization their credential is removed within (as
/// `flows::member_organization` chooses it). A member in no organization is
/// not among them: no one can act for them, and their link waits for their
/// return as that of a member who must reconnect.
const LINKED: &str = "FROM member_github_accounts a JOIN LATERAL (SELECT org_id FROM memberships WHERE user_id=a.user_id AND active ORDER BY org_id LIMIT 1) m ON true";

/// What this process is set up with, as every handler here takes it: its
/// GitHub, the sandbox access its gateway calls go through, and the issuer
/// installation administrators sign in with. A test gives its own.
pub(super) struct Host<'a> {
    github: &'a GitHub,
    gateway: AppResult<SandboxAccess>,
    issuer: Option<String>,
}

impl FromRequestParts<AppState> for Host<'static> {
    type Rejection = AppError;
    async fn from_request_parts(_: &mut Parts, _: &AppState) -> AppResult<Self> {
        Ok(Self {
            github: GitHub::get()?,
            gateway: tokens::access(),
            issuer: IdentityConfig::from_env()?.map(|identity| identity.issuer),
        })
    }
}

impl Host<'_> {
    /// Refuse anyone but an installation administrator, and with `recent` one
    /// who did not sign in within the last five minutes.
    async fn admit(&self, pool: &sqlx::PgPool, user: &CurrentUser, recent: bool) -> AppResult<()> {
        let administrator = match &self.issuer {
            Some(issuer) => installation_admin(pool, user, issuer).await?,
            None => false,
        };
        if !administrator {
            return Err(AppError::Forbidden);
        }
        if recent {
            require_recent_authentication(pool, user).await?;
        }
        Ok(())
    }
}

/// Sandbox access, which holds this Studio's App; none when its App is in its
/// own settings.
fn access(github: &GitHub) -> AppResult<&Client> {
    github.access().ok_or_else(|| {
        AppError::Conflict(
            "This Studio's GitHub App is in its own settings. Change it there.".into(),
        )
    })
}

/// Sandbox access and the App it holds now, when it can hold the tenant's own
/// App in its place. An older sandbox access cannot, and no change is asked of
/// it. This is its own answer, never the App Studio already knows.
async fn holder(github: &GitHub) -> AppResult<(&Client, Arc<GitHubApp>)> {
    let client = access(github)?;
    let held = github.ask().await?;
    if held.own().is_none() {
        return Err(AppError::Conflict(
            "This installation cannot hold your own GitHub App yet. Its operator must update sandbox access."
                .into(),
        ));
    }
    Ok((client, held))
}

/// The App in use; none while there is none.
async fn in_use(github: &GitHub) -> AppResult<Option<Arc<GitHubApp>>> {
    match github.current().await {
        Ok(app) => Ok(Some(app)),
        Err(AppError::NotConfigured(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// `app`, and whether this Studio can take its own App instead: it learns its
/// App from a sandbox access that says whether the App is the tenant's own. A
/// sandbox access older than tenant Apps never says, and a Studio whose App is
/// in its own settings has no one to ask: `own` is null.
fn status(github: &GitHub, app: Option<&GitHubApp>) -> Value {
    json!({
        "available": github.access().is_some() && app.is_some_and(|app| app.own().is_some()),
        "app": app.map(|app| json!({"slug": app.slug, "own": app.own()})),
        "callbackUrl": format!("{}/api/v1/github/callback", github.origin()),
    })
}

/// The installations connected and the members linked ([`LINKED`]).
async fn connected(pool: &sqlx::PgPool) -> AppResult<(i64, i64)> {
    Ok(sqlx::query_as(&format!(
        "SELECT (SELECT count(*) FROM github_installations),(SELECT count(*) {LINKED})"
    ))
    .fetch_one(pool)
    .await?)
}

/// [`status`] of `app`, and how much is connected.
async fn page(
    state: &AppState,
    github: &GitHub,
    app: Option<&GitHubApp>,
) -> AppResult<Json<Value>> {
    let (installations, members) = connected(&state.pool).await?;
    let mut page = status(github, app);
    page["connected"] = json!({"installations": installations, "members": members});
    Ok(Json(page))
}

/// Why something is still connected, as the page says it.
fn why(error: &AppError) -> String {
    if tokens::credential_attached(error) {
        return "A running thread still uses GitHub. Wait a minute, then select Disconnect GitHub for everyone again.".into();
    }
    match error {
        // Written where it is raised for the person who reads it.
        AppError::Unavailable(why) => why.clone(),
        _ => "Select Disconnect GitHub for everyone again.".into(),
    }
}

/// Disconnect every installation and unlink every member ([`LINKED`]), on
/// behalf of `admin`. Nothing is set aside or put back: what could not be
/// removed stays as it was, and the answer says why, for the next time.
/// Installations go first: with none left, no thread's environment attaches a
/// member's credential (`source::github::github_providers_in`), so one that a
/// running thread still holds is released at the owner's next check.
async fn disconnect_all(
    state: &AppState,
    admin: Uuid,
    client: &Client,
    gateway: &SandboxAccess,
) -> AppResult<Option<String>> {
    let installations: Vec<(Uuid, i64)> =
        sqlx::query_as("SELECT org_id,installation_id FROM github_installations")
            .fetch_all(&state.pool)
            .await?;
    let members: Vec<(Uuid, Uuid)> = sqlx::query_as(&format!("SELECT a.user_id,m.org_id {LINKED}"))
        .fetch_all(&state.pool)
        .await?;
    let authority = Authority::Access(client.clone());
    let mut remains = None;
    for (org, installation) in installations {
        let tx = state.pool.begin().await?;
        match repositories::disconnect_in(state, tx, admin, org, installation).await {
            Ok(()) | Err(AppError::NotFound) => {}
            Err(error) => {
                tracing::warn!(%installation, %error, "a GitHub installation stays connected");
                remains.get_or_insert_with(|| why(&error));
            }
        }
    }
    for (member, organization) in members {
        let unlinked =
            flows::unlink_member(state, &authority, gateway, member, organization, false).await;
        if let Err(error) = unlinked {
            tracing::warn!(%member, %error, "a member's GitHub account stays linked");
            remains.get_or_insert_with(|| why(&error));
        }
    }
    Ok(remains)
}

/// Give sandbox access the tenant's own App (`to`), or none to return to the
/// platform App, and answer the App it holds afterwards. With `clear`, the App
/// changes only while nothing is connected. The same App again, as with a new
/// key or client secret, changes no link and needs no clean state.
async fn change(
    state: &AppState,
    admin: Uuid,
    github: &GitHub,
    to: Option<wire::OwnApp>,
    clear: bool,
) -> AppResult<Option<Arc<GitHubApp>>> {
    let app_id = |app: &GitHubApp| app.answered.as_ref().map(|answered| answered.app_id);
    let (client, held) = holder(github).await?;
    let same = match &to {
        Some(wire::OwnApp::Credentials(given)) => {
            held.own() == Some(true) && app_id(&held) == Some(given.app_id)
        }
        Some(wire::OwnApp::Manifest { .. }) => false,
        None => held.own() == Some(false),
    };
    if clear && !same && connected(&state.pool).await? != (0, 0) {
        return Err(AppError::Conflict(CONNECTED.into()));
    }
    let asked = match &to {
        Some(own) => client.set_app(own).await.map(drop),
        None => client.remove_app().await,
    };
    // An answer can be lost on the way back from a change that landed, so
    // these two are settled by asking; any other error is a refusal.
    if let Err(error) = &asked
        && !matches!(error, AppError::Unavailable(_) | AppError::Internal(_))
    {
        tracing::warn!(%admin, %error, "sandbox access refused a change of GitHub App");
        return asked.map(|()| None);
    }
    // Sandbox access's own answer: the App Studio already knows may be the
    // previous one.
    let now = match github.ask().await {
        Ok(app) => Some(app),
        Err(AppError::NotConfigured(_)) => None,
        Err(error) => return Err(asked.err().unwrap_or(error)),
    };
    match asked {
        Err(error) if now.as_deref().and_then(app_id) == app_id(&held) => Err(error),
        _ => Ok(now),
    }
}

/// `GET /api/v1/admin/github/app`.
pub(super) async fn show(
    State(state): State<AppState>,
    user: CurrentUser,
    host: Host<'_>,
) -> AppResult<Json<Value>> {
    host.admit(&state.pool, &user, false).await?;
    let app = in_use(host.github).await?;
    page(&state, host.github, app.as_deref()).await
}

/// `PUT /api/v1/admin/github/app`: use an App the tenant already has.
pub(super) async fn put(
    State(state): State<AppState>,
    user: CurrentUser,
    host: Host<'_>,
    Json(credentials): Json<wire::AppCredentials>,
) -> AppResult<Json<Value>> {
    host.admit(&state.pool, &user, true).await?;
    let own = wire::OwnApp::Credentials(credentials);
    let app = change(&state, user.user_id, host.github, Some(own), true).await?;
    tracing::info!(admin = %user.user_id, "the tenant uses its own GitHub App");
    page(&state, host.github, app.as_deref()).await
}

/// `DELETE /api/v1/admin/github/app`: return to the platform App.
pub(super) async fn delete(
    State(state): State<AppState>,
    user: CurrentUser,
    host: Host<'_>,
) -> AppResult<Json<Value>> {
    host.admit(&state.pool, &user, true).await?;
    let app = change(&state, user.user_id, host.github, None, true).await?;
    tracing::info!(admin = %user.user_id, "the tenant returned to the platform GitHub App");
    page(&state, host.github, app.as_deref()).await
}

/// `POST /api/v1/admin/github/app/disconnect`: disconnect GitHub for
/// everyone, so that the App can change. `remains` says why something is
/// still connected; none when nothing is.
pub(super) async fn disconnect(
    State(state): State<AppState>,
    user: CurrentUser,
    host: Host<'_>,
) -> AppResult<Json<Value>> {
    host.admit(&state.pool, &user, true).await?;
    let (client, held) = holder(host.github).await?;
    let gateway = host.gateway?;
    let remains = disconnect_all(&state, user.user_id, client, &gateway).await?;
    tracing::info!(admin = %user.user_id, "GitHub was disconnected for everyone");
    let Json(mut page) = page(&state, host.github, Some(&held)).await?;
    page["remains"] = remains.into();
    Ok(Json(page))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewApp {
    /// The GitHub organization that owns the App; none for the administrator's
    /// own account.
    organization: Option<String>,
}

/// System's manifest for this Studio's own App, which returns its code to
/// [`created`]. The App is public, as the platform App is: GitHub lets a
/// private App be installed only on the account that owns it and authorized
/// only by that organization's members. Its name, `System <host label> <6 of
/// the flow>`, is unique and within GitHub's 34 characters.
fn own_manifest(origin: &str, flow: &str) -> Value {
    let host = url::Url::parse(origin)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned));
    let label: String = host
        .as_deref()
        .and_then(|host| host.split('.').next())
        .unwrap_or("studio")
        .chars()
        .take(20)
        .collect();
    authority::manifest(
        &format!("System {label} {}", &flow[..6]),
        &[origin.to_owned()],
        &format!("{origin}{CREATED}"),
        true,
    )
}

/// `POST /api/v1/admin/github/app/manifest`: where the browser posts System's
/// manifest to create the App on GitHub, which returns to [`created`]. No one
/// is sent there for an App that could not be taken.
pub(super) async fn manifest(
    State(state): State<AppState>,
    user: CurrentUser,
    host: Host<'_>,
    Json(input): Json<NewApp>,
) -> AppResult<Json<Value>> {
    host.admit(&state.pool, &user, true).await?;
    let github = host.github;
    holder(github).await?;
    if connected(&state.pool).await? != (0, 0) {
        return Err(AppError::Conflict(CONNECTED.into()));
    }
    let web = github.web().ok_or(AppError::Forbidden)?;
    let flow = random_state()?;
    flows::record_app_flow(&state.pool, &flow, user.user_id).await?;
    let organization = input
        .organization
        .as_deref()
        .map(str::trim)
        .filter(|organization| !organization.is_empty());
    Ok(Json(json!({
        "url": authority::new_app_url(web, organization, &flow),
        "manifest": own_manifest(github.origin(), &flow).to_string(),
    })))
}

#[derive(Deserialize)]
pub(super) struct Created {
    code: Option<String>,
    state: Option<String>,
}

/// `GET /api/v1/admin/github/app/created`: GitHub created the App from the
/// manifest. Sandbox access exchanges the code for the App's credentials, then
/// the browser returns to the settings page with the result.
pub(super) async fn created(
    State(state): State<AppState>,
    user: CurrentUser,
    host: Host<'_>,
    Query(input): Query<Created>,
) -> Response {
    let mut created = create(&state, &user, &host, input).await;
    // A reload of this address finds its flow spent. With the tenant's own App
    // in use, that is the App it created.
    if matches!(created, Err(AppError::LoginExpired))
        && matches!(host.github.current().await, Ok(app) if app.own() == Some(true))
    {
        created = Ok(());
    }
    Redirect::to(landing(&created)).into_response()
}

/// Where the browser lands once [`create`] ends.
fn landing(created: &AppResult<()>) -> &'static str {
    match created {
        Ok(()) => "/?githubApp=created",
        Err(AppError::LoginExpired) => "/?githubAppError=expired",
        Err(AppError::Invalid(_)) => "/?githubAppError=refused",
        Err(error) => {
            tracing::warn!(%error, "creating the tenant's own GitHub App failed");
            "/?githubAppError=failed"
        }
    }
}

/// The flow is the check here: single use, ten minutes, and bound to the
/// administrator who started it under a recent sign-in. A recent sign-in is
/// not asked again, because creating the App on GitHub can take longer than
/// five minutes. Nothing reaches sandbox access before the flow is taken.
async fn create(
    state: &AppState,
    user: &CurrentUser,
    host: &Host<'_>,
    input: Created,
) -> AppResult<()> {
    host.admit(&state.pool, user, false).await?;
    let flow = input.state.ok_or(AppError::LoginExpired)?;
    flows::take_app_flow(&state.pool, &flow, user.user_id).await?;
    let code = input.code.ok_or(AppError::LoginExpired)?;
    let own = wire::OwnApp::Manifest { code };
    // Taken even if someone connected since the manifest was started: GitHub
    // has made the App. They must reconnect, as `repositories.rs` names it.
    change(state, user.user_id, host.github, Some(own), false).await?;
    tracing::info!(admin = %user.user_id, "the tenant created its own GitHub App");
    Ok(())
}
