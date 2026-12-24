//! Visibility of already-observed ordinary context; never a fresh-knowledge grant.
use super::*;
use crate::intelligence::ancestry::{Ancestry, Follow};
use std::collections::HashSet;

pub(super) async fn ordinary(state: &AppState, ctx: &ExecutionContext) -> AppResult<bool> {
    if ctx.external_grant_id.is_some() || state.authz.external_grant_id().is_some() {
        return Ok(false);
    }
    let Some(conversation) = ctx.conversation_id else {
        return Ok(false);
    };
    // Browser contexts do not carry execution grants: derive this boundary from the owner.
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM agent_conversations c WHERE c.id=$1 AND c.org_id=$2 AND c.application_id='system-agent' AND NOT EXISTS(SELECT 1 FROM intelligence_external_native_sessions b WHERE b.conversation_id=c.id))")
        .bind(conversation).bind(ctx.organization_id).fetch_one(&state.pool).await?)
}

/// Those of `resources` that a conversation which has seen them may still show, with every
/// provenance ancestor rechecked against the actual actor and destination.
/// Current retrieval and immutable approvals continue to use knowledge::valid_source.
pub(super) async fn readable_among(
    state: &AppState,
    conn: &mut sqlx::PgConnection,
    ctx: &ExecutionContext,
    resources: &[Uuid],
) -> AppResult<HashSet<Uuid>> {
    let behind = Ancestry::load(
        conn,
        ctx.organization_id,
        resources,
        Follow::SourcesAndReplaced,
    )
    .await?;
    let accessible = behind.accessible(state, conn, ctx).await?;
    Ok(resources
        .iter()
        .copied()
        .filter(|&id| behind.observed(id, &accessible))
        .collect())
}
