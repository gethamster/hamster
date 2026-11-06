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
    let (project, org) =
        authorize_source_service(&state, &tenant, &backend, &headers, true).await?;
    if let Some(source) = selected_source(&state, org, project).await?
        && source["provider"] == "our_git"
    {
        if source["repositoryId"] != input.repository_id
            || source["remote"] != input.remote
            || source["branch"] != input.branch
        {
            return Err(AppError::Forbidden);
        }
        let token = studio_core::env::var("STUDIO_OUR_GIT_READ_TOKEN").map_err(|_| {
            AppError::Unavailable("Our Git release read access is not configured.".into())
        })?;
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        return Ok((
            headers,
            Json(
                json!({"token":token,"expires_at":chrono::Utc::now()+chrono::Duration::minutes(10)}),
            ),
        ));
    }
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
    authorize_source_service(state, tenant, backend, headers, false).await
}

async fn authorize_source_service(
    state: &AppState,
    tenant: &str,
    backend: &str,
    headers: &HeaderMap,
    preparation: bool,
) -> AppResult<(Uuid, Uuid)> {
    let rows:Vec<(Uuid,Uuid)>=sqlx::query_as("SELECT id,org_id FROM projects WHERE (backend_tenant_id=$1 AND backend_project_id=$2) OR (org_id::text=$1 AND id::text=$2 AND backend_project_id IS NULL) LIMIT 2")
        .bind(tenant).bind(backend).fetch_all(&state.pool).await?;
    let [(project, org)] = rows.as_slice() else {
        return Err(AppError::Unauthorized);
    };
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    let equal = |expected: &str| {
        bool::from(Sha256::digest(supplied.as_bytes()).ct_eq(&Sha256::digest(expected.as_bytes())))
    };
    if preparation && client::preparation_token().as_deref().is_some_and(equal) {
        return Ok((*project, *org));
    }
    if !client::token_for(*org, tenant, backend)?
        .as_deref()
        .is_some_and(equal)
    {
        return Err(AppError::Unauthorized);
    }
    Ok((*project, *org))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApprovalRequest {
    repository_id: String,
    remote: String,
    branch: String,
    commit_sha: String,
    tree_sha: String,
}

/// A branch push alone is not a Source approval.
pub(super) async fn approval(
    State(state): State<AppState>,
    Path((tenant, backend)): Path<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<ApprovalRequest>,
) -> AppResult<Json<Value>> {
    let (project, org) = authorize_service(&state, &tenant, &backend, &headers).await?;
    let source = selected_source(&state, org, project)
        .await?
        .ok_or(AppError::Forbidden)?;
    if source["provider"] != "our_git"
        || source["repositoryId"] != input.repository_id
        || source["remote"] != input.remote
        || source["branch"] != input.branch
    {
        return Err(AppError::Forbidden);
    }
    let approved: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM source_merged_revisions WHERE project_id=$1 AND provider='our_git' AND repository_id=$2 AND branch_ref=$3 AND commit_sha=$4 AND tree_sha=$5)")
        .bind(project).bind(input.repository_id).bind(format!("refs/heads/{}",input.branch)).bind(input.commit_sha).bind(input.tree_sha).fetch_one(&state.pool).await?;
    Ok(Json(json!({"approved":approved})))
}
