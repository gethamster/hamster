//! Project-scoped source enrollment; only OpenShell stores the credential.
use super::config::valid_branch;
use crate::{
    AppState,
    auth::CurrentUser,
    authz::Authorization,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::BTreeMap;
use uuid::Uuid;

#[cfg(test)]
#[path = "our_git_tests.rs"]
mod enrollment_tests;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Enrollment {
    pub(super) operation_id: Uuid,
    pub(super) full_name: String,
    pub(super) base_branch: String,
    pub(super) token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct InstallationEnrollment {
    operation_id: Uuid,
    full_name: String,
    base_branch: String,
}

/// This installation's Our Git base URL. It carries a path, so callers join relative
/// paths onto it.
pub(super) fn installation_base() -> AppResult<url::Url> {
    let configured = configured_base().ok_or_else(|| {
        AppError::Unavailable("Our Git is not configured for this installation.".into())
    })?;
    parse_installation_base(&configured).ok_or_else(|| {
        AppError::Unavailable(
            "Studio cannot use the Our Git setup. Ask an administrator to check it.".into(),
        )
    })
}

/// Where this installation's Our Git is, as configured: an installation that holds an Our
/// Git credential serves it under `/git/` on its public origin. `STUDIO_OUR_GIT_URL` names
/// another address instead, as local development does. A public origin on loopback, which
/// thread sandboxes cannot reach, uses the Git listener on the sandbox bridge instead
/// ([`crate::our_git_listener`]). `None` without a credential or a named address: this
/// installation has no Our Git.
pub(super) fn configured_base() -> Option<String> {
    let set = |name: &str| studio_core::env::var(name).ok().filter(|v| !v.is_empty());
    default_base(
        set("STUDIO_OUR_GIT_URL"),
        set("STUDIO_PUBLIC_ORIGIN"),
        crate::our_git_listener::address(),
        ["STUDIO_OUR_GIT_MERGE_TOKEN", "STUDIO_OUR_GIT_ENROLL_TOKEN"]
            .iter()
            .any(|name| set(name).is_some()),
    )
}

fn default_base(
    named: Option<String>,
    origin: Option<String>,
    listen: Option<std::net::SocketAddr>,
    credential: bool,
) -> Option<String> {
    named.or_else(|| {
        let origin = origin.filter(|_| credential)?;
        Some(match listen.filter(|_| loopback_origin(&origin)) {
            Some(listen) => format!("http://{listen}/git/"),
            None => format!("{}/git/", origin.trim_end_matches('/')),
        })
    })
}

fn loopback_origin(origin: &str) -> bool {
    url::Url::parse(origin).is_ok_and(|url| loopback(&url))
}

/// The addresses a sandbox's Our Git credential may reach: `STUDIO_OUR_GIT_ALLOWED_IPS`, else
/// the Git listener's own address when the Our Git address is that listener.
fn allowed_ips(base: &url::Url) -> Option<String> {
    if let Ok(addresses) = studio_core::env::var("STUDIO_OUR_GIT_ALLOWED_IPS") {
        return Some(addresses);
    }
    listener_ips(base, crate::our_git_listener::address())
}

fn listener_ips(base: &url::Url, listen: Option<std::net::SocketAddr>) -> Option<String> {
    let listen = listen?;
    let host = match base.host()? {
        url::Host::Ipv4(ip) => std::net::IpAddr::V4(ip),
        url::Host::Ipv6(ip) => std::net::IpAddr::V6(ip),
        url::Host::Domain(_) => return None,
    };
    (host == listen.ip() && base.port() == Some(listen.port()))
        .then(|| serde_json::json!([listen.ip().to_string()]).to_string())
}

pub(super) fn parse_installation_base(configured: &str) -> Option<url::Url> {
    let mut base = url::Url::parse(configured).ok()?;
    if !base.path().ends_with('/') {
        let path = format!("{}/", base.path());
        base.set_path(&path);
    }
    (matches!(base.scheme(), "https" | "http")
        && base.host_str().is_some()
        && base.username().is_empty()
        && base.password().is_none()
        && base.query().is_none()
        && base.fragment().is_none()
        && !base
            .path()
            .split('/')
            .any(|segment| matches!(segment, "." | "..")))
    .then_some(base)
}

/// Where Studio reaches this installation's Our Git without going out through its public
/// origin: `STUDIO_OUR_GIT_API_URL`, else the Git service on loopback that `/git/` on the
/// public origin forwards to (a loopback `STUDIO_GIT_AUTH_URL`), whether Studio runs it as
/// its child or the installation runs it beside Studio. Repository paths join onto it
/// without the `/git/` prefix. `None`: Studio uses the public address. Setting
/// `STUDIO_OUR_GIT_API_URL` to the public Our Git base turns the internal route off.
pub(crate) fn internal_base() -> Option<String> {
    let set = |name: &str| studio_core::env::var(name).ok().filter(|v| !v.is_empty());
    set("STUDIO_OUR_GIT_API_URL").or_else(|| child_base(&set("STUDIO_GIT_AUTH_URL")?))
}

fn child_base(auth: &str) -> Option<String> {
    let url = url::Url::parse(auth).ok()?;
    (url.scheme() == "http" && loopback(&url))
        .then(|| format!("{}/", url.origin().ascii_serialization()))
}

fn loopback(url: &url::Url) -> bool {
    url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

/// An internal base Studio may send its Our Git credential to: an origin with a path that
/// ends in `/`, over HTTPS, or plain HTTP on loopback only.
pub(crate) fn parse_internal_base(value: &str) -> Option<url::Url> {
    let url = url::Url::parse(value).ok()?;
    (matches!(url.scheme(), "https" | "http")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path().ends_with('/')
        && (url.scheme() == "https" || loopback(&url)))
    .then_some(url)
}

/// `git -c` settings that send Studio's own Git traffic for this installation's Our Git to
/// [`internal_base`]. Stored remotes keep the public address; Git rewrites it per command,
/// so a lazy blob fetch during `merge-tree` takes the same route. Every caller sends an
/// installation credential, which the Git service checks itself. A push goes to `/git/` on
/// Studio's own listener instead ([`own_git_base`]): its receive checks guard the base
/// branch and move the refs version Releases lists read. Empty without an internal base.
pub(crate) fn internal_git_config() -> Vec<String> {
    let Some(internal) = internal_base().and_then(|value| parse_internal_base(&value)) else {
        return Vec::new();
    };
    let Some(public) = configured_base().and_then(|value| parse_installation_base(&value)) else {
        return Vec::new();
    };
    rewrites(&public, &internal, own_git_base().as_ref())
}

/// The address Studio listens on, recorded when it binds.
static LISTENING: std::sync::OnceLock<std::net::SocketAddr> = std::sync::OnceLock::new();

/// Record where Studio listens, so its own pushes reach its `/git/` route over loopback.
pub fn listening_on(address: std::net::SocketAddr) {
    let _ = LISTENING.set(address);
    let config = internal_git_config();
    if !config.is_empty() {
        let read = internal_base().unwrap_or_default();
        let push = own_git_base()
            .map(|url| url.to_string())
            .unwrap_or_default();
        tracing::info!(read = %read, push = %push, "Studio reaches Our Git internally");
    }
}

/// `/git/` on Studio's own listener over loopback, or `None` before Studio binds or when it
/// listens on one other address only.
fn own_git_base() -> Option<url::Url> {
    own_git_base_at(&LISTENING.get()?.to_string())
}

fn own_git_base_at(bind: &str) -> Option<url::Url> {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    let bind: SocketAddr = bind.parse().ok()?;
    let ip = match bind.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip if ip.is_loopback() => ip,
        _ => return None,
    };
    url::Url::parse(&format!("http://{}/git/", SocketAddr::new(ip, bind.port()))).ok()
}

fn rewrites(public: &url::Url, internal: &url::Url, own: Option<&url::Url>) -> Vec<String> {
    if public == internal {
        return Vec::new();
    }
    let prefixes = prefixes(public);
    let reads = prefixes
        .iter()
        .map(|prefix| format!("url.{internal}.insteadOf={prefix}"));
    // Without Studio's own address a push keeps the public origin, not the Git service.
    let push = own.unwrap_or(public);
    let pushes = prefixes
        .iter()
        .map(|prefix| format!("url.{push}.pushInsteadOf={prefix}"));
    reads
        .chain(pushes)
        .flat_map(|setting| ["-c".to_owned(), setting])
        .collect()
}

/// The public prefixes of this installation's repositories, longest first. Bindings recorded
/// before the installation moved Our Git under `/git/` keep the root form.
fn prefixes(public: &url::Url) -> Vec<String> {
    let root = format!("{}/", public.origin().ascii_serialization());
    let mut prefixes = vec![public.to_string()];
    if root != public.as_str() {
        prefixes.push(root);
    }
    prefixes
}

/// `url` moved from this installation's public Our Git address to [`internal_base`], as
/// [`internal_git_config`] does for Git, for Studio's own HTTP calls with an installation
/// credential. Any other URL, or no internal base, leaves it as it is.
pub(crate) fn internal_url(url: &url::Url) -> url::Url {
    let internal = internal_base().and_then(|value| parse_internal_base(&value));
    let public = configured_base().and_then(|value| parse_installation_base(&value));
    match (internal, public) {
        (Some(internal), Some(public)) => moved(url, &public, &internal),
        _ => url.clone(),
    }
}

fn moved(url: &url::Url, public: &url::Url, internal: &url::Url) -> url::Url {
    prefixes(public)
        .iter()
        .find_map(|prefix| url.as_str().strip_prefix(prefix.as_str()))
        // The rest is a path under the prefix; one that starts a new authority is not.
        .filter(|rest| !rest.starts_with('/'))
        .and_then(|rest| url::Url::parse(&format!("{internal}{rest}")).ok())
        .unwrap_or_else(|| url.clone())
}

pub(super) fn installation_access_available() -> bool {
    studio_core::env::var("STUDIO_OUR_GIT_ENROLL_TOKEN").is_ok_and(|token| !token.is_empty())
}

/// Move a selected repository to a distinct workload alias without rewriting its token.
pub(crate) async fn ensure_our_git_profile(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    repository: Uuid,
) -> AppResult<()> {
    let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")
        .map_err(|_| AppError::Unavailable("Our Git needs sandbox access.".into()))?;
    let public: Option<sqlx::types::Json<system_provider_library::Configuration>> =
        sqlx::query_scalar(
            "SELECT c.public_config FROM our_git_repositories r
             JOIN provider_connections c ON c.id=r.id
             JOIN projects p ON p.id=r.project_id AND p.org_id=c.org_id
             WHERE r.id=$1 AND p.id=$2 AND p.org_id=$3 AND c.tenant_id=$4 AND r.selected
               AND c.library_id='our-git' AND c.method='token' AND c.state='active'",
        )
        .bind(repository)
        .bind(project)
        .bind(org)
        .bind(tenant)
        .fetch_optional(&state.pool)
        .await?;
    let sqlx::types::Json(public) = public.ok_or(AppError::Forbidden)?;
    let scope = crate::sandbox_access::provider_execution_scope().map_err(AppError::Internal)?;
    let resolved = system_provider_library::resolve_for_scope(
        "our-git",
        "token",
        &repository.simple().to_string(),
        &public,
        scope,
    )
    .map_err(AppError::Invalid)?;
    let access = crate::sandbox_access::SandboxAccess::from_env()
        .ok_or_else(|| AppError::Unavailable("Our Git needs sandbox access.".into()))?;
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        access.ensure_our_git_profile(
            &resolved,
            crate::integrations::sandbox_access::SYSTEM_PLACEMENT_ACTOR,
            org,
        ),
    )
    .await;
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => {
            tracing::warn!(%error, %repository, "Our Git provider profile is unavailable");
            Err(AppError::Unavailable(
                "The Our Git provider profile is unavailable.".into(),
            ))
        }
        Err(_) => Err(AppError::Unavailable(
            "Preparing the Our Git provider profile timed out.".into(),
        )),
    }
}

