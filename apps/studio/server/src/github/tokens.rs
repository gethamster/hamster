//! GitHub credentials as gateway providers, so thread environments only ever
//! hold placeholders (`.agents/skills/provider-profiles`).
//!
//! - `github-user-<member>` holds a member's user token. The gateway refreshes
//!   it with the refresh material handed over once at linking.
//! - `github-repo-<project>` holds a one-hour installation token narrowed to the
//!   project's repositories. Studio has its authority (itself in key mode,
//!   sandbox access in access mode) mint a new one before the old expires, only
//!   for repositories whose binder's GitHub account can still push to them.
use super::{
    GitHubApp,
    authority::{BinderRow, Grant, binder_columns, binder_join},
    repositories::{renamed, valid_repository_name},
};
use crate::{
    AppState,
    error::{AppError, AppResult},
    sandbox_access::{OAuthRefresh, SandboxAccess},
};
use std::{collections::HashMap, sync::Mutex};
use system_github_authority::{
    self as authority, Outcome, REPO_CREDENTIAL, REPO_PROVIDER_TYPE, USER_CREDENTIAL,
    USER_PROVIDER_TYPE, repo_provider, user_provider,
};
use uuid::Uuid;

#[cfg(test)]
#[path = "tokens_tests.rs"]
pub(crate) mod tests;

/// The actor Studio's own installation-token writes are attributed to.
pub const ROTATION_ACTOR: Uuid = crate::integrations::sandbox_access::SYSTEM_PLACEMENT_ACTOR;

pub(super) fn access() -> AppResult<SandboxAccess> {
    SandboxAccess::from_env().ok_or_else(|| {
        AppError::Unavailable(
            "GitHub connections need sandbox access, which this installation doesn't have.".into(),
        )
    })
}

fn stored(error: crate::sandbox_access::Error) -> AppError {
    tracing::error!(%error, "storing a GitHub credential failed");
    AppError::Unavailable("Storing the GitHub credential failed. Try again.".into())
}

/// Write a member's user token; with expiring tokens, the gateway takes over refresh.
pub(super) async fn save_member(
    key: &authority::App,
    member: Uuid,
    organization: Uuid,
    token: &authority::UserToken,
) -> AppResult<()> {
    let access = access()?;
    let provider = user_provider(member);
    let refresh = key.refresh(token);
    match access
        .save(
            &provider,
            USER_PROVIDER_TYPE,
            USER_CREDENTIAL,
            &token.access_token,
            member,
            organization,
        )
        .await
    {
        Ok(()) => {}
        // A member linking again (for example to connect installations) already has
        // a credential the gateway refreshes and refuses to overwrite; re-arming the
        // refresh below with the new grant keeps it current.
        Err(crate::sandbox_access::Error::Status(tonic::Code::FailedPrecondition))
            if refresh.is_some() => {}
        Err(error) => return Err(stored(error)),
    }
    if let Some(refresh) = refresh {
        access
            .configure_refresh(
                &provider,
                USER_CREDENTIAL,
                OAuthRefresh {
                    material: refresh.material,
                    secret_keys: refresh.secret_keys,
                    expires_at: refresh.expires_at,
                },
                member,
                organization,
            )
            .await
            .map_err(stored)?;
    }
    Ok(())
}

/// With normal sandboxes, give the normal gateway its reference to the member
/// token sandbox access stored in the primary gateway, as [`save_member`] does.
pub(super) async fn mirror_member(member: Uuid, organization: Uuid) -> AppResult<()> {
    access()?
        .mirror_shared(
            &user_provider(member),
            USER_PROVIDER_TYPE,
            USER_CREDENTIAL,
            member,
            organization,
        )
        .await
        .map_err(stored)
}

const ATTACHED: &str = "github-credential-attached";

/// A running sandbox still uses the credential, so it was not removed.
pub(super) fn attached() -> AppError {
    AppError::Conflict(ATTACHED.into())
}

fn removed(error: crate::sandbox_access::Error) -> AppError {
    match error {
        crate::sandbox_access::Error::Status(tonic::Code::FailedPrecondition) => attached(),
        other => {
            tracing::error!(%other, "removing a GitHub credential failed");
            AppError::Unavailable("Removing the GitHub credential failed. Try again.".into())
        }
    }
}

