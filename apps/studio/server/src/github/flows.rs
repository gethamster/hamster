//! Browser flows: a member links their GitHub account, and an organization
//! manager installs (or reconfigures) the App. Both end at one callback, which
//! always authenticates the member with GitHub so an installation is only
//! connected when that member can access it on GitHub.
use super::{GitHubApp, app::Account, authority::Authority, tokens};
use crate::{
    AppState,
    auth::CurrentUser,
    authz::Authorization,
    error::{AppError, AppResult},
    sandbox_access::SandboxAccess,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use system_github_authority::wire;
use uuid::Uuid;

const FLOW_MINUTES: i64 = 10;

fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

pub(super) fn random_state() -> AppResult<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| AppError::Unavailable("GitHub connections are unavailable.".into()))?;
    Ok(hex::encode(bytes))
}

fn no_store(value: Value) -> Response {
    let mut response = Json(value).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

/// The organization a member's own credentials are authorized within.
pub(super) async fn member_organization(state: &AppState, member: Uuid) -> AppResult<Uuid> {
    sqlx::query_scalar(
        "SELECT org_id FROM memberships WHERE user_id=$1 AND active ORDER BY org_id LIMIT 1",
    )
    .bind(member)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Forbidden)
}

async fn start(
    state: &AppState,
    app: &GitHubApp,
    member: Uuid,
    org: Option<Uuid>,
    installation: Option<i64>,
) -> AppResult<String> {
    let flow = app.flow_state(&random_state()?)?;
    record_flow(&state.pool, &flow, member, org, installation).await?;
    Ok(flow)
}

/// Store a flow for one member; only its hash is kept.
async fn record_flow(
    pool: &sqlx::PgPool,
    flow: &str,
    member: Uuid,
    org: Option<Uuid>,
    installation: Option<i64>,
) -> AppResult<()> {
    let purpose = if org.is_some() { "install" } else { "link" };
    insert_flow(pool, flow, member, org, purpose, installation).await
}

/// Store a flow that creates this Studio's own App from its manifest.
pub(super) async fn record_app_flow(
    pool: &sqlx::PgPool,
    flow: &str,
    member: Uuid,
) -> AppResult<()> {
    insert_flow(pool, flow, member, None, "app", None).await
}

async fn insert_flow(
    pool: &sqlx::PgPool,
    flow: &str,
    member: Uuid,
    org: Option<Uuid>,
    purpose: &str,
    installation: Option<i64>,
) -> AppResult<()> {
    sqlx::query("DELETE FROM github_flows WHERE expires_at < now()")
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO github_flows(state_hash,user_id,org_id,purpose,installation_id,expires_at) VALUES($1,$2,$3,$4,$5,now()+make_interval(mins=>$6))")
        .bind(hash(flow))
        .bind(member)
        .bind(org)
        .bind(purpose)
        .bind(installation)
        .bind(FLOW_MINUTES as i32)
        .execute(pool)
        .await?;
    Ok(())
}

/// Consume a link or install flow: once, unexpired, and only by the member
/// who started it.
async fn take_flow(
    pool: &sqlx::PgPool,
    flow: &str,
    member: Uuid,
) -> AppResult<(Option<Uuid>, Option<i64>)> {
    let row = sqlx::query("DELETE FROM github_flows WHERE state_hash=$1 AND user_id=$2 AND purpose<>'app' AND expires_at>now() RETURNING org_id,installation_id")
        .bind(hash(flow))
        .bind(member)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::LoginExpired)?;
    Ok((row.get("org_id"), row.get("installation_id")))
}

/// Consume an App manifest flow, as [`take_flow`] consumes the others.
pub(super) async fn take_app_flow(pool: &sqlx::PgPool, flow: &str, member: Uuid) -> AppResult<()> {
    let taken = sqlx::query("DELETE FROM github_flows WHERE state_hash=$1 AND user_id=$2 AND purpose='app' AND expires_at>now()")
        .bind(hash(flow))
        .bind(member)
        .execute(pool)
        .await?;
    if taken.rows_affected() == 0 {
        return Err(AppError::LoginExpired);
    }
    Ok(())
}

