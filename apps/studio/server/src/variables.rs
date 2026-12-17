//! Project variables. Secret material stays in the credential service; this API
//! returns only metadata for secret rows. Writes send bytes to the credential owner.
use crate::{
    AppState,
    auth::CurrentUser,
    authz::Authorization,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{delete, get, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgRow};
use std::collections::BTreeSet;
use uuid::Uuid;
pub(crate) mod agent;
mod environment;
mod preview_links;
mod resolution;
pub(crate) mod rows;
pub(crate) mod sealed;
pub(crate) mod secret_move;
pub(crate) mod secret_store;
mod secrets;
#[cfg(test)]
mod tests;
pub(crate) use resolution::{
    binding_snapshot, build_secrets_snapshot, build_snapshot, delivery_snapshot,
};

/// Connects app secret storage to the server's pool, logs which keys it has and starts the
/// background re-encryption after a key rotation. Every process that serves Studio calls it.
pub fn start_app_secrets(pool: &sqlx::PgPool) {
    sealed::register(pool);
    sealed::report_configuration();
    sealed::start_rotation(pool.clone());
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/secrets",
            axum::routing::post(secrets::save),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/secrets/{id}",
            delete(secrets::remove),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/variables",
            get(list).post(save),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/variables/delivery-environment",
            put(environment::select),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/preview-links",
            put(preview_links::set),
        )
        .route(
            "/api/v1/admin/organizations/{org}/projects/{project}/variables/{id}",
            delete(remove),
        )
        .route("/api/v1/admin/secret-keys", get(secret_keys))
}

/// Per key ID, how many app secrets use it, so an operator can see a key is unused before
/// removing it. Counts only, for installation admins.
async fn secret_keys(State(state): State<AppState>, user: CurrentUser) -> AppResult<Json<Value>> {
    let issuer = crate::auth::identity::IdentityConfig::from_env()?
        .ok_or(AppError::Forbidden)?
        .issuer;
    if !crate::auth::identity::installation_admin(&state.pool, &user, &issuer).await? {
        return Err(AppError::Forbidden);
    }
    Ok(Json(sealed::key_report(&state.pool).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    name: String,
    #[serde(default)]
    environment: String,
    value: String,
    consumers: BTreeSet<Consumer>,
    expected_revision: Option<i64>,
}

#[derive(Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
enum Consumer {
    Delivery,
    Build,
    Publication,
    Deployment,
}

impl Consumer {
    fn name(&self) -> &'static str {
        match self {
            Self::Delivery => "delivery",
            Self::Build => "build",
            Self::Publication => "publication",
            Self::Deployment => "deployment",
        }
    }
}

const MAX_VARIABLE_BYTES: usize = 65_536;

impl Input {
    fn validate(&self) -> AppResult<()> {
        let mut name = self.name.bytes();
        if self.name.len() > 128
            || !name
                .next()
                .is_some_and(|b| b.is_ascii_uppercase() || b == b'_')
            || !name.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
            || self.environment.len() > 128
            || !self
                .environment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            || self.value.len() > MAX_VARIABLE_BYTES
            || self.value.contains('\0')
            || self.expected_revision.is_some_and(|r| r < 1)
        {
            return Err(AppError::Invalid(
                "Provide a valid variable name, environment, value, and revision.".into(),
            ));
        }
        if self.consumers.contains(&Consumer::Delivery)
            && !resolution::delivery_name_allowed(&self.name)
        {
            return Err(AppError::Invalid(
                "Studio reserves this name. Enter a different variable name.".into(),
            ));
        }
        Ok(())
    }
}

fn projection(row: &PgRow) -> Value {
    let mut result = json!({"id":row.get::<Uuid,_>("id"),"name":row.get::<String,_>("name"),
        "environment":row.get::<String,_>("environment"),"kind":row.get::<String,_>("kind"),
        "consumers":row.get::<Vec<String>,_>("consumers"),"revision":row.get::<i64,_>("revision")});
    if row.get::<String, _>("kind") == "variable" {
        result["value"] = json!(row.get::<Option<String>, _>("value"));
    }
    result
}

async fn authorize(state: &AppState, actor: Uuid, org: Uuid, project: Uuid) -> AppResult<()> {
    state.authz.check(actor, org, org, "manage_org").await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM projects WHERE id=$1 AND org_id=$2)")
            .bind(project)
            .bind(org)
            .fetch_one(&state.pool)
            .await?;
    if !exists {
        return Err(AppError::NotFound);
    }
    Ok(())
}

