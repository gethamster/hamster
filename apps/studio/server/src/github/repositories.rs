//! Organization GitHub settings: connected installations, the repositories they
//! grant, and each project's selected repositories.
use super::{
    GitHubApp,
    app::Repository,
    authority,
    cache::{self, InstallationCacheKey, RepoCacheKey},
    tokens,
};
use crate::{
    AppState,
    auth::CurrentUser,
    authz::Authorization,
    error::{AppError, AppResult, BinderWait},
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use futures::future::join_all;
use serde::Deserialize;
use serde_json::{Value, json};
use system_github_authority::wire;
use uuid::Uuid;

#[derive(Default, Deserialize)]
pub(super) struct OverviewQuery {
    #[serde(default)]
    refresh: Option<String>,
}

impl OverviewQuery {
    fn force_refresh(&self) -> bool {
        matches!(self.refresh.as_deref(), Some("1" | "true" | "yes"))
    }
}

pub(crate) async fn installations(
    state: &AppState,
    org: Uuid,
) -> AppResult<Vec<(i64, String, String)>> {
    Ok(sqlx::query_as(
        "SELECT installation_id,account_login,account_type FROM github_installations WHERE org_id=$1 ORDER BY account_login",
    )
    .bind(org)
    .fetch_all(&state.pool)
    .await?)
}

/// Whether `full_name` is `owner/repo` and safe in a URL path: `.` and `..` would name
/// another path.
pub(crate) fn valid_repository_name(full_name: &str) -> bool {
    system_github_authority::valid_full_name(full_name)
        && full_name.split('/').all(|part| !matches!(part, "." | ".."))
}

/// A default branch the database accepts; anything else leaves the stored one.
fn valid_default_branch(branch: Option<&str>) -> Option<&str> {
    branch.filter(|branch| !branch.is_empty() && branch.len() <= 255)
}

/// Store GitHub's current name (and default branch, when known) for a repository it renamed
/// or transferred, in every project that selects it under this installation, and drop what
/// was cached under the old name. GitHub's repository id does not change. Answers the
/// projects that changed; an invalid name changes none.
pub(crate) async fn sync_renamed_repository(
    pool: &sqlx::PgPool,
    installation_id: i64,
    repository_id: i64,
    full_name: &str,
    default_branch: Option<&str>,
) -> AppResult<Vec<Uuid>> {
    if !valid_repository_name(full_name) {
        return Ok(Vec::new());
    }
    let projects: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE project_repositories r
         SET full_name=$3, default_branch=COALESCE($4::text, r.default_branch)
         FROM github_installations i
         JOIN projects p ON p.org_id=i.org_id
         WHERE r.org_id=i.org_id
           AND r.installation_id=i.installation_id
           AND r.project_id=p.id
           AND r.installation_id=$1
           AND r.repository_id=$2
           AND (r.full_name<>$3 OR ($4::text IS NOT NULL AND r.default_branch<>$4::text))
         RETURNING r.project_id",
    )
    .bind(installation_id)
    .bind(repository_id)
    .bind(full_name)
    .bind(valid_default_branch(default_branch))
    .fetch_all(pool)
    .await?;
    renamed(installation_id, &projects);
    Ok(projects)
}

/// Drop what is cached for `projects` whose repositories of `installation` have new names.
pub(super) fn renamed(installation: i64, projects: &[Uuid]) {
    if projects.is_empty() {
        return;
    }
    for project in projects {
        crate::source::changes::cache::invalidate_project(*project);
    }
    cache::invalidate_installation(installation as u64);
    tracing::info!(%installation, projects = projects.len(), "took GitHub's current repository name");
}

/// What `member` reaches in `installation` as GitHub answers now. Selected repositories take
/// the names it gives; a failure to store them waits for the next listing. Only a live answer
/// may do this: a cached one can be older than the stored name.
pub(crate) async fn list_live(
    authority: &authority::Authority,
    pool: &sqlx::PgPool,
    installation: i64,
    member: Uuid,
) -> AppResult<Vec<Repository>> {
    let listed = authority
        .repositories(pool, installation as u64, member)
        .await?;
    if let Err(error) = reconcile(pool, installation, &listed).await {
        tracing::warn!(%installation, %error, "GitHub's current repository names wait for the next listing");
    }
    Ok(listed)
}

async fn reconcile(pool: &sqlx::PgPool, installation: i64, listed: &[Repository]) -> AppResult<()> {
    let stored: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT DISTINCT repository_id,full_name,default_branch FROM project_repositories WHERE installation_id=$1",
    )
    .bind(installation)
    .fetch_all(pool)
    .await?;
    for (id, full_name, default_branch) in stored {
        if let Some(live) = listed.iter().find(|live| live.id as i64 == id)
            && (live.full_name != full_name || live.default_branch != default_branch)
        {
            sync_renamed_repository(
                pool,
                installation,
                id,
                &live.full_name,
                Some(&live.default_branch),
            )
            .await?;
        }
    }
    Ok(())
}

