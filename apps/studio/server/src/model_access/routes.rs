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
    let native = vertex::from_env().ok().flatten();
    let hosted = config::from_env().ok().flatten().or_else(|| {
        native
            .as_ref()
            .filter(|cfg| cfg.brokered)
            .map(|cfg| cfg.admission.clone())
    });
    router_with_configs(hosted, native)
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
        .route("/internal/agent/model/authorize", post(authorize_sandbox))
        .route("/api/models/vertex-token", post(super::sessions::issue))
        .route("/internal/models/claim", post(claim))
        .route("/internal/models/authorize", post(authorize))
        .route("/internal/models/complete", post(complete))
        .route("/internal/models/telemetry", post(telemetry))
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
    let providers = if let Some(model) = platform::from_env()? {
        vec![model.provider()]
    } else {
        available_providers(
            config.is_some() && !native.as_ref().is_some_and(|cfg| cfg.brokered),
            native.is_some(),
            config.is_none() && !native.as_ref().is_some_and(|cfg| cfg.brokered),
        )
    };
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
    fields(&args, &["provider", "label", "operationId", "apiKey"])?;
    let provider = text(&args, "provider", 128)?;
    if router_providers::PROVIDERS.contains(&provider) {
        return Err(AppError::Invalid(
            "Manage this connection in Providers.".into(),
        ));
    }
    if args.get("apiKey").is_some() {
        return Err(AppError::Forbidden);
    }
    route(provider)?;
    // A client names a new connection with a random (version 4) UUID. Studio derives the
    // platform connection's id as a version 5 UUID, so a client can never take it.
    if id(&args, "operationId")?.get_version_num() != 4 {
        return Err(AppError::Invalid(
            "The operation ID must be a random (version 4) UUID. Generate a new one and send the request again.".into(),
        ));
    }
    if platform::from_env()?.is_some() {
        return Err(vertex::platform_provided("added"));
    }
    if native.as_ref().is_some_and(|cfg| cfg.brokered) && provider != vertex::PROVIDER {
        return Err(AppError::Forbidden);
    }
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
            "Studio already used this request for a different change. Reload the page and try again.".into(),
        ));
    }
    tx.commit().await?;
    Ok(private(connections::projection(&row)))
}