pub(super) async fn account(
    State(state): State<AppState>,
    user: CurrentUser,
) -> AppResult<Response> {
    let row = sqlx::query(
        "SELECT login,linked_at,reach IS NOT NULL AS reached FROM member_github_accounts WHERE user_id=$1",
    )
    .bind(user.user_id)
    .fetch_optional(&state.pool)
    .await?;
    // Two different reasons to link once more. Here but never where the key is
    // held (after a switch to access mode): nothing they bound is minted. Linked
    // before Studio recorded what they reach: nothing is listed for them to
    // choose, while what they already bound keeps minting.
    let app = GitHubApp::current().await;
    let unusable = super::app::unusable(&app);
    let relink_to_mint = match (&app, &row) {
        (Ok(app), Some(_)) => match app.authority.links().await {
            Ok(links) => links.is_some_and(|links| !links.linked(user.user_id)),
            Err(error) => {
                tracing::warn!(%error, "sandbox access GitHub links unavailable");
                false
            }
        },
        _ => false,
    };
    let relink_to_list = row
        .as_ref()
        .is_some_and(|row| !row.get::<bool, _>("reached"));
    Ok(no_store(json!({
        "configured": app.is_ok() && unusable.is_none(),
        "unusable": unusable,
        "githubWaitingAuthorizations": crate::source::readiness::github_waiting_authorizations(&state.pool, user.user_id, false).await?,
        "account": row.map(|row| json!({
            "login": row.get::<String, _>("login"),
            "linkedAt": row.get::<chrono::DateTime<chrono::Utc>, _>("linked_at").to_rfc3339(),
            "relinkToMint": relink_to_mint,
            "relinkToList": relink_to_list,
        })),
    })))
}

pub(super) async fn link(State(state): State<AppState>, user: CurrentUser) -> AppResult<Response> {
    let app = GitHubApp::current().await?;
    let redirect = personal_redirect(&state, &app, user.user_id).await?;
    Ok(no_store(json!({"redirectUrl": redirect})))
}

/// A one-use browser link that links `member`'s own GitHub account when they return.
async fn personal_redirect(state: &AppState, app: &GitHubApp, member: Uuid) -> AppResult<String> {
    let flow = start(state, app, member, None, None).await?;
    Ok(app.authorize_url(&flow, app.redirect_uri()?))
}