pub(super) fn credential_attached(error: &AppError) -> bool {
    matches!(error, AppError::Conflict(message) if message == ATTACHED)
}

pub(super) async fn delete_member(
    access: &SandboxAccess,
    member: Uuid,
    organization: Uuid,
) -> AppResult<()> {
    let provider = user_provider(member);
    let mut attempts = 0;
    loop {
        match access.delete(&provider, member, organization).await {
            Ok(()) => return Ok(()),
            // The gateway's refresh worker can hold the credential for one attempt.
            Err(crate::sandbox_access::Error::Status(tonic::Code::Aborted)) if attempts < 2 => {
                attempts += 1;
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            Err(error) => return Err(removed(error)),
        }
    }
}

/// Outcome of waiting out a sandbox that still lists the member credential.
pub(super) enum MemberRelease {
    /// The gateway credential is gone.
    Removed,
    /// A new `member_github_accounts` row appeared. The credential was left
    /// in place, and the caller must not write the previous row back.
    Relinked,
}

/// Delete after thread sandboxes have released the provider. OpenShell refuses
/// the delete while any sandbox still lists it.
pub(super) async fn delete_member_released(
    pool: &sqlx::PgPool,
    access: &SandboxAccess,
    member: Uuid,
    organization: Uuid,
) -> AppResult<MemberRelease> {
    // The owner reconciles a running sandbox on its 30s check, then detaches.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(40);
    loop {
        // Reconnect saves the new token before it inserts the row. Once that
        // row is visible, a delete would remove the new token and leave the
        // account pointing at nothing.
        if account_relinked(pool, member).await? {
            tracing::info!(%member, "GitHub account was linked again; leaving the new credential");
            return Ok(MemberRelease::Relinked);
        }
        match delete_member(access, member, organization).await {
            Ok(()) => return Ok(MemberRelease::Removed),
            Err(error) if credential_attached(&error) && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            }
            Err(error) => {
                if account_relinked(pool, member).await? {
                    tracing::info!(%member, "GitHub account was linked again; leaving the new credential");
                    return Ok(MemberRelease::Relinked);
                }
                // The normal-gateway reference may already be gone while the
                // primary secret remains. Put the reference back so a retry
                // still resolves. This replaces an existing provider's
                // credential, so it must not run after a reconnect.
                if let Err(repair) = access
                    .mirror_shared(
                        &user_provider(member),
                        USER_PROVIDER_TYPE,
                        USER_CREDENTIAL,
                        member,
                        organization,
                    )
                    .await
                {
                    tracing::warn!(%repair, "GitHub credential reference was not restored");
                }
                return Err(if credential_attached(&error) {
                    AppError::Unavailable(
                        "A running thread still uses GitHub. Stop the thread, then try again."
                            .into(),
                    )
                } else {
                    error
                });
            }
        }
    }
}

async fn account_relinked(pool: &sqlx::PgPool, member: Uuid) -> AppResult<bool> {
    let linked: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM member_github_accounts WHERE user_id=$1)")
            .bind(member)
            .fetch_one(pool)
            .await?;
    Ok(linked)
}

/// What rotation last wrote for each project.
#[derive(Clone, Copy)]
enum Written {
    /// A stored token that expires then.
    Expires(chrono::DateTime<chrono::Utc>),
    /// Nothing could be minted; checked again then, or sooner after a link.
    Waiting(chrono::DateTime<chrono::Utc>),
    /// Repositories were removed, and the stored token that still reaches them
    /// was neither deleted nor replaced; due until one of those succeeds.
    Stale,
}

fn written() -> &'static Mutex<HashMap<Uuid, Written>> {
    static WRITTEN: std::sync::LazyLock<Mutex<HashMap<Uuid, Written>>> =
        std::sync::LazyLock::new(Default::default);
    &WRITTEN
}

fn recorded(project: Uuid) -> Option<Written> {
    written()
        .lock()
        .ok()
        .and_then(|map| map.get(&project).copied())
}

fn record(project: Uuid, state: Option<Written>) {
    if let Ok(mut map) = written().lock() {
        match state {
            Some(state) => map.insert(project, state),
            None => map.remove(&project),
        };
    }
}

