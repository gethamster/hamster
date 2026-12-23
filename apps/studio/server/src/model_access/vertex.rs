//! Native Vertex selection binds Studio authority to the VM's configured public model identity.
use super::{connections, id, number, text};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::DateTime;
#[cfg(test)]
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::{PgConnection, Row, postgres::PgRow};
use uuid::Uuid;

#[path = "vertex/budgets.rs"]
mod budgets;
#[cfg(test)]
#[path = "vertex/smoke.rs"]
mod smoke;
#[cfg(test)]
#[path = "vertex/tests.rs"]
mod tests;

pub use studio_core::model_access_vertex_config::{
    Binding, Config, MODEL, PROVIDER, from_env, supports_model,
};

/// Authorize the configured VM model through the same organization-admin operation as other connections.
/// Active denotes an authorized binding, not an assertion of successful credential lookup or inference.
pub(super) async fn create(
    state: &AppState,
    cfg: &Config,
    actor: Uuid,
    org: Uuid,
    args: &Value,
) -> AppResult<Value> {
    if cfg.derived_connection_only {
        // The platform provides this connection, and the broker would never serve another.
        return Err(platform_provided("created"));
    }
    let connection = id(args, "operationId")?;
    let label = text(args, "label", 120)?.trim();
    if label.is_empty() {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    connections::admin(state, &mut tx, actor, org).await?;
    sqlx::query("INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,state,provider_binding,authorized_by) VALUES($1,$2,$3,$4,'platform',$5,'active',$6,$7) ON CONFLICT(id) DO NOTHING")
        .bind(connection).bind(org).bind(&cfg.admission.tenant).bind(PROVIDER).bind(label).bind(cfg.binding.value()?).bind(actor).execute(&mut *tx).await?;
    let row = sqlx::query("SELECT * FROM model_connections WHERE id=$1")
        .bind(connection)
        .fetch_one(&mut *tx)
        .await?;
    if row.get::<Uuid, _>("org_id") != org
        || row.get::<String, _>("tenant_id") != cfg.admission.tenant
        || row.get::<String, _>("provider") != PROVIDER
        || row.get::<String, _>("ownership") != "platform"
        || row.get::<String, _>("label") != label
        || row.get::<Option<Value>, _>("provider_binding") != Some(cfg.binding.value()?)
    {
        return Err(AppError::Conflict(
            "Studio already used this request for a different change. Reload the page and try again.".into(),
        ));
    }
    tx.commit().await?;
    Ok(connections::projection(&row))
}
async fn selected(
    state: &AppState,
    conn: &mut PgConnection,
    cfg: &Config,
    org: Uuid,
) -> AppResult<PgRow> {
    connections::ensure_platform(
        conn,
        &cfg.admission.tenant,
        super::Wire::Vertex,
        Some(cfg.binding.value()?),
        org,
    )
    .await?;
    let row=sqlx::query("SELECT * FROM model_connections WHERE org_id=$1 AND tenant_id=$2 AND provider=$3 AND state='active' AND is_default FOR UPDATE")
        .bind(org).bind(&cfg.admission.tenant).bind(PROVIDER).fetch_optional(&mut *conn).await?;
    let Some(row) = row else {
        return Err(nothing_selected(conn, cfg, org).await?);
    };
    // Where the broker lists only the derived connection, any other selected row is refused
    // first, whatever its binding: a hand-enrolled row has none.
    if cfg.derived_connection_only {
        derived_selected(cfg, org, row.get("id"))?;
    }
    let stored: Binding = serde_json::from_value(
        row.get::<Option<Value>, _>("provider_binding")
            .ok_or_else(|| super::denied("vertex: connection has no binding"))?,
    )
    .map_err(|_| super::denied("vertex: connection binding is invalid"))?;
    stored.validate()?;
    let expected = Binding {
        model_id: cfg.binding.model_id.clone(),
        ..stored.clone()
    };
    if expected != cfg.binding {
        return Err(super::denied(
            "vertex: connection binding differs from configured identity",
        ));
    }
    let row = if stored.model_id != cfg.binding.model_id {
        // The installation owns this default. Keep its existing connection identity
        // when an updated configuration selects another supported Gemini model.
        sqlx::query("UPDATE model_connections SET provider_binding=$2,updated_at=now() WHERE id=$1 AND ownership='platform' RETURNING *")
            .bind(row.get::<Uuid, _>("id"))
            .bind(cfg.binding.value()?)
            .fetch_optional(&mut *conn)
            .await?
            .ok_or(AppError::Forbidden)?
    } else {
        row
    };
    connections::authorized(state, conn, &row).await?;
    Ok(row)
}
/// No Vertex connection is selected. Where the broker serves only the derived connection and
/// that is not active (revoked, or never added because another row exists), only the
/// operator's replacement procedure helps; otherwise nothing is selected.
async fn nothing_selected(conn: &mut PgConnection, cfg: &Config, org: Uuid) -> AppResult<AppError> {
    if cfg.derived_connection_only && !derived_active(conn, cfg, org).await? {
        tracing::error!(%org, "no Vertex connection is selected and the derived platform connection is not active");
        return Ok(connections::operator_refusal());
    }
    Ok(super::no_hosted_connection(PROVIDER))
}
/// The installation's broker lists only the derived platform connection, so a permit for any
/// other connection would be refused there. Refuse it here instead: whether or not the
/// derived row is active, Studio cannot use the selected one. The selection is only reachable
/// by an operator's change to an existing installation or by hand, so the refusal names the
/// operator.
fn derived_selected(cfg: &Config, org: Uuid, selected: Uuid) -> AppResult<()> {
    let derived = connections::platform_connection_id(&cfg.admission.tenant, org, PROVIDER);
    if selected == derived {
        return Ok(());
    }
    tracing::error!(%org, %selected, %derived, "selected Vertex connection is not the derived platform connection");
    Err(connections::operator_refusal())
}
/// Whether the organization's derived platform connection exists and is active.
async fn derived_active(conn: &mut PgConnection, cfg: &Config, org: Uuid) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM model_connections WHERE id=$1 AND org_id=$2 AND tenant_id=$3 AND provider=$4 AND state='active')",
    )
    .bind(connections::platform_connection_id(&cfg.admission.tenant, org, PROVIDER))
    .bind(org)
    .bind(&cfg.admission.tenant)
    .bind(PROVIDER)
    .fetch_one(&mut *conn)
    .await?)
}
/// With `platform_connection: "derived"`, no client adds a Vertex connection: the platform
/// provides the organization's one connection.
pub(super) fn platform_provided(action: &str) -> AppError {
    AppError::Invalid(format!(
        "The platform provides this organization’s AI model connection. Nothing needs to be {action}."
    ))
}
/// Existing signed native callback authentication precedes budget admission and accounting.
#[cfg(test)]
pub(crate) async fn execute(
    state: &AppState,
    cfg: &Config,
    capability: &str,
    args: &Value,
) -> AppResult<Value> {
    execute_scoped(state, cfg, capability, args, None).await
}

pub(crate) async fn execute_scoped(
    state: &AppState,
    cfg: &Config,
    capability: &str,
    args: &Value,
    pre_scoped: Option<(&AppState, &crate::intelligence::ExecutionContext)>,
) -> AppResult<Value> {
    match capability {
        "budget.policy" => {
            super::admission_pool::when_unlocked(|| {
                budgets::policy(state, cfg, &args["scope"], pre_scoped)
            })
            .await
        }
        "budget.reserve" => budgets::reserve(state, cfg, args, pre_scoped).await,
        "budget.settle" => budgets::settle(state, cfg, args).await,
        _ => Err(AppError::Forbidden),
    }
}