/// Why a selected repository gets no token yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Waiting {
    /// Access mode: no member linked where the key is held reaches the installation.
    InstallationNotConnected,
    /// GitHub no longer has the App installed there.
    InstallationGone,
    /// Its binder's Studio user was deleted; a manager removes it and chooses it again.
    BinderGone,
    /// Its binder never linked GitHub in Studio.
    BinderNotLinked,
    /// Its binder linked in Studio, but not where the key is held.
    BinderMustReconnect,
}

impl Waiting {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::InstallationNotConnected => "installation_not_connected",
            Self::InstallationGone => "installation_gone",
            Self::BinderGone => "binder_gone",
            Self::BinderNotLinked => "binder_not_linked",
            Self::BinderMustReconnect => "binder_must_reconnect",
        }
    }
}

/// A project's selected GitHub repository, and why it waits, if it does.
pub(crate) struct Selected {
    pub project_id: Uuid,
    pub installation_id: i64,
    pub repository_id: i64,
    pub full_name: String,
    pub default_branch: String,
    pub base_branch: String,
    /// Who it is bound to, by name, while that member is in Studio.
    pub binder: Option<String>,
    pub binder_id: Option<Uuid>,
    pub waiting: Option<Waiting>,
}

/// Every selected GitHub repository of a project or organization, and whether
/// the key holder could not answer, which leaves their waiting reasons unknown.
pub(crate) struct SelectedRepositories {
    pub repositories: Vec<Selected>,
    pub unavailable: bool,
}

/// A selected repository's row: its binder, and the binder's name while they are in Studio.
#[derive(sqlx::FromRow)]
struct SelectedRow {
    project_id: Uuid,
    #[sqlx(flatten)]
    binder: authority::BinderRow,
    default_branch: String,
    base_branch: String,
    binder_name: Option<String>,
}

async fn fetch_selected_rows(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Option<Uuid>,
) -> AppResult<Vec<SelectedRow>> {
    Ok(sqlx::query_as(concat!(
        "SELECT p.project_id,",
        authority::binder_columns!(),
        ",p.default_branch,COALESCE(p.base_branch,p.default_branch) AS base_branch,u.name AS binder_name FROM project_repositories p ",
        authority::binder_join!(),
        " LEFT JOIN users u ON u.id=p.added_by WHERE p.org_id=$1 AND ($2::uuid IS NULL OR p.project_id=$2) ORDER BY p.full_name"
    ))
    .bind(org)
    .bind(project)
    .fetch_all(pool)
    .await?)
}

/// Shared outcome of one `app.authority.links()` call so `selected` and `reachable`
/// never perform redundant sandbox-access round trips during one overview read.
enum LinksOutcome {
    Ok(Option<wire::Links>),
    Unavailable,
}

async fn fetch_links(app: &GitHubApp) -> LinksOutcome {
    match app.authority.links().await {
        Ok(links) => LinksOutcome::Ok(links),
        Err(error) => {
            tracing::warn!(%error, "sandbox access GitHub links unavailable");
            LinksOutcome::Unavailable
        }
    }
}

async fn resolve_selected(
    app: Option<&GitHubApp>,
    rows: Vec<SelectedRow>,
    shared_links: Option<&LinksOutcome>,
    force_refresh: bool,
) -> SelectedRepositories {
    let mut unavailable = false;
    // In access mode sandbox access must also have seen the binder link and a
    // member reach the installation.
    // Only selected repositories need them: none selected is no outage.
    let owned_links;
    let links: Option<&wire::Links> = match app {
        Some(app) if !rows.is_empty() => {
            let outcome = match shared_links {
                Some(outcome) => outcome,
                None => {
                    owned_links = fetch_links(app).await;
                    &owned_links
                }
            };
            match outcome {
                LinksOutcome::Ok(links) => links.as_ref(),
                LinksOutcome::Unavailable => {
                    unavailable = true;
                    None
                }
            }
        }
        _ => None,
    };
    let mut gone = Vec::new();
    if let Some(app) = app {
        let mut installations: Vec<i64> =
            rows.iter().map(|row| row.binder.installation_id).collect();
        installations.sort_unstable();
        installations.dedup();
        let (app_api, app_slug) = app.cache_scope();
        let checks = installations
            .into_iter()
            .filter(|installation| {
                !links.is_some_and(|links| !links.installations.contains(&(*installation as u64)))
            })
            .map(|installation| {
                let key = InstallationCacheKey {
                    app_api: app_api.clone(),
                    app_slug: app_slug.clone(),
                    installation: installation as u64,
                };
                let authority = app.authority.clone();
                async move {
                    let result = cache::installation_exists(key, force_refresh, move || {
                        let authority = authority.clone();
                        async move {
                            authority
                                .installation(installation as u64)
                                .await
                                .map(|_| ())
                        }
                    })
                    .await;
                    (installation, result)
                }
            });
        for (installation, result) in join_all(checks).await {
            match result {
                Ok(()) => {}
                Err(AppError::NotFound) => gone.push(installation),
                Err(error) => {
                    tracing::warn!(%installation, %error, "GitHub installation unavailable");
                    unavailable = true;
                }
            }
        }
    }
    let repositories = rows
        .into_iter()
        .map(|row| {
            let installation = row.binder.installation_id;
            let added_by = row.binder.added_by;
            // The first reason shown is the step that fixes it: a binder who
            // reconnects also connects the installations they reach, so the
            // installation is named not connected only when its binder is fine.
            let waiting = if gone.contains(&installation) {
                Some(Waiting::InstallationGone)
            } else if let Some(wait) = row.binder.wait() {
                Some(match wait {
                    BinderWait::Gone => Waiting::BinderGone,
                    BinderWait::MustLink => Waiting::BinderNotLinked,
                })
            } else if links
                .is_some_and(|links| !added_by.is_some_and(|member| links.linked(member)))
            {
                Some(Waiting::BinderMustReconnect)
            } else if links
                .is_some_and(|links| !links.installations.contains(&(installation as u64)))
            {
                Some(Waiting::InstallationNotConnected)
            } else {
                None
            };
            Selected {
                project_id: row.project_id,
                installation_id: installation,
                repository_id: row.binder.repository_id,
                full_name: row.binder.full_name,
                default_branch: row.default_branch,
                base_branch: row.base_branch,
                binder: row.binder_name,
                binder_id: added_by,
                waiting,
            }
        })
        .collect();
    SelectedRepositories {
        repositories,
        unavailable,
    }
}

