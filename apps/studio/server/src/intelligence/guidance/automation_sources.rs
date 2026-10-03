//! An approved evidence read scope never changes execution, editing or delegation scope.
use super::{
    super::{ExecutionContext, coordination as c},
    automation::source_guard,
};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::{Value, json};
use sqlx::{PgConnection, Row};
use uuid::Uuid;
/// Approved source evidence remains a live condition on every execution/resume.
pub async fn validate_automation_sources_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    ctx: &ExecutionContext,
    grant: Uuid,
) -> AppResult<()> {
    with_automation_read_sources_in_tx(state, conn, ctx, grant).await?;
    Ok(())
}

/// Carry approved evidence into a newly bound native conversation before exposing its prompt.
pub async fn capture_automation_sources_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    ctx: &ExecutionContext,
    grant: Uuid,
    conversation: Uuid,
) -> AppResult<()> {
    let scoped = with_automation_read_sources_in_tx(state, conn, ctx, grant).await?;
    let state = &scoped;
    let refs:Option<Value>=sqlx::query_scalar("SELECT source_refs FROM intelligence_automation_requests WHERE org_id=$1 AND grant_id=$2 AND state='authorized'").bind(ctx.organization_id).bind(grant).fetch_optional(&mut *conn).await?;
    let Some(refs) = refs else {
        return Ok(());
    };
    let bound:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_conversations WHERE id=$1 AND org_id=$2 AND creator_id=$3 AND automation_grant_id=$4 AND application_id='system-agent' AND isolated)").bind(conversation).bind(ctx.organization_id).bind(ctx.actor_id).bind(grant).fetch_one(&mut *conn).await?;
    if !bound || ctx.automation_grant_id != Some(grant) {
        return Err(AppError::Forbidden);
    }
    state
        .authz
        .check_in_tx(
            conn,
            ctx.actor_id,
            ctx.organization_id,
            conversation,
            "read",
        )
        .await?;
    for source in refs.as_array().ok_or(AppError::Forbidden)? {
        let id = c::id(source, "id")?;
        let version = source["version"].as_i64().ok_or(AppError::Forbidden)?;
        state
            .authz
            .ensure_audience_subset_in_tx(conn, ctx.organization_id, id, conversation)
            .await?;
        if source["closureOnly"] == true {
            continue;
        }
        let previous:Option<i64>=sqlx::query_scalar("SELECT source_version FROM intelligence_context_sources WHERE conversation_id=$1 AND source_id=$2 FOR UPDATE").bind(conversation).bind(id).fetch_optional(&mut *conn).await?;
        if previous.is_some_and(|previous| previous != version) {
            return Err(AppError::Conflict(
                "The continuing conversation contains a different source revision.".into(),
            ));
        }
        sqlx::query("INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(conversation_id,source_id) DO NOTHING").bind(ctx.organization_id).bind(conversation).bind(id).bind(version).bind(ctx.actor_id).bind(ctx.policy_revision).execute(&mut *conn).await?;
    }
    Ok(())
}