/// Whether a project's token is due: unknown, within 20 minutes of expiry,
/// waited out, or stale.
fn due(project: Uuid, now: chrono::DateTime<chrono::Utc>) -> bool {
    match recorded(project) {
        None | Some(Written::Stale) => true,
        Some(Written::Expires(at)) => at < now + chrono::Duration::minutes(20),
        Some(Written::Waiting(until)) => until <= now,
    }
}

/// Whether the stored token must be deleted: repositories were `removed` since
/// it was minted, or an earlier delete of it failed.
fn owes_delete(removed: bool, written: Option<Written>) -> bool {
    removed || matches!(written, Some(Written::Stale))
}

/// What one rotation decided for a project.
pub(crate) enum Rotation {
    /// The project has no repositories left.
    Unbound,
    /// A token for exactly the repositories that kept a binder with write.
    Token {
        token: super::app::InstallationToken,
        /// This pass removed repositories, which the stored token still
        /// reaches until this one replaces it.
        unbound: bool,
    },
    /// Repositories remain, but none can be minted for now: their binders have
    /// not linked GitHub (where the key is held), the installation is not
    /// connected there or is gone from GitHub, or GitHub refuses the
    /// installation's mint. `unbound` says this pass removed
    /// repositories, which a stored token would still cover.
    Waiting { unbound: bool },
}

/// Why Studio removed a repository from a project.
#[derive(Clone, Copy)]
enum Revoked {
    /// GitHub answered that the binder's account cannot push to it.
    CannotPush,
    /// The binder unlinked their GitHub account in Studio.
    BinderUnlinked,
    /// The repository is no longer in the installation: its scope changed,
    /// not the binder's access.
    LeftInstallation,
}

impl Revoked {
    fn reason(self) -> &'static str {
        match self {
            Self::CannotPush => "binder_cannot_push",
            Self::BinderUnlinked => "binder_unlinked_github",
            Self::LeftInstallation => "repository_left_installation",
        }
    }
}

/// How long a waiting project goes unchecked, so it is not retried every tick.
const WAITING_RECHECK: chrono::Duration = chrono::Duration::minutes(60);

/// Mint and store a project's installation token now; removes it when the
/// project no longer has repositories.
pub async fn rotate_project(state: &AppState, org: Uuid, project: Uuid) -> AppResult<()> {
    let app = match GitHubApp::configured().await {
        Ok(app) => app,
        Err(AppError::NotConfigured(_)) => return Ok(()),
        Err(error) => return Err(error),
    };
    store_rotation(&state.pool, &app, &access()?, org, project, false).await
}

/// [`rotate_project`], where `unbound` says the caller already removed some of
/// the project's repositories.
async fn store_rotation(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    access: &SandboxAccess,
    org: Uuid,
    project: Uuid,
    unbound: bool,
) -> AppResult<()> {
    // Minting can fail through a GitHub outage; the stored token must not keep
    // reaching removed repositories meanwhile. OpenShell refuses the delete
    // while a sandbox lists the provider; then a minted token replaces it.
    let mut gone = false;
    if owes_delete(unbound, recorded(project)) {
        match forget_token(access, org, project).await {
            Ok(()) => gone = true,
            Err(error) => {
                tracing::warn!(%project, %error, "the stored GitHub token waits to be replaced")
            }
        }
    }
    match rotate(pool, app, org, project).await? {
        Rotation::Unbound if gone => Ok(()),
        Rotation::Unbound => forget_token(access, org, project).await,
        Rotation::Waiting { unbound: removed } => {
            // Nothing replaces the stored token until a binder links, and it
            // would keep reaching the removed repositories until it expires.
            // Otherwise it covers only bindings that remain and expires on its own.
            if owes_delete(removed && !gone, recorded(project)) {
                forget_token(access, org, project).await?;
            }
            // A link or connect rechecks sooner (`recheck_waiting`).
            record(
                project,
                Some(Written::Waiting(chrono::Utc::now() + WAITING_RECHECK)),
            );
            Ok(())
        }
        Rotation::Token {
            token,
            unbound: removed,
        } => {
            if let Err(error) = access
                .save(
                    &repo_provider(project),
                    REPO_PROVIDER_TYPE,
                    REPO_CREDENTIAL,
                    &token.token,
                    ROTATION_ACTOR,
                    org,
                )
                .await
            {
                if removed {
                    record(project, Some(Written::Stale));
                }
                return Err(stored(error));
            }
            record(project, Some(Written::Expires(token.expires_at)));
            Ok(())
        }
    }
}

