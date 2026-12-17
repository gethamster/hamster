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
//! that leaves nothing to clean up. Sandbox access enforces that where it
//! makes the change, against the links it holds. Studio asks first only to
//! say so before anything is sent.
use super::{
    access::{CONNECTED, Client},
    app::{GitHub, GitHubApp},
    flows::{self, random_state},
    repositories, tokens,
};
use crate::{
    AppState,
    auth::{
        CurrentUser,
        identity::{
            IdentityConfig, installation_admin, installation_administrator,
            require_recent_authentication,
        },
    },
    error::{AppError, AppResult},
    sandbox_access::SandboxAccess,
    system_mcp::links::SettingsPage,
};
use axum::{
    Json,
    extract::{FromRequestParts, Query, State},
    http::request::Parts,
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};
use studio_identity::settings::{
    Authority, Caller, Definition, Entries, Field, Resolution, SafeValue, Scope, ValueKind,
    Visibility,
};
use system_github_authority::{self as authority, wire};
use uuid::Uuid;

#[cfg(test)]
#[path = "own_app_tests.rs"]
mod tests;

pub(crate) const SETTING: Definition = Definition {
    key: "source/github-app",
    scope: Scope::Instance,
    page: "instance-source",
    label: "GitHub App",
    search_words: &[
        "source",
        "instance source",
        "github app",
        "connect github",
        "disconnect github",
    ],
    entries: Entries::One {
        kind: ValueKind::Fields {
            fields: &[
                Field {
                    name: "app",
                    kind: ValueKind::Text { max_chars: None },
                },
                Field {
                    name: "own",
                    kind: ValueKind::Boolean,
                },
                Field {
                    name: "managementAvailable",
                    kind: ValueKind::Boolean,
                },
                Field {
                    name: "connectionsPresent",
                    kind: ValueKind::Boolean,
                },
            ],
        },
        visibility: Visibility::Hidden,
        resolve: |state, caller| Box::pin(read_setting(state, caller)),
        change: None,
    },
};

async fn read_setting(state: &AppState, caller: Caller<'_>) -> AppResult<Resolution> {
    let is_admin = match caller.authority {
        Authority::Browser(user) => match IdentityConfig::from_env()? {
            Some(identity) => installation_admin(&state.pool, &user, &identity.issuer).await?,
            None => false,
        },
        Authority::Agent(grant) => installation_administrator(&state.pool, grant.actor_id).await?,
    };
    if !is_admin {
        return Ok(Resolution::Refused);
    }
    setting_status(state, GitHub::get()?).await
}

async fn setting_status(state: &AppState, github: &GitHub) -> AppResult<Resolution> {
    let app = in_use(github).await?;
    let available = management_available(github, app.as_deref());
    let (installations, members) = page_connections(state, github, app.as_deref()).await?;
    let value = SafeValue::Fields(
        [
            (
                "app",
                app.as_ref()
                    .map_or(SafeValue::Absent, |app| SafeValue::Text(app.slug.clone())),
            ),
            (
                "own",
                app.as_ref()
                    .and_then(|app| app.own())
                    .map_or(SafeValue::Absent, SafeValue::Boolean),
            ),
            ("managementAvailable", SafeValue::Boolean(available)),
            (
                "connectionsPresent",
                SafeValue::Boolean(installations != 0 || members != 0),
            ),
        ]
        .into(),
    );
    let reason = if !available {
        "This installation does not offer GitHub App management in Studio."
    } else if installations != 0 || members != 0 {
        "Disconnect GitHub for everyone in signed-in Studio before changing the App."
    } else {
        "Create an App, choose an existing App, or manage App credentials in signed-in Studio."
    };
    Ok(Resolution::NeedsPerson {
        value,
        reason,
        url: SettingsPage::InstanceSource.url(state.config.origin()),
    })
}

/// Where GitHub returns the code for an App created from the manifest.
const CREATED: &str = "/api/v1/admin/github/app/created";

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

fn management_available(github: &GitHub, app: Option<&GitHubApp>) -> bool {
    github.access().is_some() && app.is_some_and(|app| app.own().is_some())
}