/// Revalidate server-issued evidence and mount exact immutable versions for reads only.
pub async fn with_automation_read_sources_in_tx(
    state: &AppState,
    conn: &mut PgConnection,
    ctx: &ExecutionContext,
    grant: Uuid,
) -> AppResult<AppState> {
    let row=sqlx::query("SELECT actor_id,audience,source_refs,external_grant_id,target_id FROM intelligence_automation_requests WHERE org_id=$1 AND grant_id=$2 AND state='authorized'").bind(ctx.organization_id).bind(grant).fetch_optional(&mut *conn).await?;
    let Some(row) = row else {
        return Ok(state.clone());
    };
    if row.get::<Uuid, _>("actor_id") != ctx.actor_id
        || row.get::<Vec<Uuid>, _>("audience") != ctx.audience
        || row.get::<Option<Uuid>, _>("external_grant_id") != ctx.external_grant_id
        || (ctx.external_grant_id.is_some()
            && state.authz.external_grant_id() != ctx.external_grant_id)
    {
        return Err(AppError::Forbidden);
    }
    // Linearize evidence validation with policy/content mutations before constructing the view.
    state
        .authz
        .check_in_tx(
            conn,
            ctx.actor_id,
            ctx.organization_id,
            row.get("target_id"),
            "read",
        )
        .await?;
    let sources = approved_closure(
        conn,
        ctx.organization_id,
        &row.get::<Value, _>("source_refs"),
    )
    .await?;
    let frozen_refs: Value = row.get("source_refs");
    let frozen = frozen_refs
        .as_array()
        .ok_or(AppError::Forbidden)?
        .iter()
        .map(|source| {
            Ok((
                c::id(source, "id")?,
                source["version"].as_i64().ok_or(AppError::Forbidden)?,
            ))
        })
        .collect::<AppResult<std::collections::BTreeMap<Uuid, i64>>>()?;
    if frozen.into_iter().collect::<Vec<_>>() != sources {
        return Err(AppError::Conflict(
            "The proposal's approved evidence closure changed. Request new approval.".into(),
        ));
    }
    let scoped = AppState {
        authz: std::sync::Arc::new(
            state
                .authz
                .within_resource(ctx.organization_id, row.get("target_id"))
                .within_approved_read_sources(ctx.organization_id, sources.clone())?,
        ),
        ..state.clone()
    };
    source_guard(&scoped, conn, ctx, &row.get::<Value, _>("source_refs")).await?;
    for (id, _) in &sources {
        c::authorize(&scoped, conn, ctx, *id, "read").await?;
    }
    Ok(scoped)
}
async fn approved_closure(
    conn: &mut PgConnection,
    org: Uuid,
    refs: &Value,
) -> AppResult<Vec<(Uuid, i64)>> {
    let mut pending = Vec::new();
    for source in refs.as_array().ok_or(AppError::Forbidden)? {
        pending.push((
            c::id(source, "id")?,
            source["version"].as_i64().ok_or(AppError::Forbidden)?,
            0usize,
        ));
    }
    let mut approved = std::collections::BTreeMap::new();
    while let Some((id, expected, depth)) = pending.pop() {
        if depth >= 16 || approved.len() > 500 {
            return Err(AppError::Forbidden);
        }
        if let Some(previous) = approved.get(&id) {
            if *previous != expected {
                return Err(AppError::Forbidden);
            }
            continue;
        }
        let row=sqlx::query("SELECT r.version,r.kind,k.source_resource_id,k.source_version,k.supersedes_id FROM resources r LEFT JOIN intelligence_records k ON k.resource_id=r.id WHERE r.id=$1 AND r.org_id=$2").bind(id).bind(org).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
        if row.get::<i64, _>("version") != expected {
            return Err(AppError::Forbidden);
        }
        approved.insert(id, expected);
        if let Some(source) = row.get::<Option<Uuid>, _>("source_resource_id") {
            pending.push((
                source,
                row.get::<Option<i64>, _>("source_version")
                    .ok_or(AppError::Forbidden)?,
                depth + 1,
            ));
        }
        if let Some(old) = row.get::<Option<Uuid>, _>("supersedes_id") {
            let version: Option<i64> =
                sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2")
                    .bind(old)
                    .bind(org)
                    .fetch_optional(&mut *conn)
                    .await?;
            pending.push((old, version.ok_or(AppError::Forbidden)?, depth + 1));
        }
        if row.get::<String, _>("kind") == "skill" {
            let sources:Value=sqlx::query_scalar("SELECT r.source_refs FROM intelligence_skills s JOIN intelligence_skill_revisions r ON r.skill_id=s.resource_id AND r.revision=s.current_revision WHERE s.resource_id=$1 AND s.disabled_at IS NULL AND r.enabled").bind(id).fetch_optional(&mut *conn).await?.ok_or(AppError::Forbidden)?;
            for source in sources.as_array().ok_or(AppError::Forbidden)? {
                pending.push((
                    c::id(source, "sourceId")?,
                    source["sourceVersion"]
                        .as_i64()
                        .ok_or(AppError::Forbidden)?,
                    depth + 1,
                ));
            }
        }
    }
    if approved.len() > 500 {
        return Err(AppError::Forbidden);
    }
    Ok(approved.into_iter().collect())
}

/// Freeze the whole evidence closure at proposal creation; future graph changes cannot widen it.
pub(super) async fn freeze_sources_in_tx(
    conn: &mut PgConnection,
    org: Uuid,
    roots: &Value,
) -> AppResult<Value> {
    let root_ids = roots
        .as_array()
        .ok_or(AppError::Forbidden)?
        .iter()
        .map(|source| c::id(source, "id"))
        .collect::<AppResult<std::collections::BTreeSet<_>>>()?;
    Ok(json!(approved_closure(conn,org,roots).await?.into_iter().map(|(id,version)|json!({"id":id,"version":version,"closureOnly":!root_ids.contains(&id)})).collect::<Vec<_>>()))
}