/// Enroll with the installation's delivery credential without sending it to a browser.
pub(super) async fn enroll_installation(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<InstallationEnrollment>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, project, "git_merge")
        .await?;
    // The installation credential reads every repository. It must not connect another
    // organization's repository; the same answer as a repository that does not exist.
    if owned_by_another_organization(&input.full_name, org) {
        return Err(AppError::NotFound);
    }
    claimable(&state, user, org, project, &input.full_name).await?;
    let token = studio_core::env::var("STUDIO_OUR_GIT_ENROLL_TOKEN").map_err(|_| {
        AppError::Unavailable("Installation source access is not configured.".into())
    })?;
    enroll_with(
        &state,
        user,
        org,
        project,
        Enrollment {
            operation_id: input.operation_id,
            full_name: input.full_name,
            base_branch: input.base_branch,
            token,
        },
    )
    .await
}

/// Whether `user` may connect the installation repository `full_name` to `project`. A
/// repository no project of this organization has connected is unclaimed: the first
/// project to connect it owns it. A repository another project owns needs Merge Git
/// there too, so connecting it here does not open that project's code to this one.
///
/// The owner is the repository's access project when it has one, and Merge Git there is
/// read as Git access itself reads it (`require_our_git_access_in`): an archived access
/// project still grants it. The Foundry project move archived the old projects but kept
/// them as their repositories' access projects, so an archived owner is ordinary.
async fn claimable(
    state: &AppState,
    user: CurrentUser,
    org: Uuid,
    project: Uuid,
    full_name: &str,
) -> AppResult<()> {
    let refused: Vec<(String, bool)> = sqlx::query_as(
        "SELECT o.name,o.archived_at IS NOT NULL FROM projects o WHERE o.org_id=$1 AND o.id<>$3 \
           AND o.id IN (SELECT COALESCE(r.access_project_id,r.project_id) FROM our_git_repositories r \
                        JOIN projects p ON p.id=r.project_id AND p.org_id=$1 WHERE r.full_name=$2) \
           AND NOT authz_permission_valid($1,$4,o.id,'git_merge',false,ARRAY[]::uuid[]) \
         ORDER BY o.name,o.id",
    )
    .bind(org)
    .bind(full_name)
    .bind(project)
    .bind(user.user_id)
    .fetch_all(&state.pool)
    .await?;
    if refused.is_empty() {
        Ok(())
    } else {
        Err(claim_refusal(full_name, &refused))
    }
}