pub(super) async fn unlink(
    State(state): State<AppState>,
    user: CurrentUser,
) -> AppResult<StatusCode> {
    let app = GitHubApp::configured().await?;
    let organization = member_organization(&state, user.user_id).await?;
    unlink_member(
        &state,
        &app.authority,
        &tokens::access()?,
        user.user_id,
        organization,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Unlink `member`'s GitHub account: their credential in the gateway, their
/// link, what they bound, and what `authority` saw of them. While a running
/// thread holds the credential, the link is set aside until the thread
/// releases it, and put back if it does not.
async fn unlink_member(
    state: &AppState,
    authority: &Authority,
    access: &SandboxAccess,
    member: Uuid,
    organization: Uuid,
) -> AppResult<()> {
    // The row identifies this link. A reconnect updates `linked_at`, and this
    // handler must not delete that replacement or the credential it stored.
    let existing = sqlx::query(
        "SELECT github_user_id, linked_at FROM member_github_accounts WHERE user_id=$1",
    )
    .bind(member)
    .fetch_optional(&state.pool)
    .await?;
    // A sandbox that still lists this provider makes OpenShell refuse the
    // delete. Drop this link's row only after that refusal, then retry once
    // the owner detaches. If a reconnect inserts a row during the retry,
    // leave that credential and do not write this row back over it.
    if let Err(error) = tokens::delete_member(access, member, organization).await {
        if !tokens::credential_attached(&error) {
            return Err(error);
        }
        let removed = if let Some(row) = existing.as_ref() {
            let removed = sqlx::query(
                "DELETE FROM member_github_accounts WHERE user_id=$1 AND github_user_id=$2 AND linked_at=$3 RETURNING github_user_id, login, linked_at, reach",
            )
            .bind(member)
            .bind(row.get::<i64, _>("github_user_id"))
            .bind(row.get::<chrono::DateTime<chrono::Utc>, _>("linked_at"))
            .fetch_optional(&state.pool)
            .await?;
            if removed.is_none() {
                return Ok(());
            }
            removed
        } else {
            None
        };
        match tokens::delete_member_released(&state.pool, access, member, organization).await {
            Ok(tokens::MemberRelease::Removed) => {
                forget(state, authority, member).await?;
                tracing::info!(%member, "unlinked GitHub account");
                return Ok(());
            }
            Ok(tokens::MemberRelease::Relinked) => return Ok(()),
            Err(error) => {
                if let Some(row) = removed {
                    sqlx::query(
                        "INSERT INTO member_github_accounts(user_id,github_user_id,login,linked_at,reach) VALUES($1,$2,$3,$4,$5) ON CONFLICT(user_id) DO NOTHING",
                    )
                    .bind(member)
                    .bind(row.get::<i64, _>("github_user_id"))
                    .bind(row.get::<String, _>("login"))
                    .bind(row.get::<chrono::DateTime<chrono::Utc>, _>("linked_at"))
                    .bind(row.get::<Option<serde_json::Value>, _>("reach"))
                    .execute(&state.pool)
                    .await?;
                }
                return Err(error);
            }
        }
    }
    if let Some(row) = existing {
        sqlx::query(
            "DELETE FROM member_github_accounts WHERE user_id=$1 AND github_user_id=$2 AND linked_at=$3",
        )
        .bind(member)
        .bind(row.get::<i64, _>("github_user_id"))
        .bind(row.get::<chrono::DateTime<chrono::Utc>, _>("linked_at"))
        .execute(&state.pool)
        .await?;
    }
    forget(state, authority, member).await?;
    tracing::info!(%member, "unlinked GitHub account");
    Ok(())
}

/// The member unlinked GitHub: every repository they bound is removed, and
/// whoever holds the key forgets their account. If forgetting fails, nothing
/// stands on it: Studio, which names every binder, no longer has the account.
async fn forget(state: &AppState, authority: &Authority, member: Uuid) -> AppResult<()> {
    super::cache::invalidate_member(member);
    tokens::unbind_member(state, member).await?;
    if let Err(error) = authority.unlink(member).await {
        tracing::warn!(%member, %error, "sandbox access still records an unlinked GitHub account");
    }
    super::cache::invalidate_member(member);
    Ok(())
}

pub(super) async fn install(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Response> {
    let (mut started, connect_url) = begin_install_inner(&state, user.user_id, org, false).await?;
    if let Some(fields) = started.as_object_mut() {
        fields.insert("connectUrl".into(), Value::String(connect_url));
    }
    Ok(no_store(started))
}

/// Starts connecting the GitHub App installations this member can access.
/// `installUrl` is GitHub's install page, which does not call Studio back.
/// `redirectUrl` is the connect flow, which does.
/// With `device`, for the person's agent, also a device code (`userCode` at
/// `verificationUri`) when the App's holder can start one: the person enters it on
/// GitHub, and no browser has to be signed in to Studio.
pub(crate) async fn begin_install(
    state: &AppState,
    member: Uuid,
    org: Uuid,
    device: bool,
) -> AppResult<Value> {
    Ok(begin_install_inner(state, member, org, device).await?.0)
}

async fn begin_install_inner(
    state: &AppState,
    member: Uuid,
    org: Uuid,
    device: bool,
) -> AppResult<(Value, String)> {
    let app = GitHubApp::current().await?;
    state.authz.check(member, org, org, "manage_org").await?;
    let flow = start(state, &app, member, Some(org), None).await?;
    let mut started = json!({
        "installUrl": app.install_url(),
        "redirectUrl": app.authorize_url(&flow, app.redirect_uri()?),
        "expiresInMinutes": FLOW_MINUTES,
    });
    if device && let Some(code) = super::device::start(state, &app, member, org).await {
        add_code(&mut started, code);
    }
    let connect_url = app.install_connect_url(&flow);
    Ok((started, connect_url))
}

/// Starts linking this member's own GitHub account from their agent: the browser link,
/// which finishes only in a browser signed in to Studio as them. An admin of this instance
/// also gets a device code when the App's holder can start one. It records the account only
/// and never connects an installation, whoever starts it. While the member's install code
/// waits it starts nothing: that install links the account too.
pub(crate) async fn begin_link(state: &AppState, member: Uuid, org: Uuid) -> AppResult<Value> {
    if let Some(expires_at) = super::device::waiting_install(&state.pool, org, member).await? {
        return Err(AppError::Conflict(
            crate::source::readiness::waiting_device_approval(Some(&expires_at.to_rfc3339())),
        ));
    }
    let app = GitHubApp::current().await?;
    let admin = match state.authz.check(member, org, org, "manage_org").await {
        Ok(()) => true,
        Err(AppError::Forbidden | AppError::NotFound) => false,
        Err(error) => return Err(error),
    };
    let mut started = json!({
        "redirectUrl": personal_redirect(state, &app, member).await?,
        "expiresInMinutes": FLOW_MINUTES,
    });
    if admin && let Some(code) = super::device::start_link(state, &app, member, org).await {
        add_code(&mut started, code);
    }
    Ok(started)
}

fn add_code(started: &mut Value, code: Value) {
    if let (Some(fields), Value::Object(code)) = (started.as_object_mut(), code) {
        fields.extend(code);
    }
}

#[derive(Deserialize)]
pub(super) struct Callback {
    state: Option<String>,
    code: Option<String>,
    installation_id: Option<i64>,
    setup_action: Option<String>,
}

#[derive(Clone, Copy)]
pub(super) enum FlowPurpose {
    Personal,
    Installation(Uuid),
    Unknown,
}

impl FlowPurpose {
    pub(super) fn organization(self) -> Option<Uuid> {
        match self {
            Self::Installation(org) => Some(org),
            Self::Personal | Self::Unknown => None,
        }
    }
}

pub(super) async fn callback(
    State(state): State<AppState>,
    user: Result<CurrentUser, AppError>,
    Query(input): Query<Callback>,
) -> Response {
    // An install started without a Studio flow state (e.g. from GitHub's App
    // page or an agent's installUrl) lands here when the App requests OAuth on
    // install. Never exchange the code or require a session; send the browser
    // to the friendly Studio landing without logging a failure or notifying
    // the member's agent.
    if input.state.is_none()
        && (input.installation_id.is_some() || input.setup_action.is_some())
    {
        return error_redirect("finish-in-studio", "&githubScope=organization");
    }
    let user = match user {
        Ok(user) => user,
        Err(error) => return error.into_response(),
    };
    let requested = input.setup_action.as_deref() == Some("request");
    // Return to the settings page that started the flow: an organization's
    // installations, or the member's own account link.
    let purpose = match input.state.as_deref() {
        Some(flow) => sqlx::query_as::<_, (String, Option<Uuid>)>(
            "SELECT purpose,org_id FROM github_flows WHERE state_hash=$1 AND user_id=$2 AND purpose<>'app'",
        )
        .bind(hash(flow))
        .bind(user.user_id)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten()
        .map(|(purpose, org)| match (purpose.as_str(), org) {
            ("link", None) => FlowPurpose::Personal,
            ("install", Some(org)) => FlowPurpose::Installation(org),
            _ => FlowPurpose::Unknown,
        })
        .unwrap_or(FlowPurpose::Unknown),
        None => FlowPurpose::Unknown,
    };
    let mut scope = if purpose.organization().is_some() {
        "&githubScope=organization"
    } else {
        ""
    };
    let notification_org = purpose.organization();
    let mut replayed = false;
    let result = match complete(&state, &user, input).await {
        // The flow is single use, so a reload, a prefetch or a second tab after
        // a successful connect finds it gone. Report the finished connection without
        // firing a duplicate `setup.updated` event.
        Err(AppError::LoginExpired)
            if !matches!(purpose, FlowPurpose::Personal)
                && matches!(just_connected(&state.pool, user.user_id).await, Ok(true)) =>
        {
            replayed = true;
            scope = "&githubScope=organization";
            Ok(Next::Done(None))
        }
        result => result,
    };
    // The account the link recorded, named to a member who linked their own.
    let mut recorded = None;
    let location = match result {
        Ok(Next::Done(linked)) => {
            recorded = linked;
            format!("/?githubConnected=1{scope}")
        }
        Ok(Next::Continue(url)) => url,
        Err(error) => {
            let code = if requested && matches!(error, AppError::NotFound) {
                "requested"
            } else {
                failure_code(&error)
            };
            if code == "failed" {
                tracing::warn!(%error, "GitHub connection failed");
            }
            tracing::warn!(
                target: studio_core::onboarding::LOG_TARGET,
                event = "onboarding.source_connected",
                channel = "browser",
                provider = "github",
                stage = "account_link",
                user_id = %user.user_id,
                outcome = "rejected",
                error_code = code,
                "GitHub connection failed"
            );
            format!("/?githubConnectionError={code}{scope}")
        }
    };
    if let Some(detail) = location
        .split_once("githubConnectionError=")
        .map(|(_, rest)| rest.split('&').next().unwrap_or("failed"))
    {
        let cause = if matches!(purpose, FlowPurpose::Personal) {
            personal_failure_cause(detail)
        } else {
            failure_cause(detail)
        };
        let _ = super::device::browser_failed(
            &state,
            purpose,
            user.user_id,
            &format!("The GitHub browser step failed: {cause}"),
            cause,
        )
        .await;
        return error_redirect(detail, scope);
    } else if !replayed && location.contains("githubConnected=1") && !scope.is_empty() {
        // Only an organization's installations connect GitHub for setup: a member
        // linking their own account connects no installation.
        let state = state.clone();
        let member = user.user_id;
        tokio::spawn(async move {
            crate::system_mcp::setup::notify_github(
                &state,
                member,
                notification_org,
                true,
                "connected",
            )
            .await;
        });
    } else if matches!(purpose, FlowPurpose::Personal)
        && let Some(account) = recorded
    {
        // A member's own link names the account, so their agent can say whose it is.
        let state = state.clone();
        let member = user.user_id;
        tokio::spawn(async move {
            crate::system_mcp::setup::notify_github_link(&state, member, &account).await;
        });
    }
    Redirect::to(&location).into_response()
}

/// Redirect the browser (or popup) back to Studio with the failure code so the page closes
/// the popup and broadcasts the error to the opener instead of leaving a raw 400 page open.
pub(super) fn error_redirect(code: &str, scope: &str) -> Response {
    Redirect::to(&format!("/?githubConnectionError={code}{scope}")).into_response()
}

/// The callback's code for a failed connect, which [`failure_cause`] explains.
pub(super) fn failure_code(error: &AppError) -> &'static str {
    match error {
        AppError::Conflict(_) => "conflict",
        AppError::Forbidden => "forbidden",
        AppError::LoginExpired => "expired",
        AppError::NotFound => "not-installed",
        _ => "failed",
    }
}

/// A personal link's failure cause: a personal link involves no installation and connects
/// nothing, so it speaks only of the account.
pub(super) fn personal_failure_cause(code: &str) -> &'static str {
    match code {
        "forbidden" => "GitHub did not authorize this member's identity.",
        "expired" => "The GitHub code or link expired or was already used.",
        _ => "GitHub did not finish linking the account.",
    }
}

/// A safe failure cause, without authorization instructions or internal errors.
pub(super) fn failure_cause(code: &str) -> &'static str {
    match code {
        "not-installed" => {
            "This GitHub account has write access to no repository the App is installed on. Install the App on the account or organization that owns the repository, or add the repository to the App's repository list. Then try again."
        }
        "requested" => {
            "A GitHub organization owner must approve the install. Then select Reconnect."
        }
        "finish-in-studio" => {
            "The GitHub App is installed. Go back to where you started and continue there."
        }
        "expired" => "The GitHub code or connect link expired or was already used.",
        "forbidden" => {
            "This GitHub user needs write access to a repository in the installation, and the member must be an admin of this instance."
        }
        "conflict" => "The account or installation conflicts with an existing connection.",
        _ => "GitHub did not finish connecting.",
    }
}

