//! Retire the former automatic diagnostic project without discarding its history.
use crate::{AppState, authz::Authorization, error::AppResult};
use serde_json::json;
use std::collections::HashMap;
use studio_core::{credentials::Credentials, project_bindings::INSTANCE_SIGNALS as BACKEND};
use uuid::Uuid;

struct Binding {
    organization: Uuid,
    tenant: String,
}

fn configured() -> anyhow::Result<Option<Binding>> {
    let Ok(organization) = studio_core::env::var("STUDIO_BOOTSTRAP_ORGANIZATION_ID") else {
        return Ok(None);
    };
    let organization: Uuid = organization.parse()?;
    let entries: HashMap<String, Credentials> = serde_json::from_str(
        &studio_core::env::var("STUDIO_BACKEND_CREDENTIALS_JSON").unwrap_or_else(|_| "{}".into()),
    )?;
    let Some(grant) = entries.get(BACKEND).filter(|grant| {
        grant.organization_id == organization
            && !grant.tenant_id.is_empty()
            && grant.repo.as_deref().is_none_or(str::is_empty)
    }) else {
        return Ok(None);
    };
    Ok(Some(Binding {
        organization,
        tenant: grant.tenant_id.clone(),
    }))
}

/// Runs before agent dispatch starts. Existing operator and customer projects stay intact.
pub async fn retire(state: &AppState) -> AppResult<usize> {
    let Some(binding) = configured()? else {
        return Ok(0);
    };
    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
        .bind(binding.organization)
        .fetch_optional(&mut *tx)
        .await?;
    // Match the original automatic project's private, repository-free binding.
    let projects: Vec<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT p.id,r.creator_id FROM projects p JOIN resources r ON r.id=p.id AND r.org_id=p.org_id \
         WHERE p.org_id=$1 AND p.backend_tenant_id=$2 AND p.backend_project_id=$3 \
         AND p.archived_at IS NULL AND p.unit_id IS NULL AND r.kind='project' AND r.private \
         AND NOT EXISTS(SELECT 1 FROM our_git_repositories g WHERE g.project_id=p.id) \
         AND NOT EXISTS(SELECT 1 FROM source_release_scopes s WHERE s.project_id=p.id) \
         ORDER BY p.id FOR UPDATE OF p,r",
    )
    .bind(binding.organization)
    .bind(&binding.tenant)
    .bind(BACKEND)
    .fetch_all(&mut *tx)
    .await?;
    let ids: Vec<Uuid> = projects.iter().map(|(id, _)| *id).collect();
    sqlx::query("UPDATE projects SET archived_at=now() WHERE id=ANY($1)")
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE agent_connections SET revoked_at=COALESCE(revoked_at,now()),token_hash=NULL WHERE project_id=ANY($1) AND revoked_at IS NULL")
        .bind(&ids).execute(&mut *tx).await?;
    sqlx::query("UPDATE signals_discovery_jobs SET state='failed' WHERE project_id=ANY($1) AND state IN ('pending','thread_pending')")
        .bind(&ids).execute(&mut *tx).await?;
    crate::team_work::workspace::archive_in_tx(&mut tx, &ids).await?;
    crate::team_work::delivery_archive::archive_in_tx(&mut tx, &ids).await?;
    for &(project, actor) in &projects {
        Authorization::bump_in_tx(
            &mut tx,
            binding.organization,
            actor,
            project,
            "project.archive",
            json!({"reason":"automatic_system_operations_retired"}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(ids.len())
}
