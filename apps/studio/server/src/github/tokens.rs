//! GitHub credentials as gateway providers, so thread environments only ever
//! hold placeholders (`.agents/skills/provider-profiles`).
//!
//! - `github-user-<member>` holds a member's user token. The gateway refreshes
//!   it with the refresh material handed over once at linking.
//! - `github-repo-<project>` holds a one-hour installation token narrowed to the
//!   project's repositories. Studio mints a new one before the old expires.
use super::GitHubApp;
use crate::{
    AppState,
    error::{AppError, AppResult},
    sandbox_access::{OAuthRefresh, SandboxAccess},
};
use std::{collections::HashMap, sync::Mutex};
use uuid::Uuid;

pub const USER_TYPE: &str = "github-user";
pub const USER_CREDENTIAL: &str = "GITHUB_USER_TOKEN";
pub const REPO_TYPE: &str = "github-installation";
pub const REPO_CREDENTIAL: &str = "GITHUB_INSTALLATION_TOKEN";

/// The actor Studio's own installation-token writes are attributed to.
pub const ROTATION_ACTOR: Uuid = crate::integrations::sandbox_access::SYSTEM_PLACEMENT_ACTOR;

fn compact(id: Uuid) -> String {
    id.simple().to_string()[..12].to_owned()
}

pub fn user_provider(member: Uuid) -> String {
    format!("github-user-{}", compact(member))
}

pub fn repo_provider(project: Uuid) -> String {
    format!("github-repo-{}", compact(project))
}

fn access() -> AppResult<SandboxAccess> {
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
pub async fn save_member(
    app: &GitHubApp,
    member: Uuid,
    organization: Uuid,
    token: &super::app::UserToken,
) -> AppResult<()> {
    let access = access()?;
    let provider = user_provider(member);
    let refreshing = token.refresh_token.is_some() && token.expires_in.is_some();
    match access
        .save(
            &provider,
            USER_TYPE,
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
            if refreshing => {}
        Err(error) => return Err(stored(error)),
    }
    if let (Some(refresh), Some(seconds)) = (&token.refresh_token, token.expires_in) {
        access
            .configure_refresh(
                &provider,
                USER_CREDENTIAL,
                OAuthRefresh {
                    client_id: &app.client_id,
                    client_secret: app.client_secret(),
                    refresh_token: refresh,
                    expires_at: chrono::Utc::now() + chrono::Duration::seconds(seconds),
                },
                member,
                organization,
            )
            .await
            .map_err(stored)?;
    }
    Ok(())
}

pub async fn delete_member(member: Uuid, organization: Uuid) -> AppResult<()> {
    access()?
        .delete(&user_provider(member), member, organization)
        .await
        .map_err(stored)
}

/// When each project's installation token was last written to expire.
fn written() -> &'static Mutex<HashMap<Uuid, chrono::DateTime<chrono::Utc>>> {
    static WRITTEN: std::sync::OnceLock<Mutex<HashMap<Uuid, chrono::DateTime<chrono::Utc>>>> =
        std::sync::OnceLock::new();
    WRITTEN.get_or_init(Default::default)
}

/// Mint and store a project's installation token now; removes it when the
/// project no longer has repositories.
pub async fn rotate_project(state: &AppState, org: Uuid, project: Uuid) -> AppResult<()> {
    let Some(app) = GitHubApp::get() else {
        return Ok(());
    };
    let access = access()?;
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT installation_id,repository_id FROM project_repositories WHERE org_id=$1 AND project_id=$2",
    )
    .bind(org)
    .bind(project)
    .fetch_all(&state.pool)
    .await?;
    let provider = repo_provider(project);
    let Some(installation) = rows.first().map(|row| row.0) else {
        written().lock().map(|mut map| map.remove(&project)).ok();
        return access
            .delete(&provider, ROTATION_ACTOR, org)
            .await
            .map_err(stored);
    };
    let ids: Vec<u64> = rows.iter().map(|row| row.1 as u64).collect();
    let token = app
        .installation_token(installation as u64, Some(&ids))
        .await?;
    access
        .save(
            &provider,
            REPO_TYPE,
            REPO_CREDENTIAL,
            &token.token,
            ROTATION_ACTOR,
            org,
        )
        .await
        .map_err(stored)?;
    if let Ok(mut map) = written().lock() {
        map.insert(project, token.expires_at);
    }
    Ok(())
}

/// Keep every project's installation token at least 20 minutes from expiry.
pub async fn rotate_due(state: &AppState) -> AppResult<()> {
    if GitHubApp::get().is_none() {
        return Ok(());
    }
    let projects: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT DISTINCT org_id,project_id FROM project_repositories")
            .fetch_all(&state.pool)
            .await?;
    let horizon = chrono::Utc::now() + chrono::Duration::minutes(20);
    for (org, project) in projects {
        let due = written()
            .lock()
            .map(|map| map.get(&project).is_none_or(|at| *at < horizon))
            .unwrap_or(true);
        if due && let Err(error) = rotate_project(state, org, project).await {
            tracing::warn!(%project, %error, "GitHub installation token rotation pending");
        }
    }
    Ok(())
}

/// Background rotation, every minute.
pub async fn run(state: AppState) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        if let Err(error) = rotate_due(&state).await {
            tracing::warn!(%error, "GitHub installation token rotation pending");
        }
    }
}
