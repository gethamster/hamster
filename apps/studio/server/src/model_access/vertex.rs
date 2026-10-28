//! Native Vertex selection binds Studio authority to the VM's configured public model identity.
use super::{config, connections, id, number, text};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row, postgres::PgRow};
use uuid::Uuid;

#[cfg(test)]
#[path = "vertex/automation_smoke.rs"]
mod automation_smoke;
#[path = "vertex/budgets.rs"]
mod budgets;
#[cfg(test)]
#[path = "vertex/smoke.rs"]
mod smoke;
#[cfg(test)]
#[path = "vertex/tests.rs"]
mod tests;

pub const PROVIDER: &str = "google.vertex.chat";
const MODEL: &str = "gemini-4-argon";
const SERVICE_ACCOUNT: &str = "foundry-vertex@oss-foundry.iam.gserviceaccount.com";

/// Public model identity; credentials belong to the VM metadata source, outside Studio.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub project_id: String,
    pub location: String,
    pub model_id: String,
    pub service_account: String,
}
impl Binding {
    fn validate(&self) -> AppResult<()> {
        // Match the native Agent's metadata source and pinned Vertex endpoint.
        if self.project_id != "oss-foundry"
            || self.location != "global"
            || self.model_id != MODEL
            || self.service_account != SERVICE_ACCOUNT
        {
            return Err(AppError::Invalid(
                "Invalid native Vertex model identity.".into(),
            ));
        }
        Ok(())
    }
    fn value(&self) -> AppResult<Value> {
        serde_json::to_value(self).map_err(|_| AppError::Forbidden)
    }
}
#[derive(Clone)]
pub struct Config {
    pub binding: Binding,
    pub admission: config::Config,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Installation {
    tenant_id: String,
    binding: Binding,
}
impl Config {
    /// Use the existing internal service authority; this creates no credential or enrollment ceremony.
    pub fn new(
        tenant: String,
        binding: Binding,
        authority: String,
        policy: config::Policy,
    ) -> AppResult<Self> {
        binding.validate()?;
        Ok(Self {
            binding,
            admission: config::Config::new(tenant, authority, policy)?,
        })
    }
}
/// Load only public model identity and finite policy, with the existing native service authority.
pub fn from_env() -> AppResult<Option<Config>> {
    let values = ["FOUNDRY_VERTEX_BINDING_JSON", "FOUNDRY_VERTEX_POLICY_JSON"]
        .map(|name| std::env::var(name).ok());
    if values.iter().all(Option::is_none) {
        return Ok(None);
    }
    let [Some(binding), Some(policy)] = values else {
        return Err(AppError::Invalid(
            "Native Vertex configuration must be complete.".into(),
        ));
    };
    if std::env::var_os("FOUNDRY_MODEL_BROKER_AUTHORITY").is_some() {
        return Err(AppError::Invalid(
            "Native Vertex cannot use a model credential broker.".into(),
        ));
    }
    let authority = std::env::var("FOUNDRY_ADAM_SERVICE_SECRET")
        .map_err(|_| AppError::Invalid("Native service authority is required.".into()))?;
    let installation: Installation = serde_json::from_str(&binding)
        .map_err(|_| AppError::Invalid("Invalid native Vertex binding.".into()))?;
    let policy = serde_json::from_str(&policy)
        .map_err(|_| AppError::Invalid("Invalid native Vertex budget policy.".into()))?;
    Config::new(
        installation.tenant_id,
        installation.binding,
        authority,
        policy,
    )
    .map(Some)
}

/// Authorize the configured VM model through the same organization-admin operation as other connections.
/// Active denotes an authorized binding, not an assertion of successful credential lookup or inference.
pub(super) async fn create(
    state: &AppState,
    cfg: &Config,
    actor: Uuid,
    org: Uuid,
    args: &Value,
) -> AppResult<Value> {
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
            "Connection operation identity was reused.".into(),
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
    let row=sqlx::query("SELECT * FROM model_connections WHERE org_id=$1 AND tenant_id=$2 AND provider=$3 AND state='active' AND is_default FOR SHARE")
        .bind(org).bind(&cfg.admission.tenant).bind(PROVIDER).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
    if row.get::<Option<Value>, _>("provider_binding") != Some(cfg.binding.value()?) {
        return Err(AppError::Forbidden);
    }
    connections::admin(
        state,
        conn,
        row.get::<Option<Uuid>, _>("authorized_by")
            .ok_or(AppError::Forbidden)?,
        org,
    )
    .await?;
    Ok(row)
}
/// Existing signed native callback authentication precedes budget admission and accounting.
pub(crate) async fn execute(
    state: &AppState,
    cfg: &Config,
    capability: &str,
    args: &Value,
) -> AppResult<Value> {
    match capability {
        "budget.policy" => budgets::policy(state, cfg, &args["scope"]).await,
        "budget.reserve" => budgets::reserve(state, cfg, args).await,
        "budget.settle" => budgets::settle(state, cfg, args).await,
        _ => Err(AppError::Forbidden),
    }
}
