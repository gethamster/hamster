//! Scoped, short-lived source access for the release control service only.
use super::*;
use axum::http::{HeaderMap, header};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    repository_id: String,
    remote: String,
    branch: String,
}

pub(super) async fn lease(
    State(state): State<AppState>,
    Path((tenant, backend)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<Request>,
) -> AppResult<(HeaderMap, Json<Value>)> {
    let (project, org) = authorize_service(&state, &tenant, &backend, &headers).await?;
    let repository_id = input
        .repository_id
        .parse::<i64>()
        .map_err(|_| AppError::Forbidden)?;
    let row:Option<(i64,String,String)>=sqlx::query_as("SELECT installation_id,full_name,COALESCE(base_branch,default_branch) FROM project_repositories WHERE project_id=$1 AND org_id=$2 AND repository_id=$3 AND NOT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$1 AND selected)")
        .bind(project).bind(org).bind(repository_id).fetch_optional(&state.pool).await?;
    let (installation, name, branch) = row.ok_or(AppError::Forbidden)?;
    if input.remote != format!("https://github.com/{name}.git") || input.branch != branch {
        return Err(AppError::Forbidden);
    }
    let token = crate::github::GitHubApp::configured()?
        .source_token(installation as u64, repository_id as u64)
        .await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok((
        headers,
        Json(json!({"token":token.token,"expires_at":token.expires_at})),
    ))
}

pub(super) async fn authorize_service(
    state: &AppState,
    tenant: &str,
    backend: &str,
    headers: &HeaderMap,
) -> AppResult<(Uuid, Uuid)> {
    let rows:Vec<(Uuid,Uuid)>=sqlx::query_as("SELECT id,org_id FROM projects WHERE (backend_tenant_id=$1 AND backend_project_id=$2) OR (org_id::text=$1 AND id::text=$2 AND backend_project_id IS NULL) LIMIT 2")
        .bind(tenant).bind(backend).fetch_all(&state.pool).await?;
    let [(project, org)] = rows.as_slice() else {
        return Err(AppError::Unauthorized);
    };
    let expected = client::token_for(*org, tenant, backend)?.ok_or(AppError::Unauthorized)?;
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    if !bool::from(Sha256::digest(supplied.as_bytes()).ct_eq(&Sha256::digest(expected.as_bytes())))
    {
        return Err(AppError::Unauthorized);
    }
    Ok((*project, *org))
}