/// Every selected GitHub repository of `org`, or of one project, with why it
/// waits: from its binder, and from the installation as the key holder answers
/// now. Never from who asks, whose reach says only what they may choose.
pub(crate) async fn selected(
    pool: &sqlx::PgPool,
    app: Option<&GitHubApp>,
    org: Uuid,
    project: Option<Uuid>,
) -> AppResult<SelectedRepositories> {
    let rows = fetch_selected_rows(pool, org, project).await?;
    Ok(resolve_selected(app, rows, None, false).await)
}

/// What a member reaches across the organization's connected installations.
#[derive(Default)]
pub(crate) struct Reachable {
    /// Each repository with its installation and that installation's account login.
    pub all: Vec<(i64, String, Repository)>,
    /// Connected accounts that GitHub or the key holder didn't answer for.
    pub unreachable: Vec<UnreachableAccount>,
    /// The member has no recorded GitHub authorization for listing repositories.
    pub must_link: bool,
    pub member_authorized: Option<bool>,
}

impl Reachable {
    pub(crate) fn repositories_unavailable(&self) -> bool {
        self.unreachable.iter().any(UnreachableAccount::unanswered)
    }
}

pub(crate) struct UnreachableAccount {
    pub installation_id: i64,
    pub account: String,
    pub reason: &'static str,
    pub retryable: bool,
}

impl UnreachableAccount {
    /// GitHub or the key holder left this account unanswered, rather than answering that its
    /// installation is not connected.
    pub(crate) fn unanswered(&self) -> bool {
        self.reason != "installation_not_connected"
    }
}

/// What a member's own GitHub account holds on a repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Reach {
    None,
    Read,
    Write,
}

/// Map a single-binder `Decided` response to `Reach`.
///
/// Uses the additive `levels` field when present (interface level 2), and falls back
/// to `outcomes` when talking to an older `sandbox-access` that omits `levels`.
pub(crate) fn reach_from_decided(decided: &system_github_authority::wire::Decided) -> Reach {
    let Some(outcome) = decided.outcomes.first() else {
        return Reach::None;
    };
    match outcome {
        system_github_authority::Outcome::Write => Reach::Write,
        system_github_authority::Outcome::Denied => {
            match decided.levels.first().and_then(Option::as_deref) {
                Some("read") => Reach::Read,
                _ => Reach::None,
            }
        }
        system_github_authority::Outcome::NotCovered
        | system_github_authority::Outcome::NotLinked => Reach::None,
    }
}

/// What `member`'s own linked GitHub account holds on this repository now, as GitHub answers
/// the key holder for that account's id. Never the recorded snapshot, never the binder's standing.
#[cfg(test)]
pub(crate) async fn member_reach(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    member: Uuid,
    repository: &authority::BinderRow,
) -> AppResult<Reach> {
    let Some((github_user_id, login)) = crate::github::linked_account(pool, member).await? else {
        return Ok(Reach::None);
    };
    member_reach_for_account(app, member, github_user_id, login, repository).await
}