/// The refusal that names each project whose Merge Git is missing, and who can grant it.
fn claim_refusal(full_name: &str, owners: &[(String, bool)]) -> AppError {
    let names: Vec<String> = owners
        .iter()
        .map(|(name, archived)| {
            if *archived {
                format!("the archived project {name}")
            } else {
                format!("the project {name}")
            }
        })
        .collect();
    let owners = match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    };
    AppError::ForbiddenBecause(format!(
        "{full_name} is also in {owners}. To add it here, you need Merge Git there too. \
         An admin of this instance can give it in Settings > Access."
    ))
}

/// Whether `full_name` is under the owner Studio gives another organization
/// (`system-<organization id>`). Any other owner is an installation repository that an
/// operator made, which every organization of the installation may connect.
pub(super) fn owned_by_another_organization(full_name: &str, org: Uuid) -> bool {
    let owner = full_name.split('/').next().unwrap_or_default();
    owner.strip_prefix("system-").is_some_and(|id| {
        id.len() == 32
            && id.bytes().all(|b| b.is_ascii_hexdigit())
            && !id.eq_ignore_ascii_case(&org.simple().to_string())
    })
}

fn configuration(input: &Enrollment) -> AppResult<system_provider_library::Configuration> {
    if input.full_name.split('/').count() != 2
        || !valid_branch(&input.full_name)
        || !valid_branch(&input.base_branch)
        || input.token.is_empty()
        || input.token.len() > 65_536
        || !input.token.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return Err(AppError::Invalid(
            "Enter a repository, branch, and access token.".into(),
        ));
    }
    let base = installation_base()?;
    let remote = base
        .join(&format!("{}.git", input.full_name))
        .map_err(|_| AppError::Invalid("Use a repository name of 1–64 letters, numbers, hyphens, or underscores, starting with a letter or number.".into()))?;
    let mut public = BTreeMap::from([("remote".into(), remote.to_string())]);
    if let Some(addresses) = allowed_ips(&base) {
        public.insert("allowedIps".into(), addresses);
    }
    Ok(public)
}

