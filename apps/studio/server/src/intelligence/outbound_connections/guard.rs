use super::*;

/// Every cached-token read and callback retry passes this owning check first.
pub(super) async fn valid(
    state: &AppState,
    conn: &mut PgConnection,
    row: &PgRow,
    approved: bool,
) -> AppResult<Provider> {
    current(state, conn, row, approved, false).await
}

pub(super) async fn response_replay(
    state: &AppState,
    conn: &mut PgConnection,
    row: &PgRow,
) -> AppResult<Provider> {
    current(state, conn, row, false, true).await
}

async fn current(
    state: &AppState,
    conn: &mut PgConnection,
    row: &PgRow,
    approved: bool,
    allow_denied: bool,
) -> AppResult<Provider> {
    let ctx = context(row)?;
    let target: Uuid = row.get("target_id");
    c::authorize(state, conn, &ctx, target, "read").await?;
    let organization = organization::is_organization(row);
    if row.get::<DateTime<Utc>, _>("expires_at") <= Utc::now()
        || row.get::<String, _>("state") == "revoked"
        || !allow_denied && row.get::<String, _>("state") == "denied"
        || approved && !organization && row.get::<String, _>("state") != "approved"
    {
        return Err(AppError::Forbidden);
    }
    if !organization {
        let owner: Uuid = row
            .get::<Option<Uuid>, _>("owner_id")
            .ok_or(AppError::Forbidden)?;
        if !ctx.audience.contains(&owner) {
            return Err(AppError::Forbidden);
        }
        state
            .authz
            .check_in_tx(conn, owner, ctx.organization_id, target, "read")
            .await?;
    }
    let configured = configured(&row.get::<String, _>("provider_id"))?;
    if provider_digest(&configured)? != row.get::<String, _>("provider_hash") {
        return Err(AppError::Forbidden);
    }
    if organization {
        organization::valid(state, conn, row, &configured, approved, allow_denied).await?;
    } else if configured.ownership != Ownership::Personal {
        return Err(AppError::Forbidden);
    }
    let conversation=sqlx::query("SELECT c.harness_session_id,EXISTS(SELECT 1 FROM intelligence_external_native_sessions e WHERE e.conversation_id=c.id) AS external_native FROM agent_conversations c WHERE c.id=$1 AND c.org_id=$2 AND c.application_id='system-agent'")
        .bind(ctx.conversation_id).bind(ctx.organization_id).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
    if conversation
        .get::<Option<String>, _>("harness_session_id")
        .as_deref()
        != Some(row.get::<String, _>("session_id").as_str())
        || conversation.get::<bool, _>("external_native")
    {
        return Err(AppError::Forbidden);
    }
    let version: Option<i64> =
        sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2 FOR SHARE")
            .bind(target)
            .bind(ctx.organization_id)
            .fetch_optional(&mut *conn)
            .await?;
    if version != Some(row.get::<i64, _>("target_version"))
        || !presentation::snapshot_valid(state, conn, &ctx, &row.get("source_snapshot")).await?
        || !knowledge::valid_source(state, conn, &ctx, configured.resource_id).await?
    {
        return Err(AppError::Forbidden);
    }
    Ok(configured)
}
