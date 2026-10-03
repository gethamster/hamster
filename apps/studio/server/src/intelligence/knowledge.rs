//! Owning knowledge store. Permission checks precede projections and durable receipts.
use super::ExecutionContext;
use crate::{
    AppState,
    error::{AppError, AppResult},
    workspace,
};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Row, Transaction};
use uuid::Uuid;
mod embeddings;
#[cfg(test)]
mod scoped_retrieval_smoke;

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
pub(crate) async fn put(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
    kind: &str,
    data: Value,
    private: bool,
) -> AppResult<Value> {
    let title = text(&args, "title", 240)?;
    let body = args["body"].as_str().unwrap_or("");
    if body.chars().count() > 32000 {
        return Err(AppError::Invalid("Body is too long.".into()));
    }
    let existing = args
        .get("id")
        .filter(|value| !value.is_null())
        .map(|_| id(&args, "id"))
        .transpose()?;
    let parent = if let Some(resource) = existing {
        sqlx::query_scalar::<_, Option<Uuid>>(
            "SELECT parent_id FROM resources WHERE id=$1 AND org_id=$2 AND kind=$3",
        )
        .bind(resource)
        .bind(ctx.organization_id)
        .bind(kind)
        .fetch_optional(&state.pool)
        .await?
        .flatten()
        .ok_or(AppError::NotFound)?
    } else {
        id(&args, "parentId")?
    };
    let mut tx = state.pool.begin().await?;
    guard(
        state,
        &mut tx,
        ctx,
        existing.unwrap_or(parent),
        if existing.is_some() { "edit" } else { "create" },
        false,
    )
    .await?;
    // Parent and source permissions are checked for the destination before any content is stored.
    if !private {
        guard(
            state,
            &mut tx,
            ctx,
            existing.unwrap_or(parent),
            "read",
            true,
        )
        .await?;
    }
    let mut source = args
        .get("sourceResourceId")
        .filter(|v| !v.is_null())
        .map(|_| id(&args, "sourceResourceId"))
        .transpose()?;
    let mut source_version = args.get("sourceVersion").and_then(Value::as_i64);
    if let Some(resource) = existing {
        let previous:(Option<Uuid>,Option<i64>)=sqlx::query_as("SELECT source_resource_id,source_version FROM intelligence_records WHERE resource_id=$1").bind(resource).fetch_one(&mut *tx).await?;
        if !args.get("sourceResourceId").is_some() {
            source = previous.0;
            source_version = previous.1;
        } else if previous.0.is_some() && source != previous.0 {
            return Err(AppError::Conflict(
                "Keep the original provenance. Create a new cited record to replace it.".into(),
            ));
        }
    }
    if source.is_some() != source_version.is_some() {
        return Err(AppError::Invalid(
            "Source identity and version must be supplied together.".into(),
        ));
    }
    if let Some(source) = source {
        guard(state, &mut tx, ctx, source, "read", !private).await?;
        if !valid_source(state, &mut tx, ctx, source).await? {
            return Err(AppError::Forbidden);
        }
        if !private {
            state
                .authz
                .ensure_audience_subset_in_tx(
                    &mut tx,
                    ctx.organization_id,
                    source,
                    existing.unwrap_or(parent),
                )
                .await?;
        }
        let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
            .bind(source)
            .fetch_one(&mut *tx)
            .await?;
        if Some(version) != source_version {
            return Err(AppError::Conflict("The source changed.".into()));
        }
    }
    let supersedes = args
        .get("supersedesId")
        .filter(|v| !v.is_null())
        .map(|_| id(&args, "supersedesId"))
        .transpose()?;
    if let Some(old) = supersedes {
        guard(state, &mut tx, ctx, old, "edit", false).await?;
        guard(state, &mut tx, ctx, old, "read", true).await?;
        state
            .authz
            .ensure_audience_subset_in_tx(&mut tx, ctx.organization_id, old, parent)
            .await?;
        let same:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM resources r JOIN intelligence_records k ON k.resource_id=r.id WHERE r.id=$1 AND r.org_id=$2 AND r.kind=$3 AND k.tombstoned_at IS NULL)").bind(old).bind(ctx.organization_id).bind(kind).fetch_one(&mut *tx).await?;
        if !same || Some(old) == existing || existing.is_some() {
            return Err(AppError::Invalid(
                "Supersession requires a new record of the same kind.".into(),
            ));
        }
    }
    if let Some(replay) = receipt(&mut tx, ctx, operation, &args).await? {
        let replay_id = id(&replay, "id")?;
        if !accessible(state, &mut tx, ctx, replay_id).await?
            || !source_visible(state, &mut tx, ctx, replay_id).await?
        {
            return Err(AppError::NotFound);
        }
        tx.commit().await?;
        return Ok(replay);
    }
    let resource = existing.unwrap_or_else(Uuid::new_v4);
    if existing.is_some() {
        expected(&mut tx, resource, &args).await?;
        let deleted: bool = sqlx::query_scalar(
            "SELECT tombstoned_at IS NOT NULL FROM intelligence_records WHERE resource_id=$1",
        )
        .bind(resource)
        .fetch_one(&mut *tx)
        .await?;
        if deleted {
            return Err(AppError::Conflict(
                "Deleted records cannot be edited.".into(),
            ));
        }
        sqlx::query("UPDATE resources SET version=version+1,data=$2,updated_at=now() WHERE id=$1")
            .bind(resource)
            .bind(data)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE intelligence_records SET title=$2,body=$3,source_resource_id=$4,source_version=$5 WHERE resource_id=$1").bind(resource).bind(title).bind(body).bind(source).bind(source_version).execute(&mut *tx).await?;
    } else {
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id,data) VALUES($1,$2,$3,$4,$5,$6,$7,$8)").bind(resource).bind(ctx.organization_id).bind(parent).bind(ctx.project_id).bind(kind).bind(private).bind(ctx.actor_id).bind(data).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, ctx.organization_id, resource, ctx.actor_id)
            .await?;
        sqlx::query("INSERT INTO intelligence_records(resource_id,title,body,source_resource_id,source_version,supersedes_id) VALUES($1,$2,$3,$4,$5,$6)").bind(resource).bind(title).bind(body).bind(source).bind(source_version).bind(supersedes).execute(&mut *tx).await?;
    }
    if !source_visible(state, &mut tx, ctx, resource).await? {
        return Err(AppError::Conflict(
            "The resulting provenance is stale, cyclic, or inaccessible.".into(),
        ));
    }
    let result = project(&mut tx, resource).await?;
    finish(&mut tx, ctx, operation, &args, resource, &result).await?;
    tx.commit().await?;
    Ok(result)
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
pub(crate) async fn read(
    state: &AppState,
    ctx: &ExecutionContext,
    args: Value,
    kinds: &[&str],
) -> AppResult<Value> {
    let resource = id(&args, "id")?;
    let mut tx = state.pool.begin().await?;
    guard(state, &mut tx, ctx, resource, "read", true).await?;
    if !source_visible(state, &mut tx, ctx, resource).await? {
        return Err(AppError::NotFound);
    }
    let result = project(&mut tx, resource).await?;
    if !kinds.contains(&result["kind"].as_str().unwrap_or("")) {
        return Err(AppError::NotFound);
    }
    tx.commit().await?;
    Ok(result)
}
pub(crate) async fn search(
    state: &AppState,
    ctx: &ExecutionContext,
    args: Value,
    kinds: &[&str],
) -> AppResult<Value> {
    let query = args["query"].as_str().unwrap_or("");
    if query.len() > 2000 {
        return Err(AppError::Invalid("Query is too long.".into()));
    }
    let max = limit(&args)?;
    let semantic = if kinds == ["knowledge"] && args["retrieval"] != "lexical" {
        match embeddings::candidates(state, ctx, query).await {
            Ok(candidates) => candidates,
            Err(AppError::Forbidden | AppError::Unauthorized) => return Err(AppError::Forbidden),
            Err(error) => {
                tracing::warn!(error=%error,"semantic retrieval unavailable; using lexical search");
                None
            }
        }
    } else {
        None
    };
    let mut tx = state.pool.begin().await?;
    guard(
        state,
        &mut tx,
        ctx,
        ctx.resource_id.unwrap_or(ctx.organization_id),
        "read",
        false,
    )
    .await?;
    let ids:Vec<Uuid>=sqlx::query_scalar("SELECT r.id FROM resources r JOIN intelligence_records k ON k.resource_id=r.id WHERE r.org_id=$1 AND r.kind=ANY($2) AND k.tombstoned_at IS NULL AND NOT EXISTS(SELECT 1 FROM intelligence_records n WHERE n.supersedes_id=r.id AND n.tombstoned_at IS NULL) AND ($3='' OR k.search @@ websearch_to_tsquery('english',$3)) ORDER BY ts_rank(k.search,websearch_to_tsquery('english',$3)) DESC,r.updated_at DESC,r.id LIMIT 200").bind(ctx.organization_id).bind(kinds).bind(query).fetch_all(&mut *tx).await?;
    let retrieval = if semantic.is_some() {
        "hybrid"
    } else {
        "lexical"
    };
    // Reciprocal-rank merge preserves lexical matches while adding semantic evidence.
    let mut scores = std::collections::HashMap::<Uuid, f64>::new();
    for (rank, resource) in ids.into_iter().enumerate() {
        *scores.entry(resource).or_default() += 1.0 / (60.0 + rank as f64);
    }
    if let Some(ids) = semantic {
        for (rank, resource) in ids.into_iter().enumerate() {
            *scores.entry(resource).or_default() += 1.0 / (60.0 + rank as f64);
        }
    }
    let mut merged: Vec<_> = scores.into_iter().collect();
    merged.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let mut results = Vec::new();
    for (resource, _) in merged {
        if accessible(state, &mut tx, ctx, resource).await?
            && source_visible(state, &mut tx, ctx, resource).await?
        {
            results.push(project(&mut tx, resource).await?);
            if results.len() >= max as usize {
                break;
            }
        }
    }
    tx.commit().await?;
    Ok(json!({"items":results,"retrieval":retrieval,"limit":max}))
}
async fn neighbors(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    let resource = id(&args, "id")?;
    let max = limit(&args)?;
    let mut tx = state.pool.begin().await?;
    guard(state, &mut tx, ctx, resource, "read", true).await?;
    if !source_visible(state, &mut tx, ctx, resource).await? {
        return Err(AppError::NotFound);
    }
    let rows=sqlx::query("SELECT CASE WHEN from_id=$1 THEN to_id ELSE from_id END AS id,relation FROM intelligence_edges WHERE from_id=$1 OR to_id=$1 ORDER BY created_at DESC LIMIT 100").bind(resource).fetch_all(&mut *tx).await?;
    let mut items = Vec::new();
    for row in rows {
        let neighbor: Uuid = row.get("id");
        if accessible(state, &mut tx, ctx, neighbor).await?
            && valid_source(state, &mut tx, ctx, neighbor).await?
        {
            let derived: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM intelligence_records WHERE resource_id=$1)",
            )
            .bind(neighbor)
            .fetch_one(&mut *tx)
            .await?;
            let target = if derived {
                project(&mut tx, neighbor).await?
            } else {
                let r = sqlx::query(
                    "SELECT kind,version,data->>'title' AS title FROM resources WHERE id=$1",
                )
                .bind(neighbor)
                .fetch_one(&mut *tx)
                .await?;
                json!({"id":neighbor,"kind":r.get::<String,_>("kind"),"version":r.get::<i64,_>("version"),"title":r.get::<Option<String>,_>("title")})
            };
            items.push(json!({"relation":row.get::<String,_>("relation"),"resource":target}));
            if items.len() >= max as usize {
                break;
            }
        }
    }
    tx.commit().await?;
    Ok(json!({"items":items}))
}
async fn link(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    let from = id(&args, "fromId")?;
    let to = id(&args, "toId")?;
    if from == to {
        return Err(AppError::Invalid(
            "A resource cannot link to itself.".into(),
        ));
    }
    let relation = text(&args, "relation", 80)?;
    let mut tx = state.pool.begin().await?;
    guard(state, &mut tx, ctx, from, "edit", false).await?;
    guard(state, &mut tx, ctx, to, "read", true).await?;
    if !source_visible(state, &mut tx, ctx, from).await?
        || !valid_source(state, &mut tx, ctx, to).await?
    {
        return Err(AppError::Forbidden);
    }
    state
        .authz
        .ensure_audience_subset_in_tx(&mut tx, ctx.organization_id, to, from)
        .await?;
    let from_valid:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_records WHERE resource_id=$1 AND tombstoned_at IS NULL)").bind(from).fetch_one(&mut *tx).await?;
    if !from_valid {
        return Err(AppError::NotFound);
    }
    if let Some(replay) = receipt(&mut tx, ctx, "knowledge.link", &args).await? {
        tx.commit().await?;
        return Ok(replay);
    }
    expected(&mut tx, from, &args).await?;
    sqlx::query("INSERT INTO intelligence_edges(from_id,to_id,relation,actor_id) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING").bind(from).bind(to).bind(relation).bind(ctx.actor_id).execute(&mut *tx).await?;
    sqlx::query("UPDATE resources SET version=version+1,updated_at=now() WHERE id=$1")
        .bind(from)
        .execute(&mut *tx)
        .await?;
    let result = project(&mut tx, from).await?;
    finish(&mut tx, ctx, "knowledge.link", &args, from, &result).await?;
    tx.commit().await?;
    Ok(result)
}
pub async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    match operation {
        "knowledge.search" => search(state, ctx, args, &["knowledge"]).await,
        "knowledge.get" => read(state, ctx, args, &["knowledge"]).await,
        "knowledge.neighbors" => neighbors(state, ctx, args).await,
        "knowledge.put" => put(state, ctx, operation, args, "knowledge", json!({}), false).await,
        "knowledge.delete" => delete(state, ctx, operation, args, &["knowledge"]).await,
        "knowledge.link" => link(state, ctx, args).await,
        "knowledge.index" => embeddings::index(state, ctx, args).await,
        _ => Err(AppError::Invalid("Unsupported knowledge operation.".into())),
    }
}
