//! Server-owned execution affinity. Neither model arguments nor a changed default retarget retained work.
use super::coordination as c;
use crate::{
    AppState,
    error::{AppError, AppResult},
    integrations::{clients, runtime_owners::Aliases},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;
#[cfg(test)]
pub(crate) mod smoke;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RuntimeOwner {
    pub runtime_url: String,
    pub application_id: String,
    pub application_revision: String,
}
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Profile {
    pub runtime_url: String,
    pub application_id: String,
    pub application_revision: String,
    pub tenant_id: String,
    pub project_id: String,
}
impl RuntimeOwner {
    pub(crate) fn validate(mut self) -> AppResult<Self> {
        let url = url::Url::parse(&self.runtime_url).map_err(|_| AppError::Forbidden)?;
        let private = url.scheme() == "http"
            && url.host_str().is_some_and(|h| {
                matches!(h, "localhost" | "127.0.0.1" | "[::1]")
                    || h.ends_with(".svc.cluster.local")
            });
        if !(url.scheme() == "https" || private)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.path() != "/"
            || self.runtime_url.len() > 2048
            || self.application_id != "system-agent"
            || self.application_revision.is_empty()
            || self.application_revision.len() > 512
            || self.application_revision.chars().any(char::is_control)
        {
            return Err(AppError::Forbidden);
        }
        self.runtime_url = url.to_string();
        Ok(self)
    }
}
impl Profile {
    pub(crate) fn owner(&self) -> AppResult<RuntimeOwner> {
        RuntimeOwner {
            runtime_url: self.runtime_url.clone(),
            application_id: self.application_id.clone(),
            application_revision: self.application_revision.clone(),
        }
        .validate()
    }
    pub(crate) fn validate(mut self) -> AppResult<Self> {
        self.runtime_url = self.owner()?.runtime_url;
        if [&self.tenant_id, &self.project_id]
            .iter()
            .any(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_control))
        {
            return Err(AppError::Forbidden);
        }
        Ok(self)
    }
    pub(crate) fn execution(&self) -> clients::OrganizationExecution {
        clients::OrganizationExecution {
            tenant_id: self.tenant_id.clone(),
            project_id: self.project_id.clone(),
            runtime_url: self.runtime_url.clone(),
            application_id: self.application_id.clone(),
            revision: self.application_revision.clone(),
        }
    }
}
fn from_execution(e: clients::OrganizationExecution) -> AppResult<Profile> {
    Profile {
        runtime_url: e.runtime_url,
        application_id: e.application_id,
        application_revision: e.revision,
        tenant_id: e.tenant_id,
        project_id: e.project_id,
    }
    .validate()
}
fn retained() -> AppResult<std::collections::HashMap<Uuid, Profile>> {
    serde_json::from_str(
        &studio_core::env::var("STUDIO_RETAINED_ORGANIZATION_EXECUTION_JSON")
            .unwrap_or_else(|_| "{}".into()),
    )
    .map_err(|_| {
        AppError::Unavailable("Retained native execution configuration is invalid.".into())
    })
}
pub(crate) fn caller(args: &Value, org: Uuid) -> AppResult<RuntimeOwner> {
    if let Some(value) = args.get("_runtimeOwner").filter(|v| !v.is_null()) {
        serde_json::from_value::<RuntimeOwner>(value.clone())
            .map_err(|_| AppError::Forbidden)?
            .validate()
    } else {
        retained()?.remove(&org).ok_or(AppError::Forbidden)?.owner()
    }
}
fn row_profile(row: &sqlx::postgres::PgRow) -> AppResult<Profile> {
    Profile {
        runtime_url: row
            .get::<Option<String>, _>("runtime_url")
            .ok_or(AppError::Forbidden)?,
        application_id: row.get("application_id"),
        application_revision: row
            .get::<Option<String>, _>("application_revision")
            .ok_or(AppError::Forbidden)?,
        tenant_id: row
            .get::<Option<String>, _>("execution_tenant")
            .ok_or(AppError::Forbidden)?,
        project_id: row
            .get::<Option<String>, _>("execution_project")
            .ok_or(AppError::Forbidden)?,
    }
    .validate()
}
pub(crate) async fn conversation_in_tx(
    conn: &mut PgConnection,
    org: Uuid,
    id: Uuid,
) -> AppResult<Profile> {
    let row=sqlx::query("SELECT runtime_url,application_id,application_revision,execution_tenant,execution_project FROM agent_conversations WHERE id=$1 AND org_id=$2 AND application_id='system-agent'").bind(id).bind(org).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
    row_profile(&row)
}
pub(crate) async fn require_conversation(
    state: &AppState,
    args: &Value,
    id: Uuid,
) -> AppResult<Profile> {
    let org: Uuid = sqlx::query_scalar(
        "SELECT org_id FROM agent_conversations WHERE id=$1 AND application_id='system-agent'",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Forbidden)?;
    let mut tx = state.pool.begin().await?;
    let profile = conversation_in_tx(&mut tx, org, id).await?;
    tx.commit().await?;
    if !Aliases::configured()?.matches(org, &profile, &caller(args, org)?)? {
        return Err(AppError::Forbidden);
    }
    Ok(profile)
}
pub(crate) fn result(org: Uuid, profile: &Profile) -> AppResult<Value> {
    Ok(json!(Aliases::configured()?.canonical(org, profile)?))
}

