use super::*;
use axum::{
    Json, Router,
    extract::{Query, State},
    http::header,
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/models/settings", get(list).post(save))
        .route("/api/v1/models/catalog", get(models))
}
fn response(value: Value) -> Response {
    let mut result = Json(value).into_response();
    result.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-store".parse().expect("static header"),
    );
    result
}
async fn list(State(state): State<AppState>, user: CurrentUser) -> AppResult<Response> {
    let rows=sqlx::query("SELECT * FROM provider_connections WHERE tenant_id=$1 AND state<>'revoked' AND (scope='instance' OR (scope='personal' AND owner_user_id=$2)) ORDER BY label,id")
        .bind(tenant()?).bind(user.user_id).fetch_all(&state.pool).await?;
    let (usable, other): (Vec<_>, Vec<_>) = rows
        .iter()
        .partition(|row| compatible(&row.get::<String, _>("library_id")).is_some());
    let connections: Vec<_> = usable
        .iter()
        .map(|row| {
            let library: String = row.get("library_id");
            let reason = selection::hosted_provider_unusable_reason(&library)?;
            let mut connection = json!({
                "id": row.get::<Uuid, _>("id"),
                "libraryId": library,
                "name": row.get::<String, _>("label"),
                "scope": row.get::<String, _>("scope"),
                "state": row.get::<String, _>("state"),
                "selected": row.get::<bool, _>("selected"),
                "usable": reason.is_none(),
            });
            if let Some(reason) = reason {
                connection["unusableReason"] = json!(reason.code());
                connection["unusableMessage"] = json!(reason.message());
            }
            Ok(connection)
        })
        .collect::<AppResult<_>>()?;
    // Connected providers that cannot serve Studio's agent, so Models can say why they are missing.
    let unusable:Vec<_>=other.iter().filter_map(|row|{let entry=system_provider_library::entry(&row.get::<String,_>("library_id"))?;Some(json!({"name":row.get::<String,_>("label"),"scope":row.get::<String,_>("scope"),"category":entry.category}))}).collect();
    let rows=sqlx::query("SELECT role,scope,connection_id,model_id FROM provider_model_defaults WHERE tenant_id=$1 AND (scope='instance' OR owner_user_id=$2)")
        .bind(tenant()?).bind(user.user_id).fetch_all(&state.pool).await?;
    let defaults:Vec<_>=rows.iter().map(|row|json!({"role":row.get::<String,_>("role"),"scope":row.get::<String,_>("scope"),"connectionId":row.get::<Uuid,_>("connection_id"),"modelId":row.get::<String,_>("model_id")})).collect();
    Ok(response(
        json!({"defaults":defaults,"connections":connections,"unusable":unusable,"canManageInstance":instance_admin(&state,&user).await?,"installationDefault":selection::installation_default()?}),
    ))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Save {
    scope: String,
    role: String,
    connection_id: Option<Uuid>,
    model_id: Option<String>,
}
async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<Save>,
) -> AppResult<Response> {
    if !matches!(input.role.as_str(), "system" | "discovery" | "delivery")
        || !matches!(input.scope.as_str(), "personal" | "instance")
    {
        return Err(invalid("Choose a model role and access scope."));
    }
    if input.scope == "instance" && !instance_admin(&state, &user).await? {
        return Err(AppError::Forbidden);
    }
    let owner = (input.scope == "personal").then_some(user.user_id);
    match (input.connection_id, input.model_id) {
        (None, None) => {
            sqlx::query("DELETE FROM provider_model_defaults WHERE tenant_id=$1 AND scope=$2 AND owner_user_id IS NOT DISTINCT FROM $3 AND role=$4")
            .bind(tenant()?).bind(input.scope).bind(owner).bind(input.role).execute(&state.pool).await?;
        }
        (Some(id), Some(model)) => {
            let row = connection(&state, user.user_id, id).await?;
            if !selection::model_for_library(&row.get::<String, _>("library_id"), &model) {
                return Err(invalid(
                    "Enter an exact model ID supported by this provider.",
                ));
            }
            if input.scope == "instance" && row.get::<String, _>("scope") != "instance" {
                return Err(invalid("Instance defaults require an instance provider."));
            }
            if let Some(reason) =
                selection::hosted_provider_unusable_reason(&row.get::<String, _>("library_id"))?
            {
                return Err(reason.error());
            }
            sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,owner_user_id,role,connection_id,model_id,updated_by) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(tenant_id,scope,owner_user_id,role) DO UPDATE SET connection_id=EXCLUDED.connection_id,model_id=EXCLUDED.model_id,updated_by=EXCLUDED.updated_by,updated_at=now()")
                .bind(tenant()?).bind(input.scope).bind(owner).bind(input.role).bind(id).bind(model).bind(user.user_id).execute(&state.pool).await?;
        }
        _ => return Err(invalid("Choose both a provider and a model.")),
    }
    Ok(response(json!({"saved":true})))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Catalog {
    connection_id: Uuid,
}
async fn models(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(input): Query<Catalog>,
) -> AppResult<Response> {
    let row = connection(&state, user.user_id, input.connection_id).await?;
    let models = match row.get::<String, _>("library_id").as_str() {
        "openrouter" => catalog::openrouter().await?,
        "codex" => crate::providers::codex_models(&state, user.user_id).await?,
        _ => Vec::new(),
    };
    Ok(response(json!({"models":models})))
}