async fn list(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
) -> AppResult<Json<Value>> {
    list_in(&state, user.user_id, org, project).await.map(Json)
}

/// The project's variables with values, its secrets as metadata only, the delivery
/// environment and preview links, as Settings > Variables and secrets shows them.
async fn list_in(state: &AppState, actor: Uuid, org: Uuid, project: Uuid) -> AppResult<Value> {
    authorize(state, actor, org, project).await?;
    let rows = rows::rows_on(&state.pool, project).await?;
    let selection = sqlx::query("SELECT delivery_variable_environment,delivery_variable_revision,preview_links FROM projects WHERE id=$1 AND org_id=$2")
        .bind(project).bind(org).fetch_optional(&state.pool).await?.ok_or(AppError::NotFound)?;
    Ok(
        json!({"projectId":project,"buildSecretsAvailable":secret_store::available(),"variables":rows.iter().map(projection).collect::<Vec<_>>(),
        "deliveryEnvironment":{"name":selection.get::<String,_>("delivery_variable_environment"),"revision":selection.get::<i64,_>("delivery_variable_revision")},
        "previewLinks":{"enabled":selection.get::<bool,_>("preview_links"),"offered":crate::team_work::preview::offered(),"sizePage":crate::team_work::instance_settings_page(state)}}),
    )
}

async fn save(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project)): Path<(Uuid, Uuid)>,
    Json(input): Json<Input>,
) -> AppResult<Json<Value>> {
    match save_in(&state, user.user_id, org, project, input, Mode::Save, None).await? {
        Saved::Written(row) | Saved::Replayed(row) => Ok(Json(row)),
        Saved::Taken { .. } => Err(AppError::Internal(anyhow::anyhow!(
            "a variable save by name reported a taken name"
        ))),
    }
}

/// Which row a variable write may change.
enum Mode {
    /// Settings: create the name, or change it at `expected_revision`.
    Save,
    /// Create only, as the row with this id: a retry with the same id returns that row.
    Create(Uuid),
    /// Change only the row with this id, at `expected_revision`.
    Update(Uuid),
}

/// What a variable write did.
pub(crate) enum Saved {
    Written(Value),
    /// `Mode::Create` found the row its own id made before: nothing changed.
    Replayed(Value),
    /// `Mode::Create` found another row with this name and environment: nothing changed.
    Taken {
        id: Uuid,
        kind: String,
        revision: i64,
    },
}

async fn save_in(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    input: Input,
    mode: Mode,
    grant: Option<WriteGrant<'_>>,
) -> AppResult<Saved> {
    input.validate()?;
    authorize(state, actor, org, project).await?;
    let rechecked = recheck_variable_grant(state, grant).await?;
    let mut tx = state.pool.begin().await?;
    check_write_authority(state, &mut tx, actor, org, project, rechecked.as_ref()).await?;
    let consumers: Vec<&str> = input.consumers.iter().map(Consumer::name).collect();
    let prior = sqlx::query("SELECT id,name,environment,kind,value,consumers,revision FROM project_variables WHERE project_id=$1 AND environment=$2 AND name=$3 FOR UPDATE")
        .bind(project).bind(&input.environment).bind(&input.name).fetch_optional(&mut *tx).await?;
    let row = match (prior, mode) {
        (Some(prior), Mode::Create(id)) if prior.get::<Uuid, _>("id") == id => {
            return Ok(Saved::Replayed(projection(&prior)));
        }
        (Some(prior), Mode::Create(_)) => {
            return Ok(Saved::Taken {
                id: prior.get("id"),
                kind: prior.get("kind"),
                revision: prior.get("revision"),
            });
        }
        (Some(prior), Mode::Update(id)) if prior.get::<Uuid, _>("id") != id => {
            return Err(AppError::Conflict(
                "The variable changed or no longer exists; reload it.".into(),
            ));
        }
        (Some(prior), Mode::Save | Mode::Update(_)) => {
            if prior.get::<String, _>("kind") != "variable" {
                return Err(AppError::Forbidden);
            }
            if Some(prior.get::<i64, _>("revision")) != input.expected_revision {
                return Err(AppError::Conflict(
                    "Reload the variable before changing it.".into(),
                ));
            }
            sqlx::query("UPDATE project_variables SET value=$2,consumers=$3,revision=revision+1,updated_by=$4,updated_at=now() WHERE id=$1 RETURNING id,name,environment,kind,value,consumers,revision")
                .bind(prior.get::<Uuid,_>("id")).bind(&input.value).bind(&consumers).bind(actor).fetch_one(&mut *tx).await?
        }
        (None, mode) => {
            if input.expected_revision.is_some() || matches!(mode, Mode::Update(_)) {
                return Err(AppError::Conflict("The variable no longer exists.".into()));
            }
            let id = match mode {
                Mode::Create(id) => id,
                _ => Uuid::new_v4(),
            };
            sqlx::query("INSERT INTO project_variables(id,project_id,environment,name,kind,value,consumers,updated_by) VALUES($7,$1,$2,$3,'variable',$4,$5,$6) ON CONFLICT DO NOTHING RETURNING id,name,environment,kind,value,consumers,revision")
                .bind(project).bind(&input.environment).bind(&input.name).bind(&input.value).bind(&consumers).bind(actor).bind(id).fetch_optional(&mut *tx).await?
                .ok_or_else(|| AppError::Conflict("Someone else just created this variable. Reload the page and try again.".into()))?
        }
    };
    Authorization::bump_in_tx(&mut tx, org, actor, project, "project.variable.save",
        json!({"name":input.name,"environment":input.environment,"consumers":consumers,"revision":row.get::<i64,_>("revision")})).await?;
    let result = projection(&row);
    audit_settings_write(&mut tx, grant, row.get("id"), false).await?;
    tx.commit().await?;
    Ok(Saved::Written(result))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    revision: i64,
}

