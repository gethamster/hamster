//! Conversational organization operations call the same transaction-bound admin owners.
use super::{ExecutionContext, knowledge as store};
use crate::{
    AppState, authz,
    error::{AppError, AppResult},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateUnit {
    operation_id: String,
    name: String,
    parent_id: Option<Uuid>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateProject {
    operation_id: String,
    name: String,
    unit_id: Option<Uuid>,
    repository_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateName {
    operation_id: String,
    id: Uuid,
    name: String,
    expected_version: i64,
}
fn parse<T: serde::de::DeserializeOwned>(args: &Value) -> AppResult<T> {
    serde_json::from_value(args.clone()).map_err(|_| {
        AppError::Invalid("Provide the declared organization operation fields.".into())
    })
}

pub async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    match operation {
        "organization.list" => list(state, ctx, args).await,
        "organization.directory" => directory(state, ctx).await,
        "organization.create_unit" | "organization.create_project" |
        "organization.update_unit" | "organization.update_project" => mutate(state, ctx, operation, args).await,
        _ => Err(AppError::Invalid("Unsupported organization operation. Access changes and invitations require an authenticated decision.".into())),
    }
}

async fn project(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    resource: Uuid,
) -> AppResult<Value> {
    sqlx::query_scalar("SELECT jsonb_build_object('id',r.id,'kind',r.kind,'version',r.version,'name',coalesce(p.name,b.name),'parentId',r.parent_id,'projectId',r.project_id,'executionConfigured',p.backend_project_id IS NOT NULL) FROM resources r LEFT JOIN projects p ON p.id=r.id AND p.org_id=r.org_id LEFT JOIN business_units b ON b.id=r.id AND b.org_id=r.org_id WHERE r.org_id=$1 AND r.id=$2 AND r.kind IN ('project','business_unit')")
        .bind(org).bind(resource).fetch_optional(&mut **tx).await?.ok_or(AppError::NotFound)
}

async fn list(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    let limit = store::limit(&args)? as usize;
    let query = args.get("query").and_then(Value::as_str).unwrap_or("");
    if query.len() > 200 {
        return Err(AppError::Invalid(
            "Use a search of at most 200 characters.".into(),
        ));
    }
    let allowed = if ctx.external_grant_id.is_some() {
        Some(super::projects::AllowedProjects::load(state, ctx).await?)
    } else {
        None
    };
    let mut tx = state.pool.begin().await?;
    // Everything is read before the organization's row is taken; the check at the end decides
    // whether any of it leaves.
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT r.id FROM resources r LEFT JOIN projects p ON p.id=r.id LEFT JOIN business_units b ON b.id=r.id WHERE r.org_id=$1 AND r.kind IN ('project','business_unit') AND position(lower($2) in lower(coalesce(p.name,b.name)))>0 ORDER BY coalesce(p.name,b.name),r.id LIMIT 500")
        .bind(ctx.organization_id).bind(query).fetch_all(&mut *tx).await?;
    let accessible = store::accessible_among(state, &mut tx, ctx, &ids).await?;
    let mut items = Vec::new();
    let mut truncated = false;
    for id in ids {
        let visible = if accessible.contains(&id) {
            true
        } else if let Some(ref allowed) = allowed
            && allowed.contains(id)
        {
            let proj_state = allowed.state_for(state, id)?;
            store::accessible(&proj_state, &mut tx, ctx, id).await?
        } else {
            false
        };
        if visible {
            if items.len() == limit {
                truncated = true;
                break;
            }
            items.push(project(&mut tx, ctx.organization_id, id).await?);
        }
    }
    let scope = ctx
        .resource_id
        .or(ctx.project_id)
        .unwrap_or(ctx.organization_id);
    store::guard_read(state, &mut tx, ctx, scope, true).await?;
    tx.commit().await?;
    Ok(json!({"items":items,"truncated":truncated}))
}

async fn directory(state: &AppState, ctx: &ExecutionContext) -> AppResult<Value> {
    // Verified internal chat conversations (Slack DMs and all-linked private channels) mount
    // `within_project(home)` on their external grant, which would otherwise block checking
    // `manage_org` on the organization resource (`project_id IS NULL`). Widen to
    // `across_projects()` only for verified, non-external, non-fallback chat links; ordinary
    // single-project MCP grants, external Slack Connect channels, and fallback channels remain
    // fenced, and `across_projects()` preserves `resource_scope` and live `manage_org` checks.
    let dir_state = if let (Some(grant), Some(conv)) = (ctx.external_grant_id, ctx.conversation_id)
    {
        let is_chat = crate::agent_access::is_verified_chat_link(
            &state.pool,
            conv,
            grant,
            ctx.actor_id,
            ctx.organization_id,
        )
        .await?;
        if is_chat {
            let flags = super::projects::load_chat_flags(state, Some(conv)).await?;
            if !flags.external && !flags.fallback {
                AppState {
                    authz: std::sync::Arc::new(state.authz.across_projects()),
                    ..state.clone()
                }
            } else {
                state.clone()
            }
        } else {
            state.clone()
        }
    } else {
        state.clone()
    };
    // Only reads, so it shares the organization's row with other checks.
    let dir_state = dir_state.sharing_revision();
    let mut tx = dir_state.pool.begin().await?;
    store::guard(
        &dir_state,
        &mut tx,
        ctx,
        ctx.organization_id,
        "manage_org",
        true,
    )
    .await?;
    // Administrative directory details cannot be published into a non-admin audience.
    for actor in &ctx.audience {
        dir_state
            .authz
            .check_in_tx(
                &mut tx,
                *actor,
                ctx.organization_id,
                ctx.organization_id,
                "manage_org",
            )
            .await?;
    }
    let groups = sqlx::query_scalar::<_, Value>("SELECT jsonb_build_object('groupId',id,'name',name) FROM authz_groups WHERE org_id=$1 ORDER BY name,id LIMIT 200")
        .bind(ctx.organization_id).fetch_all(&mut *tx).await?;
    let roles = sqlx::query_scalar::<_, Value>("SELECT jsonb_build_object('roleId',id,'name',name,'actions',actions,'builtin',builtin,'tier',tier) FROM authz_roles WHERE org_id=$1 AND name NOT LIKE 'Owner: %' ORDER BY tier DESC NULLS LAST,name,id LIMIT 200")
        .bind(ctx.organization_id).fetch_all(&mut *tx).await?;
    let people = sqlx::query_scalar::<_, Value>("SELECT jsonb_build_object('userId',u.id,'name',u.name,'email',u.email,'kind',m.kind) FROM memberships m JOIN users u ON u.id=m.user_id WHERE m.org_id=$1 AND authz_member_valid($1,u.id) ORDER BY u.name,u.id LIMIT 200")
        .bind(ctx.organization_id).fetch_all(&mut *tx).await?;
    let repositories = crate::integrations::configured_repositories(ctx.organization_id)?;
    tx.commit().await?;
    Ok(json!({"groups":groups,"roles":roles,"people":people,"repositories":repositories}))
}

async fn source_ceiling(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    destination: Uuid,
) -> AppResult<()> {
    let Some(conversation) = ctx.conversation_id else {
        return Ok(());
    };
    let rows = sqlx::query("SELECT source_id,source_version FROM intelligence_context_sources WHERE org_id=$1 AND conversation_id=$2")
        .bind(ctx.organization_id).bind(conversation).fetch_all(&mut **tx).await?;
    for row in rows {
        let source: Uuid = row.get("source_id");
        if !store::valid_source(state, tx, ctx, source).await? {
            return Err(AppError::Forbidden);
        }
        let version: i64 =
            sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2")
                .bind(source)
                .bind(ctx.organization_id)
                .fetch_one(&mut **tx)
                .await?;
        if version != row.get::<i64, _>("source_version") {
            return Err(AppError::Conflict(
                "A source changed. Read it again before changing organization resources.".into(),
            ));
        }
        state
            .authz
            .ensure_audience_subset_in_tx(tx, ctx.organization_id, source, destination)
            .await?;
    }
    Ok(())
}

async fn validated_receipt(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    operation: &str,
    args: &Value,
) -> AppResult<Option<Value>> {
    let receipt = store::receipt(tx, ctx, operation, args).await?;
    if let Some(result) = &receipt {
        // Replaying a creation cannot reveal a resource after its access changes.
        store::guard(state, tx, ctx, store::id(result, "id")?, "read", true).await?;
    }
    Ok(receipt)
}

async fn mutate(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    crate::authz::lock_organization(&mut tx, ctx.organization_id)
        .await?
        .ok_or(AppError::NotFound)?;
    // This check also applies the server-mounted project and automation resource ceilings.
    store::guard(state, &mut tx, ctx, ctx.organization_id, "manage_org", true).await?;
    let (resource, result) = match operation {
        "organization.create_unit" => {
            let input: CreateUnit = parse(&args)?;
            crate::integrations::operations::validate_operation(&input.operation_id)?;
            let parent = input.parent_id.unwrap_or(ctx.organization_id);
            store::guard(state, &mut tx, ctx, parent, "read", true).await?;
            source_ceiling(state, &mut tx, ctx, parent).await?;
            if let Some(replay) = validated_receipt(state, &mut tx, ctx, operation, &args).await? {
                tx.commit().await?;
                return Ok(replay);
            }
            let result = authz::create_unit_in_tx(
                state,
                &mut tx,
                ctx.actor_id,
                ctx.organization_id,
                authz::UnitInput {
                    name: input.name,
                    parent_id: input.parent_id,
                },
            )
            .await?;
            (store::id(&result, "id")?, result)
        }
        "organization.create_project" => {
            let input: CreateProject = parse(&args)?;
            crate::integrations::operations::validate_operation(&input.operation_id)?;
            let parent = input.unit_id.unwrap_or(ctx.organization_id);
            store::guard(state, &mut tx, ctx, parent, "read", true).await?;
            source_ceiling(state, &mut tx, ctx, parent).await?;
            if let Some(replay) = validated_receipt(state, &mut tx, ctx, operation, &args).await? {
                tx.commit().await?;
                return Ok(replay);
            }
            let result = authz::create_project_in_tx(
                state,
                &mut tx,
                ctx.actor_id,
                ctx.organization_id,
                authz::ProjectInput {
                    name: input.name,
                    unit_id: input.unit_id,
                    repository_id: input.repository_id,
                    slug: None,
                    backend_tenant_id: None,
                    backend_project_id: None,
                },
            )
            .await?;
            (store::id(&result, "id")?, result)
        }
        _ => {
            let input: UpdateName = parse(&args)?;
            crate::integrations::operations::validate_operation(&input.operation_id)?;
            store::guard(state, &mut tx, ctx, input.id, "read", true).await?;
            source_ceiling(state, &mut tx, ctx, input.id).await?;
            if let Some(replay) = validated_receipt(state, &mut tx, ctx, operation, &args).await? {
                tx.commit().await?;
                return Ok(replay);
            }
            let kind = if operation == "organization.update_unit" {
                "business_unit"
            } else {
                "project"
            };
            let result = authz::rename_in_tx(
                state,
                &mut tx,
                ctx.actor_id,
                ctx.organization_id,
                input.id,
                kind,
                authz::RenameInput {
                    name: input.name,
                    expected_version: input.expected_version,
                },
            )
            .await?;
            (input.id, result)
        }
    };
    let mut projection = project(&mut tx, ctx.organization_id, resource).await?;
    projection["operationId"] = args["operationId"].clone();
    projection["status"] = json!("completed");
    // Creation helpers supply the authoritative reference; no model-selected IDs.
    debug_assert_eq!(result["id"], projection["id"]);
    store::finish(&mut tx, ctx, operation, &args, resource, &projection).await?;
    tx.commit().await?;
    Ok(projection)
}

#[cfg(test)]
#[path = "organization_smoke.rs"]
mod smoke;
