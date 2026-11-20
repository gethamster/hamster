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
/// another address instead, as local development does. `None` without either: this
/// installation has no Our Git.
pub(super) fn configured_base() -> Option<String> {
    let set = |name: &str| studio_core::env::var(name).ok().filter(|v| !v.is_empty());
    default_base(
        set("STUDIO_OUR_GIT_URL"),
        set("STUDIO_PUBLIC_ORIGIN"),
        ["STUDIO_OUR_GIT_MERGE_TOKEN", "STUDIO_OUR_GIT_ENROLL_TOKEN"]
            .iter()
            .any(|name| set(name).is_some()),
    )
}

fn default_base(named: Option<String>, origin: Option<String>, credential: bool) -> Option<String> {
    named.or_else(|| {
        origin
            .filter(|_| credential)
            .map(|origin| format!("{}/git/", origin.trim_end_matches('/')))
    })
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
async fn claimable(
    state: &AppState,
    user: CurrentUser,
    org: Uuid,
    project: Uuid,
    full_name: &str,
) -> AppResult<()> {
    let owners: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT COALESCE(r.access_project_id,r.project_id) FROM our_git_repositories r \
         JOIN projects p ON p.id=r.project_id AND p.org_id=$1 WHERE r.full_name=$2",
    )
    .bind(org)
    .bind(full_name)
    .fetch_all(&state.pool)
    .await?;
    for owner in owners.into_iter().filter(|owner| *owner != project) {
        state
            .authz
            .check(user.user_id, org, owner, "git_merge")
            .await?;
    }
    Ok(())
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
    if let Ok(addresses) = studio_core::env::var("STUDIO_OUR_GIT_ALLOWED_IPS") {
        public.insert("allowedIps".into(), addresses);
    }
    Ok(public)
}

/// The branch tip Studio reads with its merge credential.
pub(super) async fn merge_tip(remote: &str, branch: &str) -> AppResult<String> {
    let token = studio_core::env::var("STUDIO_OUR_GIT_MERGE_TOKEN")
        .map_err(|_| AppError::Unavailable("Our Git merge access is not configured.".into()))?;
    branch_tip(remote, branch, &token).await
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
