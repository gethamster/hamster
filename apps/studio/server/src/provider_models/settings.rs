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
        .route(
            "/api/v1/models/reasoning",
            axum::routing::post(save_reasoning_route),
        )
        .route(
            "/api/v1/models/coding-agent",
            axum::routing::post(save_coding_agent_route),
        )
        .route("/api/v1/models/catalog", get(models))
        .route(
            "/api/v1/models/rate-limit-hint",
            get(super::rate_limit_hint::hint),
        )
}
pub(super) fn response(value: Value) -> Response {
    let mut result = Json(value).into_response();
    result.headers_mut().insert(
        header::CACHE_CONTROL,
        "no-store".parse().expect("static header"),
    );
    result
}
async fn list(State(state): State<AppState>, user: CurrentUser) -> AppResult<Response> {
    let admin = instance_admin(&state, &user).await?;
    Ok(response(settings_for(&state, user.user_id, admin).await?))
}
/// What Settings → Personal → Inference (Models tab) shows `user`: their providers, each job's default model and
/// whether they may change the instance's defaults. The System MCP's `read models` too.
pub(crate) async fn settings_for(
    state: &AppState,
    user: Uuid,
    can_manage_instance: bool,
) -> AppResult<Value> {
    let rows=sqlx::query("SELECT * FROM provider_connections WHERE tenant_id=$1 AND state<>'revoked' AND (scope='instance' OR (scope='personal' AND owner_user_id=$2)) ORDER BY label,id")
        .bind(tenant()?).bind(user).fetch_all(&state.pool).await?;
    let endpoints_available = endpoints::available().await;
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|row| {
            endpoints_available || row.get::<String, _>("library_id") != "openai-compatible"
        })
        .collect();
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
    // A Delivery row saved before the job was removed is never read, so it is not shown.
    let rows=sqlx::query("SELECT role,scope,connection_id,model_id FROM provider_model_defaults WHERE tenant_id=$1 AND role<>'delivery' AND (scope='instance' OR owner_user_id=$2)")
        .bind(tenant()?).bind(user).fetch_all(&state.pool).await?;
    // A Decisions row with no connection is the platform choice.
    let platform = decisions::platform_id(&tenant()?);
    let defaults:Vec<_>=rows.iter().map(|row|json!({"role":row.get::<String,_>("role"),"scope":row.get::<String,_>("scope"),"connectionId":row.get::<Option<Uuid>,_>("connection_id").unwrap_or(platform),"modelId":row.get::<String,_>("model_id")})).collect();
    let reasoning: Vec<Value> = sqlx::query("SELECT scope,role,effort FROM provider_model_reasoning WHERE tenant_id=$1 AND (scope='instance' OR owner_user_id=$2)")
        .bind(tenant()?).bind(user).fetch_all(&state.pool).await?
        .iter().map(|row| json!({"scope":row.get::<String,_>("scope"),"role":row.get::<String,_>("role"),"effort":row.get::<String,_>("effort")})).collect();
    let mut reasoning_options = json!({});
    for scope in ["personal", "instance"] {
        reasoning_options[scope] = match discovery_model(&rows, &usable, scope) {
            Some((provider, model)) => {
                let advertised = catalog::advertised_reasoning(provider, &model).await;
                json!({"supported":advertised.efforts,"default":advertised.default,"adjustable":true})
            }
            // The installation default is not a Settings choice, so no level is sent with it.
            None => json!({"supported":[],"default":null,"adjustable":false}),
        };
    }
    let coding_agent: Option<String> =
        sqlx::query_scalar("SELECT preferred_coding_agent FROM users WHERE id=$1")
            .bind(user)
            .fetch_one(&state.pool)
            .await?;
    let has_model = chief_has_model(&state.pool).await?;
    let mut payload = json!({"codingAgent":coding_agent,"defaults":defaults,"connections":connections,"unusable":unusable,"canManageInstance":can_manage_instance,"installationDefault":selection::installation_default()?,"chiefHasModel":has_model,"reasoning":reasoning,"reasoningOptions":reasoning_options,"decisions":decisions::offer(&connections)?,"codingProblem":coding::problem(state).await?});
    if !has_model && !can_manage_instance {
        payload["administrators"] = json!(model_administrators(&state.pool, user).await?);
    }
    Ok(payload)
}
/// Active administrators sharing an organization with `user` who can choose Chief's model:
/// installation administrators first, falling back to organization administrators.
async fn model_administrators(pool: &sqlx::PgPool, user: Uuid) -> AppResult<Vec<String>> {
    if let Some(config) = crate::auth::identity::IdentityConfig::from_env()? {
        let names: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT btrim(u.name) AS name \
             FROM identity_administrators a \
             JOIN external_identities e ON e.id=a.identity_id \
             JOIN users u ON u.id=e.user_id \
             WHERE e.issuer=$1 AND u.active AND u.id<>$2 AND btrim(u.name)<>'' \
               AND EXISTS ( \
                 SELECT 1 FROM memberships m1 \
                 JOIN memberships m2 ON m2.org_id=m1.org_id \
                 WHERE m1.user_id=$2 AND m2.user_id=u.id \
               ) \
             ORDER BY name LIMIT 5",
        )
        .bind(&config.issuer)
        .bind(user)
        .fetch_all(pool)
        .await?;
        if !names.is_empty() {
            return Ok(names);
        }
    }
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT btrim(u.name) AS name \
         FROM authz_grants g \
         JOIN authz_roles r ON r.id=g.role_id AND r.org_id=g.org_id \
         JOIN users u ON u.id=g.subject_id \
         JOIN memberships m1 ON m1.org_id=g.org_id AND m1.user_id=$1 \
         JOIN memberships m2 ON m2.org_id=g.org_id AND m2.user_id=u.id \
         WHERE g.effect='allow' AND g.subject_type='user' \
           AND 'manage_org'=ANY(r.actions) \
           AND u.active AND u.id<>$1 AND btrim(u.name)<>'' \
         ORDER BY name LIMIT 5",
    )
    .bind(user)
    .fetch_all(pool)
    .await?;
    Ok(names)
}
/// Whether Chief has a model to answer with: the installation's own (its Vertex default or
/// hosted transport), or an instance Default or Discovery choice on an active, selected
/// connection the agent can use. Settings carry it as `chiefHasModel`, so the Chief page hides
/// its composer exactly when an ask would be refused. A model configuration Studio cannot read, or no provider registry, is not a missing model.
pub(crate) async fn chief_has_model(pool: &sqlx::PgPool) -> AppResult<bool> {
    if selection::installation_default().map_or(true, |default| default.is_some())
        || selection::hosted_transport().unwrap_or(true)
    {
        return Ok(true);
    }
    let Ok(tenant) = tenant() else {
        return Ok(true);
    };
    let libraries: Vec<String> = sqlx::query_scalar("SELECT p.library_id FROM provider_model_defaults d JOIN provider_connections p ON p.id=d.connection_id WHERE d.tenant_id=$1 AND p.tenant_id=$1 AND d.scope='instance' AND d.role IN ('system','discovery') AND p.state='active' AND p.selected")
        .bind(tenant).fetch_all(pool).await?;
    Ok(libraries
        .iter()
        .any(|library| compatible(library).is_some()))
}
/// The provider and model Discovery uses for `scope` in Settings: its own choice, else
/// Default's, and for Personal the instance's after the person's. `None` is the installation
/// default.
fn discovery_model(
    defaults: &[PgRow],
    connections: &[&PgRow],
    scope: &str,
) -> Option<(&'static str, String)> {
    let sources: &[&str] = if scope == "personal" {
        &["personal", "instance"]
    } else {
        &["instance"]
    };
    sources.iter().find_map(|source| {
        let chosen = |role: &str| {
            defaults.iter().find(|row| {
                row.get::<String, _>("scope") == *source && row.get::<String, _>("role") == role
            })
        };
        let row = chosen("discovery").or_else(|| chosen("system"))?;
        let connection = connections
            .iter()
            .find(|item| item.get::<Uuid, _>("id") == row.get::<Uuid, _>("connection_id"))?;
        Some((
            compatible(&connection.get::<String, _>("library_id"))?.as_str(),
            row.get("model_id"),
        ))
    })
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SaveCodingAgent {
    coding_agent: Option<String>,
}
/// Sets the coding agent the member's threads use unless a request names another; none
/// returns to automatic, the delivery agent's fixed order.
async fn save_coding_agent_route(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<SaveCodingAgent>,
) -> AppResult<Response> {
    if let Some(name) = &input.coding_agent
        && !crate::team_work::CODING_AGENTS.contains(&name.as_str())
    {
        return Err(invalid(
            "Choose Claude Code, Codex or Cursor, or Automatic.",
        ));
    }
    sqlx::query("UPDATE users SET preferred_coding_agent=$2 WHERE id=$1")
        .bind(user.user_id)
        .bind(input.coding_agent)
        .execute(&state.pool)
        .await?;
    Ok(response(json!({"saved":true})))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SaveReasoning {
    pub(crate) scope: String,
    pub(crate) role: String,
    pub(crate) effort: Option<String>,
}
async fn save_reasoning_route(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<SaveReasoning>,
) -> AppResult<Response> {
    let admin = input.scope == "instance" && instance_admin(&state, &user).await?;
    save_reasoning(&state, user.user_id, admin, input).await?;
    Ok(response(json!({"saved":true})))
}
/// Sets how much the Discovery model reasons for one scope; no effort returns to the
/// model's own default. A level the current model does not offer is kept and not sent.
pub(crate) async fn save_reasoning(
    state: &AppState,
    user: Uuid,
    can_manage_instance: bool,
    input: SaveReasoning,
) -> AppResult<()> {
    if input.role != "discovery" || !matches!(input.scope.as_str(), "personal" | "instance") {
        return Err(invalid(
            "Reasoning is set for Discovery, for you or the instance.",
        ));
    }
    if input.scope == "instance" && !can_manage_instance {
        return Err(AppError::Forbidden);
    }
    let owner = (input.scope == "personal").then_some(user);
    match input.effort {
        None => {
            sqlx::query("DELETE FROM provider_model_reasoning WHERE tenant_id=$1 AND scope=$2 AND owner_user_id IS NOT DISTINCT FROM $3 AND role=$4")
                .bind(tenant()?).bind(input.scope).bind(owner).bind(input.role).execute(&state.pool).await?;
        }
        Some(effort) if reasoning::valid(&effort) => {
            sqlx::query("INSERT INTO provider_model_reasoning(tenant_id,scope,owner_user_id,role,effort,updated_by) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(tenant_id,scope,owner_user_id,role) DO UPDATE SET effort=excluded.effort,updated_by=excluded.updated_by,updated_at=now()")
                .bind(tenant()?).bind(input.scope).bind(owner).bind(input.role).bind(effort).bind(user).execute(&state.pool).await?;
        }
        Some(_) => return Err(invalid("Choose a reasoning level from the list.")),
    }
    Ok(())
}
/// Why a Delivery choice is refused: the job was removed, and a delivery runs on the
/// Discovery model.
pub(crate) const REMOVED_DELIVERY: &str = "Delivery has no model setting of its own: it runs on the Discovery model. Choose the Discovery model instead.";
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Save {
    pub(crate) scope: String,
    pub(crate) role: String,
    pub(crate) connection_id: Option<Uuid>,
    pub(crate) model_id: Option<String>,
}
async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<Save>,
) -> AppResult<Response> {
    let admin = input.scope == "instance" && instance_admin(&state, &user).await?;
    save_default(&state, user.user_id, admin, input).await?;
    Ok(response(json!({"saved":true})))
}
/// Sets or clears one job's default model; `None` for both clears it. The System MCP's
/// `update models/defaults/<job>` too, so both check the same rules.
pub(crate) async fn save_default(
    state: &AppState,
    user: Uuid,
    can_manage_instance: bool,
    input: Save,
) -> AppResult<()> {
    if input.role == decisions::ROLE {
        return decisions::save(state, user, can_manage_instance, input).await;
    }
    if input.role == "delivery" {
        return Err(invalid(REMOVED_DELIVERY));
    }
    if input.role == coding::ROLE && input.scope != "instance" {
        return Err(invalid(
            "Built-in coding uses one choice for the whole instance. Choose Instance.",
        ));
    }
    if !matches!(input.role.as_str(), "system" | "discovery" | coding::ROLE)
        || !matches!(input.scope.as_str(), "personal" | "instance")
    {
        return Err(invalid("Choose a model role and access scope."));
    }
    if input.scope == "instance" && !can_manage_instance {
        return Err(AppError::Forbidden);
    }
    let owner = (input.scope == "personal").then_some(user);
    match (input.connection_id, input.model_id) {
        (None, None) => {
            sqlx::query("DELETE FROM provider_model_defaults WHERE tenant_id=$1 AND scope=$2 AND owner_user_id IS NOT DISTINCT FROM $3 AND role=$4")
            .bind(tenant()?).bind(input.scope).bind(owner).bind(input.role).execute(&state.pool).await?;
        }
        (Some(id), Some(model)) => {
            let row = connection(state, user, id).await?;
            if row.get::<String, _>("library_id") == "openai-compatible" {
                endpoints::require().await?;
                let models = endpoints::configured_models(&row.get::<Value, _>("public_config"))?;
                if !models.is_empty() && !models.iter().any(|entry| entry["id"] == model) {
                    return Err(invalid("Choose a model configured for this endpoint."));
                }
            }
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
            if input.role == coding::ROLE
                && let Some(provider) = compatible(&row.get::<String, _>("library_id"))
                && let Some(why) = coding::unsuitable(provider, &model).await
            {
                return Err(invalid(&why));
            }
            sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,owner_user_id,role,connection_id,model_id,updated_by) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(tenant_id,scope,owner_user_id,role) DO UPDATE SET connection_id=EXCLUDED.connection_id,model_id=EXCLUDED.model_id,updated_by=EXCLUDED.updated_by,updated_at=now()")
                .bind(tenant()?).bind(input.scope).bind(owner).bind(input.role).bind(id).bind(model).bind(user).execute(&state.pool).await?;
        }
        _ => return Err(invalid("Choose both a provider and a model.")),
    }
    Ok(())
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
    Ok(response(
        catalog_for(&state, user.user_id, input.connection_id).await?,
    ))
}
/// The models a provider connection `user` can see offers, as Settings → Personal → Inference (Models tab) lists them.
pub(crate) async fn catalog_for(
    state: &AppState,
    user: Uuid,
    connection_id: Uuid,
) -> AppResult<Value> {
    let row = connection(state, user, connection_id).await?;
    let models = match row.get::<String, _>("library_id").as_str() {
        "openrouter" => (*catalog::openrouter().await?).clone(),
        "codex" => crate::providers::codex_models(),
        "openai-compatible" => endpoints::models(state, user, &row).await?,
        _ => Vec::new(),
    };
    Ok(json!({"models":models}))
}
