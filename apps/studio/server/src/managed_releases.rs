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
mod artifacts;
mod client;
mod mutations;
mod source_credentials;
#[cfg(test)]
mod tests;

pub fn router() -> Router<AppState> {
    Router::new()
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
    let (configuration, builds) =
        tokio::try_join!(client.get("configuration"), client.get("builds"))?;
    Ok(Json(
        json!({"available":true,"configuration":projection(&configuration),"builds":builds}),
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

fn projection(configuration: &Value) -> Value {
    if configuration.is_null() {
        Value::Null
    } else {
        json!({
            "mode":configuration["mode"], "revision":configuration["revision"], "recipe":configuration["recipe"],
            "platform":configuration["platform"], "requiredChecks":configuration["required_checks"],
            "source":{"provider":configuration["source"]["provider"],"repositoryId":configuration["source"]["repository_id"],"branch":configuration["source"]["branch"]}
        })
    }
}