pub(crate) fn selection(args: &Value) -> AppResult<(Option<Value>, Value)> {
    let owner = args
        .get("_runtimeOwner")
        .filter(|v| !v.is_null())
        .cloned()
        .map(|v| {
            serde_json::from_value::<RuntimeOwner>(v)
                .map_err(|_| AppError::Forbidden)?
                .validate()
                .map(|o| json!(o))
        })
        .transpose()?;
    let mut values = serde_json::Map::new();
    for (org, profile) in retained()? {
        values.insert(org.to_string(), json!(profile.validate()?));
    }
    values.insert("_runtimeOwnerAliases".into(), Aliases::configured()?.json());
    Ok((owner, Value::Object(values)))
}

pub(crate) async fn require_channel_admission(state: &AppState, args: &Value) -> AppResult<()> {
    let connection = super::channels::configured(c::id(args, "connectionId")?)?;
    let id:Option<Uuid>=sqlx::query_scalar("SELECT conversation_id FROM intelligence_channel_threads WHERE org_id=$1 AND connection_id=$2 AND provider_workspace=$3 AND thread_key=$4")
        .bind(connection.organization_id).bind(connection.connection_id).bind(c::text(args,"providerWorkspace",256)?).bind(c::text(args,"threadKey",500)?).fetch_optional(&state.pool).await?.flatten();
    let profile = if let Some(id) = id {
        require_conversation(state, args, id).await?
    } else {
        from_execution(clients::organization_execution(connection.organization_id)?)?
    };
    if !Aliases::configured()?.matches(
        connection.organization_id,
        &profile,
        &caller(args, connection.organization_id)?,
    )? {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

pub(crate) async fn matches_conversation_in_tx(
    conn: &mut PgConnection,
    args: &Value,
    org: Uuid,
    id: Uuid,
) -> AppResult<bool> {
    match (caller(args, org), conversation_in_tx(conn, org, id).await) {
        (Ok(a), Ok(p)) => Aliases::configured()?.matches(org, &p, &a),
        (Err(AppError::Forbidden), _) | (_, Err(AppError::Forbidden)) => Ok(false),
        (Err(e), _) | (_, Err(e)) => Err(e),
    }
}
pub(crate) fn conversation_selector(
    alias: &str,
    owner_param: usize,
    legacy_param: usize,
) -> String {
    let caller = format!("coalesce(${owner_param},${legacy_param}->({alias}.org_id::text))");
    let profile = format!(
        "jsonb_build_object('runtimeUrl',{alias}.runtime_url,'applicationId',{alias}.application_id,'applicationRevision',{alias}.application_revision,'tenantId',{alias}.execution_tenant,'projectId',{alias}.execution_project)"
    );
    let equal = owner_predicate(alias, &profile, &caller, legacy_param);
    format!("({alias}.application_id='system-agent' AND ({equal}))")
}
fn owner_fields(left: &str, right: &str) -> String {
    format!(
        "(({left})->>'applicationId'=({right})->>'applicationId' AND ({left})->>'applicationRevision'=({right})->>'applicationRevision' AND rtrim(({left})->>'runtimeUrl','/')=rtrim(({right})->>'runtimeUrl','/'))"
    )
}
fn owner_predicate(alias: &str, profile: &str, caller: &str, legacy_param: usize) -> String {
    let direct = owner_fields(profile, caller);
    let p_legacy = owner_fields(profile, "compat->'profile'");
    let p_canonical = owner_fields(profile, "compat->'canonicalOwner'");
    let c_legacy = owner_fields(caller, "compat->'profile'");
    let c_canonical = owner_fields(caller, "compat->'canonicalOwner'");
    format!(
        "({direct} OR EXISTS(SELECT 1 FROM jsonb_array_elements(${legacy_param}->'_runtimeOwnerAliases') compat WHERE compat->>'organizationId'={alias}.org_id::text AND compat->'profile'->>'tenantId'=({profile})->>'tenantId' AND compat->'profile'->>'projectId'=({profile})->>'projectId' AND ({p_legacy} OR {p_canonical}) AND ({c_legacy} OR {c_canonical})))"
    )
}