/// Whether this member finished connecting an organization's installation
/// within the last flow window: they linked GitHub then, and an installation
/// they connected is still there.
async fn just_connected(pool: &sqlx::PgPool, member: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM member_github_accounts a JOIN github_installations i ON i.connected_by=a.user_id
         WHERE a.user_id=$1 AND a.linked_at>now()-make_interval(mins=>$2))",
    )
    .bind(member)
    .bind(FLOW_MINUTES as i32)
    .fetch_one(pool)
    .await?)
}

enum Next {
    /// Connected; for a member's own link, the account it recorded.
    Done(Option<LinkedAccount>),
    /// The next GitHub page in the same popup: authorization, or the App's install page.
    Continue(String),
}

async fn complete(state: &AppState, user: &CurrentUser, input: Callback) -> AppResult<Next> {
    let app = GitHubApp::current().await?;
    let flow = input.state.ok_or(AppError::LoginExpired)?;
    // One use, bound to the signed-in member who started it.
    let (org, stored_installation) = take_flow(&state.pool, &flow, user.user_id).await?;
    let installation = input.installation_id.or(stored_installation);
    // Connect starts with GitHub authorization, which connects every installation the member
    // reaches. When it reaches none, the same popup continues to GitHub's install page, which
    // returns here with the new installation. An install callback or a requested install never
    // continues, so the flow goes to the install page at most once.
    let may_install = installation.is_none() && input.setup_action.is_none();
    let Some(code) = input.code else {
        // An installation without user authorization: authenticate the member first.
        let Some(org) = org else {
            return Err(AppError::LoginExpired);
        };
        let flow = start(state, &app, user.user_id, Some(org), installation).await?;
        return Ok(Next::Continue(
            app.authorize_url(&flow, app.redirect_uri()?),
        ));
    };
    let organization = match org {
        Some(org) => org,
        None => member_organization(state, user.user_id).await?,
    };
    let named = installation
        .map(u64::try_from)
        .transpose()
        .map_err(|_| AppError::Forbidden)?;
    let linked = app
        .authority
        .link(
            wire::LinkRequest {
                code,
                redirect_uri: app.redirect_uri()?.to_owned(),
                member: user.user_id,
                installation: named,
            },
            organization,
        )
        .await?;
    match finish_link(state, user.user_id, org, &linked).await {
        Ok(account) => Ok(Next::Done(Some(account))),
        Err(AppError::NotFound) if may_install && org.is_some() => {
            let flow = start(state, &app, user.user_id, org, None).await?;
            Ok(Next::Continue(app.install_connect_url(&flow)))
        }
        Err(error) => Err(error),
    }
}

