use super::*;
use axum::{
    Json,
    extract::{Path, State},
    response::Response,
};
use serde::Deserialize;
use std::collections::BTreeMap;

static MUTATIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
pub(super) async fn guard() -> AppResult<tokio::sync::SemaphorePermit<'static>> {
    MUTATIONS
        .acquire()
        .await
        .map_err(|_| AppError::Unavailable("Providers are unavailable.".into()))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Create {
    operation_id: Uuid,
    library_id: String,
    method: String,
    scope: String,
    name: String,
    values: BTreeMap<String, String>,
}
async fn authorize_scope(state: &AppState, user: &CurrentUser, scope: &str) -> AppResult<()> {
    match scope {
        "personal" => Ok(()),
        "instance" if instance_admin(state, user).await? => Ok(()),
        _ => Err(AppError::Forbidden),
    }
}
pub(super) async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(args): Json<Create>,
) -> AppResult<Response> {
    let _guard = guard().await?;
    authorize_scope(&state, &user, &args.scope).await?;
    import_legacy(&state.pool, user.user_id).await?;
    if args.name.trim().is_empty() || args.name.len() > 120 {
        return Err(invalid("Enter a provider name."));
    }
    let prepared = credentials::prepare(&args.library_id, &args.method, &args.values)?;
    let entry = system_provider_library::entry(&args.library_id).ok_or(AppError::NotFound)?;
    let id = args.operation_id;
    let name = system_provider_library::connection_name(&id.simple().to_string());
    let profile = system_provider_library::profile_name(&id.simple().to_string());
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,public_config) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12) ON CONFLICT(id) DO NOTHING")
        .bind(id).bind(tenant()?).bind(&args.library_id).bind(&args.method).bind(entry.slot).bind(&args.scope)
        .bind((args.scope=="personal").then_some(user.user_id)).bind(user.user_id).bind(args.name.trim()).bind(name).bind(profile)
        .bind(serde_json::to_value(&prepared.public).map_err(|_|AppError::Forbidden)?).execute(&state.pool).await?;
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if row.get::<String, _>("tenant_id") != tenant()?
        || row.get::<Option<Uuid>, _>("created_by") != Some(user.user_id)
        || row.get::<String, _>("library_id") != args.library_id
        || row.get::<String, _>("scope") != args.scope
        || row.get::<String, _>("method") != args.method
        || row.get::<String, _>("label") != args.name.trim()
        || row.get::<Value, _>("public_config") != json!(prepared.public)
        || row.get::<String, _>("state") == "revoked"
    {
        return Err(AppError::Conflict(
            "Provider operation identity was reused.".into(),
        ));
    }
    let new = row.get::<String, _>("state") != "active";
    if new {
        connect(&state, user.user_id, &row, prepared).await?;
    }
    tx.commit().await?;
    if new {
        activate(&state, id, false).await?;
    }
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    Ok(routes::response(repository::projection(&row, true)))
}
pub(super) async fn connect(
    state: &AppState,
    actor: Uuid,
    row: &PgRow,
    prepared: credentials::Prepared,
) -> AppResult<()> {
    let id = row.get::<Uuid, _>("id").simple().to_string();
    let resolved = system_provider_library::resolve(
        &row.get::<String, _>("library_id"),
        &row.get::<String, _>("method"),
        &id,
        &prepared.public,
    )
    .map_err(invalid)?;
    let name = system_provider_library::connection_name(&id);
    let org = match row.get::<Option<Uuid>, _>("org_id") {
        Some(org) => org,
        None => context_org(&state.pool, actor).await?,
    };
    let access = crate::sandbox_access::SandboxAccess::from_env()
        .ok_or_else(|| AppError::Unavailable("OpenShell is unavailable.".into()))?;
    access
        .connect_provider(
            &name,
            &resolved,
            prepared.credentials,
            prepared.material,
            prepared.expires_at,
            row.get("revision"),
            actor,
            org,
        )
        .await
        .map_err(|error| {
            tracing::warn!(%error,"provider connection failed");
            AppError::Unavailable(
                "Could not connect this provider. Check the credentials and retry.".into(),
            )
        })
}
pub(super) async fn select(state: &AppState, id: Uuid) -> AppResult<()> {
    activate(state, id, false).await
}
pub(super) async fn activate_migrated(state: &AppState, id: Uuid) -> AppResult<()> {
    activate(state, id, true).await
}
async fn activate(state: &AppState, id: Uuid, preserve_selection: bool) -> AppResult<()> {
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(734901)")
        .execute(&mut *tx)
        .await?;
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if matches!(
        row.get::<String, _>("state").as_str(),
        "revoked" | "revoking"
    ) {
        return Err(AppError::Conflict("Provider was disconnected.".into()));
    }
    if preserve_selection {
        let selected: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM provider_connections WHERE tenant_id=$1 AND slot=$2 AND scope=$3 AND owner_user_id IS NOT DISTINCT FROM $4 AND org_id IS NOT DISTINCT FROM $5 AND selected AND id<>$6)")
            .bind(row.get::<String,_>("tenant_id")).bind(row.get::<String,_>("slot")).bind(row.get::<String,_>("scope"))
            .bind(row.get::<Option<Uuid>,_>("owner_user_id")).bind(row.get::<Option<Uuid>,_>("org_id")).bind(id).fetch_one(&mut *tx).await?;
        if selected {
            tx.commit().await?;
            return Ok(());
        }
    }
    sqlx::query("UPDATE provider_connections SET selected=false WHERE tenant_id=$1 AND slot=$2 AND scope=$3 AND owner_user_id IS NOT DISTINCT FROM $4 AND org_id IS NOT DISTINCT FROM $5 AND selected")
        .bind(row.get::<String,_>("tenant_id")).bind(row.get::<String,_>("slot")).bind(row.get::<String,_>("scope"))
        .bind(row.get::<Option<Uuid>,_>("owner_user_id")).bind(row.get::<Option<Uuid>,_>("org_id")).execute(&mut *tx).await?;
    sqlx::query(
        "UPDATE provider_connections SET state='active',selected=true,updated_at=now() WHERE id=$1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    changed(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn changed(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>) -> AppResult<()> {
    sqlx::query("UPDATE team_delivery_environments SET provider_revision=provider_revision+1")
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE team_workspaces SET provider_revision=provider_revision+1")
        .execute(&mut **tx)
        .await?;
    Ok(())
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Replace {
    revision: i64,
    values: BTreeMap<String, String>,
    scope: Option<String>,
}
pub(super) async fn replace(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(args): Json<Replace>,
) -> AppResult<Response> {
    let _guard = guard().await?;
    let before = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 AND tenant_id=$2")
        .bind(id)
        .bind(tenant()?)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    if !repository::can_manage(&state, &user, &before).await? {
        return Err(AppError::Forbidden);
    }
    let old_scope = before.get::<String, _>("scope");
    let scope = args.scope.as_deref().unwrap_or(&old_scope);
    authorize_scope(&state, &user, scope).await?;
    let prepared = credentials::prepare(
        &before.get::<String, _>("library_id"),
        &before.get::<String, _>("method"),
        &args.values,
    )?;
    let legacy = before.get::<Option<String>, _>("legacy_kind").is_some();
    if !legacy && scope != old_scope {
        return Err(invalid("Create a new provider to change who can use it."));
    }
    if !legacy && before.get::<Value, _>("public_config") != json!(prepared.public) {
        return Err(invalid(
            "Create a new provider to change its endpoint or account.",
        ));
    }
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if row.get::<i64, _>("revision") != args.revision || row.get::<String, _>("state") == "revoked"
    {
        return Err(AppError::Conflict("Reload the changed provider.".into()));
    }
    let config = json!(prepared.public);
    connect(&state, user.user_id, &row, prepared).await?;
    if legacy {
        disconnect_legacy(&state, &user, &row).await?;
    }
    sqlx::query("UPDATE provider_connections SET provider_name=$2,profile_name=$3,public_config=$4,scope=$5,owner_user_id=$6,org_id=NULL,selected=false,legacy_kind=NULL,revision=revision+1,updated_at=now() WHERE id=$1")
        .bind(id).bind(system_provider_library::connection_name(&id.simple().to_string())).bind(system_provider_library::profile_name(&id.simple().to_string()))
        .bind(config).bind(scope).bind((scope=="personal").then_some(user.user_id)).execute(&mut *tx).await?;
    tx.commit().await?;
    activate(&state, id, false).await?;
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    Ok(routes::response(repository::projection(&row, true)))
}
async fn disconnect_legacy(state: &AppState, user: &CurrentUser, row: &PgRow) -> AppResult<()> {
    let kind = row.get::<Option<String>, _>("legacy_kind");
    if kind.as_deref() != Some("codex") {
        let org = row
            .get::<Option<Uuid>, _>("org_id")
            .unwrap_or(context_org(&state.pool, user.user_id).await?);
        crate::sandbox_access::SandboxAccess::from_env()
            .ok_or(AppError::Forbidden)?
            .delete(&row.get::<String, _>("provider_name"), user.user_id, org)
            .await
            .map_err(|_| AppError::Unavailable("Could not disconnect the old provider.".into()))?;
    }
    match kind.as_deref() {
        Some("claude") => {
            sqlx::query(
                "UPDATE member_coding_subscriptions SET claude_saved_at=NULL WHERE user_id=$1",
            )
            .bind(user.user_id)
            .execute(&state.pool)
            .await?;
        }
        Some("codex") => {
            sqlx::query("UPDATE member_coding_subscriptions SET codex_saved_at=NULL,codex_handoff=NULL,codex_revision=codex_revision+1 WHERE user_id=$1").bind(user.user_id).execute(&state.pool).await?;
        }
        Some("model") => {
            sqlx::query("UPDATE model_connections SET state='revoked',is_default=false,revision=revision+1 WHERE id=$1").bind(row.get::<Uuid,_>("id")).execute(&state.pool).await?;
        }
        _ => {}
    }
    Ok(())
}
pub(super) async fn revoke(state: &AppState, user: &CurrentUser, before: PgRow) -> AppResult<()> {
    let id = before.get::<Uuid, _>("id");
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if row.get::<i64, _>("revision") != before.get::<i64, _>("revision") {
        return Err(AppError::Conflict("Reload the changed provider.".into()));
    }
    if row.get::<Option<String>, _>("legacy_kind").is_some() {
        disconnect_legacy(state, user, &row).await?;
    } else {
        let org = context_org(&state.pool, user.user_id).await?;
        crate::sandbox_access::SandboxAccess::from_env()
            .ok_or(AppError::Forbidden)?
            .revoke_provider(
                &row.get::<String, _>("provider_name"),
                &row.get::<String, _>("profile_name"),
                row.get("revision"),
                user.user_id,
                org,
            )
            .await
            .map_err(|_| {
                AppError::Unavailable(
                    "Could not disconnect this provider. Retry the action.".into(),
                )
            })?;
    }
    sqlx::query("UPDATE provider_connections SET state='revoked',selected=false,revision=revision+1,updated_at=now() WHERE id=$1").bind(id).execute(&mut *tx).await?;
    changed(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}
