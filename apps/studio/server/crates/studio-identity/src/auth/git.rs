//! Verify Git credentials with their issuer before applying Studio project roles. A member's
//! Git connection token (`hog_`) and a thread's own Git token (`hot_`) are checked by Studio
//! itself; every other credential is asked of the Git service.
mod delivery_check;
mod member;
mod public;
mod receive;
mod thread;
use super::{identity::ZitadelClient, tenant_roles};
use crate::{
    AppState,
    agent_access::{GitMember, ThreadGit},
    error::AppError,
};
use axum::{
    Router,
    extract::State,
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
pub use delivery_check::check_delivery_credential;
pub use receive::bump_refs;
use serde::Deserialize;
use sqlx::Row;
use std::{collections::HashSet, time::Duration};
use uuid::Uuid;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/internal/git/authorize", get(authorize))
        .route("/internal/git/receive-pack", post(receive::receive))
        .route("/git", any(public::serve))
        .route("/git/", any(public::serve))
        .route("/git/{*rest}", any(public::serve))
}

struct Config {
    auth_url: url::Url,
    services: HashSet<String>,
    merge_services: HashSet<String>,
    merge_authorization: Option<HeaderValue>,
    /// The installation credentials Studio forwards a member's Git connection request with:
    /// `read` for fetches, and `member` (else `delivery`) for pushes.
    read_authorization: Option<HeaderValue>,
    member_authorization: Option<HeaderValue>,
    /// The credentials the installation gives coding sessions, whose pushes are for `threads/*`,
    /// each with its setting. The Git service names them as it likes. Studio forwards the
    /// requests of a thread's own sign-in with the first.
    delivery_authorizations: Vec<(&'static str, HeaderValue)>,
    organization: Option<Uuid>,
}
fn bearer(value: &str) -> Result<HeaderValue, StatusCode> {
    let mut header = HeaderValue::from_str(&format!("Bearer {value}"))
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    header.set_sensitive(true);
    Ok(header)
}
const DELIVERY_TOKEN: &str = "STUDIO_OUR_GIT_DELIVERY_TOKEN";
const ENROLL_TOKEN: &str = "STUDIO_OUR_GIT_ENROLL_TOKEN";
/// The delivery credentials by setting. An installation may have either setting, or both.
fn delivery_credentials(
    delivery: Option<String>,
    enroll: Option<String>,
) -> Result<Vec<(&'static str, HeaderValue)>, StatusCode> {
    let enroll = enroll.filter(|value| Some(value) != delivery.as_ref());
    [(DELIVERY_TOKEN, delivery), (ENROLL_TOKEN, enroll)]
        .into_iter()
        .filter_map(|(setting, value)| Some((setting, value?)))
        .map(|(setting, value)| Ok((setting, bearer(&value)?)))
        .collect()
}
fn setting(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}
/// The Git service credential of members' pushes: `STUDIO_OUR_GIT_MEMBER_TOKEN`, else one
/// derived from the merge token, so Studio and the Git service it runs agree on it without a
/// new secret in any deployment. It is a write principal in no service or merge list, so the
/// Git service's own rules refuse it the base branch and `threads/*`.
pub fn member_token() -> Option<String> {
    use sha2::{Digest, Sha256};
    setting("STUDIO_OUR_GIT_MEMBER_TOKEN").or_else(|| {
        setting("STUDIO_OUR_GIT_MERGE_TOKEN").map(|merge| {
            let digest = Sha256::digest(format!("studio-our-git-member\0{merge}").as_bytes());
            format!("member_{}", hex::encode(digest))
        })
    })
}
impl Config {
    fn from_env() -> Result<Self, StatusCode> {
        let auth_url =
            std::env::var("STUDIO_GIT_AUTH_URL").map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let services =
            std::env::var("STUDIO_GIT_SERVICE_PRINCIPALS_JSON").unwrap_or_else(|_| "[]".into());
        let merge_services = std::env::var("STUDIO_GIT_MERGE_SERVICE_PRINCIPALS_JSON")
            .unwrap_or_else(|_| "[]".into());
        let merge_authorization = std::env::var("STUDIO_OUR_GIT_MERGE_TOKEN")
            .ok()
            .map(|value| bearer(&value))
            .transpose()?;
        // A Git service Studio does not run may not know the member principal yet; its
        // operator adds STUDIO_OUR_GIT_MEMBER_TOKEN. Until then members push as delivery.
        let member = if std::env::var_os("STUDIO_OUR_GIT_PROGRAM").is_some() {
            member_token()
        } else {
            setting("STUDIO_OUR_GIT_MEMBER_TOKEN")
        };
        let member_authorization = member
            .or_else(|| setting(DELIVERY_TOKEN))
            .map(|value| bearer(&value))
            .transpose()?;
        let read_authorization = setting("STUDIO_OUR_GIT_READ_TOKEN")
            .map(|value| bearer(&value))
            .transpose()?;
        let delivery_authorizations =
            delivery_credentials(setting(DELIVERY_TOKEN), setting(ENROLL_TOKEN))?;
        Ok(Self {
            auth_url: auth_url_checked(&auth_url)?,
            services: serde_json::from_str(&services)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
            merge_services: serde_json::from_str(&merge_services)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?,
            merge_authorization,
            read_authorization,
            member_authorization,
            delivery_authorizations,
            organization: std::env::var("STUDIO_BOOTSTRAP_ORGANIZATION_ID")
                .ok()
                .and_then(|value| Uuid::parse_str(&value).ok())
                .filter(|id| !id.is_nil()),
        })
    }
}

fn auth_url_checked(value: &str) -> Result<url::Url, StatusCode> {
    let url = url::Url::parse(value).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let loopback = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if !loopback
        || !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/_auth/me"
    {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(url)
}

#[derive(Debug, PartialEq, Eq)]
enum Access {
    Read,
    Write,
    /// A `git-receive-pack` POST: a write whose ref commands only the receive route
    /// reads, so only that route authorizes it.
    Receive,
    Admin,
}
#[derive(Debug, PartialEq, Eq)]
struct Target {
    repository: Option<String>,
    access: Access,
}

fn one_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<&'a str, StatusCode> {
    let mut values = headers.get_all(name).iter();
    let value = values.next().ok_or(StatusCode::FORBIDDEN)?;
    if values.next().is_some() {
        return Err(StatusCode::FORBIDDEN);
    }
    value.to_str().map_err(|_| StatusCode::FORBIDDEN)
}

fn target(headers: &HeaderMap) -> Result<Target, StatusCode> {
    let original = one_header(headers, "x-original-uri")?;
    if original.len() > 8192 || original.contains(['\\', '#']) {
        return Err(StatusCode::FORBIDDEN);
    }
    let uri: Uri = original.parse().map_err(|_| StatusCode::FORBIDDEN)?;
    if uri.scheme().is_some() || uri.authority().is_some() || uri.path().contains('%') {
        return Err(StatusCode::FORBIDDEN);
    }
    let method: Method = one_header(headers, "x-original-method")?
        .parse()
        .map_err(|_| StatusCode::FORBIDDEN)?;
    let path = uri
        .path()
        .strip_prefix("/git")
        .filter(|p| p.is_empty() || p.starts_with('/'))
        .ok_or(StatusCode::FORBIDDEN)?;
    let parts: Vec<&str> = path
        .trim_matches('/')
        .split('/')
        .filter(|p| !p.is_empty())
        .collect();
    if path.contains("//") || parts.iter().any(|p| matches!(*p, "." | "..")) {
        return Err(StatusCode::FORBIDDEN);
    }
    let safe = matches!(method, Method::GET | Method::HEAD);
    let global = parts.len() <= 1
        || parts == ["services", "setup.json"]
        || parts == ["services", "api", "instance"]
        || parts == ["api", "v1"]
        || parts == ["api", "v1", "me"]
        || parts == ["api", "v1", "authenticate"]
        || parts == ["api-browser", "v1", "me"]
        || parts == ["api-browser", "v1", "authenticate"]
        || parts == ["api", "v1", "owners"]
        || (parts.len() == 5 && parts.starts_with(&["api", "v1", "owners"]) && parts[4] == "repos")
        || parts == ["services", "api", "owners"]
        || (parts.len() == 4 && parts.starts_with(&["services", "api", "owners"]));
    if global {
        return if safe {
            Ok(Target {
                repository: None,
                access: Access::Read,
            })
        } else {
            Err(StatusCode::FORBIDDEN)
        };
    }
    let repo_parts = &parts[..];
    if repo_parts.len() < 2 {
        return Err(StatusCode::FORBIDDEN);
    }
    let owner = repo_parts[0];
    let repo = repo_parts[1].strip_suffix(".git").unwrap_or(repo_parts[1]);
    let valid = |s: &str| {
        !s.is_empty()
            && s.len() <= 255
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && s != "."
            && s != ".."
    };
    if !valid(owner) || !valid(repo) {
        return Err(StatusCode::FORBIDDEN);
    }
    let tail = &repo_parts[2..];
    let tail = if tail
        .first()
        .is_some_and(|s| matches!(*s, "api" | "api-browser"))
    {
        &tail[1..]
    } else {
        tail
    };
    let operation = tail.join("/");
    let service: Vec<_> = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .filter(|(key, _)| key == "service")
        .map(|(_, value)| value.into_owned())
        .collect();
    if service.len() > 1
        || service
            .iter()
            .any(|s| !matches!(s.as_str(), "git-upload-pack" | "git-receive-pack"))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let access =
        if operation == "info/refs" && service.first().is_some_and(|s| s == "git-receive-pack") {
            if !safe {
                return Err(StatusCode::FORBIDDEN);
            }
            Access::Write
        } else if safe
            || (method == Method::POST
                && matches!(
                    operation.as_str(),
                    "git-upload-pack" | "info/lfs/objects/batch"
                ))
        {
            // LFS batch only describes transfers; upload PUT and verify remain writes.
            Access::Read
        } else if method == Method::POST && operation == "git-receive-pack" {
            Access::Receive
        } else if (method == Method::POST && operation == "info/lfs/verify")
            || (method == Method::PUT && operation.starts_with("info/lfs/objects/"))
        {
            Access::Write
        } else if matches!(method, Method::PUT | Method::DELETE | Method::POST)
            && (operation.is_empty()
                || operation == "policy"
                || operation.starts_with("policy/")
                || operation == "settings"
                || operation.starts_with("settings/"))
        {
            Access::Admin
        } else {
            return Err(StatusCode::FORBIDDEN);
        };
    Ok(Target {
        repository: Some(format!("{owner}/{repo}")),
        access,
    })
}

#[derive(Deserialize)]
struct Principal {
    principal: String,
    write: bool,
}
fn transport() -> Result<reqwest::Client, StatusCode> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

/// For Git transfers: no total limit short of an hour, so a large clone or push ends.
fn streaming_transport() -> Result<reqwest::Client, StatusCode> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(3600))
        .build()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

