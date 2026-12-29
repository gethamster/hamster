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
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Create {
    pub(super) operation_id: Uuid,
    pub(super) library_id: String,
    pub(super) method: String,
    pub(super) scope: String,
    pub(super) name: String,
    pub(super) values: BTreeMap<String, String>,
}
pub(super) async fn authorize_scope(
    state: &AppState,
    user: &CurrentUser,
    scope: &str,
) -> AppResult<()> {
    match scope {
        "personal" => Ok(()),
        "instance" if instance_admin(state, user).await? => Ok(()),
        _ => Err(AppError::Forbidden),
    }
}
pub(super) fn valid_name(name: &str) -> AppResult<()> {
    if name.trim().is_empty() || name.chars().count() > 120 {
        return Err(invalid("Enter a provider name."));
    }
    Ok(())
}
pub(super) async fn create(
    State(state): State<AppState>,
    user: CurrentUser,
    Json(args): Json<Create>,
) -> AppResult<Response> {
    reject_oauth_fields(&args.library_id, &args.method)?;
    create_connection(&state, &user, args).await
}

pub(super) fn reject_oauth_fields(library: &str, method: &str) -> AppResult<()> {
    let entry = system_provider_library::entry(library).ok_or(AppError::NotFound)?;
    let method = entry
        .methods
        .iter()
        .find(|item| item.id == method)
        .ok_or(AppError::Forbidden)?;
    if method.flow == "oauth" {
        return Err(invalid("Use Sign in to connect this provider."));
    }
    Ok(())
}