/// The branch tip Studio reads with its merge credential.
pub(super) async fn merge_tip(remote: &str, branch: &str) -> AppResult<String> {
    let token = studio_core::env::var("STUDIO_OUR_GIT_MERGE_TOKEN")
        .map_err(|_| AppError::Unavailable("Our Git merge access is not configured.".into()))?;
    let remote = url::Url::parse(remote)
        .map(|remote| internal_url(&remote).to_string())
        .unwrap_or_else(|_| remote.to_owned());
    branch_tip(&remote, branch, &token).await
}

/// Read the exact advertised branch, without executing source or following a redirect.
async fn branch_tip(remote: &str, branch: &str, token: &str) -> AppResult<String> {
    let failure = || {
        AppError::Unavailable(
            "Could not read the selected Our Git branch with this credential.".into(),
        )
    };
    let http = reqwest::Client::builder()
        .user_agent(concat!("hamster-source/", env!("CARGO_PKG_VERSION")))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|_| failure())?;
    let mut authorization = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| failure())?;
    authorization.set_sensitive(true);
    let mut response = http
        .get(format!("{remote}/info/refs?service=git-upload-pack"))
        .header(reqwest::header::AUTHORIZATION, authorization)
        .send()
        .await
        .map_err(|_| failure())?;
    if response.status() != reqwest::StatusCode::OK
        || response
            .content_length()
            .is_some_and(|size| size > 1024 * 1024)
    {
        return Err(failure());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| failure())? {
        if bytes.len() + chunk.len() > 1024 * 1024 {
            return Err(failure());
        }
        bytes.extend_from_slice(&chunk);
    }
    advertised_tip(&bytes, branch).ok_or_else(failure)
}