/// The GitHub account a link recorded for a member, and the other account it
/// replaced, if the member was linked to one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LinkedAccount {
    pub github_user_id: i64,
    pub login: String,
    pub replaced: Option<String>,
}

impl LinkedAccount {
    /// Names the account, so the person can tell whether the approval was theirs.
    pub(crate) fn sentence(&self) -> String {
        match &self.replaced {
            Some(previous) => format!(
                "GitHub account {} is linked, in place of {previous}.",
                self.login
            ),
            None => format!("GitHub account {} is linked.", self.login),
        }
    }

    /// What another member who linked this account first is told.
    pub(crate) fn also_linked(&self, by: &str) -> String {
        format!(
            "GitHub account {}, which this member linked, is now also linked by {by}.",
            self.login
        )
    }
}

/// The other active members who linked `linked`'s account, with each organization they
/// share with `member`, and `member`'s name.
pub(crate) async fn also_linked_by(
    pool: &sqlx::PgPool,
    member: Uuid,
    linked: &LinkedAccount,
) -> AppResult<(String, Vec<(Uuid, Uuid)>)> {
    let others = sqlx::query_as(
        "SELECT g.user_id, mine.org_id FROM member_github_accounts g
         JOIN memberships theirs ON theirs.user_id=g.user_id AND theirs.active
         JOIN memberships mine ON mine.org_id=theirs.org_id AND mine.user_id=$2 AND mine.active
         WHERE g.github_user_id=$1 AND g.user_id<>$2
         ORDER BY g.user_id, mine.org_id",
    )
    .bind(linked.github_user_id)
    .bind(member)
    .fetch_all(pool)
    .await?;
    let name = sqlx::query_scalar("SELECT name FROM users WHERE id=$1")
        .bind(member)
        .fetch_one(pool)
        .await?;
    Ok((name, others))
}

