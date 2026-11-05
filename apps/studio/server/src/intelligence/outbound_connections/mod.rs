//! Personal outbound credentials remain in the harness's encrypted vault. Studio owns their use.
use super::{ExecutionContext, coordination as c, knowledge, presentation};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row, postgres::PgRow};
use uuid::Uuid;
mod guard;
mod operations;
mod organization;
mod projection;
mod routes;
pub use projection::{redact_event, redacted_stream};
pub use routes::router;
#[cfg(test)]
mod organization_smoke;
#[cfg(test)]
mod smoke;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Provider {
    pub id: String,
    pub label: String,
    pub organization_id: Uuid,
    pub resource_id: Uuid,
    pub resource_url: String,
    pub authorization_origin: String,
    pub read_url: String,
    /// Loopback transport is allowed only for the explicitly synthetic qualification provider.
    #[serde(default)]
    pub synthetic: bool,
    #[serde(default, skip_serializing_if = "Ownership::is_personal")]
    pub ownership: Ownership,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Ownership {
    #[default]
    Personal,
    Organization,
}
impl Ownership {
    fn is_personal(&self) -> bool {
        *self == Self::Personal
    }
}

fn configured(id: &str) -> AppResult<Provider> {
    let raw =
        studio_core::env::var("STUDIO_OUTBOUND_PROVIDERS_JSON").unwrap_or_else(|_| "[]".into());
    if raw.len() > 65536 {
        return Err(AppError::Unavailable(
            "Connection configuration is unavailable.".into(),
        ));
    }
    let providers: Vec<Provider> = serde_json::from_str(&raw)
        .map_err(|_| AppError::Unavailable("Connection configuration is unavailable.".into()))?;
    if providers.len() > 16 {
        return Err(AppError::Unavailable(
            "Connection configuration exceeds its bound.".into(),
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for p in &providers {
        if p.id.is_empty()
            || p.id.len() > 64
            || !p.id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !seen.insert(&p.id)
            || p.label.is_empty()
            || p.label.len() > 100
        {
            return Err(AppError::Unavailable(
                "Connection configuration is invalid.".into(),
            ));
        }
        for value in [&p.resource_url, &p.authorization_origin, &p.read_url] {
            let url = provider_url(value, p.synthetic)?;
            if url.query().is_some() || url.fragment().is_some() {
                return Err(AppError::Unavailable(
                    "Connection URLs must not contain credentials.".into(),
                ));
            }
        }
        if provider_url(&p.resource_url, p.synthetic)?.origin()
            != provider_url(&p.read_url, p.synthetic)?.origin()
        {
            return Err(AppError::Unavailable(
                "A protected read must stay within its configured resource.".into(),
            ));
        }
    }
    providers
        .into_iter()
        .find(|p| p.id == id)
        .ok_or(AppError::NotFound)
}
fn provider_url(value: &str, synthetic: bool) -> AppResult<url::Url> {
    let u = url::Url::parse(value).map_err(|_| AppError::Forbidden)?;
    let local = matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !u.username().is_empty()
        || u.password().is_some()
        || u.host_str().is_none()
        || !(u.scheme() == "https" || synthetic && local && u.scheme() == "http")
    {
        return Err(AppError::Forbidden);
    }
    Ok(u)
}
fn provider_digest(provider: &Provider) -> AppResult<String> {
    c::digest(&serde_json::to_value(provider).map_err(|e| AppError::Internal(e.into()))?)
}
fn context(row: &PgRow) -> AppResult<ExecutionContext> {
    serde_json::from_value(crate::intelligence::without_retired_automation(
        row.get("execution_context"),
    )?)
    .map_err(|_| AppError::Forbidden)
}
async fn load(conn: &mut PgConnection, id: Uuid) -> AppResult<PgRow> {
    sqlx::query("SELECT * FROM intelligence_outbound_connections WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(AppError::NotFound)
}
fn same_execution(stored: &ExecutionContext, current: &ExecutionContext) -> AppResult<()> {
    if stored.organization_id != current.organization_id
        || stored.actor_id != current.actor_id
        || stored.conversation_id != current.conversation_id
        || stored.audience != current.audience
        || stored.policy_revision != current.policy_revision
        || stored.external_grant_id != current.external_grant_id
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}
fn projection(row: &PgRow) -> Value {
    let organization = organization::is_organization(row);
    let connection: Option<Uuid> = row.get("organization_connection_id");
    let credential_owner: Option<Uuid> = if organization {
        Some(row.get("org_id"))
    } else {
        row.get("owner_id")
    };
    json!({"id":row.get::<Uuid,_>("id"),"providerId":row.get::<String,_>("provider_id"),"credentialOwnerId":credential_owner,"ownership":if organization {"organization"} else {"personal"},"organizationConnectionId":connection,"credentialScope":connection.map(|id|format!("outbound-org-{id}")).unwrap_or_else(||format!("outbound-{}",row.get::<Uuid,_>("id"))),"state":row.get::<String,_>("state"),"verified":row.get::<Option<DateTime<Utc>>,_>("verified_at").is_some()&&row.get::<String,_>("state")=="approved","expiresAt":row.get::<DateTime<Utc>,_>("expires_at"),"synthetic":row.get::<Value,_>("provider")["synthetic"]})
}

/// These operations are native-only; browser approval uses the authenticated routes below.
pub async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    if ctx.conversation_id.is_none() || ctx.external_grant_id.is_some() {
        return Err(AppError::Forbidden);
    }
    match operation {
        "outbound.list" => list(state, ctx, args).await,
        "outbound.prepare" => operations::prepare(state, ctx, args).await,
        "outbound.resume" => operations::resume(state, ctx, args).await,
        "outbound.guard" | "outbound.challenge" | "outbound.verified" => {
            operations::update(state, ctx, operation, args).await
        }
        _ => Err(AppError::NotFound),
    }
}
async fn list(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    if args.as_object().is_none_or(|map| !map.is_empty()) {
        return Err(AppError::Forbidden);
    }
    let raw =
        studio_core::env::var("STUDIO_OUTBOUND_PROVIDERS_JSON").unwrap_or_else(|_| "[]".into());
    if raw.len() > 65536 {
        return Err(AppError::Forbidden);
    }
    let providers: Vec<Provider> = serde_json::from_str(&raw)
        .map_err(|_| AppError::Unavailable("Connection configuration is unavailable.".into()))?;
    if providers.len() > 16 {
        return Err(AppError::Forbidden);
    }
    let mut tx = state.pool.begin().await?;
    let mut result = vec![];
    for provider in providers {
        let provider = configured(&provider.id)?;
        if provider.organization_id == ctx.organization_id
            && (provider.ownership == Ownership::Organization || ctx.audience == vec![ctx.actor_id])
            && knowledge::valid_source(state, &mut tx, ctx, provider.resource_id).await?
        {
            result.push(json!({"providerId":provider.id,"label":provider.label,"sourceId":provider.resource_id,"synthetic":provider.synthetic,"ownership":provider.ownership}));
        }
    }
    tx.commit().await?;
    Ok(json!({"providers":result}))
}