fn advertised_tip(mut bytes: &[u8], branch: &str) -> Option<String> {
    let wanted = format!("refs/heads/{branch}");
    let mut tip = None;
    while !bytes.is_empty() {
        let size = usize::from_str_radix(std::str::from_utf8(bytes.get(..4)?).ok()?, 16).ok()?;
        if size == 0 {
            bytes = &bytes[4..];
            continue;
        }
        if size < 4 || size > bytes.len() {
            return None;
        }
        let line = std::str::from_utf8(&bytes[4..size])
            .ok()?
            .split('\0')
            .next()?
            .trim_end_matches('\n');
        if let Some((commit, name)) = line.split_once(' ')
            && name == wanted
        {
            if !matches!(commit.len(), 40 | 64)
                || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
                || commit.bytes().all(|byte| byte == b'0')
                || tip.is_some()
            {
                return None;
            }
            tip = Some(commit.to_ascii_lowercase());
        }
        bytes = &bytes[size..];
    }
    tip
}

pub(super) struct Prepared {
    pub(super) public: system_provider_library::Configuration,
    resolved: system_provider_library::Resolved,
    name: String,
}

pub(super) async fn enroll(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Enrollment>,
) -> AppResult<Json<Value>> {
    // A caller-supplied token reads and writes a repository Studio did not create, so it
    // stays with the organization administrator. Creating a repository, and connecting an
    // installation repository (`enroll_installation`), are a project contributor's work.
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    enroll_with(&state, user, org, project, input).await
}

/// Reserve and activate an enrollment once the caller's own check passed.
async fn enroll_with(
    state: &AppState,
    user: CurrentUser,
    org: Uuid,
    project: Uuid,
    input: Enrollment,
) -> AppResult<Json<Value>> {
    let prepared = reserve(
        state,
        user,
        org,
        project,
        &input,
        &format!("source-{}", input.operation_id),
        "Our Git",
    )
    .await?;
    activate(state, user, org, project, input, prepared).await
}