/// `app`, and whether this Studio can take its own App instead: it learns its
/// App from a sandbox access that says whether the App is the tenant's own. A
/// sandbox access older than tenant Apps never says, and a Studio whose App is
/// in its own settings has no one to ask: `own` is null.
fn status(github: &GitHub, app: Option<&GitHubApp>) -> Value {
    json!({
        "available": management_available(github, app),
        "app": app.map(|app| json!({"slug": app.slug, "own": app.own()})),
        "callbackUrl": format!("{}/api/v1/github/callback", github.origin()),
    })
}

/// Every member with a GitHub link: Studio's rows, and with `access` the
/// links sandbox access holds, which differ after an answer was lost. A
/// member in no organization is among them.
async fn linked(pool: &sqlx::PgPool, access: Option<&Client>) -> AppResult<BTreeSet<Uuid>> {
    let mut members: BTreeSet<Uuid> =
        sqlx::query_scalar("SELECT user_id FROM member_github_accounts")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    if let Some(client) = access {
        members.extend(client.links().await?.members);
    }
    Ok(members)
}

/// The installations connected and the members linked ([`linked`]).
async fn connected(pool: &sqlx::PgPool, access: Option<&Client>) -> AppResult<(i64, usize)> {
    let installations = sqlx::query_scalar("SELECT count(*) FROM github_installations")
        .fetch_one(pool)
        .await?;
    Ok((installations, linked(pool, access).await?.len()))
}

/// [`status`] of `app`, and how much is connected.
async fn page(
    state: &AppState,
    github: &GitHub,
    app: Option<&GitHubApp>,
) -> AppResult<Json<Value>> {
    let counted = page_connections(state, github, app).await?;
    Ok(answer(github, app, counted))
}

async fn page_connections(
    state: &AppState,
    github: &GitHub,
    app: Option<&GitHubApp>,
) -> AppResult<(i64, usize)> {
    let access = github
        .access()
        .filter(|_| management_available(github, app));
    connected(&state.pool, access).await
}

/// [`status`] of `app` with the installations and members `counted`.
fn answer(
    github: &GitHub,
    app: Option<&GitHubApp>,
    (installations, members): (i64, usize),
) -> Json<Value> {
    let mut page = status(github, app);
    page["connected"] = json!({"installations": installations, "members": members});
    Json(page)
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

/// Disconnect every installation and unlink every member ([`linked`]), on
/// behalf of `admin`. Sandbox access removes a member's credential with their
/// link, so a member needs no organization to be acted within. Nothing is set
/// aside or put back: what could not be removed stays as it was, and the
/// answer says why, for the next time. Installations go first: with none
/// left, no thread's environment attaches a member's credential
/// (`source::github::github_providers_in`), so one that a running thread
/// still holds is released at the owner's next check.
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
    // Studio's row of each member: what identifies that link, which a
    // reconnect replaces, and the organization Studio removes the member's
    // credential within (as `flows::member_organization` chooses it), none
    // for a member in none.
    type Row = (i64, chrono::DateTime<chrono::Utc>, Option<Uuid>);
    let rows: HashMap<Uuid, Row> = sqlx::query_as::<_, (Uuid, i64, chrono::DateTime<chrono::Utc>, Option<Uuid>)>("SELECT a.user_id,a.github_user_id,a.linked_at,(SELECT org_id FROM memberships WHERE user_id=a.user_id AND active ORDER BY org_id LIMIT 1) FROM member_github_accounts a")
        .fetch_all(&state.pool)
        .await?
        .into_iter()
        .map(|(member, account, linked_at, organization)| (member, (account, linked_at, organization)))
        .collect();
    let mut members: BTreeSet<Uuid> = rows.keys().copied().collect();
    members.extend(client.links().await?.members);
    for member in members {
        let row = rows.get(&member);
        // Studio removes the credential too, where it can act for the
        // member: a sandbox access from before it removed credentials itself
        // only forgets the link.
        let removed = match row.and_then(|(.., organization)| *organization) {
            Some(organization) => tokens::delete_member(gateway, member, organization).await,
            None => Ok(()),
        };
        let unlinked = match removed {
            Ok(()) => client.unlink(member).await,
            Err(error) => Err(error),
        };
        if let Err(error) = unlinked {
            tracing::warn!(%member, %error, "a member's GitHub account stays linked");
            remains.get_or_insert_with(|| why(&error));
            continue;
        }
        let Some((account, linked_at, _)) = row else {
            continue;
        };
        // Only the link that was read. A member who connected again since
        // keeps the new row, which sandbox access holds the link of.
        let deleted = sqlx::query("DELETE FROM member_github_accounts WHERE user_id=$1 AND github_user_id=$2 AND linked_at=$3")
            .bind(member)
            .bind(account)
            .bind(linked_at)
            .execute(&state.pool)
            .await?;
        if deleted.rows_affected() == 0 {
            remains.get_or_insert_with(|| {
                "A member connected GitHub again. Select Disconnect GitHub for everyone again."
                    .into()
            });
            continue;
        }
        tokens::unbind_member(state, member).await?;
    }
    super::cache::invalidate_all();
    Ok(remains)
}

