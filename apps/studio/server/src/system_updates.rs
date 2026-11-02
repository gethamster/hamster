//! Installation administration forwards fixed requests to the owning update controller.
pub mod features;
mod kubernetes;
mod wire;
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{Json, Router, extract::State, routing::get};
use serde_json::{Value, json};
use std::path::PathBuf;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/system/updates", get(status).post(submit))
        .route("/api/v1/system/features", get(effective_features))
        .route("/api/v1/system/release-details", get(release_details))
}
async fn authorize(state: &AppState, user: &CurrentUser) -> AppResult<()> {
    let issuer = crate::auth::identity::IdentityConfig::from_env()?
        .ok_or(AppError::Forbidden)?
        .issuer;
    let allowed = installation_admin(&state.pool, user, &issuer).await?;
    if !allowed {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
pub(crate) async fn installation_admin(
    pool: &sqlx::PgPool,
    user: &CurrentUser,
    issuer: &str,
) -> AppResult<bool> {
    let allowed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM identity_administrators a JOIN external_identities e ON e.id=a.identity_id JOIN browser_sessions b ON b.identity_id=e.id WHERE e.user_id=$1 AND e.issuer=$2 AND b.id=$3 AND b.user_id=$1 AND b.login_kind IN ('oidc','recovery'))").bind(user.user_id).bind(issuer).bind(user.session_id).fetch_one(pool).await?;
    Ok(allowed)
}
fn installation() -> AppResult<PathBuf> {
    std::env::var_os("STUDIO_SYSTEM_UPDATE_STATE").map(PathBuf::from).filter(|p| p.is_absolute()).ok_or_else(|| AppError::Unavailable("Updates are unavailable for this installation. Its launcher must supply the updater connection.".into()))
}
async fn installed_status() -> AppResult<Option<wire::Status>> {
    if let Some(path) =
        std::env::var_os("SYSTEM_RELEASE_SNAPSHOT_FILE").filter(|value| !value.is_empty())
    {
        let path = PathBuf::from(path);
        if !path.is_absolute() {
            return Err(AppError::Unavailable(
                "The installed release snapshot path must be absolute.".into(),
            ));
        }
        return tokio::task::spawn_blocking(move || -> anyhow::Result<Option<wire::Status>> {
            use std::io::Read;
            let file = match std::fs::File::open(path) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            anyhow::ensure!(
                file.metadata()?.is_file() && file.metadata()?.len() <= 65536,
                "invalid installed release snapshot"
            );
            let mut bytes = Vec::new();
            file.take(65537).read_to_end(&mut bytes)?;
            anyhow::ensure!(
                bytes.len() <= 65536,
                "installed release snapshot exceeds size limit"
            );
            let release: features::InstalledRelease = serde_json::from_slice(&bytes)?;
            Ok(Some(release.into_status()?))
        })
        .await
        .map_err(anyhow::Error::from)?
        .map_err(AppError::from);
    }
    let Ok(installation) = installation() else {
        return Ok(None);
    };
    tokio::task::spawn_blocking(move || {
        let dir = wire::inbox(&installation)?;
        wire::read::<wire::Status>(&dir, "status.json")
    })
    .await
    .map_err(anyhow::Error::from)?
    .map_err(AppError::from)
}
async fn effective_features(_user: CurrentUser) -> AppResult<Json<features::Snapshot>> {
    Ok(Json(installed_features().await?))
}
pub async fn installed_features() -> AppResult<features::Snapshot> {
    let status = installed_status().await?;
    Ok(features::Snapshot::installed(status.as_ref()))
}
async fn release_details(_user: CurrentUser) -> AppResult<Json<Value>> {
    let status = installed_status().await?;
    Ok(Json(features::release_details(status.as_ref())?))
}
async fn status(State(state): State<AppState>, user: CurrentUser) -> AppResult<Json<Value>> {
    authorize(&state, &user).await?;
    if let Some(inbox) = kubernetes::Inbox::from_env().await? {
        return Ok(Json(inbox.status().await?));
    }
    let installation = installation()?;
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<Value> {
        let dir = wire::inbox(&installation)?;
        let status = wire::read::<wire::Status>(&dir, "status.json")?;
        let pending = wire::read::<wire::Request>(&dir, "request.json")?;
        Ok(json!({"status":status,"pending":pending.map(|r|r.id)}))
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(Json(result))
}
async fn submit(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(action): Json<wire::Action>,
) -> AppResult<Json<Value>> {
    authorize(&state, &user).await?;
    let request = wire::Request {
        id: uuid::Uuid::new_v4(),
        action,
    };
    request
        .validate()
        .map_err(|e| AppError::Invalid(e.to_string()))?;
    if let Some(inbox) = kubernetes::Inbox::from_env().await? {
        inbox.submit(&request).await?;
        return Ok(Json(json!({"requestId":request.id})));
    }
    let installation = installation()?;
    let id = request.id;
    tokio::task::spawn_blocking(move || -> AppResult<()> {
        let dir = wire::inbox(&installation)?;
        wire::write(&dir, "request.json", &request, true).map_err(|e| {
            if e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists)
            {
                AppError::Conflict(
                    "An update request is already pending. Wait for its result.".into(),
                )
            } else {
                AppError::Internal(e)
            }
        })?;
        Ok(())
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(Json(json!({"requestId":id})))
}

/// Mac installations poll through their installation-owned CLI; Linux retains its systemd timer.
/// A detached child continues an update when the Studio process itself restarts.
pub fn start_poller() -> Option<tokio::task::JoinHandle<()>> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let cli = std::env::var_os("STUDIO_SYSTEM_UPDATE_CLI")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())?;
    let state = installation().ok()?;
    let scope = std::env::var("STUDIO_SYSTEM_UPDATE_SCOPE").ok()?;
    if !matches!(scope.as_str(), "local" | "studio") {
        return None;
    }
    Some(tokio::spawn(async move {
        loop {
            use std::{os::unix::process::CommandExt, process::Stdio};
            let mut command = tokio::process::Command::new(&cli);
            command
                .args(["update", "--poll", "--scope", &scope, "--state-dir"])
                .arg(&state);
            command.as_std_mut().process_group(0);
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            match command.status().await {
                Ok(status) if status.success() => {}
                result => tracing::warn!(?result, "Installation update poll is unavailable"),
            }
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_update_authorization_uses_existing_installation_admin_binding()
    -> anyhow::Result<()> {
        studio_db::test_util::isolated("update_admin", |pool| async move {
            let user = CurrentUser { user_id: uuid::Uuid::new_v4(), session_id: uuid::Uuid::new_v4() };
            let identity = uuid::Uuid::new_v4();
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Updater test')").bind(user.user_id).execute(&pool).await?;
            sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,'https://identity.test','updater-test')").bind(identity).bind(user.user_id).execute(&pool).await?;
            sqlx::query("INSERT INTO browser_sessions(id,user_id,identity_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'fixture-session','fixture-csrf','oidc',now()+interval '1 hour')").bind(user.session_id).bind(user.user_id).bind(identity).execute(&pool).await?;
            assert!(!installation_admin(&pool,&user,"https://identity.test").await?);
            sqlx::query("INSERT INTO identity_administrators(identity_id) VALUES($1)").bind(identity).execute(&pool).await?;
            assert!(installation_admin(&pool,&user,"https://identity.test").await?);
            assert!(!installation_admin(&pool,&user,"https://other.test").await?);
            let other = CurrentUser { session_id: uuid::Uuid::new_v4(), ..user };
            assert!(!installation_admin(&pool,&other,"https://identity.test").await?);
            sqlx::query("DELETE FROM identity_administrators WHERE identity_id=$1").bind(identity).execute(&pool).await?;
            assert!(!installation_admin(&pool,&user,"https://identity.test").await?);
            Ok(())
        }).await
    }
}