/// Delete the project's stored token. A failure leaves the project stale, so
/// every pass tries again before minting.
async fn forget_token(access: &SandboxAccess, org: Uuid, project: Uuid) -> AppResult<()> {
    match access
        .delete(&repo_provider(project), ROTATION_ACTOR, org)
        .await
    {
        Ok(()) => {
            record(project, None);
            Ok(())
        }
        Err(error) => {
            record(project, Some(Written::Stale));
            Err(stored(error))
        }
    }
}

/// How long a project whose rotation failed goes unchecked, so a failing
/// GitHub or sandbox access is not asked again every tick.
const FAILED_RECHECK: chrono::Duration = chrono::Duration::minutes(5);

/// After a failed rotation, wait [`FAILED_RECHECK`] before the next one. A
/// stale project stays due: its stored token still reaches removed repositories.
fn back_off(project: Uuid, now: chrono::DateTime<chrono::Utc>) {
    if !matches!(recorded(project), Some(Written::Stale)) {
        record(project, Some(Written::Waiting(now + FAILED_RECHECK)));
    }
}

/// After a member links or a manager connects, every waiting project is
/// checked on the next tick instead of waiting out its recheck. Projects with
/// a stored token keep it until it nears expiry.
pub(super) fn recheck_waiting() {
    if let Ok(mut map) = written().lock() {
        map.retain(|_, written| !matches!(written, Written::Waiting(_)));
    }
}

/// Re-check every binder of a project with one minted token. A binder GitHub
/// says cannot push unbinds their repository as `binder_cannot_push`; a
/// repository the installation no longer covers is unbound as
/// `repository_left_installation`. A binder with no linked account, or not
/// linked where the key is held, keeps their repository and gets nothing
/// minted. An unanswered check changes nothing.
pub(crate) async fn rotate(
    pool: &sqlx::PgPool,
    app: &GitHubApp,
    org: Uuid,
    project: Uuid,
) -> AppResult<Rotation> {
    let rows: Vec<BinderRow> = sqlx::query_as(concat!(
        "SELECT ",
        binder_columns!(),
        " FROM project_repositories p ",
        binder_join!(),
        " WHERE p.org_id=$1 AND p.project_id=$2 ORDER BY p.repository_id"
    ))
    .bind(org)
    .bind(project)
    .fetch_all(pool)
    .await?;
    let Some(installation) = rows.first().map(|row| row.installation_id as u64) else {
        return Ok(Rotation::Unbound);
    };
    let grant = Grant {
        installation,
        binders: rows.iter().filter_map(BinderRow::binding).collect(),
    };
    if grant.binders.is_empty() {
        return Ok(Rotation::Waiting { unbound: false });
    }
    let decided = match app.authority.mint(&grant, None).await {
        Ok(decided) => decided,
        // Not connected where the key is held, gone from GitHub, or refused by
        // it (a suspended installation, a mint GitHub will not grant): checked
        // again hourly, or sooner after a link or connect (`recheck_waiting`).
        // GitHub settings show which (`repositories::overview`).
        Err(AppError::NotFound | AppError::Forbidden) => {
            return Ok(Rotation::Waiting { unbound: false });
        }
        Err(error) => return Err(error),
    };
    if let Some(token) = &decided.token
        && let Err(error) =
            adopt_current_names(pool, org, project, installation as i64, &token.repositories).await
    {
        tracing::warn!(%project, %error, "GitHub's current repository names wait for the next rotation");
    }
    let revoked: Vec<Revocation> = grant
        .binders
        .iter()
        .zip(&decided.outcomes)
        .filter_map(|(binding, outcome)| {
            let why = match outcome {
                Outcome::Denied => Revoked::CannotPush,
                Outcome::NotCovered => Revoked::LeftInstallation,
                _ => return None,
            };
            rows.iter()
                .find(|row| row.repository_id as u64 == binding.repository_id)
                .map(|row| Revocation {
                    repository_id: row.repository_id,
                    full_name: &row.full_name,
                    added_by: row.added_by,
                    why,
                })
        })
        .collect();
    let unbound = unbind(pool, org, project, &revoked).await?;
    let remaining = rows.len() - revoked.len();
    match decided.token {
        Some(token) => Ok(Rotation::Token { token, unbound }),
        None if remaining > 0 => Ok(Rotation::Waiting { unbound }),
        None => Ok(Rotation::Unbound),
    }
}