enum CredentialSource {
    Form,
    OAuth,
}
impl CredentialSource {
    fn prepare(
        &self,
        library: &str,
        method: &str,
        values: &BTreeMap<String, String>,
    ) -> AppResult<credentials::Prepared> {
        match self {
            Self::Form => credentials::prepare(library, method, values),
            Self::OAuth => credentials::prepare_oauth(library, method, values),
        }
    }
}
pub(super) async fn create_connection(
    state: &AppState,
    user: &CurrentUser,
    args: Create,
) -> AppResult<Response> {
    create_with_source(state, user, args, CredentialSource::Form).await
}
pub(super) async fn create_oauth_connection(
    state: &AppState,
    user: &CurrentUser,
    args: Create,
) -> AppResult<Response> {
    create_with_source(state, user, args, CredentialSource::OAuth).await
}
async fn create_with_source(
    state: &AppState,
    user: &CurrentUser,
    args: Create,
    source: CredentialSource,
) -> AppResult<Response> {
    let _guard = guard().await?;
    authorize_scope(state, user, &args.scope).await?;
    import_legacy(&state.pool, user.user_id).await?;
    valid_name(&args.name)?;
    if args.library_id == "openai-compatible" {
        crate::provider_models::endpoints::require().await?;
    }
    let prepared = source.prepare(&args.library_id, &args.method, &args.values)?;
    // Check the recipe (such as an endpoint this installation cannot reach) before the
    // connection is stored, so a refused one leaves no provider behind.
    let resolved = resolve(
        &args.library_id,
        &args.method,
        &args.operation_id.simple().to_string(),
        &prepared.public,
    )?;
    let entry = system_provider_library::entry(&args.library_id).ok_or(AppError::NotFound)?;
    let candidate = shared_hosts::Candidate {
        library: &args.library_id,
        slot: entry.slot,
        scope: &args.scope,
        profile: &resolved.profile,
    };
    shared_hosts::refuse(state, user, candidate).await?;
    if matches!(source, CredentialSource::Form) {
        key_check::verify(&args.library_id, &prepared.credentials).await?;
    }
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
        || matches!(
            row.get::<String, _>("state").as_str(),
            "revoked" | "revoking"
        )
    {
        return Err(AppError::Conflict(
            concat!(
                studio_core::product_name!(),
                " already used this request for a different change. Reload the page and try again."
            )
            .into(),
        ));
    }
    let new = row.get::<String, _>("state") != "active";
    if new && let Err(error) = connect(state, user.user_id, &row, prepared).await {
        drop(tx);
        // A connection that never became active is not a provider to reconnect: remove it.
        // The person tries again with what the error says.
        sqlx::query("DELETE FROM provider_connections WHERE id=$1 AND state<>'active'")
            .bind(id)
            .execute(&state.pool)
            .await?;
        return Err(error);
    }
    tx.commit().await?;
    if new {
        activate(state, id, false).await?;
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
    let resolved = resolve(
        &row.get::<String, _>("library_id"),
        &row.get::<String, _>("method"),
        &id,
        &prepared.public,
    )?;
    let name = system_provider_library::connection_name(&id);
    let org = match row.get::<Option<Uuid>, _>("org_id") {
        Some(org) => org,
        None => context_org(&state.pool, actor).await?,
    };
    let access = crate::sandbox_access::SandboxAccess::from_env()
        .ok_or_else(|| connection_error(crate::sandbox_access::Error::NotConfigured))?;
    // A finished sign-in's token exists only in this request, so a save that did not
    // reach the gateway is tried again before the member must sign in again.
    let mut pause = SAVE_RETRY;
    for _ in 1..SAVE_ATTEMPTS {
        match access
            .connect_provider(
                &name,
                &resolved,
                prepared.credentials.clone(),
                prepared.material.clone(),
                prepared.expires_at,
                row.get("revision"),
                actor,
                org,
            )
            .await
        {
            Err(error) if transient(&error) => {
                tracing::warn!(%error, step = "save_to_sandbox_gateway", "provider save did not reach the gateway; retrying");
                tokio::time::sleep(pause).await;
                pause *= 2;
            }
            result => return result.map_err(connection_error),
        }
    }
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
        .map_err(connection_error)
}

/// The connection's recipe on this installation: its execution scope and the endpoints it
/// may reach ([`super::endpoint_reach`]).
fn resolve(
    library: &str,
    method: &str,
    id: &str,
    public: &BTreeMap<String, String>,
) -> AppResult<system_provider_library::Resolved> {
    // Selection metadata belongs to Studio, not the released OpenShell profile recipe.
    let mut public = public.clone();
    if library == "openai-compatible" {
        public.remove("transport");
        public.remove("models");
    }
    system_provider_library::resolve_for_reach(
        library,
        method,
        id,
        &public,
        execution_scope()?,
        super::endpoint_reach()?,
    )
    .map_err(invalid)
}

const SAVE_ATTEMPTS: u32 = 3;
const SAVE_RETRY: std::time::Duration = std::time::Duration::from_millis(500);

/// A save that did not reach the gateway or got no answer, which is safe to repeat:
/// each step replaces the provider in place.
pub(super) fn transient(error: &crate::sandbox_access::Error) -> bool {
    use crate::sandbox_access::Error;
    use tonic::Code;
    matches!(
        error,
        Error::Unavailable | Error::Status(Code::Unavailable | Code::DeadlineExceeded)
    )
}

/// The credentials were accepted (an API key, or a finished sign-in); the
/// failure is in saving them to the sandbox gateway. Say what failed and what
/// helps, and log the cause (never the credentials).
pub(super) fn connection_error(error: crate::sandbox_access::Error) -> AppError {
    use crate::sandbox_access::Error;
    use tonic::Code;
    tracing::warn!(%error, step = "save_to_sandbox_gateway", "provider connection failed");
    let message = match error {
        Error::ExecutionScopeMismatch => {
            "This provider uses a different execution scope. Disconnect it and create a new connection for this installation.".to_owned()
        }
        Error::Status(Code::ResourceExhausted) => {
            "The sandbox gateway has reached its operation limit. Wait a minute and try again. If it keeps failing, contact support@tryhamster.com with the instance address.".to_owned()
        }
        Error::Unavailable | Error::Status(Code::Unavailable | Code::DeadlineExceeded | Code::Aborted | Code::Cancelled) => {
            "Could not save the credentials: the sandbox gateway did not respond. Retry in a moment.".to_owned()
        }
        Error::ProfileRefused => {
            "Could not save the credentials: the sandbox gateway refused this provider's setup. Contact support@tryhamster.com with the instance address. Signing in again will not help.".to_owned()
        }
        Error::NotConfigured | Error::Status(Code::Unauthenticated | Code::PermissionDenied) => {
            "Could not save the credentials: this installation's sandbox access is not set up. An administrator needs to check sandbox access.".to_owned()
        }
        Error::Status(Code::InvalidArgument | Code::FailedPrecondition) => {
            "Could not save the credentials: the sandbox gateway rejected them. Check them, or sign in again.".to_owned()
        }
        Error::Status(code) => format!(
            "Could not save the credentials to the sandbox gateway ({code:?}). Retry, and report it if it keeps failing."
        ),
        // Only sandbox access's GitHub routes answer over HTTP; a provider
        // save reaching one is outside the contract.
        Error::Http { .. } | Error::Decode => {
            "Could not save the credentials to the sandbox gateway. Retry, and report it if it keeps failing.".to_owned()
        }
    };
    AppError::Unavailable(message)
}
pub(super) async fn select(state: &AppState, user: &CurrentUser, row: &PgRow) -> AppResult<()> {
    // A legacy row can lack a recipe of this library; it then has no rule to compare.
    if let Ok(resolved) = stored_recipe(row) {
        let candidate = shared_hosts::Candidate {
            library: row.get("library_id"),
            slot: row.get("slot"),
            scope: row.get("scope"),
            profile: &resolved.profile,
        };
        shared_hosts::refuse(state, user, candidate).await?;
    }
    activate(state, row.get("id"), false).await
}

/// The recipe of a stored connection, from what the row says about it.
pub(super) fn stored_recipe(row: &PgRow) -> AppResult<system_provider_library::Resolved> {
    let public =
        serde_json::from_value(row.get("public_config")).map_err(|_| AppError::Forbidden)?;
    resolve(
        row.get("library_id"),
        row.get("method"),
        &row.get::<Uuid, _>("id").simple().to_string(),
        &public,
    )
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
    pub(super) revision: i64,
    pub(super) values: BTreeMap<String, String>,
    pub(super) scope: Option<String>,
}
pub(super) async fn replace(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(args): Json<Replace>,
) -> AppResult<Response> {
    let row = sqlx::query(
        "SELECT library_id,method FROM provider_connections WHERE id=$1 AND tenant_id=$2",
    )
    .bind(id)
    .bind(tenant()?)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::NotFound)?;
    reject_oauth_fields(
        &row.get::<String, _>("library_id"),
        &row.get::<String, _>("method"),
    )?;
    replace_connection(&state, &user, id, args).await
}