/// The App sandbox access holds now, by its own answer; none while it holds
/// none.
async fn asked(github: &GitHub) -> AppResult<Option<Arc<GitHubApp>>> {
    match github.ask().await {
        Ok(app) => Ok(Some(app)),
        Err(AppError::NotConfigured(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Give sandbox access the tenant's own App (`to`), or none to return to the
/// platform App, and answer the App it holds afterwards with what was
/// connected. The App changes only while nothing is connected. The same App
/// again, as with a new key or client secret, changes no link and needs no
/// clean state. What is connected is read before the change, so no lookup
/// after it can fail a change that was made.
async fn change(
    state: &AppState,
    admin: Uuid,
    github: &GitHub,
    to: Option<wire::OwnApp>,
) -> AppResult<(Option<Arc<GitHubApp>>, (i64, usize))> {
    let app_id = |app: &GitHubApp| app.answered.as_ref().map(|answered| answered.app_id);
    let (client, held) = holder(github).await?;
    let same = match &to {
        Some(wire::OwnApp::Credentials(given)) => {
            held.own() == Some(true) && app_id(&held) == Some(given.app_id)
        }
        Some(wire::OwnApp::Manifest { .. }) => false,
        None => held.own() == Some(false),
    };
    let counted = connected(&state.pool, Some(client)).await?;
    if !same && counted != (0, 0) {
        return Err(AppError::Conflict(CONNECTED.into()));
    }
    let answered = match &to {
        Some(own) => client.set_app(own).await.map(Some),
        None => client.remove_app().await.map(|()| None),
    };
    let app = match answered {
        // Sandbox access's own answer to the change is the App it holds. No
        // second ask follows that could fail after the change was made.
        Ok(Some(answered)) => github.adopt(answered).await.map(Some),
        // A return to the platform App answers no App, so it is asked for.
        Ok(None) => asked(github).await,
        // An answer can be lost on the way back from a change that landed, so
        // these two are settled by asking: a changed App is the change.
        Err(error @ (AppError::Unavailable(_) | AppError::Internal(_))) => {
            match asked(github).await {
                Ok(now) if now.as_deref().and_then(app_id) != app_id(&held) => Ok(now),
                _ => Err(error),
            }
        }
        Err(error) => {
            tracing::warn!(%admin, %error, "sandbox access refused a change of GitHub App");
            Err(error)
        }
    }?;
    super::cache::invalidate_all();
    Ok((app, counted))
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
    let (app, counted) = change(&state, user.user_id, host.github, Some(own)).await?;
    tracing::info!(admin = %user.user_id, "the tenant uses its own GitHub App");
    Ok(answer(host.github, app.as_deref(), counted))
}

/// `DELETE /api/v1/admin/github/app`: return to the platform App.
pub(super) async fn delete(
    State(state): State<AppState>,
    user: CurrentUser,
    host: Host<'_>,
) -> AppResult<Json<Value>> {
    host.admit(&state.pool, &user, true).await?;
    let (app, counted) = change(&state, user.user_id, host.github, None).await?;
    tracing::info!(admin = %user.user_id, "the tenant returned to the platform GitHub App");
    Ok(answer(host.github, app.as_deref(), counted))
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
    let (client, _) = holder(github).await?;
    if connected(&state.pool, Some(client)).await? != (0, 0) {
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
        // Someone connected GitHub while the App was created: the previous
        // App is still in use.
        Err(AppError::Conflict(why)) if why == CONNECTED => "/?githubAppError=connected",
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
    change(state, user.user_id, host.github, Some(own)).await?;
    tracing::info!(admin = %user.user_id, "the tenant created its own GitHub App");
    Ok(())
}