fn available_providers(hosted: bool, native: bool, _direct: bool) -> Vec<&'static str> {
    let mut providers = Vec::new();
    if hosted {
        providers.extend(["openai.responses", "anthropic.messages"]);
    }
    if native {
        providers.push(vertex::PROVIDER);
    }
    providers
}
async fn change(
    State(state): State<AppState>,
    Extension(native): Extension<Option<vertex::Config>>,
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
    let provider = row.get::<String, _>("provider");
    if router_providers::PROVIDERS.contains(&provider.as_str()) {
        return Err(AppError::Invalid(
            "Manage this connection in Providers.".into(),
        ));
    }
    let platform_bedrock = provider == platform::PROVIDER
        && row.get::<String, _>("ownership") == "platform"
        && row
            .get::<Option<Value>, _>("provider_binding")
            .is_some_and(|binding| binding["kind"] == "bedrock");
    match text(&args, "action", 16)? {
        "select" if row.get::<String, _>("state") == "active" => {
            if platform_reserves(
                platform::from_env()?.as_ref(),
                &provider,
                &row.get::<String, _>("ownership"),
                row.get::<Option<Value>, _>("provider_binding").as_ref(),
            ) {
                return Err(AppError::Forbidden);
            }
            sqlx::query("UPDATE model_connections SET is_default=false WHERE org_id=$1 AND provider=$2 AND is_default").bind(org).bind(row.get::<String,_>("provider")).execute(&mut *tx).await?;
            sqlx::query("UPDATE model_connections SET is_default=true,authorized_by=$2,updated_at=now() WHERE id=$1").bind(id).bind(user.user_id).execute(&mut *tx).await?;
        }
        "revoke" => {
            // With `platform_connection: "derived"` the platform provides this connection,
            // and an administrator can neither create nor enroll another, so revoking it
            // would leave the organization with no hosted model until the operator repairs it.
            if row.get::<String, _>("state") != "revoked"
                && (platform_bedrock
                    || native.as_ref().is_some_and(|cfg| {
                        cfg.derived_connection_only
                            && id
                                == connections::platform_connection_id(
                                    &cfg.admission.tenant,
                                    org,
                                    vertex::PROVIDER,
                                )
                    }))
            {
                return Err(AppError::Conflict(
                    "This AI model connection belongs to the platform, so an administrator can’t revoke it."
                        .into(),
                ));
            }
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
/// The installation's platform model owns its provider: only the platform's own derived
/// connection may be the default for it, so `policy` always finds that connection.
fn platform_reserves(
    platform: Option<&platform::Config>,
    provider: &str,
    ownership: &str,
    binding: Option<&Value>,
) -> bool {
    platform.is_some_and(|model| {
        provider == model.provider()
            && !(ownership == "platform"
                && binding.is_some_and(|binding| binding["kind"] == model.value()["kind"]))
    })
}
async fn authorize_sandbox(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> AppResult<Response> {
    fields(&args, &["permit"])?;
    let (binding, _) = crate::team_work::minion::authorize_binding(&state, &headers).await?;
    let permit = text(&args, "permit", 256)?;
    let scope: Value = sqlx::query_scalar("SELECT scope FROM model_call_permits WHERE permit_hash=$1 AND permit_expires_at>now() AND deadline>now() AND lease_id IS NULL AND completion IS NULL")
        .bind(hash(permit)).fetch_optional(&state.pool).await?.ok_or(AppError::Forbidden)?;
    if scope["sandboxBindingId"] != json!(binding) {
        return Err(AppError::Forbidden);
    }
    // Recheck the grant, conversation and current sandbox generation before any send.
    crate::intelligence::budgets::scoped(&state, &scope).await?;
    Ok(private(json!({"authorized":true})))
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
            "web_search_capable",
            "endpoint_capable",
        ],
    )?;
    let state = admission_pool::state(&state);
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
    let state = admission_pool::state(&state);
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
    let state = admission_pool::state(&state);
    let error_code = headers
        .get("x-hamster-model-error-code")
        .and_then(|value| value.to_str().ok());
    Ok(private(
        permits::complete_with_error(&state, &cfg, &args, error_code).await?,
    ))
}

async fn telemetry(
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
            "spans",
        ],
    )?;
    Ok(private(permits::telemetry(&state, &cfg, &args).await?))
}
async fn enroll(
    State(state): State<AppState>,
    Extension(config): Extension<Option<config::Config>>,
    Extension(native): Extension<Option<vertex::Config>>,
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
    // In the brokered Vertex mode this route answers with the Vertex broker authority. Where
    // the broker lists only the derived connection, an enrolled Vertex row is never served.
    if platform::from_env()?.is_some()
        || (native.is_some_and(|native| native.derived_connection_only)
            && text(&args, "provider", 128)? == vertex::PROVIDER)
    {
        return Err(vertex::platform_provided("enrolled"));
    }
    Ok(private(connections::enroll(&state, &cfg, &args).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn installation(region: &str, model_id: &str) -> platform::Config {
        platform::Config {
            binding: platform::Binding {
                region: region.into(),
                model_id: model_id.into(),
            },
            admission: super::super::smoke::config(),
            router: region.is_empty(),
        }
    }
    #[test]
    fn platform_reserves_only_the_active_platform_provider() {
        let customer = json!({"kind":"openshell"});
        let bedrock = installation("us-west-2", "us.anthropic.claude-sonnet-5-5");
        let router = installation("", "particle-ai/particle-1");
        let bedrock_binding = bedrock.value();
        let router_binding = router.value();
        // No installation model: nothing is reserved.
        assert!(!platform_reserves(
            None,
            platform::PROVIDER,
            "customer",
            None
        ));
        // Bedrock: the derived Bedrock connection stays selectable, any other Anthropic one is refused.
        assert!(!platform_reserves(
            Some(&bedrock),
            platform::PROVIDER,
            "platform",
            Some(&bedrock_binding)
        ));
        assert!(platform_reserves(
            Some(&bedrock),
            platform::PROVIDER,
            "customer",
            None
        ));
        assert!(platform_reserves(
            Some(&bedrock),
            platform::PROVIDER,
            "customer",
            Some(&customer)
        ));
        assert!(!platform_reserves(
            Some(&bedrock),
            "openai.responses",
            "customer",
            None
        ));
        // OpenRouter: the customer's own Anthropic connection is not the platform's provider.
        assert!(!platform_reserves(
            Some(&router),
            platform::PROVIDER,
            "customer",
            None
        ));
        assert!(!platform_reserves(
            Some(&router),
            platform::PROVIDER,
            "customer",
            Some(&customer)
        ));
        // The OpenRouter provider stays reserved to its derived connection.
        assert!(!platform_reserves(
            Some(&router),
            platform::ROUTER,
            "platform",
            Some(&router_binding)
        ));
        assert!(platform_reserves(
            Some(&router),
            platform::ROUTER,
            "customer",
            Some(&customer)
        ));
    }
}
