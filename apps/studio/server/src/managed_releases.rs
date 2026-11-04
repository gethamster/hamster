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
mod client;
#[cfg(test)]
mod tests;

pub fn router() -> Router<AppState> {
    Router::new().route(
        "/api/v1/admin/organizations/{org}/projects/{project}/releases",
        get(overview),
    )
}

async fn overview(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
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
    let Some(client) = (match binding {
        (Some(tenant), Some(backend)) => client::Client::configured(org, &tenant, &backend)?,
        _ => None,
    }) else {
        return Ok(Json(
            json!({"available":false,"configuration":null,"builds":[]}),
        ));
    };
    let (configuration, builds) =
        tokio::try_join!(client.get("configuration"), client.get("builds"))?;
    let configuration = if configuration.is_null() {
        Value::Null
    } else {
        json!({
            "mode":configuration["mode"], "revision":configuration["revision"], "recipe":configuration["recipe"],
            "platform":configuration["platform"], "requiredChecks":configuration["required_checks"],
            "source":{"provider":configuration["source"]["provider"],"repositoryId":configuration["source"]["repository_id"],"branch":configuration["source"]["branch"]}
        })
    };
    Ok(Json(
        json!({"available":true,"configuration":configuration,"builds":builds}),
    ))
}