/// Live reach check when the caller's linked GitHub account has already been read.
pub(crate) async fn member_reach_for_account(
    app: &GitHubApp,
    member: Uuid,
    github_user_id: i64,
    login: String,
    repository: &authority::BinderRow,
) -> AppResult<Reach> {
    let (Ok(installation), Ok(repository_id), Ok(github_user_id)) = (
        u64::try_from(repository.installation_id),
        u64::try_from(repository.repository_id),
        u64::try_from(github_user_id),
    ) else {
        return Ok(Reach::None);
    };
    let grant = authority::Grant {
        installation,
        binders: vec![authority::Binding {
            repository_id,
            member,
            account: super::app::GitHubAccount {
                github_user_id,
                login,
            },
        }],
    };
    let decided = app.authority.check_decided(&grant).await?;
    Ok(reach_from_decided(&decided))
}

async fn member_has_reach(pool: &sqlx::PgPool, member: Uuid) -> AppResult<Option<bool>> {
    Ok(
        sqlx::query_scalar("SELECT reach IS NOT NULL FROM member_github_accounts WHERE user_id=$1")
            .bind(member)
            .fetch_optional(pool)
            .await?,
    )
}

fn member_authorized_from_links(
    has_reach: Option<bool>,
    app: Option<&GitHubApp>,
    links: Option<&LinksOutcome>,
    member: Uuid,
) -> Option<bool> {
    if has_reach != Some(true) {
        return Some(false);
    }
    match (app, links) {
        (Some(_), Some(LinksOutcome::Ok(Some(links)))) => Some(links.linked(member)),
        (Some(_), Some(LinksOutcome::Ok(None))) => Some(true),
        (Some(_), Some(LinksOutcome::Unavailable)) | (Some(_), None) | (None, _) => None,
    }
}

/// Local consent and the key holder's record are separate. An unanswered holder is unknown,
/// not evidence that the member needs to authorize again.
pub(crate) async fn member_authorized(
    pool: &sqlx::PgPool,
    app: Option<&GitHubApp>,
    member: Uuid,
) -> AppResult<Option<bool>> {
    let reached = member_has_reach(pool, member).await?;
    if reached != Some(true) {
        return Ok(Some(false));
    }
    match app {
        Some(app) => {
            let outcome = fetch_links(app).await;
            Ok(member_authorized_from_links(
                reached,
                Some(app),
                Some(&outcome),
                member,
            ))
        }
        None => Ok(None),
    }
}

async fn resolve_reachable(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    org: Uuid,
    member: Uuid,
    installations: &[(i64, String)],
    has_reach: Option<bool>,
    shared_links: Option<&LinksOutcome>,
    force_refresh: bool,
) -> Reachable {
    let owned_links;
    let member_authorized = if has_reach != Some(true) {
        Some(false)
    } else {
        let outcome = match shared_links {
            Some(outcome) => outcome,
            None => {
                owned_links = fetch_links(app).await;
                &owned_links
            }
        };
        member_authorized_from_links(has_reach, Some(app), Some(outcome), member)
    };
    let mut reached = Reachable {
        must_link: member_authorized == Some(false),
        member_authorized,
        ..Reachable::default()
    };
    let (app_api, app_slug) = app.cache_scope();
    let lookups = installations.iter().map(|(installation, account)| {
        let installation = *installation;
        let account = account.clone();
        let key = RepoCacheKey {
            app_api: app_api.clone(),
            app_slug: app_slug.clone(),
            org,
            installation: installation as u64,
            member,
        };
        let authority = app.authority.clone();
        let pool = pool.clone();
        async move {
            let result = cache::repositories(key, force_refresh, move || {
                let authority = authority.clone();
                let pool = pool.clone();
                async move { list_live(&authority, &pool, installation, member).await }
            })
            .await;
            (installation, account, result)
        }
    });
    for (installation, account, result) in join_all(lookups).await {
        match result {
            Ok(repositories) => reached.all.extend(
                repositories
                    .iter()
                    .cloned()
                    .map(|repository| (installation, account.clone(), repository)),
            ),
            Err(AppError::MustLinkGitHub) => {
                reached.must_link = true;
                reached.member_authorized = Some(false);
            }
            Err(error) => {
                tracing::warn!(%installation, %error, "GitHub installation repositories unavailable");
                let (reason, retryable) = match error {
                    AppError::NotFound => ("installation_not_connected", false),
                    AppError::Unavailable(_) => ("github_unavailable", true),
                    AppError::Forbidden => ("github_access_refused", false),
                    AppError::NotConfigured(_) => ("app_not_configured", false),
                    AppError::Internal(_) => ("sandbox_contract_mismatch", false),
                    _ => ("lookup_failed", false),
                };
                reached.unreachable.push(UnreachableAccount {
                    installation_id: installation,
                    account,
                    reason,
                    retryable,
                });
            }
        }
    }
    reached
}

