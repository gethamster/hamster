//! Trusted host-only export for an authorized model claim.
use super::*;
use system_sandbox_credential_relay::{Config, Primary, Source};
use zeroize::Zeroizing;

pub(crate) async fn for_call(state: &AppState, row: &PgRow) -> AppResult<Zeroizing<String>> {
    tokio::time::timeout(std::time::Duration::from_secs(3), configured(state, row))
        .await
        .map_err(|_| unavailable())?
}
async fn configured(state: &AppState, row: &PgRow) -> AppResult<Zeroizing<String>> {
    if let Ok(path) = studio_core::env::var("STUDIO_PROVIDER_CREDENTIALS_CONFIG") {
        let raw = tokio::fs::read(path).await.map_err(|_| unavailable())?;
        let config: Config = serde_json::from_slice(&raw).map_err(|_| unavailable())?;
        let primary = Primary::connect(&config).await.map_err(|_| unavailable())?;
        return from_source(
            state,
            row,
            &primary,
            config.minimum_remaining_lifetime_seconds,
        )
        .await;
    }
    let access =
        studio_identity::sandbox_access::SandboxAccess::from_env().ok_or_else(unavailable)?;
    from_sandbox_access(state, row, &access).await
}
fn unavailable() -> AppError {
    AppError::Unavailable("Studio cannot read the credentials for the selected model. Reconnect the provider in Settings.".into())
}

async fn from_sandbox_access(
    state: &AppState,
    row: &PgRow,
    access: &studio_identity::sandbox_access::SandboxAccess,
) -> AppResult<Zeroizing<String>> {
    let scope: Value = row.get("scope");
    let check = async || {
        let (scoped, context) = crate::intelligence::budgets::scoped(state, &scope).await?;
        let mut conn = state.pool.acquire().await?;
        selection::authorize_call(&scoped, &context, &mut conn, row).await
    };
    check().await?;
    let key = match row.get::<String, _>("provider").as_str() {
        "openrouter.chat" => "OPENROUTER_API_KEY",
        "tuara.chat" => "TUARA_API_KEY",
        "openai.responses" => "OPENAI_API_KEY",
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
    let member = scope
        .get("actorId")
        .and_then(|value| value.as_str())
        .and_then(|value| value.parse().ok())
        .ok_or(AppError::Forbidden)?;
    let organization = scope
        .get("organizationId")
        .and_then(|value| value.as_str())
        .and_then(|value| value.parse().ok())
        .ok_or(AppError::Forbidden)?;
    // Match the standalone relay default lifetime (30–3600, typically 300).
    const LIFETIME_SECONDS: u64 = 300;
    let result = async {
        let value = access
            .provider_credential(&name, key, LIFETIME_SECONDS, member, organization)
            .await
            .map_err(|_| anyhow::anyhow!("sandbox access credential export failed"))?;
        anyhow::ensure!(
            !value.is_empty() && value.len() <= 8192,
            "invalid usable credential"
        );
        Ok::<_, anyhow::Error>(Zeroizing::new(value))
    };
    let value = tokio::time::timeout(std::time::Duration::from_secs(2), result)
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?;
    check().await?;
    Ok(value)
}

pub(super) async fn from_source(
    state: &AppState,
    row: &PgRow,
    source: &dyn Source,
    lifetime: u64,
) -> AppResult<Zeroizing<String>> {
    let scope: Value = row.get("scope");
    let check = async || {
        let (scoped, context) = crate::intelligence::budgets::scoped(state, &scope).await?;
        let mut conn = state.pool.acquire().await?;
        selection::authorize_call(&scoped, &context, &mut conn, row).await
    };
    check().await?;
    let key = match row.get::<String, _>("provider").as_str() {
        "openrouter.chat" => "OPENROUTER_API_KEY",
        "tuara.chat" => "TUARA_API_KEY",
        "openai.responses" => "OPENAI_API_KEY",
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
