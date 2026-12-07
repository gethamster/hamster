//! Organization GitHub settings: connected installations, the repositories they
//! grant, and each project's selected repositories.
use super::{GitHubApp, app::Repository, authority, tokens};
use crate::{
    AppState,
    auth::CurrentUser,
    authz::Authorization,
    error::{AppError, AppResult, BinderWait},
};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde_json::{Value, json};
use uuid::Uuid;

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

/// Every selected GitHub repository of `org`, or of one project, with why it
/// waits: from its binder, and from the installation as the key holder answers
/// now. Never from who asks, whose reach says only what they may choose.
pub(crate) async fn selected(
    pool: &sqlx::PgPool,
    app: Option<&GitHubApp>,
    org: Uuid,
    project: Option<Uuid>,
) -> AppResult<SelectedRepositories> {
    let rows: Vec<SelectedRow> = sqlx::query_as(concat!(
        "SELECT p.project_id,",
        authority::binder_columns!(),
        ",p.default_branch,COALESCE(p.base_branch,p.default_branch) AS base_branch,u.name AS binder_name FROM project_repositories p ",
        authority::binder_join!(),
        " LEFT JOIN users u ON u.id=p.added_by WHERE p.org_id=$1 AND ($2::uuid IS NULL OR p.project_id=$2) ORDER BY p.full_name"
    ))
    .bind(org)
    .bind(project)
    .fetch_all(pool)
    .await?;
    let mut unavailable = false;
    // In access mode sandbox access must also have seen the binder link and a
    // member reach the installation.
    // Only selected repositories need them: none selected is no outage.
    let links = match app {
        Some(app) if !rows.is_empty() => app.authority.links().await.unwrap_or_else(|error| {
            tracing::warn!(%error, "sandbox access GitHub links unavailable");
            unavailable = true;
            None
        }),
        _ => None,
    };
    let mut gone = Vec::new();
    if let Some(app) = app {
        let mut installations: Vec<i64> =
            rows.iter().map(|row| row.binder.installation_id).collect();
        installations.sort_unstable();
        installations.dedup();
        for installation in installations {
            if links
                .as_ref()
                .is_some_and(|links| !links.installations.contains(&(installation as u64)))
            {
                continue;
            }
            match app.authority.installation(installation as u64).await {
                Ok(_) => {}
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
                .as_ref()
                .is_some_and(|links| !added_by.is_some_and(|member| links.linked(member)))
            {
                Some(Waiting::BinderMustReconnect)
            } else if links
                .as_ref()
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
    Ok(SelectedRepositories {
        repositories,
        unavailable,
    })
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
    #[allow(dead_code)]
    // Returned once sandbox-access-github carries the collaborator level (§4.5).
    Read,
    Write,
}

/// What `member`'s own linked GitHub account holds on this repository now, as GitHub answers
/// the key holder for that account's id. Never the recorded snapshot, never the binder's standing.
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
    // ponytail: the wire answers push or not; `Read` arrives with the level field of §4.5.
    Ok(match app.authority.check(&grant).await?.as_slice() {
        [system_github_authority::Outcome::Write] => Reach::Write,
        _ => Reach::None,
    })
}

/// Local consent and the key holder's record are separate. An unanswered holder is unknown,
/// not evidence that the member needs to authorize again.
pub(crate) async fn member_authorized(
    pool: &sqlx::PgPool,
    app: Option<&GitHubApp>,
    member: Uuid,
) -> AppResult<Option<bool>> {
    let reached: Option<bool> =
        sqlx::query_scalar("SELECT reach IS NOT NULL FROM member_github_accounts WHERE user_id=$1")
            .bind(member)
            .fetch_optional(pool)
            .await?;
    if reached != Some(true) {
        return Ok(Some(false));
    }
    match app {
        Some(app) => match app.authority.links().await {
            Ok(Some(links)) => Ok(Some(links.linked(member))),
            Ok(None) => Ok(Some(true)),
            Err(error) => {
                tracing::warn!(%error, "GitHub member authorization unavailable");
                Ok(None)
            }
        },
        None => Ok(None),
    }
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
    let installations: Vec<(i64, String)> = sqlx::query_as(
        "SELECT installation_id,account_login FROM github_installations WHERE org_id=$1 ORDER BY account_login",
    )
    .bind(org)
    .fetch_all(pool)
    .await?;
    let member_authorized = member_authorized(pool, Some(app), member).await?;
    let mut reached = Reachable {
        must_link: member_authorized == Some(false),
        member_authorized,
        ..Reachable::default()
    };
    for (installation, account) in installations {
        match app
            .authority
            .repositories(pool, installation as u64, member)
            .await
        {
            Ok(repositories) => reached.all.extend(
                repositories
                    .into_iter()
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
    Ok(reached)
}

pub(super) async fn overview(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Json<Value>> {
    let configured = GitHubApp::current().await;
    let unusable = super::app::unusable(&configured);
    overview_with(&state, &user, org, configured.as_deref().ok(), unusable).await
}

/// `GET .../projects/{project}/github`: what a member who manages this project's
/// repositories may choose from, and only this project's selection.
pub(super) async fn project_overview(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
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
    )
    .await
}

pub(crate) async fn overview_with(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    app: Option<&GitHubApp>,
    unusable: Option<String>,
) -> AppResult<Json<Value>> {
    overview_scoped(state, user, org, None, app, unusable).await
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
) -> AppResult<Json<Value>> {
    let admin = state
        .authz
        .permissions(user.user_id, org, org, &["manage_org"])
        .await?
        .allows("manage_org");
    let allowed = match project {
        None => admin,
        Some(project) => state
            .authz
            .permissions(user.user_id, org, project, &["git_merge"])
            .await?
            .allows("git_merge"),
    };
    if !allowed {
        return Err(AppError::Forbidden);
    }
    let connected = installations(state, org).await?;
    let SelectedRepositories {
        repositories: selected,
        mut unavailable,
    } = selected(&state.pool, app, org, project).await?;
    // The manager lists only what their own linked account reaches.
    let reached = match app {
        Some(app) => reachable(&state.pool, app, org, user.user_id).await?,
        None => Reachable::default(),
    };
    unavailable |= reached.repositories_unavailable();
    let repositories: Vec<Value> = reached
        .all
        .iter()
        .map(|(installation, _, r)| {
            json!({"installationId": installation, "id": r.id, "fullName": r.full_name, "defaultBranch": r.default_branch, "private": r.private})
        })
        .collect();
    let link_to_list = reached.must_link;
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
    let projects: Vec<(Uuid, String)> =
        sqlx::query_as(
            "SELECT id,name FROM projects WHERE org_id=$1 AND ($2::uuid IS NULL OR id=$2) ORDER BY name",
        )
        .bind(org)
        .bind(project)
            .fetch_all(&state.pool)
            .await?;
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
        "githubWaitingAuthorizations": crate::source::readiness::github_waiting_authorizations(&state.pool, user.user_id, true).await?,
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
    if !connected {
        let disconnected = match GitHubApp::configured().await {
            Ok(app) => app.authority.disconnect(installation as u64).await,
            Err(AppError::NotConfigured(_)) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(error) = disconnected {
            tracing::warn!(%installation, %error, "sandbox access still has a disconnected installation connected");
        }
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
            assert_eq!(member_reach(&pool, &app, reader, &repo).await?, Reach::None);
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
}
