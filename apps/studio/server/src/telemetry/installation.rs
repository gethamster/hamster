//! Reconcile the installer-declared private operations project through Studio's owning APIs.
use crate::{
    AppState,
    authz::{Authorization, ProjectInput, create_project_in_tx},
    error::{AppError, AppResult},
};
use serde_json::json;
use std::{collections::HashMap, time::Duration};
use studio_core::credentials::Credentials;
use tokio::task::JoinHandle;
use uuid::Uuid;

const BACKEND: &str = "system-operations";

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
            && grant
                .signals_token
                .as_deref()
                .is_some_and(|token| !token.is_empty())
    }) else {
        return Ok(None);
    };
    Ok(Some(Binding {
        organization,
        tenant: grant.tenant_id.clone(),
    }))
}

/// A one-time startup reconciliation also waits for a fresh installation's owner bootstrap.
pub fn start(state: AppState) -> Option<JoinHandle<()>> {
    let binding = match configured() {
        Ok(Some(binding)) => binding,
        Ok(None) => return None,
        Err(_) => {
            tracing::warn!("Installation telemetry project configuration unavailable");
            return None;
        }
    };
    Some(tokio::spawn(async move {
        loop {
            match reconcile(&state, &binding).await {
                Ok(Some(project)) => {
                    tracing::info!(%project, "Installation telemetry project is available");
                    return;
                }
                Ok(None) => {}
                Err(_) => {
                    tracing::warn!("Installation telemetry project awaits owner reconciliation")
                }
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    }))
}

async fn reconcile(state: &AppState, binding: &Binding) -> AppResult<Option<Uuid>> {
    let mut tx = state.pool.begin().await?;
    // Use the same organization row lock as create_project_in_tx. Replicas cannot
    // create competing projects while first sign-in and this startup task overlap.
    let owner: Option<Uuid> = sqlx::query_scalar(
        "SELECT r.creator_id FROM organizations o JOIN resources r ON r.id=o.id AND r.org_id=o.id
         WHERE o.id=$1 AND r.kind='organization' FOR UPDATE OF o",
    )
    .bind(binding.organization)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(owner) = owner else {
        return Ok(None);
    };
    state
        .authz
        .check_in_tx(
            &mut tx,
            owner,
            binding.organization,
            binding.organization,
            "manage_org",
        )
        .await?;
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM projects WHERE org_id=$1 AND backend_tenant_id=$2 AND backend_project_id=$3 ORDER BY id LIMIT 1",
    )
    .bind(binding.organization)
    .bind(&binding.tenant)
    .bind(BACKEND)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(project) = existing {
        // Preserve the owner's existing project, including its access and archive decisions.
        return Ok(Some(project));
    }
    let created = create_project_in_tx(
        state,
        &mut tx,
        owner,
        binding.organization,
        ProjectInput {
            name: "System Operations".into(),
            unit_id: None,
            repository_id: None,
            slug: None,
            backend_tenant_id: Some(binding.tenant.clone()),
            backend_project_id: Some(BACKEND.into()),
        },
    )
    .await?;
    let project = created["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok())
        .ok_or(AppError::Internal(anyhow::anyhow!(
            "Operations project creation returned no identity"
        )))?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, binding.organization, project, owner)
        .await?;
    sqlx::query("UPDATE resources SET private=true,version=version+1 WHERE org_id=$1 AND id=$2")
        .bind(binding.organization)
        .bind(project)
        .execute(&mut *tx)
        .await?;
    Authorization::bump_in_tx(
        &mut tx,
        binding.organization,
        owner,
        project,
        "access.inheritance",
        json!({"private":true}),
    )
    .await?;
    tx.commit().await?;
    Ok(Some(project))
}