pub(super) async fn replace_connection(
    state: &AppState,
    user: &CurrentUser,
    id: Uuid,
    args: Replace,
) -> AppResult<Response> {
    replace_with_source(state, user, id, args, CredentialSource::Form).await
}
pub(super) async fn replace_oauth_connection(
    state: &AppState,
    user: &CurrentUser,
    id: Uuid,
    args: Replace,
) -> AppResult<Response> {
    replace_with_source(state, user, id, args, CredentialSource::OAuth).await
}
async fn replace_with_source(
    state: &AppState,
    user: &CurrentUser,
    id: Uuid,
    args: Replace,
    source: CredentialSource,
) -> AppResult<Response> {
    let _guard = guard().await?;
    let before = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 AND tenant_id=$2")
        .bind(id)
        .bind(tenant()?)
        .fetch_optional(&state.pool)
        .await?
        .ok_or(AppError::NotFound)?;
    if !repository::can_manage(state, user, &before).await? {
        return Err(AppError::Forbidden);
    }
    if before.get::<i64, _>("revision") != args.revision
        || matches!(
            before.get::<String, _>("state").as_str(),
            "revoked" | "revoking"
        )
    {
        return Err(AppError::Conflict(
            "This provider changed. Reload the page and try again.".into(),
        ));
    }
    let old_scope = before.get::<String, _>("scope");
    let scope = args.scope.as_deref().unwrap_or(&old_scope);
    authorize_scope(state, user, scope).await?;
    let prepared = source.prepare(
        &before.get::<String, _>("library_id"),
        &before.get::<String, _>("method"),
        &args.values,
    )?;
    if matches!(source, CredentialSource::Form) {
        key_check::verify(
            &before.get::<String, _>("library_id"),
            &prepared.credentials,
        )
        .await?;
    }
    let legacy = before.get::<Option<String>, _>("legacy_kind").is_some();
    if !legacy && scope != old_scope {
        return Err(invalid("Create a new provider to change who can use it."));
    }
    if !legacy
        && !credentials::same_public(
            &before.get::<String, _>("library_id"),
            &before.get::<Value, _>("public_config"),
            &prepared.public,
        )
    {
        return Err(invalid(
            "Create a new provider to change its endpoint or account.",
        ));
    }
    if legacy {
        let draining = begin_drain(state, &before, "pending").await?;
        drop(_guard);
        if !delete_drained(state, user, &draining).await? {
            return Ok(routes::response(repository::projection(&draining, true)));
        }
        let _guard = guard().await?;
        return save_replacement(state, user, &draining, prepared, scope).await;
    }
    save_replacement(state, user, &before, prepared, scope).await
}