/// GitHub's current name for each repository a token covers, where it differs
/// from the stored one: a renamed or transferred repository keeps working under
/// the name GitHub gives it now. An older sandbox access sends no names, and then
/// nothing changes. Answers the projects that took a new name.
async fn adopt_current_names(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    installation: i64,
    repositories: &[authority::Repository],
) -> sqlx::Result<Vec<Uuid>> {
    let (ids, names): (Vec<i64>, Vec<String>) = repositories
        .iter()
        .filter(|repository| valid_repository_name(&repository.full_name))
        .map(|repository| (repository.id as i64, repository.full_name.clone()))
        .unzip();
    let projects: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE project_repositories p SET full_name=n.full_name
         FROM UNNEST($3::bigint[], $4::text[]) AS n(repository_id, full_name)
         WHERE p.org_id=$1 AND p.project_id=$2 AND p.repository_id=n.repository_id AND p.full_name<>n.full_name
         RETURNING p.project_id",
    )
    .bind(org)
    .bind(project)
    .bind(&ids)
    .bind(&names)
    .fetch_all(pool)
    .await?;
    renamed(installation, &projects);
    Ok(projects)
}

/// Every repository `member` bound, removed because they unlinked GitHub, each
/// with that reason in the audit record. Their projects' tokens follow.
pub(super) async fn unbind_member(state: &AppState, member: Uuid) -> AppResult<()> {
    let app = match GitHubApp::configured().await {
        Ok(app) => Some(app),
        Err(AppError::NotConfigured(_)) => None,
        Err(error) => {
            tracing::warn!(%member, %error, "the unlinked member's project tokens follow on the next rotation");
            None
        }
    };
    let access = app.zip(access().ok());
    unbind_member_with(
        &state.pool,
        access.as_ref().map(|(app, access)| (&**app, access)),
        member,
    )
    .await
}

/// [`unbind_member`] with the app and sandbox access that hold the tokens.
async fn unbind_member_with(
    pool: &sqlx::PgPool,
    tokens: Option<(&GitHubApp, &SandboxAccess)>,
    member: Uuid,
) -> AppResult<()> {
    let rows: Vec<(Uuid, Uuid, i64, String)> = sqlx::query_as(
        "SELECT org_id,project_id,repository_id,full_name FROM project_repositories WHERE added_by=$1",
    )
    .bind(member)
    .fetch_all(pool)
    .await?;
    let mut projects = std::collections::BTreeSet::new();
    for (org, project, repository_id, full_name) in &rows {
        let revocation = Revocation {
            repository_id: *repository_id,
            full_name,
            added_by: Some(member),
            why: Revoked::BinderUnlinked,
        };
        if unbind(pool, *org, *project, &[revocation]).await? {
            projects.insert((*org, *project));
        }
    }
    let Some((app, access)) = tokens else {
        return Ok(());
    };
    for (org, project) in projects {
        if let Err(error) = store_rotation(pool, app, access, org, project, true).await {
            tracing::warn!(%project, %error, "the project's GitHub token will follow on the next rotation");
        }
    }
    Ok(())
}

/// A repository binding Studio removes, as it was read.
struct Revocation<'a> {
    repository_id: i64,
    full_name: &'a str,
    /// The binder that was checked; a binding re-bound since is left alone.
    added_by: Option<Uuid>,
    why: Revoked,
}

/// Drop repositories Studio knows their binders no longer authorize, each with
/// its reason in the audit record. Returns whether any was removed.
async fn unbind(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    revoked: &[Revocation<'_>],
) -> AppResult<bool> {
    if revoked.is_empty() {
        return Ok(false);
    }
    let mut tx = pool.begin().await?;
    let mut any = false;
    for revocation in revoked {
        let removed = sqlx::query(
            "DELETE FROM project_repositories WHERE org_id=$1 AND project_id=$2 AND repository_id=$3 AND added_by IS NOT DISTINCT FROM $4",
        )
        .bind(org)
        .bind(project)
        .bind(revocation.repository_id)
        .bind(revocation.added_by)
        .execute(&mut *tx)
        .await?;
        if removed.rows_affected() == 0 {
            continue;
        }
        any = true;
        let reason = revocation.why.reason();
        // Studio itself unbinds, so no member is the actor.
        sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) VALUES($1,NULL,$2,'project.repositories.revoked',$3)")
            .bind(org)
            .bind(project)
            .bind(serde_json::json!({"repository": revocation.full_name, "reason": reason}))
            .execute(&mut *tx)
            .await?;
        tracing::info!(%project, repository = revocation.repository_id, reason, "unbound a repository");
    }
    tx.commit().await?;
    Ok(any)
}

