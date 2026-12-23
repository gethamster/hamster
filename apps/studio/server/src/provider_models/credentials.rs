//! Trusted host-only export for an authorized model claim.
use super::*;
use crate::intelligence::ExecutionContext;
use system_sandbox_credential_relay::Source;
use zeroize::Zeroizing;

/// The stored call's credential, for a claim whose scope `context` the caller has already
/// resolved. A broker's claim gives up sooner (`model_access::permits::CLAIM_SECONDS`) and
/// logs the step and timings; this bound is for a claim with no limit of its own.
pub(crate) async fn for_call(
    state: &AppState,
    context: &ExecutionContext,
    row: &PgRow,
) -> AppResult<Zeroizing<String>> {
    tokio::time::timeout(EXPORT_LIMIT, configured(state, context, row))
        .await
        .map_err(|_| unavailable())?
}
const EXPORT_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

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
    let value = tokio::time::timeout(EXPORT_LIMIT, async {
        let (source, lifetime) = source().await?;
        let mut values = source
            .resolve(
                &tenant()?,
                &row.get::<String, _>("provider_name"),
                &["OPENAI_API_KEY".into()],
                lifetime,
            )
            .await
            .map_err(|_| unavailable())?;
        let value = values.remove("OPENAI_API_KEY").ok_or_else(unavailable)?;
        if value.value.is_empty() || value.value.len() > 8192 {
            return Err(unavailable());
        }
        Ok(Zeroizing::new(value.value))
    })
    .await
    .map_err(|_| unavailable())??;
    check().await?;
    Ok(value)
}
/// The credential authority a test's claims export from, in place of the operator's.
#[cfg(test)]
pub(crate) static TEST_SOURCE: std::sync::Mutex<Option<std::sync::Arc<dyn Source>>> =
    std::sync::Mutex::new(None);

/// The authority every export reads from, for a call and for a server's model list alike.
async fn source() -> AppResult<(std::sync::Arc<dyn Source>, u64)> {
    #[cfg(test)]
    {
        let source = TEST_SOURCE.lock().unwrap().clone();
        if let Some(source) = source {
            return Ok((source, 300));
        }
    }
    let (source, lifetime) = credential_source::configured()
        .await
        .map_err(|_| unavailable())?;
    Ok((source.into(), lifetime))
}

async fn configured(
    state: &AppState,
    context: &ExecutionContext,
    row: &PgRow,
) -> AppResult<Zeroizing<String>> {
    let (source, lifetime) = source().await?;
    from_source(state, context, row, &*source, lifetime).await
}
pub(super) fn unavailable() -> AppError {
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