async fn save_replacement(
    state: &AppState,
    user: &CurrentUser,
    before: &PgRow,
    prepared: credentials::Prepared,
    scope: &str,
) -> AppResult<Response> {
    let id: Uuid = before.get("id");
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if row.get::<i64, _>("revision") != before.get::<i64, _>("revision")
        || matches!(
            row.get::<String, _>("state").as_str(),
            "revoked" | "revoking"
        )
    {
        return Err(AppError::Conflict(
            "This provider changed. Reload the page and try again.".into(),
        ));
    }
    if !repository::can_manage(state, user, &row).await? {
        return Err(AppError::Forbidden);
    }
    let config = json!(prepared.public);
    connect(state, user.user_id, &row, prepared).await?;
    clear_legacy(&mut tx, user, &row).await?;
    sqlx::query("UPDATE provider_connections SET provider_name=$2,profile_name=$3,public_config=$4,scope=$5,owner_user_id=$6,org_id=NULL,selected=false,legacy_kind=NULL,revision=revision+1,updated_at=now() WHERE id=$1")
        .bind(id).bind(system_provider_library::connection_name(&id.simple().to_string())).bind(system_provider_library::profile_name(&id.simple().to_string()))
        .bind(config).bind(scope).bind((scope=="personal").then_some(user.user_id)).execute(&mut *tx).await?;
    tx.commit().await?;
    activate(state, id, false).await?;
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    Ok(routes::response(repository::projection(&row, true)))
}

/// Publish the deselection before waiting for OpenShell's attachment drain.
/// A retry of a revocation resumes the same revision rather than re-notifying every owner.
async fn begin_drain(state: &AppState, before: &PgRow, phase: &str) -> AppResult<PgRow> {
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 FOR UPDATE")
        .bind(before.get::<Uuid, _>("id"))
        .fetch_one(&mut *tx)
        .await?;
    if row.get::<i64, _>("revision") != before.get::<i64, _>("revision") {
        return Err(AppError::Conflict(
            "This provider changed. Reload the page and try again.".into(),
        ));
    }
    let current: String = row.get("state");
    let staged_reconnect = phase == "pending"
        && current == "pending"
        && !row.get::<bool, _>("selected")
        && row.get::<i64, _>("revision") > 1
        && row.get::<Option<String>, _>("legacy_kind").is_some();
    if current == "revoked" || (phase == "revoking" && current == "revoking") || staged_reconnect {
        tx.commit().await?;
        return Ok(row);
    }
    if current == "revoking" {
        return Err(AppError::Conflict("Provider is disconnecting.".into()));
    }
    let row = sqlx::query("UPDATE provider_connections SET state=$2,selected=false,revision=revision+1,updated_at=now() WHERE id=$1 RETURNING *")
        .bind(row.get::<Uuid, _>("id")).bind(phase).fetch_one(&mut *tx).await?;
    changed(&mut tx).await?;
    tx.commit().await?;
    if phase == "revoking" && row.get::<String, _>("library_id") == "our-git" {
        crate::source::export_cache::remove(row.get::<Uuid, _>("id")).await;
    }
    Ok(row)
}

