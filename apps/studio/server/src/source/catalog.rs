//! The Our Git repositories this installation's enrollment credential can see,
//! so an administrator picks one instead of typing its name. Listing grants no
//! more than "Connect with installation access", which accepts any of them.
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;

const MAX_OWNERS: usize = 100;
const MAX_REPOSITORIES: usize = 1000;
const MAX_RESPONSE_BYTES: usize = 65536;

pub(super) async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2)")
            .bind(project)
            .bind(org)
            .fetch_one(&state.pool)
            .await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    let catalog = Catalog::configured()?;
    let owners: Vec<String> = catalog.get("/services/api/owners").await?;
    if owners.len() > MAX_OWNERS || !owners.iter().all(|owner| valid_name(owner)) {
        return Err(unavailable());
    }
    let mut repositories = Vec::new();
    for owner in owners {
        let names: Vec<String> = catalog
            .get(&format!("/services/api/owners/{owner}"))
            .await?;
        if repositories.len() + names.len() > MAX_REPOSITORIES
            || !names.iter().all(|name| valid_name(name))
        {
            return Err(unavailable());
        }
        repositories.extend(names.into_iter().map(|name| format!("{owner}/{name}")));
    }
    repositories.sort();
    Ok(Json(
        json!({"repositories": repositories.into_iter().map(|full_name| json!({"fullName": full_name})).collect::<Vec<_>>()}),
    ))
}

fn unavailable() -> AppError {
    AppError::Unavailable("Could not list Our Git repositories. Retry shortly.".into())
}

/// Owner and repository path segments Our Git serves and enrollment accepts.
fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !matches!(name, "." | "..")
        && !name.starts_with(['-', '.'])
        && !name.ends_with(".lock")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

struct Catalog {
    http: reqwest::Client,
    origin: url::Url,
    token: String,
}

impl Catalog {
    fn configured() -> AppResult<Self> {
        let token = studio_core::env::var("STUDIO_OUR_GIT_ENROLL_TOKEN")
            .ok()
            .filter(|token| !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or_else(|| {
                AppError::Unavailable("Installation source access is not configured.".into())
            })?;
        let origin = studio_core::env::var("STUDIO_OUR_GIT_URL")
            .ok()
            .and_then(|url| url::Url::parse(&url).ok())
            .filter(|url| matches!(url.scheme(), "https" | "http") && url.path() == "/")
            .ok_or_else(|| {
                AppError::Unavailable("Our Git is not configured for this installation.".into())
            })?;
        let http = reqwest::Client::builder()
            .user_agent(concat!("hamster-source/", env!("CARGO_PKG_VERSION")))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|error| AppError::Internal(error.into()))?;
        Ok(Self {
            http,
            origin,
            token,
        })
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> AppResult<T> {
        let url = self.origin.join(path).map_err(|_| unavailable())?;
        let mut authorization =
            reqwest::header::HeaderValue::from_str(&format!("Bearer {}", self.token))
                .map_err(|_| unavailable())?;
        authorization.set_sensitive(true);
        let mut response = self
            .http
            .get(url)
            .header(reqwest::header::AUTHORIZATION, authorization)
            .send()
            .await
            .map_err(|_| unavailable())?;
        if response.status() != reqwest::StatusCode::OK {
            tracing::warn!(status = %response.status(), path, "Our Git repository listing failed");
            return Err(unavailable());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
            if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(unavailable());
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| unavailable())
    }
}

#[cfg(test)]
mod tests {
    use super::valid_name;

    #[test]
    fn listed_names_must_be_single_safe_segments() {
        for name in ["oss-system", "team_a", "app.v2"] {
            assert!(valid_name(name), "{name}");
        }
        for name in [
            "", ".", "..", "-x", ".hidden", "a/b", "a b", "x.lock", "a?b",
        ] {
            assert!(!valid_name(name), "{name:?}");
        }
    }
}