/// Persist a scoped operation before any external repository or credential write.
pub(super) async fn reserve(
    state: &AppState,
    user: CurrentUser,
    org: Uuid,
    project: Uuid,
    input: &Enrollment,
    slot: &str,
    label: &str,
) -> AppResult<Prepared> {
    state
        .authz
        .check(user.user_id, org, project, "git_merge")
        .await?;
    let public = configuration(input)?;
    let tenant = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT")
        .map_err(|_| AppError::Unavailable("Our Git needs sandbox access.".into()))?;
    let scope = crate::sandbox_access::provider_execution_scope().map_err(AppError::Internal)?;
    let id = input.operation_id;
    let resolved = system_provider_library::resolve_for_scope(
        "our-git",
        "token",
        &id.simple().to_string(),
        &public,
        scope,
    )
    .map_err(AppError::Invalid)?;
    let name = system_provider_library::connection_name(&id.simple().to_string());
    let profile = system_provider_library::profile_name(&id.simple().to_string());
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, project, "git_merge")
        .await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2 AND archived_at IS NULL)",
    )
    .bind(project)
    .bind(org)
    .fetch_one(&mut *tx)
    .await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config) VALUES($1,$2,'our-git','token',$3,'organization',$4,$5,$6,$7,$8,$9) ON CONFLICT(id) DO NOTHING")
        .bind(id).bind(&tenant).bind(slot).bind(org).bind(user.user_id).bind(label).bind(&name).bind(&profile).bind(json!(public)).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch) SELECT id,$2,$3,$4 FROM provider_connections WHERE id=$1 AND tenant_id=$5 AND org_id=$6 AND library_id='our-git' ON CONFLICT(id) DO NOTHING")
        .bind(id).bind(project).bind(&input.full_name).bind(&input.base_branch).bind(&tenant).bind(org).execute(&mut *tx).await?;
    let row=sqlx::query("SELECT p.*,r.project_id,r.full_name,r.base_branch,r.selected AS source_selected FROM provider_connections p JOIN our_git_repositories r ON r.id=p.id WHERE p.id=$1 FOR UPDATE OF p")
        .bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::Conflict("Studio already used this request for a different change. Reload the page and try again.".into()))?;
    if row.get::<String, _>("tenant_id") != tenant
        || row.get::<Option<Uuid>, _>("org_id") != Some(org)
        || row.get::<Uuid, _>("project_id") != project
        || row.get::<String, _>("library_id") != "our-git"
        || row.get::<String, _>("slot") != slot
        || row.get::<Value, _>("public_config") != json!(public)
        || row.get::<String, _>("full_name") != input.full_name
        || row.get::<String, _>("base_branch") != input.base_branch
        || !matches!(row.get::<String, _>("state").as_str(), "pending" | "active")
    {
        return Err(AppError::Conflict(
            "Studio already used this request for a different change. Reload the page and try again.".into(),
        ));
    }
    tx.commit().await?;
    Ok(Prepared {
        public,
        resolved,
        name,
    })
}

