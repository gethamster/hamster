//! One scoped provider registry; each capability retains its credential owner.
mod credentials;
pub(crate) mod infrastructure;
mod key_check;
mod migration;
mod mutations;
#[cfg(test)]
pub(crate) use mutations::mark_revoked as test_mark_revoked;
mod oauth;
mod oauth_claude;
mod oauth_codex;
mod oauth_cursor;
mod oauth_native;
mod provider_identities;
mod recipes;
mod repository;
mod revocations;
pub use revocations::run as finish_revocations;
mod routes;
pub(crate) mod runner_sessions;
mod runners;
mod shared_hosts;
#[cfg(test)]
mod tests;
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
#[cfg(test)]
pub(crate) use oauth::attempts_for;
pub(crate) use oauth::{
    CURSOR_UNUSED, offered, rollout_hold_seconds, start_for_member, status_for_member,
    submit_for_member, subscription, used_for_coding,
};
pub(crate) use oauth_codex::models as codex_models;
pub(crate) use recipes::refresh_selected;
pub(crate) use repository::can_detach;
pub(crate) use repository::{
    authorize_credential, coding_subscription_providers, coding_subscriptions, held_in_slot,
    selected, selected_codex_account, selected_on,
};
pub fn router() -> axum::Router<AppState> {
    routes::router()
        .merge(infrastructure::router())
        .merge(runners::router())
        .merge(runner_sessions::router())
}
use serde_json::{Value, json};
use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;

/// Import an operator-selected Codex sign-in into the local team fixture.
/// This is not an HTTP endpoint; normal installations retain browser sign-in.
pub async fn import_local_codex(
    state: &AppState,
    actor: Uuid,
    path: &std::path::Path,
    operation: Uuid,
) -> AppResult<()> {
    if state.config.installation != "team-alignment" || !state.config.bind.ip().is_loopback() {
        return Err(AppError::Forbidden);
    }
    let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM provider_connections WHERE id=$1 AND owner_user_id=$2 AND library_id='codex' AND state='active')")
        .bind(operation).bind(actor).fetch_one(&state.pool).await?;
    if active {
        return Ok(());
    }
    let auth = std::fs::read_to_string(path)
        .map_err(|_| invalid("Could not read the selected local Codex sign-in file."))?;
    mutations::create_connection(
        state,
        &CurrentUser {
            user_id: actor,
            session_id: Uuid::nil(),
        },
        mutations::Create {
            operation_id: operation,
            library_id: "codex".into(),
            method: "subscription".into(),
            scope: "personal".into(),
            name: "Local development Codex".into(),
            values: [("authJson".into(), auth)].into(),
        },
    )
    .await?;
    Ok(())
}

fn tenant() -> AppResult<String> {
    studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT").map_err(|_| {
        AppError::Unavailable("Providers are unavailable for this installation.".into())
    })
}
fn execution_scope() -> AppResult<system_provider_library::ExecutionScope> {
    crate::sandbox_access::provider_execution_scope().map_err(AppError::Internal)
}
/// Which model endpoints this installation accepts. A Studio whose model calls go through
/// the hosted transport serves a hosted tenant: its endpoints stay public, so neither
/// Studio nor a sandbox reaches into the host's loopback. Sandbox access applies the same
/// rule from its own deployment profile.
pub(crate) fn endpoint_reach() -> AppResult<system_provider_library::EndpointReach> {
    Ok(if crate::provider_models::hosted_transport()? {
        system_provider_library::EndpointReach::Public
    } else {
        system_provider_library::EndpointReach::Host
    })
}
async fn instance_admin(state: &AppState, user: &CurrentUser) -> AppResult<bool> {
    let Some(config) = crate::auth::identity::IdentityConfig::from_env()? else {
        return Ok(false);
    };
    crate::auth::identity::installation_admin(&state.pool, user, &config.issuer).await
}
async fn context_org(pool: &sqlx::PgPool, actor: Uuid) -> AppResult<Uuid> {
    sqlx::query_scalar(
        "SELECT org_id FROM memberships WHERE user_id=$1 AND active ORDER BY org_id LIMIT 1",
    )
    .bind(actor)
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::Forbidden)
}
fn invalid(message: impl Into<String>) -> AppError {
    AppError::Invalid(message.into())
}

/// A held legacy Claude sign-in, as `import_legacy` stores it, for tests of readers.
#[cfg(test)]
pub(crate) const TEST_LEGACY_CLAUDE: &str = "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected,legacy_kind) VALUES(gen_random_uuid(),'legacy-test','claude-code','subscription','claude-code','personal',$1::uuid,$1::uuid,'Claude','claude-sub-' || replace($1::uuid::text,'-',''),'claude-subscription','active',false,'claude')";

pub(crate) async fn import_legacy(pool: &sqlx::PgPool, actor: Uuid) -> AppResult<()> {
    import_legacy_rows(&mut *pool.acquire().await?, Some(actor)).await
}

/// [`import_legacy`] through `conn` alone, for a caller that holds a transaction.
pub(crate) async fn import_legacy_on(conn: &mut sqlx::PgConnection, actor: Uuid) -> AppResult<()> {
    import_legacy_rows(conn, Some(actor)).await
}

/// Imports every member's legacy rows, so readers can use `provider_connections` alone.
/// Idempotent: a member already imported, or who disconnected, gains no new row.
pub(crate) async fn import_all_legacy(pool: &sqlx::PgPool) -> AppResult<()> {
    import_legacy_rows(&mut *pool.acquire().await?, None).await
}

async fn import_legacy_rows(conn: &mut sqlx::PgConnection, actor: Option<Uuid>) -> AppResult<()> {
    let tenant = tenant()?;
    for (kind, library, profile, column, state, selected) in [
        (
            "claude",
            "claude-code",
            "claude-subscription",
            "claude_saved_at",
            "active",
            true,
        ),
        ("codex", "codex", "", "codex_saved_at", "pending", false),
    ] {
        // The provider names match `claude_provider` and the earlier per-member Codex name.
        let provider = if kind == "claude" {
            "'claude-sub-' || left(replace(user_id::text,'-',''),12)"
        } else {
            "'legacy-codex-' || replace(user_id::text,'-','')"
        };
        let query = format!(
            "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,created_by,label,provider_name,profile_name,state,selected,legacy_kind,created_at) SELECT md5($1 || ':' || $2 || ':' || user_id::text)::uuid,$1,$4,'subscription',$4,'personal',user_id,user_id,$5,{provider},$6,$7,$8,$2,{column} FROM member_coding_subscriptions WHERE ($3::uuid IS NULL OR user_id=$3) AND {column} IS NOT NULL ON CONFLICT DO NOTHING"
        );
        sqlx::query(&query)
            .bind(&tenant)
            .bind(kind)
            .bind(actor)
            .bind(library)
            .bind(if kind == "claude" { "Claude" } else { "Codex" })
            .bind(profile)
            .bind(state)
            .bind(selected)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}