/// Record the member's fresh link and tell the account's other holders, then, for an
/// organization's flow, connect the installations they can push in.
pub(super) async fn finish_link(
    state: &AppState,
    member: Uuid,
    org: Option<Uuid>,
    linked: &wire::Linked,
) -> AppResult<LinkedAccount> {
    let previous = record_link(&state.pool, member, linked).await?;
    super::cache::invalidate_member(member);
    if let Some(org) = org {
        super::cache::invalidate_org(org);
    }
    let github_user_id = linked.account.github_user_id as i64;
    let changed = previous
        .as_ref()
        .is_none_or(|(id, _)| *id != github_user_id);
    let account = LinkedAccount {
        github_user_id,
        login: linked.account.login.clone(),
        replaced: previous.filter(|_| changed).map(|(_, login)| login),
    };
    tokens::recheck_waiting();
    tracing::info!(%member, "linked GitHub account");
    tracing::info!(
        target: studio_core::onboarding::LOG_TARGET,
        event = "onboarding.source_connected",
        channel = "browser",
        provider = "github",
        stage = "account_link",
        user_id = %member,
        org_id = org.map(|id| id.to_string()).unwrap_or_default(),
        outcome = "ok",
        "GitHub account linked"
    );
    // A link that makes the account this member's, personal or install, may record an account
    // another member linked. Told apart from this flow, so no link waits on another member's
    // webhook. Linking the same account again tells nobody again.
    if changed {
        let (notice, told) = (state.clone(), account.clone());
        tokio::spawn(async move {
            crate::system_mcp::setup::notify_github_owners(&notice, member, &told).await;
        });
    }
    if let Some(org) = org {
        if linked.forbidden {
            return Err(AppError::Forbidden);
        }
        if linked.installations.is_empty() {
            return Err(AppError::NotFound);
        }
        for found in &linked.installations {
            let id = i64::try_from(found.id).map_err(|_| AppError::Forbidden)?;
            record_installation(state, member, org, id, &found.account).await?;
        }
        super::cache::invalidate_org(org);
    }
    Ok(account)
}

