//! Optional managed Releases settings; installation Updates remain separate.
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::get,
};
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
) -> AppResult<Json<Value>> {
    if build.len() != 64 || !build.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(AppError::NotFound);
    }
    let client = client_for(&state, &user, org, project)
        .await?
        .ok_or_else(|| {
            AppError::Unavailable("Managed Releases is not configured for this project.".into())
        })?;
    Ok(Json(client.get_segments(&["builds", &build]).await?))
}

async fn overview(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    let Some(client) = client_for(&state, &user, org, project).await? else {
        return Ok(Json(
            json!({"available":false,"configuration":null,"builds":[]}),
        ));
    };
    let (configuration, builds, capabilities, source) = tokio::try_join!(
        client.get("configuration"),
        client.get("builds"),
        client.get("capabilities"),
        selected_source(&state, org, project)
    )?;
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
        json!({"available":true,"configuration":projection(&configuration),"configurationEditable":client.configuration_editable,"builds":builds,"source":source,"publicationAvailable":capabilities["publication"]==true,"postBuildAvailable":capabilities["post_build"]==true,"variablesChanged":client.configuration_editable && variables_changed}),
    ))
}

async fn client_for(
    state: &AppState,
    user: &CurrentUser,
    org: Uuid,
    project: Uuid,
) -> AppResult<Option<client::Client>> {
    state
        .authz
        .check(user.user_id, org, org, "manage_org")
        .await?;
    let row = sqlx::query(
        "SELECT backend_tenant_id,backend_project_id FROM projects WHERE id=$1 AND org_id=$2",
    )
    .bind(project)
    .bind(org)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    let binding: (Option<String>, Option<String>) =
        (row.get("backend_tenant_id"), row.get("backend_project_id"));
    match binding {
        (Some(tenant), Some(backend)) => client::Client::configured(org, &tenant, &backend),
        (None, None) => client::Client::configured(org, &org.to_string(), &project.to_string()),
        _ => Ok(None),
    }
}

async fn selected_source(state: &AppState, org: Uuid, project: Uuid) -> AppResult<Option<Value>> {
    let own: Option<(Uuid, String, String, Value)> = sqlx::query_as("SELECT r.id,r.full_name,r.base_branch,p.public_config FROM our_git_repositories r JOIN provider_connections p ON p.id=r.id WHERE r.project_id=$1 AND r.selected AND p.org_id=$2 AND p.state='active'")
        .bind(project).bind(org).fetch_optional(&state.pool).await?;
    if let Some((id, name, branch, public)) = own {
        return Ok(Some(
            json!({"provider":"our_git","repositoryId":id.to_string(),"name":name,"branch":branch,"remote":public["remote"]}),
        ));
    }
    let rows: Vec<(i64,String,String)> = sqlx::query_as("SELECT repository_id,full_name,COALESCE(base_branch,default_branch) FROM project_repositories WHERE project_id=$1 AND org_id=$2 AND NOT EXISTS(SELECT 1 FROM our_git_repositories WHERE project_id=$1 AND selected) ORDER BY repository_id LIMIT 2")
        .bind(project).bind(org).fetch_all(&state.pool).await?;
    Ok(match rows.as_slice() {
        [(id, name, branch)] => Some(
            json!({"provider":"github","repositoryId":id.to_string(),"name":name,"branch":branch,"remote":format!("https://github.com/{name}.git")}),
        ),
        _ => None,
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
