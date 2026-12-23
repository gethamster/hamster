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
use std::collections::HashSet;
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
    if value < 1 {
        return Err(AppError::Invalid("Limit must be between 1 and 20.".into()));
    }
    // More than a page holds gets a full page; the answer says when more is left.
    Ok(value.min(20))
}
/// What a read refused because the access rules changed after its context was built says.
pub(crate) const ACCESS_RULES_CHANGED: &str = "Access rules changed. Retry the request.";

/// Whether `error` is only that the access rules changed after the context was built.
pub(crate) fn access_rules_changed(error: &AppError) -> bool {
    matches!(error, AppError::Conflict(message) if message == ACCESS_RULES_CHANGED)
}
pub(crate) async fn guard(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    resource: Uuid,
    action: &str,
    audience: bool,
) -> AppResult<()> {
    guard_with_authz(&state.authz, tx, ctx, resource, action, audience).await
}

/// Side-effect-free read guard: takes `FOR SHARE` on `organizations` instead of `FOR UPDATE`,
/// staying linearizable with revocations while letting concurrent live callbacks run in parallel.
pub(crate) async fn guard_read(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    resource: Uuid,
    audience: bool,
) -> AppResult<()> {
    let authz = state.authz.for_callback_reads();
    guard_with_authz(&authz, tx, ctx, resource, "read", audience).await
}

async fn guard_with_authz(
    authz: &crate::authz::Authorization,
    tx: &mut Transaction<'_, Postgres>,
    ctx: &ExecutionContext,
    resource: Uuid,
    action: &str,
    audience: bool,
) -> AppResult<()> {
    authz
        .check_in_tx(tx, ctx.actor_id, ctx.organization_id, resource, action)
        .await?;
    let revision: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(ctx.organization_id)
        .fetch_one(&mut **tx)
        .await?;
    if revision != ctx.policy_revision {
        // A retryable conflict lets an admitted message check the current rules
        // again after an update races its access snapshot.
        return Err(AppError::Conflict(ACCESS_RULES_CHANGED.into()));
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
/// Most resources one policy query takes (`filter_visible_in_tx` refuses more).
const POLICY_BATCH: usize = 500;

/// Compiling the permission query costs far more than running it: with JIT, rechecking a
/// conversation of 5,000 records took about 1.5 seconds instead of under half a second.
async fn without_jit(tx: &mut PgConnection) -> AppResult<()> {
    sqlx::query("SET LOCAL jit = off").execute(&mut *tx).await?;
    Ok(())
}
/// Those of `resources` for which [`accessible`] says yes, in two queries per
/// [`POLICY_BATCH`] of them.
pub(crate) async fn accessible_among(
    state: &AppState,
    tx: &mut PgConnection,
    ctx: &ExecutionContext,
    resources: &[Uuid],
) -> AppResult<HashSet<Uuid>> {
    let mut among = HashSet::new();
    if resources.is_empty() {
        return Ok(among);
    }
    without_jit(tx).await?;
    for chunk in resources.chunks(POLICY_BATCH) {
        let visible = state
            .authz
            .filter_visible_in_tx(
                tx,
                ctx.actor_id,
                ctx.organization_id,
                chunk.to_vec(),
                "read",
            )
            .await?;
        if visible.is_empty() || ctx.audience.is_empty() {
            among.extend(visible);
            continue;
        }
        let permitted: Vec<Uuid> = sqlx::query_scalar(
            "SELECT p.id FROM (SELECT DISTINCT id FROM unnest($3::uuid[]) id) actor \
             CROSS JOIN LATERAL authz_permitted_resources($1,actor.id,$2::uuid[],'read') p(id) \
             GROUP BY p.id HAVING count(*)=(SELECT count(DISTINCT id) FROM unnest($3::uuid[]) id)",
        )
        .bind(ctx.organization_id)
        .bind(&visible)
        .bind(&ctx.audience)
        .fetch_all(&mut *tx)
        .await?;
        among.extend(permitted);
    }
    Ok(among)
}
/// Set-based equivalent of [`accessible`] for a slice of resources: evaluates
/// `authz_permitted_resources` once per actor instead of once per `(actor, resource)`.
pub(crate) async fn all_accessible(
    state: &AppState,
    tx: &mut PgConnection,
    ctx: &ExecutionContext,
    resources: &[Uuid],
) -> AppResult<bool> {
    if resources.is_empty() {
        return Ok(true);
    }
    let unique: Vec<Uuid> = resources
        .iter()
        .copied()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    without_jit(tx).await?;
    for chunk in unique.chunks(POLICY_BATCH) {
        let visible = state
            .authz
            .filter_visible_in_tx(
                tx,
                ctx.actor_id,
                ctx.organization_id,
                chunk.to_vec(),
                "read",
            )
            .await?;
        if visible.len() != chunk.len() {
            return Ok(false);
        }
        if !ctx.audience.is_empty() {
            let denied: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM unnest($3::uuid[]) AS actor(id) WHERE (SELECT count(*) FROM authz_permitted_resources($1,actor.id,$2::uuid[],'read')) < $4)",
            )
            .bind(ctx.organization_id)
            .bind(chunk)
            .bind(&ctx.audience)
            .bind(chunk.len() as i64)
            .fetch_one(&mut *tx)
            .await?;
            if denied {
                return Ok(false);
            }
        }
    }
    Ok(true)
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
        if let Some(old) = row.get::<Option<Uuid>, _>("supersedes_id")
            && !accessible(state, tx, ctx, old).await?
        {
            return Ok(false);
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
