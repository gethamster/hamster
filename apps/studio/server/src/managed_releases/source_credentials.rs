//! Scoped, short-lived source access for the release control service only.
use super::*;
use axum::http::{HeaderMap, header};
use serde::Deserialize;
use sha2::{Digest, Sha384};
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
    let selected = crate::github::authority::SelectedRepository::load(
        &state.pool,
        org,
        project,
        Some(repository_id),
    )
    .await?
    .pop()
    .ok_or(AppError::Forbidden)?;
    let name = &selected.binder.full_name;
    if input.remote != format!("https://github.com/{name}.git") || input.branch != selected.branch {
        return Err(AppError::Forbidden);
    }
    let grant = selected.binder.grant()?;
    let token = crate::github::GitHubApp::configured()
        .await?
        .source_token(&grant)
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
pub(crate) struct ServiceScope {
    pub(crate) project: Uuid,
    pub(crate) org: Uuid,
    pub(crate) credentials_project: Uuid,
    pub(super) repository_id: Option<String>,
    pub(crate) preparation: bool,
}

pub(super) async fn authorize_service(
    state: &AppState,
    tenant: &str,
    backend: &str,
    headers: &HeaderMap,
) -> AppResult<ServiceScope> {
    authorize_source_service(state, tenant, backend, headers, false).await
}

pub(crate) async fn authorize_source_service(
    state: &AppState,
    tenant: &str,
    backend: &str,
    headers: &HeaderMap,
    preparation: bool,
) -> AppResult<ServiceScope> {
    let mut scope = service_scope(&mut *state.pool.acquire().await?, tenant, backend).await?;
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    let equal = |expected: &str| {
        bool::from(Sha384::digest(supplied.as_bytes()).ct_eq(&Sha384::digest(expected.as_bytes())))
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

/// The Studio project a Releases scope names. It checks no credential.
pub(crate) async fn service_scope(
    db: &mut sqlx::PgConnection,
    tenant: &str,
    backend: &str,
) -> AppResult<ServiceScope> {
    let mapped: Option<ServiceScope> = sqlx::query_as("SELECT owner.id AS project,owner.org_id AS org,s.credentials_project_id AS credentials_project,s.repository_id,false AS preparation FROM source_release_scopes s JOIN projects owner ON owner.id=s.project_id AND owner.archived_at IS NULL JOIN projects credentials ON credentials.id=s.credentials_project_id AND credentials.org_id=owner.org_id WHERE s.backend_tenant_id=$1 AND s.backend_project_id=$2")
        .bind(tenant).bind(backend).fetch_optional(&mut *db).await?;
    if let Some(scope) = mapped {
        Ok(scope)
    } else {
        let rows: Vec<ServiceScope> = sqlx::query_as("SELECT id AS project,org_id AS org,id AS credentials_project,NULL::text AS repository_id,false AS preparation FROM projects WHERE archived_at IS NULL AND ((backend_tenant_id=$1 AND backend_project_id=$2) OR (org_id::text=$1 AND id::text=$2 AND backend_project_id IS NULL)) LIMIT 2")
            .bind(tenant).bind(backend).fetch_all(&mut *db).await?;
        let [scope] = <[ServiceScope; 1]>::try_from(rows).map_err(|_| AppError::Unauthorized)?;
        Ok(scope)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ApprovalRequest {
    repository_id: String,
    remote: String,
    branch: String,
    commit_sha: String,
    tree_sha: String,
    #[serde(default)]
    registered_runner: bool,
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
    let approved = accepted(
        &state.pool,
        scope.project,
        scope.credentials_project,
        &input.repository_id,
        &format!("refs/heads/{}", input.branch),
        &input.commit_sha,
        &input.tree_sha,
        input.registered_runner,
    )
    .await?;
    Ok(Json(json!({"approved":approved})))
}

/// A mirrored or imported revision can be on the release branch without a
/// reviewed Our Git submission. Only the latter may run on a registered Mac.
pub(crate) async fn accepted(
    db: impl sqlx::PgExecutor<'_>,
    project: Uuid,
    credentials_project: Uuid,
    repository: &str,
    branch: &str,
    commit: &str,
    tree: &str,
    registered: bool,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM source_merged_revisions m
        WHERE m.project_id IN ($1,$2) AND m.provider='our_git' AND m.repository_id=$3
        AND m.branch_ref=$4 AND m.commit_sha=$5 AND m.tree_sha=$6
        AND (NOT $7 OR EXISTS (SELECT FROM source_submissions s
            WHERE s.project_id=m.project_id AND s.repository_id::text=m.repository_id
              AND m.approval_reference='our_git:'||s.id::text AND s.state='merged'
              AND s.approved_by IS NOT NULL AND s.merge_sha=m.commit_sha)))",
    )
    .bind(project)
    .bind(credentials_project)
    .bind(repository)
    .bind(branch)
    .bind(commit)
    .bind(tree)
    .bind(registered)
    .fetch_one(db)
    .await?)
}
