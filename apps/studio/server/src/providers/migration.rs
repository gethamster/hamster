use super::*;
use axum::{
    Json, Router,
    extract::State,
    http::HeaderMap,
    routing::{get, post},
};
use serde::Deserialize;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/internal/providers/migrations", get(pending))
        .route("/internal/providers/migrate", post(migrate))
}
async fn owner(state: &AppState, headers: &HeaderMap) -> AppResult<()> {
    let caller = crate::agent_access::principal_auth(state, headers).await?;
    let expected =
        studio_core::env::var("SYSTEM_OWNER_SUBJECT").map_err(|_| AppError::Forbidden)?;
    if caller.subject() != expected {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
async fn pending(State(state): State<AppState>, headers: HeaderMap) -> AppResult<Json<Value>> {
    owner(&state, &headers).await?;
    let members:Vec<Uuid>=sqlx::query_scalar("SELECT user_id FROM member_coding_subscriptions WHERE codex_saved_at IS NOT NULL ORDER BY user_id LIMIT 100").fetch_all(&state.pool).await?;
    Ok(Json(json!({"members":members})))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Migration {
    user_id: Uuid,
    auth_json: Option<String>,
}
async fn migrate(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Migration>,
) -> AppResult<Json<Value>> {
    owner(&state, &headers).await?;
    let _guard = mutations::guard().await?;
    import_legacy(&state.pool, input.user_id).await?;
    let legacy=sqlx::query("SELECT * FROM provider_connections WHERE tenant_id=$1 AND owner_user_id=$2 AND legacy_kind='codex' AND state='pending' AND revision=1")
        .bind(tenant()?).bind(input.user_id).fetch_optional(&state.pool).await?;
    let Some(legacy) = legacy else {
        let retained: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM provider_connections WHERE tenant_id=$1 AND owner_user_id=$2 AND legacy_kind='codex' AND state<>'revoked')")
            .bind(tenant()?).bind(input.user_id).fetch_one(&state.pool).await?;
        return Ok(Json(json!({"migrated":!retained})));
    };
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT codex_handoff FROM member_coding_subscriptions WHERE user_id=$1",
    )
    .bind(input.user_id)
    .fetch_optional(&state.pool)
    .await?
    .flatten();
    let Some(auth) = input.auth_json.or(stored) else {
        return Ok(Json(json!({"migrated":false,"reconnect":true})));
    };
    if auth.len() > 65_536 {
        return Err(AppError::Forbidden);
    }
    let id: Uuid = legacy.get("id");
    let prepared =
        credentials::prepare("codex", "subscription", &[("authJson".into(), auth)].into())?;
    let config = json!(prepared.public);
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if row.get::<String, _>("state") != "pending" || row.get::<i64, _>("revision") != 1 {
        return Ok(Json(json!({"migrated":false})));
    }
    mutations::connect(&state, input.user_id, &row, prepared).await?;
    sqlx::query("UPDATE provider_connections SET provider_name=$2,profile_name=$3,public_config=$4,legacy_kind=NULL,state='active',selected=false,revision=revision+1 WHERE id=$1")
        .bind(id).bind(system_provider_library::connection_name(&id.simple().to_string())).bind(system_provider_library::profile_name(&id.simple().to_string())).bind(config).execute(&mut *tx).await?;
    sqlx::query("UPDATE member_coding_subscriptions SET codex_saved_at=NULL,codex_handoff=NULL,codex_revision=codex_revision+1 WHERE user_id=$1").bind(input.user_id).execute(&mut *tx).await?;
    tx.commit().await?;
    mutations::activate_migrated(&state, id).await?;
    Ok(Json(json!({"migrated":true})))
}