/// Every repository `member` reaches in `org`'s connected installations. One
/// failing account does not hide the others. An installation that is no longer
/// connected has its own recovery, not an apparently complete empty listing.
pub(crate) async fn reachable(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    org: Uuid,
    member: Uuid,
) -> AppResult<Reachable> {
    let (installations, has_reach) = tokio::try_join!(
        async {
            Ok::<Vec<(i64, String)>, AppError>(
                sqlx::query_as(
                    "SELECT installation_id,account_login FROM github_installations WHERE org_id=$1 ORDER BY account_login",
                )
                .bind(org)
                .fetch_all(pool)
                .await?,
            )
        },
        member_has_reach(pool, member),
    )?;
    Ok(resolve_reachable(
        pool,
        app,
        org,
        member,
        &installations,
        has_reach,
        None,
        false,
    )
    .await)
}

pub(super) async fn overview(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
    Query(query): Query<OverviewQuery>,
) -> AppResult<Json<Value>> {
    let configured = GitHubApp::current().await;
    let unusable = super::app::unusable(&configured);
    overview_scoped(
        &state,
        &user,
        org,
        None,
        configured.as_deref().ok(),
        unusable,
        query.force_refresh(),
    )
    .await
}

/// `GET .../projects/{project}/github`: what a member who manages this project's
/// repositories may choose from, and only this project's selection.
pub(super) async fn project_overview(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Query(query): Query<OverviewQuery>,
) -> AppResult<Json<Value>> {
    let configured = GitHubApp::current().await;
    let unusable = super::app::unusable(&configured);
    overview_scoped(
        &state,
        &user,
        org,
        Some(project),
        configured.as_deref().ok(),
        unusable,
        query.force_refresh(),
    )
    .await
}

#[cfg(test)]
pub(crate) async fn overview_with(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    app: Option<&GitHubApp>,
    unusable: Option<String>,
) -> AppResult<Json<Value>> {
    overview_scoped(state, user, org, None, app, unusable, false).await
}

/// The organization overview (`manage_org`), or with `project` that project's
/// (`git_merge` on it), which leaves out other projects.
async fn overview_scoped(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    project: Option<Uuid>,
    app: Option<&GitHubApp>,
    unusable: Option<String>,
    force_refresh: bool,
) -> AppResult<Json<Value>> {
    let (admin, allowed) = match project {
        None => {
            let admin = state
                .authz
                .permissions(user.user_id, org, org, &["manage_org"])
                .await?
                .allows("manage_org");
            (admin, admin)
        }
        Some(project) => {
            let (admin_perms, project_perms) = tokio::try_join!(
                state
                    .authz
                    .permissions(user.user_id, org, org, &["manage_org"]),
                state
                    .authz
                    .permissions(user.user_id, org, project, &["git_merge"]),
            )?;
            (
                admin_perms.allows("manage_org"),
                project_perms.allows("git_merge"),
            )
        }
    };
    if !allowed {
        return Err(AppError::Forbidden);
    }
    // A forced read syncs what the member reaches first. Once synced, only listings whose
    // reach changed are read again (the sync drops those); without a sync every one is.
    let mut force_listings = force_refresh;
    if force_refresh
        && let Some(app) = app
        && member_has_reach(&state.pool, user.user_id).await? == Some(true)
    {
        match super::flows::sync_member_installations(state, app, org, user.user_id, admin).await {
            Ok(synced) => force_listings = !synced,
            Err(error) => {
                tracing::warn!(%org, user = %user.user_id, %error, "GitHub installation sync on refresh failed");
            }
        }
    }
    let (connected, selected_rows, has_reach) = tokio::try_join!(
        installations(state, org),
        fetch_selected_rows(&state.pool, org, project),
        member_has_reach(&state.pool, user.user_id),
    )?;
    let shared_links = match app {
        Some(app) if !selected_rows.is_empty() || has_reach == Some(true) => {
            Some(fetch_links(app).await)
        }
        _ => None,
    };
    let connected_accounts: Vec<(i64, String)> = connected
        .iter()
        .map(|(id, login, _)| (*id, login.clone()))
        .collect();
    let (selected_result, reached, progress, projects, waiting_authorizations) = tokio::join!(
        resolve_selected(app, selected_rows, shared_links.as_ref(), force_refresh),
        async {
            match app {
                Some(app) => {
                    resolve_reachable(
                        &state.pool,
                        app,
                        org,
                        user.user_id,
                        &connected_accounts,
                        has_reach,
                        shared_links.as_ref(),
                        force_listings,
                    )
                    .await
                }
                None => Reachable::default(),
            }
        },
        async {
            let mut progress = json!({});
            // An admin's steps offer the install while only a personal code waits, as `read source` does.
            if admin {
                crate::source::readiness::with_install_progress(
                    &state.pool,
                    org,
                    user.user_id,
                    &mut progress,
                )
                .await?;
            } else {
                crate::source::readiness::with_device_progress(
                    &state.pool,
                    org,
                    user.user_id,
                    &mut progress,
                )
                .await?;
            }
            Ok::<Value, AppError>(progress)
        },
        async {
            Ok::<Vec<(Uuid, String)>, AppError>(
                sqlx::query_as(
                    "SELECT id,name FROM projects WHERE org_id=$1 AND ($2::uuid IS NULL OR id=$2) ORDER BY name",
                )
                .bind(org)
                .bind(project)
                .fetch_all(&state.pool)
                .await?,
            )
        },
        crate::source::readiness::github_waiting_authorizations(&state.pool, user.user_id, true),
    );
    let progress = progress?;
    let projects = projects?;
    let waiting_authorizations = waiting_authorizations?;
    let SelectedRepositories {
        repositories: mut selected,
        mut unavailable,
    } = selected_result;
    // The selection was read before GitHub listed: show the names that listing just stored.
    let outdated = |row: &Selected| {
        reached.all.iter().any(|(installation, _, live)| {
            *installation == row.installation_id
                && live.id as i64 == row.repository_id
                && (live.full_name != row.full_name || live.default_branch != row.default_branch)
        })
    };
    if selected.iter().any(outdated) {
        for stored in fetch_selected_rows(&state.pool, org, project).await? {
            if let Some(row) = selected.iter_mut().find(|row| {
                row.project_id == stored.project_id
                    && row.repository_id == stored.binder.repository_id
            }) {
                row.full_name = stored.binder.full_name;
                row.default_branch = stored.default_branch;
                row.base_branch = stored.base_branch;
            }
        }
    }
    unavailable |= reached.repositories_unavailable();
    let repositories: Vec<Value> = reached
        .all
        .iter()
        .map(|(installation, _, r)| {
            json!({"installationId": installation, "id": r.id, "fullName": r.full_name, "defaultBranch": r.default_branch, "private": r.private})
        })
        .collect();
    let link_to_list = reached.must_link;
    let selected: Vec<Value> = selected
        .iter()
        .map(|row| {
            let pending = row.waiting.map(|why| {
                crate::source::readiness::github_repository_recovery(
                    why,
                    row.binder_id,
                    row.binder.as_deref(),
                    user.user_id,
                    &progress,
                    admin,
                )
            });
            json!({
                "projectId": row.project_id,
                "installationId": row.installation_id,
                "waiting": row.waiting.map(Waiting::code),
                "nextStep": pending.as_ref().map(|pending| &pending.step),
                "nextStepAdvice": pending.as_ref().map(|pending| &pending.advice),
                "id": row.repository_id,
                "fullName": row.full_name,
                "defaultBranch": row.default_branch,
                "baseBranch": row.base_branch,
                "binder": row.binder,
            })
        })
        .collect();
    Ok(Json(json!({
        "configured": app.is_some() && unusable.is_none(),
        "unusable": unusable,
        "projects": projects.iter().map(|(id, name)| json!({"id": id, "name": name})).collect::<Vec<_>>(),
        "appSlug": app.as_ref().map(|app| app.slug.clone()),
        "installUrl": app.as_ref().map(|app| app.install_url()),
        "installations": connected.iter().map(|(id, login, kind)| json!({"id": id, "account": login, "accountType": kind, "newRepositoryUrl": app.map(|app| app.new_repository_url(login))})).collect::<Vec<_>>(),
        "repositories": repositories,
        "repositoriesUnavailable": unavailable,
        "linkToListRepositories": link_to_list,
        "githubWaitingAuthorizations": waiting_authorizations,
        "projectRepositories": selected,
    })))
}