/// Re-sync a linked member's installations and reach from GitHub using their
/// stored user token (for example on return from GitHub's installation settings
/// page, where GitHub does not redirect back to Studio). Updates the member's
/// stored `reach`, and for an organization admin records any newly reached
/// installations into `github_installations`. Only the listings of installations
/// whose reach changed are read again: an installation the member reaches as
/// before keeps its cached listing, which for a large account is most of the wait.
/// Answers whether the key holder synced.
pub(super) async fn sync_member_installations(
    state: &AppState,
    app: &GitHubApp,
    org: Uuid,
    member: Uuid,
    record_org_installations: bool,
) -> AppResult<bool> {
    let Some(linked) = app.authority.sync(member).await? else {
        return Ok(false);
    };
    let before: Option<sqlx::types::Json<system_github_authority::Reach>> =
        sqlx::query_scalar("SELECT reach FROM member_github_accounts WHERE user_id=$1")
            .bind(member)
            .fetch_optional(&state.pool)
            .await?
            .flatten();
    record_link(&state.pool, member, &linked).await?;
    let changed = changed_reach(before.as_deref(), &linked.reach);
    super::cache::invalidate_member_installations(member, &changed);
    if record_org_installations {
        // A newly recorded installation has no cached listing yet.
        for found in &linked.installations {
            if let Ok(id) = i64::try_from(found.id) {
                record_installation(state, member, org, id, &found.account).await?;
            }
        }
    }
    Ok(true)
}