/// Keep every project's installation token at least 20 minutes from expiry.
pub async fn rotate_due(state: &AppState) -> AppResult<()> {
    let projects: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT DISTINCT org_id,project_id FROM project_repositories")
            .fetch_all(&state.pool)
            .await?;
    if projects.is_empty() {
        return Ok(());
    }
    match GitHubApp::configured().await {
        Ok(_) => {}
        Err(AppError::NotConfigured(_)) => return Ok(()),
        Err(error) => return Err(error),
    }
    let now = chrono::Utc::now();
    for (org, project) in projects {
        if due(project, now)
            && let Err(error) = rotate_project(state, org, project).await
        {
            back_off(project, now);
            tracing::warn!(%project, %error, "GitHub installation token rotation pending");
        }
    }
    Ok(())
}

/// Sandbox access is refusing for load, so the remaining members would be
/// refused too.
fn exhausted(error: &crate::sandbox_access::Error) -> bool {
    matches!(
        error,
        crate::sandbox_access::Error::Status(tonic::Code::ResourceExhausted)
            | crate::sandbox_access::Error::Http { status: 429, .. }
    )
}

/// Providers written before this installation ran normal sandboxes exist only in the
/// primary gateway. Give each member's GitHub user token and legacy Claude subscription
/// its normal-gateway reference; installation tokens gain theirs at the next rotation.
pub async fn mirror_member_providers(state: &AppState) -> AppResult<()> {
    let Some(access) = SandboxAccess::from_env() else {
        return Ok(());
    };
    // Readers use `provider_connections` alone, so every legacy sign-in is imported first.
    crate::providers::import_all_legacy(&state.pool).await?;
    let members: Vec<(Uuid, Uuid, bool, bool)> = sqlx::query_as(
        "SELECT m.user_id, (SELECT org_id FROM memberships o WHERE o.user_id=m.user_id AND o.active ORDER BY org_id LIMIT 1), \
         EXISTS(SELECT 1 FROM member_github_accounts g WHERE g.user_id=m.user_id), \
         EXISTS(SELECT 1 FROM provider_connections c WHERE c.owner_user_id=m.user_id AND c.legacy_kind='claude' AND c.state<>'revoked') \
         FROM (SELECT user_id FROM member_github_accounts UNION SELECT owner_user_id FROM provider_connections WHERE legacy_kind='claude' AND state<>'revoked') m \
         WHERE EXISTS(SELECT 1 FROM memberships o WHERE o.user_id=m.user_id AND o.active)",
    )
    .fetch_all(&state.pool)
    .await?;
    for (member, organization, github, claude) in members {
        let mut mirrored = Vec::new();
        if github {
            mirrored.push(
                access
                    .mirror_shared(
                        &user_provider(member),
                        USER_PROVIDER_TYPE,
                        USER_CREDENTIAL,
                        member,
                        organization,
                    )
                    .await,
            );
        }
        if claude {
            mirrored.push(
                access
                    .mirror_claude(
                        &crate::coding_subscriptions::claude_provider(member),
                        member,
                        organization,
                    )
                    .await,
            );
        }
        let mut stop = false;
        for result in mirrored {
            if let Err(error) = result {
                stop |= exhausted(&error);
                tracing::warn!(%member, %error, "member provider reference pending");
            }
        }
        // The rest wait for the next hourly pass.
        if stop {
            break;
        }
    }
    Ok(())
}

/// Background rotation, every minute; member references are reconciled hourly.
pub async fn run(state: AppState) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut ticks: u64 = 0;
    loop {
        interval.tick().await;
        if ticks.is_multiple_of(60)
            && let Err(error) = mirror_member_providers(&state).await
        {
            tracing::warn!(%error, "member provider references pending");
        }
        ticks = ticks.wrapping_add(1);
        if let Err(error) = rotate_due(&state).await {
            tracing::warn!(%error, "GitHub installation token rotation pending");
        }
    }
}