async fn remove(
    State(state): State<AppState>,
    user: CurrentUser,
    Path((org, project, id)): Path<(Uuid, Uuid, Uuid)>,
    Query(expected): Query<Revision>,
) -> AppResult<StatusCode> {
    remove_in(
        &state,
        user.user_id,
        org,
        project,
        id,
        expected.revision,
        None,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Clone, Copy)]
pub(crate) enum WriteGrant<'a> {
    Legacy(&'a crate::agent_access::Grant),
    Settings(&'a crate::agent_access::Grant),
}

async fn audit_settings_write(
    tx: &mut sqlx::PgConnection,
    grant: Option<WriteGrant<'_>>,
    id: Uuid,
    removal: bool,
) -> AppResult<()> {
    if let Some(WriteGrant::Settings(grant)) = grant {
        let key = if removal {
            format!("variables/{id}/removal")
        } else {
            format!("variables/{id}")
        };
        crate::agent_access::audit_operation_in(
            tx,
            grant,
            crate::settings::UPDATE,
            &Value::Null,
            crate::settings::audit_subject("project", &key),
            true,
        )
        .await?;
    }
    Ok(())
}

async fn recheck_variable_grant(
    state: &AppState,
    grant: Option<WriteGrant<'_>>,
) -> AppResult<Option<crate::agent_access::RoleRechecked>> {
    match grant {
        Some(WriteGrant::Legacy(grant) | WriteGrant::Settings(grant)) => {
            crate::agent_access::recheck_member(state, grant.id)
                .await
                .map(Some)
        }
        None => Ok(None),
    }
}

async fn check_write_authority(
    state: &AppState,
    tx: &mut sqlx::PgConnection,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    rechecked: Option<&crate::agent_access::RoleRechecked>,
) -> AppResult<()> {
    if let Some(rechecked) = rechecked {
        let live =
            crate::agent_access::rechecked_grant_on(state, rechecked, project, Some(tx)).await?;
        if live.actor_id != actor || live.org_id != org {
            return Err(AppError::Forbidden);
        }
    }
    state
        .authz
        .check_in_tx(tx, actor, org, org, "manage_org")
        .await
}

async fn remove_in(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    id: Uuid,
    revision: i64,
    grant: Option<WriteGrant<'_>>,
) -> AppResult<()> {
    authorize(state, actor, org, project).await?;
    let rechecked = recheck_variable_grant(state, grant).await?;
    let mut tx = state.pool.begin().await?;
    check_write_authority(state, &mut tx, actor, org, project, rechecked.as_ref()).await?;
    let row = sqlx::query("DELETE FROM project_variables WHERE id=$1 AND project_id=$2 AND revision=$3 AND kind='variable' RETURNING name,environment")
        .bind(id).bind(project).bind(revision).fetch_optional(&mut *tx).await?
        .ok_or_else(|| AppError::Conflict("The variable changed or no longer exists; reload it.".into()))?;
    Authorization::bump_in_tx(&mut tx, org, actor, project, "project.variable.delete",
        json!({"name":row.get::<String,_>("name"),"environment":row.get::<String,_>("environment")})).await?;
    audit_settings_write(&mut tx, grant, id, true).await?;
    tx.commit().await?;
    Ok(())
}
