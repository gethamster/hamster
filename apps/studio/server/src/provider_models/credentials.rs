//! Trusted host-only export for an authorized model claim.
use super::*;
use system_sandbox_credential_relay::{Config, Primary, Source};
use zeroize::Zeroizing;

pub(crate) async fn for_call(state: &AppState, row: &PgRow) -> AppResult<Zeroizing<String>> {
    tokio::time::timeout(std::time::Duration::from_secs(3), configured(state, row))
        .await
        .map_err(|_| unavailable())?
}
/// The credential authority a test's claims export from, in place of the operator's.
#[cfg(test)]
pub(super) static TEST_SOURCE: std::sync::Mutex<Option<std::sync::Arc<dyn Source>>> =
    std::sync::Mutex::new(None);

async fn configured(state: &AppState, row: &PgRow) -> AppResult<Zeroizing<String>> {
    #[cfg(test)]
    {
        let source = TEST_SOURCE.lock().unwrap().clone();
        if let Some(source) = source {
            return from_source(state, row, &*source, 300).await;
        }
    }
    let path = studio_core::env::var("STUDIO_PROVIDER_CREDENTIALS_CONFIG")
        .map_err(|_| AppError::Unavailable("Studio cannot read the credentials for the selected model. Reconnect the provider in Settings.".into()))?;
    let raw = tokio::fs::read(path).await.map_err(|_| unavailable())?;
    let config: Config = serde_json::from_slice(&raw).map_err(|_| unavailable())?;
    let primary = Primary::connect(&config).await.map_err(|_| unavailable())?;
    from_source(
        state,
        row,
        &primary,
        config.minimum_remaining_lifetime_seconds,
    )
    .await
}
fn unavailable() -> AppError {
    AppError::Unavailable("Studio cannot read the credentials for the selected model. Reconnect the provider in Settings.".into())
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