/// Every retry rechecks the initiating user's authority. No row transaction or
/// mutation permit survives the delay, so the owner can detach this provider.
async fn delete_drained(state: &AppState, user: &CurrentUser, draining: &PgRow) -> AppResult<bool> {
    use std::time::Duration;
    use studio_identity::sandbox_access::Error;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    loop {
        let attempt = async {
            let _guard = guard().await?;
            let row =
                sqlx::query("SELECT * FROM provider_connections WHERE id=$1 AND tenant_id=$2")
                    .bind(draining.get::<Uuid, _>("id"))
                    .bind(tenant()?)
                    .fetch_one(&state.pool)
                    .await?;
            if row.get::<i64, _>("revision") != draining.get::<i64, _>("revision")
                || row.get::<String, _>("state") != draining.get::<String, _>("state")
            {
                return Err(AppError::Conflict(
                    "This provider changed. Reload the page and try again.".into(),
                ));
            }
            if !repository::can_manage(state, user, &row).await? {
                return Err(AppError::Forbidden);
            }
            if row.get::<Option<String>, _>("legacy_kind").as_deref() == Some("codex") {
                return Ok(Ok(()));
            }
            let access = crate::sandbox_access::SandboxAccess::from_env().ok_or_else(|| {
                AppError::Unavailable(
                    concat!(
                        studio_core::product_name!(),
                        " cannot reach the sandbox service. Try again in a few minutes."
                    )
                    .into(),
                )
            })?;
            let org = match row.get::<Option<Uuid>, _>("org_id") {
                Some(org) => org,
                None => context_org(&state.pool, user.user_id).await?,
            };
            let name: String = row.get("provider_name");
            let result = if row.get::<Option<String>, _>("legacy_kind").is_some() {
                access.delete(&name, user.user_id, org).await
            } else {
                access
                    .revoke_provider(
                        &name,
                        &row.get::<String, _>("profile_name"),
                        row.get("revision"),
                        user.user_id,
                        org,
                    )
                    .await
            };
            Ok::<Result<(), Error>, AppError>(result)
        };
        match tokio::time::timeout_at(deadline, attempt).await {
            Ok(Ok(Ok(()))) => return Ok(true),
            Ok(Ok(Err(Error::Status(tonic::Code::FailedPrecondition)))) => {}
            Ok(Ok(Err(error))) => {
                tracing::warn!(%error, "provider deletion failed");
                return Err(AppError::Unavailable(
                    "Could not disconnect this provider. Retry the action.".into(),
                ));
            }
            Ok(Err(error)) => return Err(error),
            Err(_) => return Ok(false),
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep_until(
            (tokio::time::Instant::now() + Duration::from_secs(2)).min(deadline),
        )
        .await;
    }
}

async fn clear_legacy(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user: &CurrentUser,
    row: &PgRow,
) -> AppResult<()> {
    match row.get::<Option<String>, _>("legacy_kind").as_deref() {
        Some("claude") => {
            sqlx::query(
                "UPDATE member_coding_subscriptions SET claude_saved_at=NULL WHERE user_id=$1",
            )
            .bind(user.user_id)
            .execute(&mut **tx)
            .await?;
        }
        Some("codex") => {
            sqlx::query("UPDATE member_coding_subscriptions SET codex_saved_at=NULL,codex_handoff=NULL,codex_revision=codex_revision+1 WHERE user_id=$1")
                .bind(user.user_id).execute(&mut **tx).await?;
        }
        Some("model") => {
            sqlx::query("UPDATE model_connections SET state='revoked',is_default=false,revision=revision+1 WHERE id=$1")
                .bind(row.get::<Uuid, _>("id")).execute(&mut **tx).await?;
        }
        _ => {}
    }
    Ok(())
}

pub(super) async fn revoke(state: &AppState, user: &CurrentUser, before: PgRow) -> AppResult<()> {
    let guard = guard().await?;
    let draining = begin_drain(state, &before, "revoking").await?;
    drop(guard);
    if draining.get::<String, _>("state") == "revoked" {
        return Ok(());
    }
    if !delete_drained(state, user, &draining).await? {
        // A sandbox still holds the provider. The background pass finishes the revoke
        // once its owner detaches it.
        tracing::warn!(
            id = %draining.get::<Uuid, _>("id"),
            provider = %draining.get::<String, _>("provider_name"),
            "provider revocation waits for a sandbox to detach the provider; it finishes in the background"
        );
        return Ok(());
    }
    mark_revoked(state, user, &draining, true).await
}

/// Mark a drained revocation revoked, unless it changed since `draining` was read. A
/// member's request checks again that they may manage it (`authorize`); the background
/// pass that finishes one (`revocations`) acts on the revoke already authorized.
pub(crate) async fn mark_revoked(
    state: &AppState,
    user: &CurrentUser,
    draining: &PgRow,
    authorize: bool,
) -> AppResult<()> {
    let _guard = self::guard().await?;
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query("SELECT * FROM provider_connections WHERE id=$1 FOR UPDATE")
        .bind(draining.get::<Uuid, _>("id"))
        .fetch_one(&mut *tx)
        .await?;
    if row.get::<i64, _>("revision") != draining.get::<i64, _>("revision")
        || row.get::<String, _>("state") != "revoking"
    {
        return Err(AppError::Conflict(
            "This provider changed. Reload the page and try again.".into(),
        ));
    }
    if authorize && !repository::can_manage(state, user, &row).await? {
        return Err(AppError::Forbidden);
    }
    clear_legacy(&mut tx, user, &row).await?;
    sqlx::query("UPDATE provider_connections SET state='revoked',updated_at=now() WHERE id=$1")
        .bind(row.get::<Uuid, _>("id"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    if row.get::<String, _>("library_id") == "our-git" {
        crate::source::export_cache::remove(row.get::<Uuid, _>("id")).await;
    }
    Ok(())
}
