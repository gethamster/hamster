//! Installation administration forwards fixed requests to the owning update controller.
pub mod features;
mod kubernetes;
mod releases;
mod wire;
use crate::{
    AppState,
    auth::{CurrentUser, identity::installation_administrator},
    error::{AppError, AppResult},
    system_mcp::links::SettingsPage,
};
use axum::{Json, Router, extract::State, routing::get};
use serde::Serialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use studio_identity::settings::{
    Authority, Caller, Definition, Entries, Field, Resolution, SafeValue, Scope, ValueKind,
    Visibility,
};
use uuid::Uuid;

const TEXT: ValueKind = ValueKind::Text { max_chars: None };

pub(crate) const SETTING: Definition = Definition {
    key: "updates/status",
    scope: Scope::Instance,
    page: "updates",
    label: "Installation updates",
    search_words: &[
        "release track",
        "update policy",
        "nightly",
        "check for updates",
        "release details",
        "installed release",
        "available release",
        "update status",
        "version",
        "upgrade",
        "releases",
    ],
    entries: Entries::One {
        kind: ValueKind::Fields {
            fields: &[
                Field {
                    name: "releaseTrack",
                    kind: TEXT,
                },
                Field {
                    name: "installedTrack",
                    kind: TEXT,
                },
                Field {
                    name: "updatePolicy",
                    kind: TEXT,
                },
                Field {
                    name: "nightlyTimeUtc",
                    kind: TEXT,
                },
                Field {
                    name: "phase",
                    kind: TEXT,
                },
                Field {
                    name: "installedRelease",
                    kind: TEXT,
                },
                Field {
                    name: "availableRelease",
                    kind: TEXT,
                },
                Field {
                    name: "updateAvailable",
                    kind: ValueKind::Boolean,
                },
                Field {
                    name: "requestPending",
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
    match caller.authority {
        Authority::Browser(user) => match authorize(state, &user).await {
            Ok(()) => {}
            Err(AppError::Forbidden) => return Ok(Resolution::Refused),
            Err(error) => return Err(error),
        },
        Authority::Agent(grant) => {
            if !installation_administrator(&state.pool, grant.actor_id).await? {
                return Ok(Resolution::Refused);
            }
        }
    }
    let (snapshot, reason) = match update_report().await {
        Ok(report) => (
            settings_status(report),
            "Open Updates in signed-in Studio for release details and any available update actions.",
        ),
        Err(AppError::Unavailable(_)) => (
            SafeValue::Absent,
            "Update status is unavailable. Open Updates in signed-in Studio.",
        ),
        Err(error) => return Err(error),
    };
    Ok(Resolution::NeedsPerson {
        value: snapshot,
        reason,
        url: SettingsPage::InstanceUpdates.url(state.config.origin()),
    })
}

#[derive(Serialize)]
struct UpdateReport {
    status: Option<wire::Status>,
    pending: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    supported_actions: Option<&'static [&'static str]>,
}

fn settings_status(report: UpdateReport) -> SafeValue {
    let pending = report.pending.is_some();
    let Some(status) = report.status else {
        return if pending {
            SafeValue::Fields([("requestPending", SafeValue::Boolean(true))].into())
        } else {
            SafeValue::Absent
        };
    };
    let policy = if status.automatic_updates {
        "automatic"
    } else if status.schedule.enabled {
        "nightly"
    } else {
        "manual"
    };
    let text = |text: &str| SafeValue::Text(text.to_owned());
    let release = |record: Option<&Value>| {
        record
            .and_then(|item| item["release_id"].as_str())
            .map_or(SafeValue::Absent, text)
    };
    let nightly_time = if policy == "nightly" {
        let minute = status.schedule.minute_utc;
        SafeValue::Text(format!("{:02}:{:02}", minute / 60, minute % 60))
    } else {
        SafeValue::Absent
    };
    let available = status
        .available
        .as_ref()
        .and_then(|item| item["no_change"].as_bool())
        .map_or(SafeValue::Absent, |no_change| {
            SafeValue::Boolean(!no_change)
        });
    SafeValue::Fields(
        [
            ("releaseTrack", text(status.track.as_str())),
            (
                "installedTrack",
                status
                    .installed_track
                    .map_or(SafeValue::Absent, |track| text(track.as_str())),
            ),
            ("updatePolicy", text(policy)),
            ("nightlyTimeUtc", nightly_time),
            ("phase", SafeValue::Text(status.phase)),
            ("installedRelease", release(status.installed.as_ref())),
            ("availableRelease", release(status.available.as_ref())),
            ("updateAvailable", available),
            ("requestPending", SafeValue::Boolean(pending)),
        ]
        .into(),
    )
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/system/updates", get(status).post(submit))
        .route("/api/v1/system/features", get(effective_features))
        .route("/api/v1/system/release-details", get(release_details))
        .route("/api/v1/system/releases", get(releases::overview))
        .route(
            "/api/v1/system/releases/candidates/{digest}",
            get(releases::candidate),
        )
}
async fn authorize(state: &AppState, user: &CurrentUser) -> AppResult<()> {
    let issuer = crate::auth::identity::IdentityConfig::from_env()?
        .ok_or(AppError::Forbidden)?
        .issuer;
    let allowed = crate::auth::identity::installation_admin(&state.pool, user, &issuer).await?;
    if !allowed {
        return Err(AppError::Forbidden);
    }
    Ok(())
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
async fn status(State(state): State<AppState>, user: CurrentUser) -> AppResult<Json<UpdateReport>> {
    authorize(&state, &user).await?;
    Ok(Json(update_report().await?))
}

async fn update_report() -> AppResult<UpdateReport> {
    if let Some(inbox) = kubernetes::Inbox::from_env().await? {
        return inbox.status().await;
    }
    let installation = installation()?;
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<UpdateReport> {
        let dir = wire::inbox(&installation)?;
        let status = wire::read::<wire::Status>(&dir, "status.json")?;
        let pending = wire::read::<wire::Request>(&dir, "request.json")?;
        Ok(UpdateReport {
            status,
            pending: pending.map(|request| request.id),
            supported_actions: None,
        })
    })
    .await
    .map_err(anyhow::Error::from)??;
    Ok(result)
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

/// User-owned installations poll through their installation-owned CLI, which the launcher
/// names. A managed Linux host names none: its systemd timer polls instead.
/// A detached child continues an update when the Studio process itself restarts.
pub fn start_poller() -> Option<tokio::task::JoinHandle<()>> {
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
    use crate::auth::identity::installation_admin;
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
