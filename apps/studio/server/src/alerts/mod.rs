//! Member-owned telemetry alerts and delivery to an existing connected agent.
pub(crate) mod destinations;
#[cfg(test)]
mod tests;
mod worker;

use crate::{
    AppState, agent_access,
    auth::CurrentUser,
    error::{AppError, AppResult},
    integrations::clients::Clients,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use studio_core::project_bindings::InstanceSignals;
use uuid::Uuid;

pub use worker::start;

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Definition {
    #[serde(default, skip_serializing)]
    operation_id: Option<Uuid>,
    name: String,
    project_id: Uuid,
    #[serde(default)]
    agent_id: Option<Uuid>,
    #[serde(default)]
    destination_id: Option<Uuid>,
    environment: String,
    service: String,
    kind: Kind,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    status_code: Option<u16>,
    threshold: f64,
    window_seconds: i64,
    duration_seconds: i64,
    enabled: bool,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Kind {
    LogCount,
    HttpStatusCount,
}

impl Definition {
    fn validate(&self) -> AppResult<()> {
        let identifier = |s: &str| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .enumerate()
                    .all(|(i, c)| c.is_ascii_alphanumeric() || i > 0 && b"._:-".contains(&c))
        };
        let bounded = |s: &str, max| {
            !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control)
        };
        if !bounded(&self.name, 120)
            || !identifier(&self.environment)
            || !identifier(&self.service)
            || self.project_id.is_nil()
            || self.agent_id.is_some_and(|id| id.is_nil())
            || self.destination_id.is_some_and(|id| id.is_nil())
            || self.agent_id.is_some() == self.destination_id.is_some()
            || !self.threshold.is_finite()
            || self.threshold < 0.0
            || !(60..=86_400).contains(&self.window_seconds)
            || self.window_seconds % 60 != 0
            || !(0..=86_400).contains(&self.duration_seconds)
            || self.duration_seconds % 60 != 0
        {
            return Err(AppError::Invalid("Use a name, project, agent, environment, service, and whole-minute alert windows up to one day.".into()));
        }
        match self.kind {
            Kind::LogCount
                if self.message.as_deref().is_some_and(|s| bounded(s, 2048))
                    && self.status_code.is_none() =>
            {
                Ok(())
            }
            Kind::HttpStatusCount
                if self.status_code.is_some_and(|s| (100..=599).contains(&s))
                    && self.message.is_none() =>
            {
                Ok(())
            }
            _ => Err(AppError::Invalid(
                "Choose a log message or an HTTP status for the alert condition.".into(),
            )),
        }
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        .merge(destinations::router())
        .route("/api/v1/alerts", get(list).post(create))
        .route("/api/v1/alerts/{id}", put(update).delete(remove))
}

fn private(value: Value) -> Response {
    ([(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

async fn authorize(state: &AppState, actor: Uuid, input: &Definition) -> AppResult<Uuid> {
    input.validate()?;
    let org: Uuid =
        sqlx::query_scalar("SELECT org_id FROM projects WHERE id=$1 AND archived_at IS NULL")
            .bind(input.project_id)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    let (tenant, backend) =
        crate::telemetry::scope(state, actor, org, input.project_id, true).await?;
    let clients = Clients::configured(org)?.within_signals_project(input.project_id);
    if !clients.signals_read_enabled(&backend, &tenant)? {
        return Err(AppError::Unavailable(
            "Connect telemetry for this project before saving an alert.".into(),
        ));
    }
    // Destination edits/removals take an exclusive lock. Recheck under a shared lock in saves.
    if let Some(id) = input.agent_id {
        let grant = agent_access::active_grant(state, id, input.project_id).await?;
        if grant.actor_id != actor {
            return Err(AppError::NotFound);
        }
        if crate::system_mcp::events::store::studio(&state.pool, grant.id)
            .await?
            .is_none()
        {
            return Err(AppError::Invalid(
                "Set up this agent's webhook in Agents settings first.".into(),
            ));
        }
    } else if let Some(id) = input.destination_id {
        destinations::authorize(state, actor, id).await?;
    }
    Ok(org)
}

async fn list(State(state): State<AppState>, user: CurrentUser) -> AppResult<Response> {
    let projects = sqlx::query(&format!("SELECT p.id,p.org_id,p.name,{} WHERE p.archived_at IS NULL AND authz_permission_valid(p.org_id,$1,p.id,'manage_access',false,ARRAY[]::uuid[]) ORDER BY p.name,p.id LIMIT 200", studio_core::project_bindings::SCOPE_COLUMNS))
        .bind(user.user_id).fetch_all(&state.pool).await?;
    // As the session does: an unreadable value only leaves projects without telemetry.
    let instance = InstanceSignals::configured().unwrap_or_else(|error| {
        tracing::warn!(%error, "Studio could not read this instance's Signals connection");
        None
    });
    let mut visible = Vec::new();
    for p in projects {
        let org: Uuid = p.get("org_id");
        let id: Uuid = p.get("id");
        let scope = InstanceSignals::scope(
            instance.as_ref(),
            org,
            id,
            studio_core::project_bindings::stored(&p),
            p.get("backend_tenant_id"),
            p.get("backend_project_id"),
        );
        // `Some(true)`: rules here count the platform's records only (see `worker`), and the
        // form says so.
        let platform = match scope {
            Ok((tenant, backend)) => Clients::configured(org)
                .and_then(|c| {
                    let c = c.within_signals_project(id);
                    if !c.signals_read_enabled(&backend, &tenant)? {
                        return Ok(None);
                    }
                    Ok(Some(!c.product_telemetry(&backend, &tenant)?))
                })
                .unwrap_or_default(),
            Err(_) => None,
        };
        if let Some(platform) = platform {
            visible.push(
                json!({"id":id,"orgId":org,"name":p.get::<String,_>("name"),"platform":platform}),
            );
        }
    }
    let connections: Vec<(Uuid,String)> = sqlx::query_as("SELECT id,label FROM agent_connections WHERE actor_id=$1 AND revoked_at IS NULL AND expires_at>now() AND token_hash IS NOT NULL ORDER BY label,id LIMIT 200")
        .bind(user.user_id).fetch_all(&state.pool).await?;
    let mut agents = Vec::new();
    for (id, label) in connections {
        let Some(webhook) = crate::system_mcp::events::store::studio(&state.pool, id).await? else {
            continue;
        };
        let mut ids = Vec::new();
        for project in &visible {
            let p =
                serde_json::from_value(project["id"].clone()).map_err(|_| AppError::Forbidden)?;
            if agent_access::active_grant(&state, id, p).await.is_ok() {
                ids.push(p);
            }
        }
        if !ids.is_empty() {
            let host = url::Url::parse(&webhook.url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_default();
            agents.push(json!({"id":id,"label":label,"projectIds":ids,"webhookHost":host}));
        }
    }
    let rows = sqlx::query("SELECT a.*,EXISTS(SELECT 1 FROM telemetry_alert_deliveries d WHERE d.alert_id=a.id AND d.state='pending') AS delivery_pending FROM telemetry_alerts a WHERE actor_id=$1 ORDER BY created_at,id LIMIT 200")
        .bind(user.user_id).fetch_all(&state.pool).await?;
    let mut items = Vec::new();
    for row in rows {
        let org = row.get("org_id");
        let project = row.get("project_id");
        if state
            .authz
            .check(user.user_id, org, project, "read")
            .await
            .is_ok()
        {
            items.push(projection(&row));
        }
    }
    let destinations = destinations::list_for_with_secret(
        &state.pool,
        state.config.harness_service_secret.as_deref(),
        user.user_id,
    )
    .await?;
    Ok(private(
        json!({"items":items,"agents":agents,"projects":visible,"destinations":destinations}),
    ))
}

fn projection(row: &sqlx::postgres::PgRow) -> Value {
    let mut value: Value = row.get("definition");
    value["id"] = json!(row.get::<Uuid, _>("id"));
    value["enabled"] = json!(row.get::<bool, _>("enabled"));
    value["lastEvaluatedAt"] =
        json!(row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("last_evaluated_at"));
    value["lastValue"] = json!(row.get::<Option<f64>, _>("last_value"));
    value["lastDeliveryAt"] =
        json!(row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("last_delivery_at"));
    value["lastDeliveryError"] = json!(row.get::<Option<String>, _>("last_delivery_error"));
    value["deliveryPending"] = json!(row.try_get::<bool, _>("delivery_pending").unwrap_or(false));
    value
}

async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(input): Json<Definition>,
) -> AppResult<Response> {
    let id = input
        .operation_id
        .filter(|id| !id.is_nil())
        .ok_or_else(|| AppError::Invalid("Provide an alert operation ID.".into()))?;
    let org = authorize(&state, user.user_id, &input).await?;
    let definition = json!(input);
    let mut tx = state.pool.begin().await?;
    if let Some(destination) = input.destination_id {
        sqlx::query("SELECT id FROM alert_destinations WHERE id=$1 AND actor_id=$2 FOR SHARE")
            .bind(destination)
            .bind(user.user_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::NotFound)?;
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(format!("alerts:{}", user.user_id))
        .execute(&mut *tx)
        .await?;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM telemetry_alerts WHERE actor_id=$1")
        .bind(user.user_id)
        .fetch_one(&mut *tx)
        .await?;
    let old = sqlx::query("SELECT * FROM telemetry_alerts WHERE id=$1")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    if let Some(row) = old {
        if row.get::<Uuid, _>("actor_id") != user.user_id
            || row.get::<Value, _>("definition") != definition
        {
            return Err(AppError::Conflict(
                "This operation already created a different alert. Refresh the page.".into(),
            ));
        }
        return Ok(private(projection(&row)));
    }
    if count >= 100 {
        return Err(AppError::Invalid(
            "Remove an alert before adding another. You can save up to 100 alerts.".into(),
        ));
    }
    let row = sqlx::query("INSERT INTO telemetry_alerts(id,actor_id,org_id,project_id,agent_id,definition,enabled) VALUES($1,$2,$3,$4,$5,$6,$7) RETURNING *")
        .bind(id).bind(user.user_id).bind(org).bind(input.project_id).bind(input.agent_id).bind(definition).bind(input.enabled).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(private(projection(&row)))
}

async fn update(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(input): Json<Definition>,
) -> AppResult<Response> {
    let org = authorize(&state, user.user_id, &input).await?;
    let mut tx = state.pool.begin().await?;
    if let Some(destination) = input.destination_id {
        sqlx::query("SELECT id FROM alert_destinations WHERE id=$1 AND actor_id=$2 FOR SHARE")
            .bind(destination)
            .bind(user.user_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::NotFound)?;
    }
    let row = sqlx::query("UPDATE telemetry_alerts SET org_id=$3,project_id=$4,agent_id=$5,definition=$6,enabled=$7,revision=revision+1,last_evaluated_at=NULL,last_value=NULL,breached_since=NULL,firing=false,incident_id=NULL,lease_id=NULL,lease_until=NULL,last_delivery_error=NULL,updated_at=now() WHERE id=$1 AND actor_id=$2 RETURNING *")
        .bind(id).bind(user.user_id).bind(org).bind(input.project_id).bind(input.agent_id).bind(json!(input)).bind(input.enabled).fetch_optional(&mut *tx).await?.ok_or(AppError::NotFound)?;
    sqlx::query("UPDATE telemetry_alert_deliveries SET state='cancelled' WHERE alert_id=$1 AND state='pending'").bind(id).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(private(projection(&row)))
}

async fn remove(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
    let row =
        sqlx::query("SELECT org_id,project_id FROM telemetry_alerts WHERE id=$1 AND actor_id=$2")
            .bind(id)
            .bind(user.user_id)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    state
        .authz
        .check(
            user.user_id,
            row.get("org_id"),
            row.get("project_id"),
            "manage_access",
        )
        .await?;
    sqlx::query("DELETE FROM telemetry_alerts WHERE id=$1 AND actor_id=$2")
        .bind(id)
        .bind(user.user_id)
        .execute(&state.pool)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
