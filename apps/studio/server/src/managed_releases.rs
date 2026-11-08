//! Optional managed Releases settings; installation Updates remain separate.
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
mod action_secrets;
mod artifacts;
mod build_secrets;
pub(crate) mod client;
mod mutations;
mod source_credentials;
#[cfg(test)]
mod tests;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/internal/managed-releases/{tenant}/{project}/source-approval", axum::routing::post(source_credentials::approval))
        .route("/internal/managed-releases/{tenant}/{project}/action-secrets", axum::routing::post(action_secrets::lease))
        .route("/internal/managed-releases/{tenant}/{project}/build-secrets", axum::routing::post(build_secrets::lease))
        .route("/internal/managed-releases/{tenant}/{project}/source-credential", axum::routing::post(source_credentials::lease))
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/releases",
            get(overview).put(mutations::save),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/releases/builds/{build}",
            get(build),
        )
        .route("/api/v1/admin/organizations/{org}/projects/{project}/releases/builds/{build}/artifacts/{digest}", get(artifacts::download))
}

async fn build(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, build)): Path<(Uuid, Uuid, String)>,
    Query(query): Query<RepositoryQuery>,
) -> AppResult<Json<Value>> {
    if build.len() != 64 || !build.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(AppError::NotFound);
    }
    let scope = resolve(&state, &user, org, project, &query).await?;
    let (client, _) = scope.configured(org)?.ok_or_else(unavailable)?;
    Ok(Json(client.get_segments(&["builds", &build]).await?))
}

