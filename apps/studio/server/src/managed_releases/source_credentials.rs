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
    let scope = authorize_source_service(&state, &tenant, &backend, &headers, true).await?;
    let project = scope.project;
    let org = scope.org;
    if scope
        .repository_id
        .as_deref()
        .is_some_and(|id| id != input.repository_id)
    {
        return Err(AppError::Forbidden);
    }
    let selected_repository = scope
        .repository_id
        .as_deref()
        .or_else(|| scope.preparation.then_some(input.repository_id.as_str()));
    if let Some(source) = selected_source(&state, org, project, selected_repository).await?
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

#[derive(sqlx::FromRow)]
pub(super) struct ServiceScope {
    pub(super) project: Uuid,
    pub(super) org: Uuid,
    pub(super) credentials_project: Uuid,
    pub(super) repository_id: Option<String>,
    pub(super) preparation: bool,
}

pub(super) async fn authorize_service(
    state: &AppState,
    tenant: &str,
    backend: &str,
    headers: &HeaderMap,
) -> AppResult<ServiceScope> {
    authorize_source_service(state, tenant, backend, headers, false).await
}

async fn authorize_source_service(
    state: &AppState,
    tenant: &str,
    backend: &str,
    headers: &HeaderMap,
    preparation: bool,
) -> AppResult<ServiceScope> {
    let mapped: Option<ServiceScope> = sqlx::query_as("SELECT owner.id AS project,owner.org_id AS org,s.credentials_project_id AS credentials_project,s.repository_id,false AS preparation FROM source_release_scopes s JOIN projects owner ON owner.id=s.project_id AND owner.archived_at IS NULL JOIN projects credentials ON credentials.id=s.credentials_project_id AND credentials.org_id=owner.org_id WHERE s.backend_tenant_id=$1 AND s.backend_project_id=$2")
        .bind(tenant).bind(backend).fetch_optional(&state.pool).await?;
    let mut scope = if let Some(scope) = mapped {
        scope
    } else {
        let rows: Vec<ServiceScope> = sqlx::query_as("SELECT id AS project,org_id AS org,id AS credentials_project,NULL::text AS repository_id,false AS preparation FROM projects WHERE archived_at IS NULL AND ((backend_tenant_id=$1 AND backend_project_id=$2) OR (org_id::text=$1 AND id::text=$2 AND backend_project_id IS NULL)) LIMIT 2")
            .bind(tenant).bind(backend).fetch_all(&state.pool).await?;
        let [scope] = <[ServiceScope; 1]>::try_from(rows).map_err(|_| AppError::Unauthorized)?;
        scope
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
        scope.preparation = true;
        return Ok(scope);
    }
    if !client::token_for(scope.org, tenant, backend)?
        .as_deref()
        .is_some_and(equal)
    {
        return Err(AppError::Unauthorized);
    }
    Ok(scope)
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
    let scope = authorize_service(&state, &tenant, &backend, &headers).await?;
    let source = selected_source(
        &state,
        scope.org,
        scope.project,
        scope.repository_id.as_deref(),
    )
    .await?
    .ok_or(AppError::Forbidden)?;
    if source["provider"] != "our_git"
        || source["repositoryId"] != input.repository_id
        || source["remote"] != input.remote
        || source["branch"] != input.branch
    {
        return Err(AppError::Forbidden);
    }
    let approved: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM source_merged_revisions WHERE project_id IN ($1,$6) AND provider='our_git' AND repository_id=$2 AND branch_ref=$3 AND commit_sha=$4 AND tree_sha=$5)")
        .bind(scope.project).bind(input.repository_id).bind(format!("refs/heads/{}",input.branch))
        .bind(input.commit_sha).bind(input.tree_sha).bind(scope.credentials_project)
        .fetch_one(&state.pool).await?;
    Ok(Json(json!({"approved":approved})))
}