/// The installations whose reach differs between `before` and `after`. With no reach
/// recorded before, every installation in `after` counts as changed.
pub(crate) fn changed_reach(
    before: Option<&system_github_authority::Reach>,
    after: &system_github_authority::Reach,
) -> Vec<u64> {
    let Some(before) = before else {
        return after.keys().copied().collect();
    };
    before
        .keys()
        .chain(after.keys())
        .copied()
        .collect::<std::collections::BTreeSet<u64>>()
        .into_iter()
        .filter(|id| before.get(id) != after.get(id))
        .collect()
}

/// The member's account and what GitHub listed them reaching; a relink
/// replaces both. Answers the account linked before, if any: its id and login.
async fn record_link(
    pool: &sqlx::PgPool,
    member: Uuid,
    linked: &wire::Linked,
) -> AppResult<Option<(i64, String)>> {
    // The subqueries read the row as it was before this statement replaced it.
    let (id, login): (Option<i64>, Option<String>) = sqlx::query_as(
        "INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,$3,$4)
         ON CONFLICT(user_id) DO UPDATE SET github_user_id=EXCLUDED.github_user_id,
           login=EXCLUDED.login,reach=EXCLUDED.reach,linked_at=now()
         RETURNING (SELECT github_user_id FROM member_github_accounts WHERE user_id=$1),
                   (SELECT login FROM member_github_accounts WHERE user_id=$1)",
    )
    .bind(member)
    .bind(linked.account.github_user_id as i64)
    .bind(&linked.account.login)
    .bind(sqlx::types::Json(&linked.reach))
    .fetch_one(pool)
    .await?;
    Ok(id.zip(login))
}

/// The GitHub account this member linked, if any: its GitHub user id and login.
pub(crate) async fn linked_account(
    db: impl sqlx::PgExecutor<'_>,
    member: Uuid,
) -> AppResult<Option<(i64, String)>> {
    Ok(
        sqlx::query_as("SELECT github_user_id,login FROM member_github_accounts WHERE user_id=$1")
            .bind(member)
            .fetch_optional(db)
            .await?,
    )
}

async fn record_installation(
    state: &AppState,
    member: Uuid,
    org: Uuid,
    installation: i64,
    account: &Account,
) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, member, org, org, "manage_org")
        .await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,$2,$3,$4,$5) ON CONFLICT(org_id,installation_id) DO UPDATE SET account_login=EXCLUDED.account_login,account_type=EXCLUDED.account_type")
        .bind(org)
        .bind(installation)
        .bind(&account.login)
        .bind(&account.kind)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    Authorization::bump_in_tx(
        &mut tx,
        org,
        member,
        org,
        "github.installation.connect",
        json!({"installationId": installation, "account": account.login}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
#[path = "flows_tests.rs"]
mod tests;
