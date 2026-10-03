//! Visibility of already-observed ordinary context; never a fresh-knowledge grant.
use super::*;
use std::collections::{BTreeSet, HashSet};

pub(super) async fn ordinary(state: &AppState, ctx: &ExecutionContext) -> AppResult<bool> {
    if ctx.automation_grant_id.is_some()
        || ctx.external_grant_id.is_some()
        || state.authz.external_grant_id().is_some()
    {
        return Ok(false);
    }
    let Some(conversation) = ctx.conversation_id else {
        return Ok(false);
    };
    // Browser contexts do not carry execution grants: derive this boundary from the owner.
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_conversations c WHERE c.id=$1 AND c.org_id=$2 AND c.application_id='system-agent' AND c.automation_grant_id IS NULL AND NOT EXISTS(SELECT 1 FROM intelligence_external_native_sessions b WHERE b.conversation_id=c.id))")
        .bind(conversation).bind(ctx.organization_id).fetch_one(&state.pool).await?)
}

/// Recheck every provenance ancestor against the actual actor and destination.
/// A version advance makes a derived record stale, not invisible historical data.
/// Current retrieval and immutable approvals continue to use knowledge::valid_source.
pub(super) async fn readable(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    ctx: &ExecutionContext,
    resource: Uuid,
) -> AppResult<bool> {
    enum Visit {
        Enter(Uuid, usize, bool, Option<i64>),
        Exit(Uuid, bool, Option<i64>),
    }
    let mut pending = vec![Visit::Enter(resource, 0, true, None)];
    let mut active = HashSet::new();
    let mut complete = BTreeSet::new();
    let mut visited = 0;
    while let Some(visit) = pending.pop() {
        let (id, depth, current, expected) = match visit {
            Visit::Exit(id, current, expected) => {
                active.remove(&id);
                complete.insert((id, current, expected));
                continue;
            }
            Visit::Enter(id, depth, current, expected) => (id, depth, current, expected),
        };
        if complete.contains(&(id, current, expected)) {
            continue;
        }
        visited += 1;
        if depth >= 16
            || visited > 250
            || !active.insert(id)
            || !knowledge::accessible(state, conn, ctx, id).await?
        {
            return Ok(false);
        }
        let row=sqlx::query("SELECT r.version,k.source_resource_id,k.source_version,k.supersedes_id,k.tombstoned_at IS NOT NULL AS deleted,EXISTS(SELECT 1 FROM intelligence_records n WHERE n.supersedes_id=r.id AND n.tombstoned_at IS NULL) AS superseded FROM resources r LEFT JOIN intelligence_records k ON k.resource_id=r.id WHERE r.id=$1 AND r.org_id=$2")
            .bind(id).bind(ctx.organization_id).fetch_optional(&mut *conn).await?;
        let Some(row) = row else { return Ok(false) };
        if expected.is_some_and(|version| version < 1 || version > row.get::<i64, _>("version"))
            || row.get::<bool, _>("deleted")
            || (current && row.get::<bool, _>("superseded"))
        {
            return Ok(false);
        }
        pending.push(Visit::Exit(id, current, expected));
        // Superseded ancestry remains part of the privacy ceiling, not current knowledge.
        if let Some(old) = row.get::<Option<Uuid>, _>("supersedes_id") {
            pending.push(Visit::Enter(old, depth + 1, false, None));
        }
        if let Some(source) = row.get::<Option<Uuid>, _>("source_resource_id") {
            if row
                .get::<Option<i64>, _>("source_version")
                .is_none_or(|version| version < 1)
            {
                return Ok(false);
            }
            pending.push(Visit::Enter(
                source,
                depth + 1,
                true,
                row.get("source_version"),
            ));
        }
    }
    Ok(true)
}
