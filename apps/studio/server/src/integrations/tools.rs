//! Narrow agent capabilities. The document is fixed by the verified conversation,
//! never selected by a model-provided user or document identifier.
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::HeaderMap,
    routing::post,
};
use serde::Deserialize;
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/internal/agent/conversations/{id}/document", post(read))
        .route(
            "/internal/agent/conversations/{id}/document/edits",
            post(edit),
        )
}
#[derive(Deserialize)]
struct Claims {
    exp: u64,
    iat: u64,
    sub: String,
    organization_id: Uuid,
    conversation_id: Uuid,
    actor_id: Uuid,
    #[serde(default)]
    external_grant_id: Option<Uuid>,
    session_id: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Edit {
    operation_id: String,
    expected_sequence: i64,
    find: String,
    replacement: String,
}
struct Target {
    state: AppState,
    actor: Uuid,
    document: Uuid,
    // Held until this immediate read/edit finishes; revocation waits for it.
    _guard: Option<crate::agent_access::OperationGuard>,
}
async fn target(
    state: &AppState,
    headers: &HeaderMap,
    id: Uuid,
    action: &str,
) -> AppResult<Target> {
    let secret = state
        .config
        .adam_service_secret
        .as_deref()
        .ok_or(AppError::Unauthorized)?;
    if secret.len() < 32 {
        return Err(AppError::Unauthorized);
    }
    let token = headers
        .get("x-adam-tool-assertion")
        .and_then(|v| v.to_str().ok())
        .filter(|s| s.len() <= 4096)
        .ok_or(AppError::Unauthorized)?;
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
    validation.set_issuer(&["adam"]);
    validation.set_audience(&["foundry-tools"]);
    validation.leeway = 0;
    let claims = jsonwebtoken::decode::<Claims>(
        token,
        &jsonwebtoken::DecodingKey::from_secret(secret.as_bytes()),
        &validation,
    )
    .map_err(|_| AppError::Unauthorized)?
    .claims;
    let now = chrono::Utc::now().timestamp().max(0) as u64;
    if claims.conversation_id != id
        || claims.sub != format!("foundry:{}:{id}", claims.organization_id)
        || claims.iat > now
        || claims.exp <= claims.iat
        || claims.exp - claims.iat > 90
    {
        return Err(AppError::Unauthorized);
    }
    let guard = match claims.external_grant_id {
        Some(grant) => Some(crate::agent_access::operation_guard(state, grant).await?),
        None => None,
    };
    let state = if let Some(grant_id) = claims.external_grant_id {
        let grant = crate::agent_access::active_grant(state, grant_id).await?;
        if grant.actor_id != claims.actor_id || grant.org_id != claims.organization_id {
            return Err(AppError::Forbidden);
        }
        AppState {
            authz: std::sync::Arc::new(state.authz.within_project(
                grant.org_id,
                grant.project_id,
                grant.id,
            )),
            ..state.clone()
        }
    } else {
        state.clone()
    };
    let row=sqlx::query("SELECT c.thread_id,r.kind FROM agent_conversations c JOIN resources r ON r.id=c.thread_id AND r.org_id=c.org_id WHERE c.id=$1 AND c.org_id=$2 AND c.adam_session_id=$3").bind(id).bind(claims.organization_id).bind(&claims.session_id).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
    if row.get::<String, _>("kind") != "document" {
        return Err(AppError::Forbidden);
    }
    let document = row.get("thread_id");
    super::conversations::load(&state, claims.actor_id, id, "comment").await?;
    state
        .authz
        .check(claims.actor_id, claims.organization_id, document, action)
        .await?;
    Ok(Target {
        state,
        actor: claims.actor_id,
        document,
        _guard: guard,
    })
}
async fn read(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> AppResult<Json<Value>> {
    let target = target(&state, &headers, id, "read").await?;
    Ok(Json(
        crate::documents::project(&target.state, target.actor, target.document).await?,
    ))
}
async fn edit(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(input): Json<Edit>,
) -> AppResult<Json<Value>> {
    let target = target(&state, &headers, id, "edit").await?;
    super::operations::validate_operation(&input.operation_id)?;
    Ok(Json(
        crate::documents::apply_text_edit_operation(
            &target.state,
            target.actor,
            target.document,
            input.expected_sequence,
            &input.find,
            &input.replacement,
            &input.operation_id,
        )
        .await?,
    ))
}
