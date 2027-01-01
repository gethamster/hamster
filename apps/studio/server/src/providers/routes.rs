use super::*;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::header,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;

pub fn router() -> Router<AppState> {
    Router::new()
        .merge(super::oauth::router())
        .merge(super::migration::router())
        .route("/api/v1/provider-library", get(library))
        .route("/api/v1/providers", get(list).post(mutations::create))
        .route("/api/v1/providers/{id}", post(change))
        .route(
            "/api/v1/providers/{id}/credentials",
            post(mutations::replace),
        )
        .layer(DefaultBodyLimit::max(131_072))
}
pub(super) fn response(value: Value) -> Response {
    let mut response = Json(value).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-store".parse().expect("static header"),
    );
    response
}
async fn library(State(state): State<AppState>, user: CurrentUser) -> AppResult<Response> {
    let mut providers = system_provider_library::catalog();
    providers.retain(|entry| super::used_for_coding(entry.id));
    if !crate::provider_models::endpoints::available().await {
        providers.retain(|entry| entry.id != "openai-compatible");
    }
    if !crate::provider_models::endpoints::enabled() {
        for entry in &mut providers {
            if entry.id == "openai-compatible" {
                for method in &mut entry.methods {
                    method.fields.retain(|field| field.id != "transport");
                }
            }
        }
    }
    Ok(response(
        json!({"providers":providers,"canManageInstance":instance_admin(&state,&user).await?}),
    ))
}
async fn list(State(state): State<AppState>, user: CurrentUser) -> AppResult<Response> {
    import_legacy(&state.pool, user.user_id).await?;
    let rows=sqlx::query("SELECT * FROM provider_connections p WHERE tenant_id=$1 AND library_id NOT IN ('our-git','tailcat','dagger') AND (scope='instance' OR (scope='personal' AND owner_user_id=$2) OR (scope='organization' AND EXISTS(SELECT 1 FROM memberships WHERE org_id=p.org_id AND user_id=$2 AND active))) AND state<>'revoked' ORDER BY created_at,id")
        .bind(tenant()?).bind(user.user_id).fetch_all(&state.pool).await?;
    let mut connections = Vec::new();
    for row in rows {
        let can_manage = repository::can_manage(&state, &user, &row).await?;
        connections.push(repository::projection(&row, can_manage));
    }
    Ok(response(
        json!({"connections":connections,"canManageInstance":instance_admin(&state,&user).await?}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    action: String,
    revision: i64,
}
async fn change(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(args): Json<Change>,
) -> AppResult<Response> {
    let guard = mutations::guard().await?;
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 AND tenant_id=$2")
        .bind(id)
        .bind(tenant()?)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    if matches!(
        row.get::<String, _>("library_id").as_str(),
        "our-git" | "tailcat" | "dagger"
    ) {
        return Err(AppError::Forbidden);
    }
    if !repository::can_manage(&state, &user, &row).await? {
        return Err(AppError::Forbidden);
    }
    if row.get::<i64, _>("revision") != args.revision {
        return Err(AppError::Conflict(
            "This provider changed. Reload the page and try again.".into(),
        ));
    }
    match args.action.as_str() {
        "select" if row.get::<String, _>("state") == "active" => {
            mutations::select(&state, &user, &row).await?
        }
        "revoke" => {
            drop(guard);
            mutations::revoke(&state, &user, row).await?;
        }
        _ => return Err(AppError::Forbidden),
    }
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    Ok(response(repository::projection(&row, true)))
}