async fn host_json(
    client: &reqwest::Client,
    config: &Config,
    headers: &HeaderMap,
    path: &str,
    limit: usize,
) -> Result<serde_json::Value, StatusCode> {
    let url = config
        .auth_url
        .join(path)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let mut request = client.get(url);
    for name in [header::AUTHORIZATION, header::COOKIE] {
        let mut values = headers.get_all(&name).iter();
        if let Some(value) = values.next() {
            if values.next().is_some() {
                return Err(StatusCode::UNAUTHORIZED);
            }
            request = request.header(name, value);
        }
    }
    let mut response = request
        .send()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if response.status() == StatusCode::UNAUTHORIZED || response.status() == StatusCode::FORBIDDEN {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if response.status() != StatusCode::OK {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    {
        if body.len() + chunk.len() > limit {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

async fn authenticate(
    client: &reqwest::Client,
    config: &Config,
    headers: &HeaderMap,
) -> Result<Principal, StatusCode> {
    let value = host_json(client, config, headers, "/_auth/me", 8192).await?;
    let principal: Principal =
        serde_json::from_value(value).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if principal.principal.is_empty() || principal.principal.len() > 320 {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(principal)
}

fn listing_owner(headers: &HeaderMap) -> Option<Option<String>> {
    let uri: Uri = one_header(headers, "x-original-uri").ok()?.parse().ok()?;
    let path = uri.path().strip_prefix("/git")?.trim_end_matches('/');
    if matches!(path, "/services/api/owners" | "/api/v1/owners") {
        return Some(None);
    }
    if let Some(owner) = path.strip_prefix("/services/api/owners/") {
        return Some(Some(owner.into()));
    }
    let owner = path
        .strip_prefix("/api/v1/owners/")?
        .strip_suffix("/repos")?;
    Some(Some(owner.into()))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !matches!(name, "." | "..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

async fn listed_repositories(
    client: &reqwest::Client,
    config: &Config,
    headers: &HeaderMap,
) -> Result<Vec<String>, StatusCode> {
    let Some(owner) = listing_owner(headers) else {
        return Ok(Vec::new());
    };
    let owners = match owner {
        Some(owner) if valid_name(&owner) => vec![owner],
        Some(_) => return Err(StatusCode::FORBIDDEN),
        None => {
            let value = host_json(client, config, headers, "/services/api/owners", 65536).await?;
            serde_json::from_value::<Vec<String>>(value)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        }
    };
    if owners.len() > 100 || owners.iter().any(|owner| !valid_name(owner)) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut repositories = Vec::new();
    for owner in owners {
        let path = format!("/services/api/owners/{owner}");
        let value = host_json(client, config, headers, &path, 65536).await?;
        let names: Vec<String> =
            serde_json::from_value(value).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if repositories.len() + names.len() > 1000 || names.iter().any(|name| !valid_name(name)) {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        repositories.extend(names.into_iter().map(|name| format!("{owner}/{name}")));
    }
    Ok(repositories)
}

async fn authorize(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let result = match Config::from_env() {
        // The edge forwards the client's own credential, which a member's or a thread's Git
        // token is not for the Git service: only Studio's own `/git/` route serves those. 403,
        // not 401: a 401 makes Git's helper throw the token away and sign in again, in a loop.
        Ok(config)
            if member::presented(&headers).is_none() && thread::presented(&headers).is_none() =>
        {
            authorize_request(&state, &headers, &config, None, None)
                .await
                .map(|_| ())
        }
        Ok(_) => Err(StatusCode::FORBIDDEN),
        Err(status) => Err(status),
    };
    let mut response = result
        .map_or_else(|status| status, |()| StatusCode::NO_CONTENT)
        .into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Who a Git request comes from: a credential the Git service vouches for, or a member's
/// Git connection or a thread's own sign-in that Studio checked itself.
enum Caller {
    Host(Principal),
    Member(GitMember),
    Thread(ThreadGit),
}
impl Caller {
    fn write(&self) -> bool {
        match self {
            Self::Host(principal) => principal.write,
            Self::Member(member) => member.ceiling == crate::agent_access::Ceiling::Write,
            Self::Thread(_) => true,
        }
    }
    fn connection(&self) -> Option<Uuid> {
        match self {
            Self::Host(_) => None,
            Self::Member(member) => Some(member.connection),
            Self::Thread(thread) => Some(thread.connection),
        }
    }
}

async fn caller(
    state: &AppState,
    client: &reqwest::Client,
    config: &Config,
    headers: &HeaderMap,
    target: &Target,
    address: Option<&str>,
) -> Result<Caller, StatusCode> {
    if let Some(token) = thread::presented(headers) {
        return thread::authenticate(state, &token?, target)
            .await
            .map(Caller::Thread);
    }
    match member::presented(headers) {
        Some(token) => member::authenticate(state, &token?, target, address)
            .await
            .map(Caller::Member),
        None => authenticate(client, config, headers)
            .await
            .map(Caller::Host),
    }
}

/// Authorizes a request that is not a push and returns the headers to forward it with: the
/// client's own, or, for a member's or a thread's token, an installation credential instead.
async fn authorize_request(
    state: &AppState,
    headers: &HeaderMap,
    config: &Config,
    identity: Option<&ZitadelClient>,
    address: Option<&str>,
) -> Result<HeaderMap, StatusCode> {
    let target = target(headers)?;
    // Pushes go through the receive route, which checks the refs they update. Refusing
    // them here makes any URL form the edge does not route there fail closed.
    if target.access == Access::Receive {
        return Err(StatusCode::FORBIDDEN);
    }
    let client = transport()?;
    let caller = caller(state, &client, config, headers, &target, address).await?;
    authorize_verified(state, headers, config, identity, &target, &caller, false).await?;
    member::forwarded(headers, config, &target, &caller)
}

/// Checks the caller's rights for the target and returns the member acting, or `None` for an
/// installation service or a thread, whose sign-in was checked for the target. `base`: the push updates the base branch, which only a merge service
/// does with its own credential; a person's base push is checked by the receive route.
async fn authorize_verified(
    state: &AppState,
    headers: &HeaderMap,
    config: &Config,
    identity: Option<&ZitadelClient>,
    target: &Target,
    caller: &Caller,
    base: bool,
) -> Result<Option<Uuid>, StatusCode> {
    if target.access != Access::Read && !caller.write() {
        return Err(StatusCode::FORBIDDEN);
    }
    let principal = match caller {
        Caller::Host(principal) => principal,
        Caller::Thread(_) => return Ok(None),
        Caller::Member(member) => {
            if target.access == Access::Admin {
                return Err(StatusCode::FORBIDDEN);
            }
            let repositories = if target.repository.is_none() {
                let reader = member::reader(config)?;
                listed_repositories(&transport()?, config, &reader).await?
            } else {
                Vec::new()
            };
            return member::authorize(state, config, member, target, &repositories)
                .await
                .map(Some);
        }
    };
    if config.services.contains(&principal.principal) {
        if base && !config.merge_services.contains(&principal.principal) {
            return Err(StatusCode::FORBIDDEN);
        }
        return Ok(None);
    }
    if target.access == Access::Admin {
        return Err(StatusCode::FORBIDDEN);
    }
    let owned;
    let identity = match identity {
        Some(identity) => identity,
        None => {
            owned = ZitadelClient::for_state(state).map_err(unavailable)?;
            &owned
        }
    };
    let repositories = if target.repository.is_none() {
        listed_repositories(&transport()?, config, headers).await?
    } else {
        Vec::new()
    };
    authorize_human(
        state,
        identity,
        config,
        &principal.principal,
        target,
        &repositories,
    )
    .await
    .map(Some)
}

fn unavailable(_: AppError) -> StatusCode {
    StatusCode::SERVICE_UNAVAILABLE
}

async fn authorize_human(
    state: &AppState,
    identity: &ZitadelClient,
    config: &Config,
    email: &str,
    target: &Target,
    listed: &[String],
) -> Result<Uuid, StatusCode> {
    let users = sqlx::query("SELECT u.id,e.subject FROM users u JOIN external_identities e ON e.user_id=u.id WHERE u.active AND e.issuer=$1 AND lower(u.email)=lower($2)")
        .bind(&identity.config.issuer).bind(email).fetch_all(&state.pool).await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if users.len() != 1 {
        return Err(StatusCode::FORBIDDEN);
    }
    let user: Uuid = users[0].get("id");
    let subject: String = users[0].get("subject");
    let provider = identity
        .request(
            reqwest::Method::GET,
            &format!(
                "/v2/users/{}",
                super::identity::segment(&subject).map_err(unavailable)?
            ),
            None,
        )
        .await
        .map_err(unavailable)?;
    if provider["user"]["userId"] != subject
        || provider["user"]["state"] != "USER_STATE_ACTIVE"
        || provider["user"]["human"]["email"]["isVerified"] != true
        || !provider["user"]["human"]["email"]["email"]
            .as_str()
            .is_some_and(|value| value.eq_ignore_ascii_case(email))
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let role = tenant_roles::current(identity, &subject)
        .await
        .map_err(unavailable)?;
    if role != tenant_roles::CurrentRole::Unmanaged && !role.grants_membership() {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    tenant_roles::synchronize(state, &mut transaction, user, role)
        .await
        .map_err(unavailable)?;
    check_rights(state, &mut transaction, config, user, target, listed).await?;
    transaction
        .commit()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(user)
}

/// The member's Git rights for the target: Read Git or Write Git on a project that connects
/// it, and Read Git on every repository a listing names.
async fn check_rights(
    state: &AppState,
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    config: &Config,
    user: Uuid,
    target: &Target,
    listed: &[String],
) -> Result<(), StatusCode> {
    let mut targets = vec![(
        scope(transaction, config, target).await?,
        if target.access == Access::Read {
            "git_read"
        } else {
            "git_write"
        },
    )];
    for repository in listed {
        let target = Target {
            repository: Some(repository.clone()),
            access: Access::Read,
        };
        targets.push((scope(transaction, config, &target).await?, "git_read"));
    }
    for (scopes, action) in targets {
        if !permitted(state, transaction, user, &scopes, action).await? {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(())
}

/// Whether the member may push the base branch directly: an Admin (Merge Git and Manage
/// access) of a project that connects the repository. Everyone else moves it by approving a
/// change.
async fn may_push_base(
    state: &AppState,
    config: &Config,
    user: Uuid,
    target: &Target,
) -> Result<bool, StatusCode> {
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let scopes = scope(&mut transaction, config, target).await?;
    let mut admin = false;
    for one in scopes.chunks(1) {
        if permitted(state, &mut transaction, user, one, "git_merge").await?
            && permitted(state, &mut transaction, user, one, "manage_access").await?
        {
            admin = true;
            break;
        }
    }
    transaction
        .commit()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(admin)
}

/// Whether any project connecting the target grants the action. A repository
/// connected to several projects is reachable through each of them, so connecting
/// it elsewhere never removes access, and grants it only to that project's members.
async fn permitted(
    state: &AppState,
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user: Uuid,
    scopes: &[(Uuid, Uuid, Option<Uuid>)],
    action: &str,
) -> Result<bool, StatusCode> {
    let authz = state.authz.sharing_revision();
    for &(org, resource, previous) in scopes {
        match authz
            .check_in_tx(transaction, user, org, resource, action)
            .await
        {
            Ok(()) => {}
            Err(AppError::Forbidden | AppError::Unauthorized | AppError::NotFound) => continue,
            Err(error) => return Err(unavailable(error)),
        }
        if let Some(previous) = previous {
            // A transfer keeps the previous project's per-repository Git grant.
            // Check it as policy even though that archived project cannot be written.
            let allowed: bool = sqlx::query_scalar(
                "SELECT authz_permission_valid($1,$2,$3,$4,false,ARRAY[]::uuid[])",
            )
            .bind(org)
            .bind(user)
            .bind(previous)
            .bind(action)
            .fetch_one(&mut **transaction)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            if !allowed {
                continue;
            }
        }
        return Ok(true);
    }
    Ok(false)
}

/// The member a Git connection token names on a request outside Git, and the projects that
/// connect one Our Git repository in which that member may read Git: the agent kit's session
/// start fetch of the lesson index (decision 7fa5b838). It runs the same checks as a Git read:
/// the token's live connection, the failure limit, the tenant role, then Read Git on each
/// project. The caller still runs the knowledge read checks of each project.
pub async fn git_token_reader(
    state: &AppState,
    headers: &HeaderMap,
    address: Option<&str>,
    repository: &str,
) -> Result<(Uuid, Vec<(Uuid, Uuid)>), StatusCode> {
    let token = member::presented(headers).ok_or(StatusCode::UNAUTHORIZED)??;
    let target = Target {
        repository: Some(repository.to_owned()),
        access: Access::Read,
    };
    let member = member::authenticate(state, &token, &target, address).await?;
    match tenant_roles::recheck_agent(state, member.user).await {
        Ok(_) => {}
        Err(AppError::Unauthorized | AppError::Forbidden | AppError::NotFound) => {
            return Err(StatusCode::FORBIDDEN);
        }
        Err(_) => return Err(StatusCode::SERVICE_UNAVAILABLE),
    }
    let mut transaction = state
        .pool
        .begin()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let rows = sqlx::query("SELECT p.org_id,p.id,r.access_project_id FROM our_git_repositories r JOIN projects p ON p.id=r.project_id JOIN provider_connections c ON c.id=r.id AND c.org_id=p.org_id WHERE r.full_name=$1 AND c.state='active' AND c.library_id='our-git' ORDER BY r.created_at,r.id")
        .bind(repository)
        .fetch_all(&mut *transaction)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let mut projects = Vec::new();
    for row in rows {
        let one = [(
            row.get::<Uuid, _>("org_id"),
            row.get::<Uuid, _>("id"),
            row.get::<Option<Uuid>, _>("access_project_id"),
        )];
        if permitted(state, &mut transaction, member.user, &one, "git_read").await? {
            projects.push((one[0].0, one[0].1));
        }
    }
    transaction
        .commit()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok((member.user, projects))
}

/// Every active project connection of the target repository, or the organization
/// itself for installation-wide requests.
async fn scope(
    connection: &mut sqlx::PgConnection,
    config: &Config,
    target: &Target,
) -> Result<Vec<(Uuid, Uuid, Option<Uuid>)>, StatusCode> {
    if let Some(repository) = &target.repository {
        let rows = sqlx::query("SELECT p.org_id,p.id,r.access_project_id FROM our_git_repositories r JOIN projects p ON p.id=r.project_id JOIN provider_connections c ON c.id=r.id AND c.org_id=p.org_id WHERE r.full_name=$1 AND c.state='active' AND c.library_id='our-git' ORDER BY r.created_at,r.id")
            .bind(repository).fetch_all(&mut *connection).await.map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        if rows.is_empty() {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(rows
            .iter()
            .map(|row| {
                (
                    row.get("org_id"),
                    row.get("id"),
                    row.get("access_project_id"),
                )
            })
            .collect())
    } else {
        let org = config.organization.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        Ok(vec![(org, org, None)])
    }
}

#[cfg(test)]
#[path = "git_tests.rs"]
mod tests;