async fn overview(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Query(query): Query<RepositoryQuery>,
) -> AppResult<Json<Value>> {
    let resolution = resolve(&state, &user, org, project, &query).await?;
    let Some((client, scope)) = resolution.configured(org)? else {
        return Ok(Json(
            json!({"available":false,"configuration":null,"builds":[],"repositories":resolution.repositories}),
        ));
    };
    let (configuration, builds, capabilities, source) = tokio::try_join!(
        client.get("configuration"),
        client.get("builds"),
        client.get("capabilities"),
        selected_source(&state, org, project, scope.repository_id.as_deref())
    )?;
    let project = scope.credentials_project_id;
    let mut connection = state.pool.acquire().await?;
    let current = crate::variables::build_snapshot(
        &mut connection,
        project,
        configuration["environment"].as_str().unwrap_or(""),
    )
    .await;
    let secrets = crate::variables::build_secrets_snapshot(
        &mut connection,
        project,
        configuration["environment"].as_str().unwrap_or(""),
    )
    .await?;
    let mut variables_changed = secrets
        != configuration
            .get("secrets")
            .cloned()
            .unwrap_or_else(|| json!({}))
        || current.map_or(true, |values| {
            json!(values)
                != configuration
                    .get("variables")
                    .cloned()
                    .unwrap_or_else(|| json!({}))
        });
    for phase in ["publication", "deployment"] {
        if let Some(saved) = configuration.get(phase).filter(|value| value.is_object()) {
            let current = crate::variables::binding_snapshot(
                &mut connection,
                project,
                configuration["environment"].as_str().unwrap_or(""),
                phase,
            )
            .await?;
            if saved.get("variables").cloned().unwrap_or_else(|| json!({})) != current["variables"]
                || saved.get("secrets").cloned().unwrap_or_else(|| json!({})) != current["secrets"]
            {
                variables_changed = true;
            }
        }
    }
    Ok(Json(
        json!({"available":true,"configuration":projection(&configuration),"configurationEditable":client.configuration_editable,"builds":builds,"source":source,"publicationAvailable":capabilities["publication"]==true,"postBuildAvailable":capabilities["post_build"]==true,"variablesChanged":client.configuration_editable && variables_changed,"repositoryId":scope.repository_id,"repositories":resolution.repositories}),
    ))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RepositoryQuery {
    repository_id: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Scope {
    repository_id: Option<String>,
    backend_tenant_id: String,
    backend_project_id: String,
    credentials_project_id: Uuid,
}

struct Resolution {
    selected: Option<Scope>,
    repositories: Vec<Value>,
    archived: bool,
}

impl Resolution {
    fn configured(&self, org: Uuid) -> AppResult<Option<(client::Client, &Scope)>> {
        let Some(scope) = self.selected.as_ref() else {
            return Ok(None);
        };
        let Some(mut client) =
            client::Client::configured(org, &scope.backend_tenant_id, &scope.backend_project_id)?
        else {
            return Ok(None);
        };
        client.configuration_editable &= !self.archived;
        Ok(Some((client, scope)))
    }
}

fn unavailable() -> AppError {
    AppError::Unavailable("Managed Releases is not configured for this repository.".into())
}

async fn resolve(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    project: Uuid,
    query: &RepositoryQuery,
) -> AppResult<Resolution> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    let row = sqlx::query("SELECT backend_tenant_id,backend_project_id,archived_at IS NOT NULL AS archived FROM projects WHERE id=$1 AND org_id=$2")
        .bind(project).bind(org).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    let archived: bool = row.get("archived");
    let scopes = sqlx::query_as::<_, Scope>("SELECT s.repository_id,s.backend_tenant_id,s.backend_project_id,s.credentials_project_id FROM source_release_scopes s JOIN projects owner ON owner.id=s.project_id JOIN projects credentials ON credentials.id=s.credentials_project_id AND credentials.org_id=owner.org_id WHERE owner.org_id=$2 AND (s.project_id=$1 OR ($3 AND s.credentials_project_id=$1)) ORDER BY s.repository_id")
        .bind(project).bind(org).bind(archived).fetch_all(&state.pool).await?;
    if !scopes.is_empty() {
        let repository_sources = sources(state, org, project).await?;
        let repositories = scopes.iter().filter_map(|scope| {
            let id = scope.repository_id.as_deref()?;
            let source = repository_sources.iter().find(|source| source["repositoryId"] == id);
            Some(json!({"repositoryId":id,"name":source.and_then(|source| source["name"].as_str()).unwrap_or(id)}))
        }).collect();
        let selected = match query.repository_id.as_deref() {
            Some(id) => Some(
                scopes
                    .into_iter()
                    .find(|scope| scope.repository_id.as_deref() == Some(id))
                    .ok_or(AppError::NotFound)?,
            ),
            None if scopes.len() == 1 => scopes.into_iter().next(),
            None => None,
        };
        return Ok(Resolution {
            selected,
            repositories,
            archived,
        });
    }
    if let Some(repository) = query.repository_id.as_deref() {
        let selected = selected_source(state, org, project, None).await?;
        if !selected.is_some_and(|source| source["repositoryId"] == repository) {
            return Err(AppError::NotFound);
        }
    }
    let binding: (Option<String>, Option<String>) =
        (row.get("backend_tenant_id"), row.get("backend_project_id"));
    let backend = match binding {
        (Some(tenant), Some(backend)) => Some((tenant, backend)),
        (None, None) => Some((org.to_string(), project.to_string())),
        _ => None,
    };
    Ok(Resolution {
        selected: backend.map(|(backend_tenant_id, backend_project_id)| Scope {
            repository_id: query.repository_id.clone(),
            backend_tenant_id,
            backend_project_id,
            credentials_project_id: project,
        }),
        repositories: Vec::new(),
        archived,
    })
}

async fn sources(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Vec<Value>> {
    let our_git: Vec<(Uuid, String, String, Value)> = sqlx::query_as("SELECT r.id,r.full_name,r.base_branch,p.public_config FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE r.project_id=$1 AND r.selected AND p.org_id=$2 AND p.library_id='our-git' AND p.state='active' ORDER BY r.full_name")
        .bind(project).bind(org).fetch_all(&state.pool).await?;
    if !our_git.is_empty() {
        return Ok(our_git.into_iter().map(|(id, name, branch, public)| {
            json!({"provider":"our_git","repositoryId":id.to_string(),"name":name,"branch":branch,"remote":public["remote"]})
        }).collect());
    }
    let github: Vec<(i64,String,String)> = sqlx::query_as("SELECT repository_id,full_name,COALESCE(base_branch,default_branch) FROM project_repositories WHERE project_id=$1 AND org_id=$2 AND NOT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$1 AND selected) ORDER BY full_name")
        .bind(project).bind(org).fetch_all(&state.pool).await?;
    Ok(github.into_iter().map(|(id, name, branch)| {
        json!({"provider":"github","repositoryId":id.to_string(),"name":name,"branch":branch,"remote":format!("https://github.com/{name}.git")})
    }).collect())
}

async fn selected_source(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    repository_id: Option<&str>,
) -> AppResult<Option<Value>> {
    let sources = sources(state, org, project).await?;
    Ok(match repository_id {
        Some(id) => sources
            .into_iter()
            .find(|source| source["repositoryId"] == id),
        None if sources.len() == 1 => sources.into_iter().next(),
        None => None,
    })
}

fn projection(configuration: &Value) -> Value {
    if configuration.is_null() {
        Value::Null
    } else {
        json!({
            "mode":configuration["mode"], "revision":configuration["revision"], "recipe":configuration["recipe"],
            "platform":configuration["platform"], "requiredChecks":configuration["required_checks"],
            "environment":configuration["environment"].as_str().unwrap_or(""),
            "publicationMethod":if configuration["publication"].is_object(){"recipe"}else{"destination"},
            "publicationSecretNames":configuration["publication"]["secrets"].as_object().map(|v|v.keys().collect::<Vec<_>>()).unwrap_or_default(),
            "deploymentSecretNames":configuration["deployment"]["secrets"].as_object().map(|v|v.keys().collect::<Vec<_>>()).unwrap_or_default(),
            "secretNames":configuration["secrets"].as_object().map(|values| values.keys().collect::<Vec<_>>()).unwrap_or_default(),
            "variableNames":configuration["variables"].as_object().map(|values| values.keys().collect::<Vec<_>>()).unwrap_or_default(),
            "source":{"provider":configuration["source"]["provider"],"repositoryId":configuration["source"]["repository_id"],"branch":configuration["source"]["branch"]}
        })
    }
}