pub(super) async fn activate(
    state: &AppState,
    user: CurrentUser,
    org: Uuid,
    project: Uuid,
    input: Enrollment,
    prepared: Prepared,
) -> AppResult<Json<Value>> {
    let Prepared {
        public,
        resolved,
        name,
    } = prepared;
    let id = input.operation_id;
    // Access calls back into Studio for current authorization. Do not hold
    // the organization's mutation lock while waiting for that read callback.
    state
        .authz
        .check(user.user_id, org, project, "git_merge")
        .await?;
    let mut tx = state.pool.begin().await?;
    let row=sqlx::query("SELECT p.state,r.selected FROM provider_connections p JOIN our_git_repositories r ON r.id=p.id WHERE p.id=$1 FOR UPDATE OF p")
        .bind(id).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    let output = json!({"repositoryId":id,"provider":"our_git","fullName":input.full_name,"defaultBranch":input.base_branch,"selected":row.get::<bool,_>("selected")});
    if row.get::<String, _>("state") == "active" {
        tx.commit().await?;
        return Ok(Json(output));
    }
    if row.get::<String, _>("state") != "pending" {
        return Err(AppError::Conflict(
            "Source connection is no longer pending.".into(),
        ));
    }
    let access = crate::sandbox_access::SandboxAccess::from_env()
        .ok_or_else(|| AppError::Unavailable("Our Git needs sandbox access.".into()))?;
    branch_tip(
        public.get("remote").expect("validated remote"),
        &input.base_branch,
        &input.token,
    )
    .await?;
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        access.connect_provider(
            &name,
            &resolved,
            BTreeMap::from([(
                system_provider_library::our_git_token_alias(&id.simple().to_string()),
                input.token,
            )]),
            BTreeMap::new(),
            None,
            1,
            user.user_id,
            org,
        ),
    )
    .await
    .map_err(|_| {
        AppError::Unavailable(
            "Our Git credential storage timed out; retry this source operation.".into(),
        )
    })?
    .map_err(|error| {
        // This error contains only a local category or gRPC status, never credentials.
        tracing::warn!(%error, repository_id=%id, "Our Git enrollment remains pending");
        AppError::Unavailable(
            "Could not store the Our Git credential. Retry this source operation.".into(),
        )
    })?;
    // Selection is a separate operation: enrollment alone cannot retarget threads.
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, project, "git_merge")
        .await?;
    sqlx::query("UPDATE provider_connections SET state='active',updated_at=now() WHERE id=$1 AND state='pending'").bind(id).execute(&mut *tx).await?;
    Authorization::bump_in_tx(
        &mut tx,
        org,
        user.user_id,
        project,
        "source.enroll",
        json!({"repositoryId":id,"provider":"our_git"}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installation_access_does_not_reach_another_organizations_owner() {
        let (ours, theirs) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let path = |org: Uuid, name: &str| format!("system-{}/{name}", org.simple());
        assert!(!owned_by_another_organization(&path(ours, "app"), ours));
        assert!(owned_by_another_organization(&path(theirs, "app"), ours));
        assert!(owned_by_another_organization(
            &path(theirs, "app")
                .to_uppercase()
                .replace("SYSTEM", "system"),
            ours
        ));
        // The owner alone, as the repository list gives it.
        assert!(owned_by_another_organization(
            &format!("system-{}", theirs.simple()),
            ours
        ));
        // An operator's repositories are not an organization's own.
        for shared in ["team/app", "system-team/app", "system-123/app", "app"] {
            assert!(!owned_by_another_organization(shared, ours), "{shared}");
        }
    }
    fn packet(value: &str) -> String {
        format!("{:04x}{value}", value.len() + 4)
    }
    #[test]
    fn advertisements_require_an_exact_branch_and_complete_packets() {
        let commit = "a".repeat(40);
        let bytes = format!(
            "{}0000{}{}0000",
            packet("# service=git-upload-pack\n"),
            packet(&format!("{commit} HEAD\0multi_ack\n")),
            packet(&format!("{commit} refs/heads/main\n"))
        );
        assert_eq!(
            advertised_tip(bytes.as_bytes(), "main"),
            Some(commit.clone())
        );
        assert_eq!(advertised_tip(bytes.as_bytes(), "other"), None);
        assert_eq!(
            advertised_tip(&bytes.as_bytes()[..bytes.len() - 1], "main"),
            None
        );
        assert_eq!(
            advertised_tip(packet("bad refs/heads/main\n").as_bytes(), "main"),
            None
        );
        assert_eq!(
            advertised_tip(
                format!(
                    "{}{}",
                    packet(&format!("{commit} refs/heads/main\n")),
                    packet(&format!("{commit} refs/heads/main\n"))
                )
                .as_bytes(),
                "main"
            ),
            None
        );
    }
}

#[cfg(test)]
mod base_tests {
    use super::parse_installation_base;

    #[test]
    fn installation_base_keeps_its_path_for_relative_joins() {
        let root = parse_installation_base("http://10.0.0.2:17460/").unwrap();
        assert_eq!(
            root.join("team/app.git").unwrap().as_str(),
            "http://10.0.0.2:17460/team/app.git"
        );
        let prefixed = parse_installation_base("https://source.example.test/git").unwrap();
        assert_eq!(prefixed.as_str(), "https://source.example.test/git/");
        assert_eq!(
            prefixed.join("services/api/owners").unwrap().as_str(),
            "https://source.example.test/git/services/api/owners"
        );
        for bad in [
            "ftp://x/",
            "https://u:p@x/",
            "https://x/?q",
            "https://x/#f",
            "not a url",
        ] {
            assert!(parse_installation_base(bad).is_none(), "{bad}");
        }
    }
}

#[cfg(test)]
mod internal_tests {
    use super::{child_base, parse_installation_base, parse_internal_base, rewrites};
    use std::io::{Read, Write};

    #[test]
    fn the_internal_base_is_the_git_service_on_loopback_or_a_safe_named_origin() {
        assert_eq!(
            child_base("http://127.0.0.1:17460/_auth/me").as_deref(),
            Some("http://127.0.0.1:17460/")
        );
        assert_eq!(child_base("http://10.0.0.2:17460/_auth/me"), None);
        assert_eq!(child_base("https://127.0.0.1:17460/_auth/me"), None);
        for good in [
            "http://127.0.0.1:17460/",
            "http://[::1]:1/",
            "https://git.internal/",
        ] {
            assert!(parse_internal_base(good).is_some(), "{good}");
        }
        for bad in [
            "http://10.0.0.2:17460/",
            "http://127.0.0.1:17460/git",
            "https://u:p@git.internal/",
            "https://git.internal/?q",
        ] {
            assert!(parse_internal_base(bad).is_none(), "{bad}");
        }
    }

    /// The paths Git asks for when `args` run with the rewrite to a loopback listener. Git
    /// gets a 404 for each, so a command never reaches a second request.
    fn requested(public: &str, args: &[&str]) -> Vec<String> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let internal =
            parse_internal_base(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        // Studio's own listener is the same one here, under `/git/` as in Studio.
        let own = internal.join("git/").unwrap();
        let config = rewrites(
            &parse_installation_base(public).unwrap(),
            &internal,
            Some(&own),
        );
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = [0; 4096];
            let read = stream.read(&mut head).unwrap();
            stream
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
            let head = String::from_utf8_lossy(&head[..read]).into_owned();
            let line = head.lines().next().unwrap_or_default();
            let _ = sent.send(vec![line.split(' ').nth(1).unwrap_or_default().to_owned()]);
        });
        let directory = tempfile::tempdir().unwrap();
        let git = || {
            let mut command = std::process::Command::new("git");
            command
                .current_dir(directory.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_TERMINAL_PROMPT", "0");
            command
        };
        assert!(
            git()
                .args(["init", "--bare", "--quiet"])
                .status()
                .unwrap()
                .success()
        );
        let status = git().args(&config).args(args).output().unwrap();
        assert!(!status.status.success());
        received
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("Git never reached the loopback listener: the rewrite did not apply")
    }

    #[test]
    fn studio_http_calls_move_only_this_installations_addresses() {
        let public = parse_installation_base("https://studio.example/git/").unwrap();
        let internal = parse_internal_base("http://127.0.0.1:17460/").unwrap();
        let moved = |url: &str| super::moved(&url::Url::parse(url).unwrap(), &public, &internal);
        assert_eq!(
            moved("https://studio.example/git/team/app.git").as_str(),
            "http://127.0.0.1:17460/team/app.git"
        );
        assert_eq!(
            moved("https://studio.example/git/").as_str(),
            "http://127.0.0.1:17460/"
        );
        assert_eq!(
            moved("https://studio.example/team/app.git").as_str(),
            "http://127.0.0.1:17460/team/app.git"
        );
        for unchanged in [
            "https://github.com/team/app.git",
            "https://studio.example.other/git/a.git",
        ] {
            assert_eq!(moved(unchanged).as_str(), unchanged);
        }
    }

    #[test]
    fn studio_git_reads_reach_the_git_service_and_pushes_studios_own_receive_route() {
        // `.invalid` never resolves: a request that is not rewritten fails without reaching
        // the listener, and the listener's accept then never returns.
        let public = "https://studio.invalid/git/";
        assert_eq!(
            requested(
                public,
                &["ls-remote", "https://studio.invalid/git/team/app.git"]
            ),
            ["/team/app.git/info/refs?service=git-upload-pack"]
        );
        // A binding recorded before Our Git moved under `/git/`.
        assert_eq!(
            requested(
                public,
                &["ls-remote", "https://studio.invalid/team/app.git"]
            ),
            ["/team/app.git/info/refs?service=git-upload-pack"]
        );
        assert_eq!(
            requested(
                public,
                &[
                    "push",
                    "https://studio.invalid/git/team/app.git",
                    ":refs/heads/x"
                ]
            ),
            ["/git/team/app.git/info/refs?service=git-receive-pack"]
        );
    }

    #[test]
    fn the_public_base_as_internal_base_turns_the_route_off() {
        let public = parse_installation_base("https://studio.example/git/").unwrap();
        assert!(rewrites(&public, &public, None).is_empty());
        let url = url::Url::parse("https://studio.example/git/team/app.git").unwrap();
        assert_eq!(super::moved(&url, &public, &public), url);
    }

    #[test]
    fn a_push_goes_to_studios_own_listener_on_loopback() {
        let own = |bind: &str| super::own_git_base_at(bind).map(|url| url.to_string());
        assert_eq!(
            own("0.0.0.0:8080").as_deref(),
            Some("http://127.0.0.1:8080/git/")
        );
        assert_eq!(
            own("127.0.0.1:17310").as_deref(),
            Some("http://127.0.0.1:17310/git/")
        );
        assert_eq!(own("[::]:8080").as_deref(), Some("http://[::1]:8080/git/"));
        assert_eq!(own("10.0.0.2:8080"), None);
    }
}
