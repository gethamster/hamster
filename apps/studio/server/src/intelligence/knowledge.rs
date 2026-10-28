//! Shared record guards and receipts for private memory, retained sources and presentation.
//! Team knowledge, goals and their relationships live in OKF files (`knowledge_files`).
use super::ExecutionContext;
use crate::{
    AppState,
    error::{AppError, AppResult},
    workspace,
};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Row, Transaction};
use uuid::Uuid;

pub(crate) fn id(args: &Value, key: &str) -> AppResult<Uuid> {
    workspace::payload_id(args, key)
}
pub(crate) fn text(args: &Value, key: &str, max: usize) -> AppResult<String> {
    let value = args[key]
        .as_str()
        .ok_or_else(|| AppError::Invalid(format!("Provide {key}.")))?;
    if value.trim().is_empty() || value.chars().count() > max {
        return Err(AppError::Invalid(format!("Invalid {key}.")));
    }
    Ok(value.to_owned())
}
pub(crate) fn limit(args: &Value) -> AppResult<i64> {
    let value = args
        .get("limit")
        .map(|v| v.as_i64().unwrap_or(0))
        .unwrap_or(10);
    if !(1..=20).contains(&value) {
        return Err(AppError::Invalid("Limit must be between 1 and 20.".into()));
    }
    Ok(value)
}
pub(crate) async fn guard(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    resource: Uuid,
    action: &str,
    audience: bool,
) -> AppResult<()> {
    state
        .authz
        .check_in_tx(tx, ctx.actor_id, ctx.organization_id, resource, action)
        .await?;
    let revision: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(ctx.organization_id)
        .fetch_one(&mut **tx)
        .await?;
    if revision != ctx.policy_revision {
        return Err(AppError::Forbidden);
    }
    if ctx.audience.is_empty() || ctx.audience.len() > 500 {
        return Err(AppError::Forbidden);
    }
    if audience {
        let denied:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM unnest($3::uuid[]) actor WHERE NOT authz_permission_valid($1,actor,$2,'read',false,ARRAY[]::uuid[]))").bind(ctx.organization_id).bind(resource).bind(&ctx.audience).fetch_one(&mut **tx).await?;
        if denied {
            return Err(AppError::Forbidden);
        }
    }
    Ok(())
}
pub(crate) async fn accessible(
    state: &AppState,
    tx: &mut PgConnection,
    ctx: &ExecutionContext,
    resource: Uuid,
) -> AppResult<bool> {
    let actor = state
        .authz
        .filter_visible_in_tx(
            tx,
            ctx.actor_id,
            ctx.organization_id,
            vec![resource],
            "read",
        )
        .await?;
    if actor.is_empty() {
        return Ok(false);
    }
    let denied:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM unnest($3::uuid[]) actor WHERE NOT authz_permission_valid($1,actor,$2,'read',false,ARRAY[]::uuid[]))").bind(ctx.organization_id).bind(resource).bind(&ctx.audience).fetch_one(&mut *tx).await?;
    Ok(!denied)
}
pub(crate) async fn project(
    tx: &mut Transaction<'_, Postgres>,
    resource: Uuid,
) -> AppResult<Value> {
    let row=sqlx::query("SELECT r.id,r.kind,r.parent_id,r.version,r.data,k.title,k.body,k.source_resource_id,k.source_version,k.supersedes_id,k.tombstoned_at IS NOT NULL AS deleted FROM resources r JOIN intelligence_records k ON k.resource_id=r.id WHERE r.id=$1").bind(resource).fetch_optional(&mut **tx).await?.ok_or(AppError::NotFound)?;
    Ok(
        json!({"id":row.get::<Uuid,_>("id"),"kind":row.get::<String,_>("kind"),"parentId":row.get::<Option<Uuid>,_>("parent_id"),"version":row.get::<i64,_>("version"),"data":row.get::<Value,_>("data"),"title":row.get::<String,_>("title"),"body":row.get::<String,_>("body"),"sourceResourceId":row.get::<Option<Uuid>,_>("source_resource_id"),"sourceVersion":row.get::<Option<i64>,_>("source_version"),"supersedesId":row.get::<Option<Uuid>,_>("supersedes_id"),"deleted":row.get::<bool,_>("deleted")}),
    )
}
pub(crate) async fn source_visible(
    state: &AppState,
    tx: &mut PgConnection,
    ctx: &ExecutionContext,
    resource: Uuid,
) -> AppResult<bool> {
    let mut current = resource;
    let mut expected = None;
    let mut seen = std::collections::HashSet::new();
    for depth in 0..16 {
        if !seen.insert(current) || !accessible(state, tx, ctx, current).await? {
            return Ok(false);
        }
        let row=sqlx::query("SELECT r.version,k.resource_id IS NOT NULL AS knowledge,k.source_resource_id,k.source_version,k.supersedes_id,k.tombstoned_at IS NOT NULL AS deleted,EXISTS(SELECT 1 FROM intelligence_records n WHERE n.supersedes_id=r.id AND n.tombstoned_at IS NULL) AS superseded FROM resources r LEFT JOIN intelligence_records k ON k.resource_id=r.id WHERE r.id=$1 AND r.org_id=$2").bind(current).bind(ctx.organization_id).fetch_optional(&mut *tx).await?;
        let Some(row) = row else { return Ok(false) };
        if let Some(old) = row.get::<Option<Uuid>, _>("supersedes_id") {
            if !accessible(state, tx, ctx, old).await? {
                return Ok(false);
            }
        }
        if expected.is_some_and(|v| v != row.get::<i64, _>("version"))
            || row.get::<bool, _>("deleted")
            || row.get::<bool, _>("superseded")
            || (depth == 0 && !row.get::<bool, _>("knowledge"))
        {
            return Ok(false);
        }
        let source: Option<Uuid> = row.get("source_resource_id");
        let Some(source) = source else {
            return Ok(true);
        };
        current = source;
        expected = row.get::<Option<i64>, _>("source_version");
        if expected.is_none() {
            return Ok(false);
        }
    }
    // Unbounded chains and cycles cannot be used to evade a source permission.
    Ok(false)
}
pub(crate) async fn expected(
    tx: &mut Transaction<'_, Postgres>,
    resource: Uuid,
    args: &Value,
) -> AppResult<()> {
    let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 FOR UPDATE")
        .bind(resource)
        .fetch_one(&mut **tx)
        .await?;
    if args["expectedVersion"].as_i64() != Some(version) {
        return Err(AppError::Conflict(
            "The resource changed. Read its current version first.".into(),
        ));
    }
    Ok(())
}
pub(crate) async fn valid_source(
    state: &AppState,
    tx: &mut PgConnection,
    ctx: &ExecutionContext,
    resource: Uuid,
) -> AppResult<bool> {
    let derived: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM intelligence_records WHERE resource_id=$1)",
    )
    .bind(resource)
    .fetch_one(&mut *tx)
    .await?;
    if derived {
        source_visible(state, tx, ctx, resource).await
    } else {
        accessible(state, tx, ctx, resource).await
    }
}
pub(crate) async fn receipt(
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    operation: &str,
    args: &Value,
) -> AppResult<Option<Value>> {
    workspace::claim_operation(
        tx,
        ctx.organization_id,
        ctx.actor_id,
        &text(args, "operationId", 200)?,
        operation,
        args,
    )
    .await
}
pub(crate) async fn finish(
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    operation: &str,
    args: &Value,
    resource: Uuid,
    result: &Value,
) -> AppResult<()> {
    workspace::finish_operation(
        tx,
        ctx.organization_id,
        ctx.actor_id,
        &text(args, "operationId", 200)?,
        result,
    )
    .await?;
    workspace::audit(
        tx,
        ctx.organization_id,
        ctx.actor_id,
        resource,
        operation,
        json!({"operationId":args["operationId"],"version":result["version"]}),
    )
    .await
}
pub(crate) async fn delete(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
    kinds: &[&str],
) -> AppResult<Value> {
    let resource = id(&args, "id")?;
    let mut tx = state.pool.begin().await?;
    guard(state, &mut tx, ctx, resource, "edit", false).await?;
    let kind: String = sqlx::query_scalar("SELECT kind FROM resources WHERE id=$1")
        .bind(resource)
        .fetch_one(&mut *tx)
        .await?;
    if !kinds.contains(&kind.as_str()) {
        return Err(AppError::NotFound);
    }
    if let Some(replay) = receipt(&mut tx, ctx, operation, &args).await? {
        tx.commit().await?;
        return Ok(replay);
    }
    expected(&mut tx, resource, &args).await?;
    sqlx::query("UPDATE intelligence_records SET title='Deleted',body='',source_resource_id=NULL,source_version=NULL,tombstoned_at=now() WHERE resource_id=$1").bind(resource).execute(&mut *tx).await?;
    sqlx::query("UPDATE resources SET data='{}',version=version+1,updated_at=now() WHERE id=$1")
        .bind(resource)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM intelligence_edges WHERE from_id=$1 OR to_id=$1")
        .bind(resource)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM intelligence_goal_evidence WHERE goal_id=$1 OR source_id=$1")
        .bind(resource)
        .execute(&mut *tx)
        .await?;
    // Retain replay hashes/identity, but erase content held by earlier write receipts.
    sqlx::query("UPDATE commands SET request='{}',result=jsonb_build_object('id',$3::uuid,'deleted',true) WHERE org_id=$1 AND result->>'id'=$2").bind(ctx.organization_id).bind(resource.to_string()).bind(resource).execute(&mut *tx).await?;
    let embeddings: bool =
        sqlx::query_scalar("SELECT to_regclass('intelligence_embeddings') IS NOT NULL")
            .fetch_one(&mut *tx)
            .await?;
    if embeddings {
        sqlx::query("DELETE FROM intelligence_embeddings WHERE resource_id=$1")
            .bind(resource)
            .execute(&mut *tx)
            .await?;
    }
    let result = project(&mut tx, resource).await?;
    finish(&mut tx, ctx, operation, &args, resource, &result).await?;
    tx.commit().await?;
    Ok(result)
}
