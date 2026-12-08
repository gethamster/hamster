//! Trusted host-only export for an authorized model claim.
use super::*;
use crate::intelligence::ExecutionContext;
use system_sandbox_credential_relay::{Config, Primary, Source};
use zeroize::Zeroizing;

pub(crate) enum CallCredential {
    Key(Zeroizing<String>),
    Grant(Zeroizing<String>),
}

/// The stored call's credential, for a claim whose scope `context` the caller has already
/// resolved. A broker's claim gives up sooner (`model_access::permits::CLAIM_SECONDS`) and
/// logs the step and timings; this bound is for a claim with no limit of its own.
pub(crate) async fn for_call(
    state: &AppState,
    context: &ExecutionContext,
    row: &PgRow,
) -> AppResult<CallCredential> {
    tokio::time::timeout(EXPORT_LIMIT, configured(state, context, row))
        .await
        .map_err(|_| unavailable())?
}
const EXPORT_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

pub(super) async fn endpoint_export_available() -> bool {
    #[cfg(test)]
    if TEST_SOURCE.lock().unwrap().is_some() {
        return true;
    }
    let Some(access) = crate::sandbox_access::SandboxAccess::from_env() else {
        return false;
    };
    matches!(tokio::time::timeout(std::time::Duration::from_secs(2), access.model_credentials(None)).await,
        Ok(Ok(value)) if value["openaiCompatible"] == true)
}

async fn endpoint_grant(name: &str) -> AppResult<Zeroizing<String>> {
    let access = crate::sandbox_access::SandboxAccess::from_env().ok_or_else(unavailable)?;
    let mut value = access
        .model_credentials(Some(name))
        .await
        .map_err(|_| unavailable())?;
    let key = value["grant"]
        .take()
        .as_str()
        .ok_or_else(unavailable)?
        .to_owned();
    if key.is_empty() || key.len() > 8192 {
        return Err(unavailable());
    }
    Ok(Zeroizing::new(key))
}

/// Catalog discovery exports only a connection this member can currently use.
pub(super) async fn for_catalog(
    state: &AppState,
    user: Uuid,
    row: &PgRow,
) -> AppResult<Zeroizing<String>> {
    let id: Uuid = row.get("id");
    let revision: i64 = row.get("revision");
    let check = async || {
        let current = connection(state, user, id).await?;
        if current.get::<i64, _>("revision") != revision
            || current.get::<String, _>("library_id") != "openai-compatible"
        {
            return Err(AppError::Forbidden);
        }
        Ok(())
    };
    check().await?;
    let name: String = row.get("provider_name");
    let value = tokio::time::timeout(EXPORT_LIMIT, endpoint_grant(&name))
        .await
        .map_err(|_| unavailable())??;
    check().await?;
    Ok(value)
}
/// The credential authority a test's claims export from, in place of the operator's.
#[cfg(test)]
pub(super) static TEST_SOURCE: std::sync::Mutex<Option<std::sync::Arc<dyn Source>>> =
    std::sync::Mutex::new(None);

async fn configured(
    state: &AppState,
    context: &ExecutionContext,
    row: &PgRow,
) -> AppResult<CallCredential> {
    let id: Option<Uuid> = row.get("provider_connection_id");
    if let Some(id) = id {
        let connection = sqlx::query("SELECT library_id,provider_name FROM provider_connections WHERE id=$1 AND tenant_id=$2")
            .bind(id).bind(tenant()?).fetch_one(&state.pool).await?;
        if connection.get::<String, _>("library_id") == "openai-compatible" {
            let mut conn = state.pool.acquire().await?;
            selection::authorize_call(&mut conn, context, row).await?;
            drop(conn);
            let name: String = connection.get("provider_name");
            #[cfg(test)]
            let fixture = TEST_SOURCE.lock().unwrap().is_some();
            #[cfg(not(test))]
            let fixture = false;
            let key = if fixture {
                Zeroizing::new("endpoint-fixture-grant".into())
            } else {
                endpoint_grant(&name).await?
            };
            let mut conn = state.pool.acquire().await?;
            selection::authorize_call(&mut conn, context, row).await?;
            return Ok(CallCredential::Grant(key));
        }
    }
    #[cfg(test)]
    {
        let source = TEST_SOURCE.lock().unwrap().clone();
        if let Some(source) = source {
            return from_source(state, context, row, &*source, 300)
                .await
                .map(CallCredential::Key);
        }
    }
    let path = studio_core::env::var("STUDIO_PROVIDER_CREDENTIALS_CONFIG")
        .map_err(|_| AppError::Unavailable("Studio cannot read the credentials for the selected model. Reconnect the provider in Settings.".into()))?;
    let raw = tokio::fs::read(path).await.map_err(|_| unavailable())?;
    let config: Config = serde_json::from_slice(&raw).map_err(|_| unavailable())?;
    let primary = Primary::connect(&config).await.map_err(|_| unavailable())?;
    from_source(
        state,
        context,
        row,
        &primary,
        config.minimum_remaining_lifetime_seconds,
    )
    .await
    .map(CallCredential::Key)
}
fn unavailable() -> AppError {
    AppError::Unavailable("Studio cannot read the credentials for the selected model. Reconnect the provider in Settings.".into())
}

/// Exports only after the call's connection is checked against `context`, and checks it
/// again after the export. `context` is the claim's own resolution of the call's scope:
/// resolving it here again, twice, made the export take more than 3 s on a loaded database
/// (Foundry, 2026-11-25), and every model call failed. The claim checks the caller's
/// authorization once more in its transaction before it answers.
pub(super) async fn from_source(
    state: &AppState,
    context: &ExecutionContext,
    row: &PgRow,
    source: &dyn Source,
    lifetime: u64,
) -> AppResult<Zeroizing<String>> {
    let check = async || {
        let mut conn = state.pool.acquire().await?;
        selection::authorize_call(&mut conn, context, row).await
    };
    check().await?;
    let key = match row.get::<String, _>("provider").as_str() {
        "openrouter.chat" => "OPENROUTER_API_KEY",
        "tuara.chat" => "TUARA_API_KEY",
        "openai.responses" | "openai.chat" => "OPENAI_API_KEY",
        "anthropic.messages" => "ANTHROPIC_API_KEY",
        _ => return Err(AppError::Forbidden),
    };
    let name: String = sqlx::query_scalar(
        "SELECT provider_name FROM provider_connections WHERE id=$1 AND tenant_id=$2",
    )
    .bind(
        row.get::<Option<Uuid>, _>("provider_connection_id")
            .ok_or(AppError::Forbidden)?,
    )
    .bind(tenant()?)
    .fetch_one(&state.pool)
    .await?;
    // Export only the stored call's credential, after current authority is checked.
    let result = async {
        let mut values = source
            .resolve(&tenant()?, &name, &[key.to_owned()], lifetime)
            .await?;
        let value = values
            .remove(key)
            .ok_or_else(|| anyhow::anyhow!("missing usable credential"))?;
        anyhow::ensure!(
            !value.value.is_empty() && value.value.len() <= 8192,
            "invalid usable credential"
        );
        Ok::<_, anyhow::Error>(Zeroizing::new(value.value))
    };
    let value = tokio::time::timeout(std::time::Duration::from_secs(2), result)
        .await
        .map_err(|_| AppError::Unavailable("Studio cannot read the credentials for the selected model. Reconnect the provider in Settings.".into()))?
        .map_err(|_| AppError::Unavailable("Studio cannot read the credentials for the selected model. Reconnect the provider in Settings.".into()))?;
    // A revoked connection or changed choice during refresh must not leave this host.
    check().await?;
    Ok(value)
}