pub(super) async fn disconnect(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, installation)): Path<(Uuid, i64)>,
) -> AppResult<StatusCode> {
    let mut tx = state.pool.begin().await?;
    state
        .authz
        .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
        .await?;
    disconnect_in(&state, tx, user.user_id, org, installation).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Disconnect `installation` from `org` in `tx`, which this commits, on behalf
/// of `actor`, whose authority the caller checked.
pub(super) async fn disconnect_in(
    state: &AppState,
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    actor: Uuid,
    org: Uuid,
    installation: i64,
) -> AppResult<()> {
    let projects: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT project_id FROM project_repositories WHERE org_id=$1 AND installation_id=$2",
    )
    .bind(org)
    .bind(installation)
    .fetch_all(&mut *tx)
    .await?;
    let removed =
        sqlx::query("DELETE FROM github_installations WHERE org_id=$1 AND installation_id=$2")
            .bind(org)
            .bind(installation)
            .execute(&mut *tx)
            .await?;
    if removed.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    let connected: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM github_installations WHERE installation_id=$1)",
    )
    .bind(installation)
    .fetch_one(&mut *tx)
    .await?;
    if !connected {
        // As sandbox access does: no member's reach stands on it until they link again.
        sqlx::query("UPDATE member_github_accounts SET reach=reach-$1 WHERE reach ? $1")
            .bind(installation.to_string())
            .execute(&mut *tx)
            .await?;
    }
    Authorization::bump_in_tx(
        &mut tx,
        org,
        actor,
        org,
        "github.installation.disconnect",
        json!({"installationId": installation}),
    )
    .await?;
    tx.commit().await?;
    cache::invalidate_installation(installation as u64);
    if !connected {
        let disconnected = match GitHubApp::configured().await {
            Ok(app) => app.authority.disconnect(installation as u64).await,
            Err(AppError::NotConfigured(_)) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = disconnected {
            tracing::warn!(%installation, %error, "sandbox access still has a disconnected installation connected");
        }
        cache::invalidate_installation(installation as u64);
    }
    for project in projects {
        if let Err(error) = tokens::rotate_project(state, org, project).await {
            tracing::warn!(%project, %error, "removing a project's GitHub token is pending");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_disconnecting_the_last_organization_drops_the_installation_from_reach()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("github_disconnect_reach", |pool| async move {
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let manager: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let other = Uuid::new_v4();
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Other','other-org')")
                .bind(other)
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,1,'writer','{\"1\":[2],\"2\":[5]}')")
                .bind(manager)
                .execute(&pool)
                .await?;
            let connect = |org: Uuid, installation: i64| {
                let pool = pool.clone();
                async move {
                    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,$2,'acme','Organization')")
                        .bind(org)
                        .bind(installation)
                        .execute(&pool)
                        .await
                }
            };
            for (org, installation) in [(org, 1), (org, 2), (other, 1)] {
                connect(org, installation).await?;
            }
            let reach = || async {
                sqlx::query_scalar::<_, Value>(
                    "SELECT reach FROM member_github_accounts WHERE user_id=$1",
                )
                .bind(manager)
                .fetch_one(&pool)
                .await
            };
            let user = CurrentUser {
                user_id: manager,
                session_id: Uuid::new_v4(),
            };
            disconnect(State(state.clone()), user, Path((org, 1))).await?;
            // Another organization still connects 1.
            assert_eq!(reach().await?, json!({"1": [2], "2": [5]}));
            connect(org, 1).await?;
            sqlx::query("DELETE FROM github_installations WHERE org_id=$1")
                .bind(other)
                .execute(&pool)
                .await?;
            disconnect(State(state.clone()), user, Path((org, 1))).await?;
            assert_eq!(reach().await?, json!({"2": [5]}));
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_member_reach_checks_live_github_and_ignores_snapshot() -> anyhow::Result<()> {
        studio_db::test_util::isolated("github_member_reach", |pool| async move {
            let (github, api) = system_github_authority::fake::GitHub::serve().await?;
            let app = GitHubApp::fixture(&api);
            let repo = authority::BinderRow {
                installation_id: 7,
                repository_id: 2,
                full_name: "acme/two".into(),
                added_by: None,
                github_user_id: None,
                login: None,
            };
            let insert_member = |pool: sqlx::PgPool, gid: i64, login: &'static str, snapshot: Value| async move {
                let id = Uuid::new_v4();
                sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                    .bind(id)
                    .bind(login)
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,$3,$4)")
                    .bind(id)
                    .bind(gid)
                    .bind(login)
                    .bind(snapshot)
                    .execute(&pool)
                    .await?;
                anyhow::Ok(id)
            };
            let writer = insert_member(
                pool.clone(),
                system_github_authority::fake::user_id("writer") as i64,
                "writer",
                json!({}),
            )
            .await?;
            let admin = insert_member(
                pool.clone(),
                system_github_authority::fake::user_id("admin") as i64,
                "admin",
                json!({}),
            )
            .await?;
            let reader = insert_member(
                pool.clone(),
                system_github_authority::fake::user_id("reader") as i64,
                "reader",
                json!({"7":[2]}),
            )
            .await?;
            let revoked = insert_member(
                pool.clone(),
                system_github_authority::fake::user_id("stranger") as i64,
                "stranger",
                json!({"7":[2]}),
            )
            .await?;
            let broken = insert_member(
                pool.clone(),
                system_github_authority::fake::user_id("flaky") as i64,
                "flaky",
                json!({}),
            )
            .await?;
            let unlinked = Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'unlinked')")
                .bind(unlinked)
                .execute(&pool)
                .await?;

            github.answer("writer", "write");
            github.answer("admin", "admin");
            github.answer("reader", "read");
            github.answer("stranger", "none");
            github.answer("flaky", "500");

            assert_eq!(member_reach(&pool, &app, writer, &repo).await?, Reach::Write);
            assert_eq!(member_reach(&pool, &app, admin, &repo).await?, Reach::Write);
            assert_eq!(member_reach(&pool, &app, reader, &repo).await?, Reach::Read);
            assert_eq!(
                member_reach(&pool, &app, revoked, &repo).await?,
                Reach::None,
                "recorded snapshot must never grant reach when live GitHub answers none"
            );
            assert_eq!(
                member_reach(&pool, &app, unlinked, &repo).await?,
                Reach::None
            );
            assert!(
                member_reach(&pool, &app, broken, &repo).await.is_err(),
                "upstream failure must fail closed"
            );
            Ok(())
        })
        .await
    }

    #[tokio::test]
    #[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
    async fn postgres_the_overview_and_a_save_take_the_names_github_lists() -> anyhow::Result<()> {
        studio_db::test_util::isolated("github_overview_renamed", |pool| async move {
            let (github, api) = system_github_authority::fake::GitHub::serve().await?;
            let app = GitHubApp::fixture(&api);
            let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
            let member: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
            let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
            let project = Uuid::new_v4();
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Names','names')")
                .bind(project).bind(org).execute(&pool).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project).bind(org).bind(member).execute(&pool).await?;
            sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,'writer','{\"7\":[2,3]}')")
                .bind(member).bind(system_github_authority::fake::USER_ID as i64).execute(&pool).await?;
            sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,7,'acme','Organization')")
                .bind(org).execute(&pool).await?;
            // GitHub has 2 as `acme/two` on `main`.
            sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,7,2,'old-owner/old-two','master',$3)")
                .bind(project).bind(org).bind(member).execute(&pool).await?;
            let stored = || async {
                sqlx::query_as::<_, (String, String)>("SELECT full_name,default_branch FROM project_repositories WHERE project_id=$1 AND repository_id=2")
                    .bind(project).fetch_one(&pool).await
            };
            let stale = || async {
                sqlx::query("UPDATE project_repositories SET full_name='old-owner/old-two',default_branch='master' WHERE repository_id=2")
                    .execute(&pool).await
            };
            let current = ("acme/two".to_owned(), "main".to_owned());
            let user = CurrentUser { user_id: member, session_id: Uuid::new_v4() };

            let overview = overview_with(&state, &user, org, Some(&app), None).await?.0;
            let row = &overview["projectRepositories"][0];
            assert_eq!(row["fullName"], "acme/two", "{overview}");
            assert_eq!(row["defaultBranch"], "main", "{overview}");
            assert_eq!(row["baseBranch"], "main", "{overview}");
            assert_eq!(stored().await?, current);

            // A name stored since a listing was cached stays: the cached one may be older.
            let _ = overview_with(&state, &user, org, Some(&app), None).await?;
            sqlx::query("UPDATE project_repositories SET full_name='acme/newer' WHERE repository_id=2")
                .execute(&pool).await?;
            let listings = github.calls("GET", "installation/repositories").len();
            let overview = overview_with(&state, &user, org, Some(&app), None).await?.0;
            assert_eq!(github.calls("GET", "installation/repositories").len(), listings, "cached");
            assert_eq!(overview["projectRepositories"][0]["fullName"], "acme/newer", "{overview}");

            // Saving a new choice beside the stale one brings that one's name up to date too.
            stale().await?;
            let pick = |repository_id| crate::source::github::Selected {
                installation_id: 7,
                repository_id,
                base_branch: None,
            };
            let saved = crate::source::github::save_with(
                &state, &app, member, org, project, vec![pick(2), pick(3)],
            )
            .await?;
            assert_eq!(saved["repositories"], json!(["acme/two", "acme/three"]));
            assert_eq!(stored().await?, current);
            Ok(())
        })
        .await
    }

    #[test]
    fn reach_from_decided_maps_levels_and_falls_back_for_legacy_wire() {
        use system_github_authority::{Outcome, wire::Decided};

        let decided = |outcome, level: Option<&str>| Decided {
            outcomes: vec![outcome],
            token: None,
            levels: vec![level.map(ToOwned::to_owned)],
        };
        assert_eq!(
            reach_from_decided(&decided(Outcome::Write, Some("admin"))),
            Reach::Write
        );
        assert_eq!(
            reach_from_decided(&decided(Outcome::Write, Some("write"))),
            Reach::Write
        );
        assert_eq!(
            reach_from_decided(&decided(Outcome::Denied, Some("read"))),
            Reach::Read
        );
        assert_eq!(
            reach_from_decided(&decided(Outcome::Denied, Some("none"))),
            Reach::None
        );
        assert_eq!(
            reach_from_decided(&decided(Outcome::Denied, None)),
            Reach::None
        );
        assert_eq!(
            reach_from_decided(&decided(Outcome::NotLinked, None)),
            Reach::None
        );
        assert_eq!(
            reach_from_decided(&decided(Outcome::NotCovered, None)),
            Reach::None
        );
        // Defensive: a Denied outcome must never escalate to Write even if a bogus level arrived.
        assert_eq!(
            reach_from_decided(&decided(Outcome::Denied, Some("write"))),
            Reach::None
        );

        // Legacy level-1 response (empty `levels`): falls back to Write vs None.
        let legacy = |outcome| Decided {
            outcomes: vec![outcome],
            token: None,
            levels: Vec::new(),
        };
        assert_eq!(reach_from_decided(&legacy(Outcome::Write)), Reach::Write);
        assert_eq!(reach_from_decided(&legacy(Outcome::Denied)), Reach::None);
        assert_eq!(reach_from_decided(&legacy(Outcome::NotLinked)), Reach::None);
        assert_eq!(
            reach_from_decided(&legacy(Outcome::NotCovered)),
            Reach::None
        );
    }
}
