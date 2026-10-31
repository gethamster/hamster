use super::*;
use crate::auth::CurrentUser;
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use sqlx::Row;
fn cfg(config: &Option<config::Config>) -> AppResult<config::Config> {
    config
        .clone()
        .ok_or_else(|| AppError::Unavailable("Hosted model access is not configured.".into()))
}
fn private(value: Value) -> Response {
    let mut r = Json(value).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    r
}
fn fields(value: &Value, allowed: &[&str]) -> AppResult<()> {
    if value
        .as_object()
        .is_none_or(|m| m.keys().any(|k| !allowed.contains(&k.as_str())))
    {
        Err(AppError::Forbidden)
    } else {
        Ok(())
    }
}
pub fn router() -> Router<AppState> {
    router_with_configs(
        config::from_env().ok().flatten(),
        vertex::from_env().ok().flatten(),
    )
}
#[cfg(test)]
pub(super) fn router_with_config(config: Option<config::Config>) -> Router<AppState> {
    router_with_configs(config, None)
}
pub(super) fn router_with_configs(
    config: Option<config::Config>,
    native: Option<vertex::Config>,
) -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/organizations/{org}/model-connections",
            get(list).post(create),
        )
        .route(
            "/api/v1/organizations/{org}/model-connections/{id}",
            post(change),
        )
        .route("/internal/models/claim", post(claim))
        .route("/internal/models/authorize", post(authorize))
        .route("/internal/models/complete", post(complete))
        .route("/internal/models/connections/enroll", post(enroll))
        .layer(DefaultBodyLimit::max(16_384))
        .layer(Extension(config))
        .layer(Extension(native))
}
async fn list(
    State(state): State<AppState>,
    Extension(config): Extension<Option<config::Config>>,
    Extension(native): Extension<Option<vertex::Config>>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
) -> AppResult<Response> {
    let mut tx = state.pool.begin().await?;
    connections::admin(&state, &mut tx, user.user_id, org).await?;
    let rows = sqlx::query(
        "SELECT * FROM model_connections WHERE org_id=$1 ORDER BY provider,created_at,id LIMIT 100",
    )
    .bind(org)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let providers = available_providers(config.is_some(), native.is_some());
    Ok(private(
        json!({"connections":rows.iter().map(connections::projection).collect::<Vec<_>>(),"configured":!providers.is_empty(),"providers":providers}),
    ))
}
async fn create(
    State(state): State<AppState>,
    Extension(config): Extension<Option<config::Config>>,
    Extension(native): Extension<Option<vertex::Config>>,
    user: CurrentUser,
    Path(org): Path<Uuid>,
    Json(args): Json<Value>,
) -> AppResult<Response> {
    fields(&args, &["provider", "label", "operationId"])?;
    let provider = text(&args, "provider", 128)?;
    route(provider)?;
    if provider == vertex::PROVIDER {
        let cfg = native.ok_or(AppError::Forbidden)?;
        return Ok(private(
            vertex::create(&state, &cfg, user.user_id, org, &args).await?,
        ));
    }
    let cfg = cfg(&config)?;
    let label = text(&args, "label", 120)?.trim();
    if label.is_empty() {
        return Err(AppError::Forbidden);
    }
    // Browser supplies only an operation identity and display fields. No cloud/provider binding.
    let id = id(&args, "operationId")?;
    let mut tx = state.pool.begin().await?;
    connections::admin(&state, &mut tx, user.user_id, org).await?;
    sqlx::query("INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,authorized_by) VALUES($1,$2,$3,$4,'customer',$5,$6) ON CONFLICT(id) DO NOTHING").bind(id).bind(org).bind(&cfg.tenant).bind(provider).bind(label).bind(user.user_id).execute(&mut *tx).await?;
    let row = sqlx::query("SELECT * FROM model_connections WHERE id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if row.get::<Uuid, _>("org_id") != org
        || row.get::<String, _>("provider") != provider
        || row.get::<String, _>("label") != label
        || row.get::<String, _>("ownership") != "customer"
    {
        return Err(AppError::Conflict(
            "Connection operation identity was reused.".into(),
        ));
    }
    tx.commit().await?;
    Ok(private(connections::projection(&row)))
}

fn available_providers(hosted: bool, native: bool) -> Vec<&'static str> {
    let mut providers = Vec::new();
    if hosted {
        providers.extend(["openai.responses", "anthropic.messages", vertex::PROVIDER]);
    }
    if native {
        if !providers.contains(&vertex::PROVIDER) {
            providers.push(vertex::PROVIDER);
        }
    }
    providers
}
async fn change(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, id)): Path<(Uuid, Uuid)>,
    Json(args): Json<Value>,
) -> AppResult<Response> {
    fields(&args, &["action", "revision"])?;
    let mut tx = state.pool.begin().await?;
    connections::admin(&state, &mut tx, user.user_id, org).await?;
    let row = sqlx::query("SELECT * FROM model_connections WHERE id=$1 AND org_id=$2 FOR UPDATE")
        .bind(id)
        .bind(org)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
    if row.get::<i64, _>("revision") != number(&args, "revision")? {
        return Err(AppError::Conflict("Reload the changed connection.".into()));
    }
    match text(&args, "action", 16)? {
        "select" if row.get::<String, _>("state") == "active" => {
            sqlx::query("UPDATE model_connections SET is_default=false WHERE org_id=$1 AND provider=$2 AND is_default").bind(org).bind(row.get::<String,_>("provider")).execute(&mut *tx).await?;
            sqlx::query("UPDATE model_connections SET is_default=true,authorized_by=$2,updated_at=now() WHERE id=$1").bind(id).bind(user.user_id).execute(&mut *tx).await?;
        }
        "revoke" => {
            sqlx::query("UPDATE model_connections SET state='revoked',is_default=false,revision=revision+1,updated_at=now() WHERE id=$1 AND state<>'revoked'").bind(id).execute(&mut *tx).await?;
        }
        _ => return Err(AppError::Forbidden),
    }
    let row = sqlx::query("SELECT * FROM model_connections WHERE id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(private(connections::projection(&row)))
}
async fn claim(
    State(state): State<AppState>,
    Extension(config): Extension<Option<config::Config>>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> AppResult<Response> {
    let cfg = cfg(&config)?;
    cfg.authenticate(&headers)?;
    fields(
        &args,
        &[
            "tenant_id",
            "permit",
            "route",
            "model_id",
            "wire_sha256",
            "input_bytes",
            "max_output_tokens",
        ],
    )?;
    Ok(private(permits::claim(&state, &cfg, &args).await?))
}
async fn authorize(
    State(state): State<AppState>,
    Extension(config): Extension<Option<config::Config>>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> AppResult<Response> {
    let cfg = cfg(&config)?;
    cfg.authenticate(&headers)?;
    fields(
        &args,
        &[
            "tenant_id",
            "call_id",
            "lease_id",
            "connection_id",
            "connection_revision",
        ],
    )?;
    Ok(private(permits::authorize(&state, &cfg, &args).await?))
}
async fn complete(
    State(state): State<AppState>,
    Extension(config): Extension<Option<config::Config>>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> AppResult<Response> {
    let cfg = cfg(&config)?;
    cfg.authenticate(&headers)?;
    fields(
        &args,
        &[
            "tenant_id",
            "call_id",
            "lease_id",
            "connection_id",
            "connection_revision",
            "outcome",
            "output_bytes",
            "input_tokens",
            "output_tokens",
        ],
    )?;
    Ok(private(permits::complete(&state, &cfg, &args).await?))
}
async fn enroll(
    State(state): State<AppState>,
    Extension(config): Extension<Option<config::Config>>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> AppResult<Response> {
    let cfg = cfg(&config)?;
    cfg.authenticate(&headers)?;
    fields(
        &args,
        &[
            "tenant_id",
            "organization_id",
            "connection_id",
            "connection_revision",
            "provider",
            "ownership",
            "enrollment_id",
            "google_subject",
            "exchange_verified_at",
            "inference_verified_at",
        ],
    )?;
    Ok(private(connections::enroll(&state, &cfg, &args).await?))
}
