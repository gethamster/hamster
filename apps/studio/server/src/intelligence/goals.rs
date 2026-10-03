//! Versioned goals, initiatives and measures with immutable evidence citations.
use super::{ExecutionContext, knowledge as store};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
const KINDS: &[&str] = &["goal", "initiative", "measure"];
pub async fn execute(
    state: &AppState,
    ctx: &ExecutionContext,
    operation: &str,
    args: Value,
) -> AppResult<Value> {
    match operation {
        "goals.list" => store::search(state, ctx, args, KINDS).await,
        "goals.get" => {
            let resource = store::id(&args, "id")?;
            let mut tx = state.pool.begin().await?;
            store::guard(state, &mut tx, ctx, resource, "read", true).await?;
            if !store::source_visible(state, &mut tx, ctx, resource).await? {
                return Err(AppError::NotFound);
            }
            let mut result = store::project(&mut tx, resource).await?;
            if !KINDS.contains(&result["kind"].as_str().unwrap_or("")) {
                return Err(AppError::NotFound);
            }
            let rows=sqlx::query("SELECT id,source_id,source_version,body FROM intelligence_goal_evidence WHERE goal_id=$1 ORDER BY created_at DESC LIMIT 100").bind(resource).fetch_all(&mut *tx).await?;
            let mut evidence = Vec::new();
            for row in rows {
                let source: Uuid = row.get("source_id");
                if !store::accessible(state, &mut tx, ctx, source).await? {
                    continue;
                }
                if !store::valid_source(state, &mut tx, ctx, source).await? {
                    continue;
                }
                let current: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
                    .bind(source)
                    .fetch_one(&mut *tx)
                    .await?;
                evidence.push(json!({"id":row.get::<Uuid,_>("id"),"sourceId":source,"sourceVersion":row.get::<i64,_>("source_version"),"stale":current!=row.get::<i64,_>("source_version"),"body":row.get::<String,_>("body")}));
                if evidence.len() == 20 {
                    break;
                }
            }
            result["evidence"] = json!(evidence);
            tx.commit().await?;
            Ok(result)
        }
        "goals.put" => {
            let kind = store::text(&args, "kind", 20)?;
            if !KINDS.contains(&kind.as_str()) {
                return Err(AppError::Invalid(
                    "Goal kind must be goal, initiative, or measure.".into(),
                ));
            }
            let status = args["state"].as_str().unwrap_or("active");
            if !["draft", "active", "paused", "achieved", "abandoned"].contains(&status) {
                return Err(AppError::Invalid("Invalid goal state.".into()));
            }
            for key in ["measureValue", "measureTarget"] {
                if args
                    .get(key)
                    .is_some_and(|v| !v.is_null() && v.as_f64().is_none())
                {
                    return Err(AppError::Invalid(format!("Invalid {key}.")));
                }
            }
            if args["unit"].as_str().is_some_and(|v| v.len() > 80) {
                return Err(AppError::Invalid("Unit is too long.".into()));
            }
            if kind == "measure" {
                store::text(&args, "unit", 80)?;
                if args.get("measureValue").is_some_and(|v| !v.is_null())
                    && (args["sourceResourceId"].as_str().is_none()
                        || args["sourceVersion"].as_i64().is_none())
                {
                    return Err(AppError::Invalid(
                        "A measured value needs a source identity and version.".into(),
                    ));
                }
            }
            if let Some(goal) = args.get("goalId").filter(|v| !v.is_null()) {
                let goal = goal
                    .as_str()
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .ok_or_else(|| AppError::Invalid("Invalid goalId.".into()))?;
                store::read(state, ctx, json!({"id":goal}), &["goal"]).await?;
                if args["parentId"].as_str() != Some(goal.to_string().as_str()) {
                    return Err(AppError::Invalid(
                        "A linked initiative or measure must be parented to its goal.".into(),
                    ));
                }
            }
            let data = json!({"state":status,"goalId":args["goalId"],"measureValue":args["measureValue"],"measureTarget":args["measureTarget"],"unit":args["unit"]});
            store::put(state, ctx, operation, args, &kind, data, false).await
        }
        "goals.delete" => store::delete(state, ctx, operation, args, KINDS).await,
        "goals.evidence" => evidence(state, ctx, args).await,
        _ => Err(AppError::Invalid("Unsupported goal operation.".into())),
    }
}
async fn evidence(state: &AppState, ctx: &ExecutionContext, args: Value) -> AppResult<Value> {
    let resource = store::id(&args, "id")?;
    let source = store::id(&args, "sourceId")?;
    if source == resource {
        return Err(AppError::Invalid(
            "Evidence must cite a separate source.".into(),
        ));
    }
    let body = store::text(&args, "body", 8000)?;
    let source_version = args["sourceVersion"]
        .as_i64()
        .ok_or_else(|| AppError::Invalid("Provide sourceVersion.".into()))?;
    let mut tx = state.pool.begin().await?;
    store::guard(state, &mut tx, ctx, resource, "edit", false).await?;
    store::guard(state, &mut tx, ctx, source, "read", true).await?;
    if !store::valid_source(state, &mut tx, ctx, source).await? {
        return Err(AppError::Forbidden);
    }
    state
        .authz
        .ensure_audience_subset_in_tx(&mut tx, ctx.organization_id, source, resource)
        .await?;
    let kind: String = sqlx::query_scalar("SELECT kind FROM resources WHERE id=$1")
        .bind(resource)
        .fetch_one(&mut *tx)
        .await?;
    if !KINDS.contains(&kind.as_str())
        || !store::source_visible(state, &mut tx, ctx, resource).await?
    {
        return Err(AppError::NotFound);
    }
    let actual: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(source)
        .fetch_one(&mut *tx)
        .await?;
    if actual != source_version {
        return Err(AppError::Conflict("Evidence source changed.".into()));
    }
    if let Some(replay) = store::receipt(&mut tx, ctx, "goals.evidence", &args).await? {
        tx.commit().await?;
        return Ok(replay);
    }
    store::expected(&mut tx, resource, &args).await?;
    let evidence = Uuid::new_v4();
    sqlx::query("INSERT INTO intelligence_goal_evidence(id,goal_id,source_id,source_version,body,actor_id) VALUES($1,$2,$3,$4,$5,$6)").bind(evidence).bind(resource).bind(source).bind(source_version).bind(body).bind(ctx.actor_id).execute(&mut *tx).await?;
    sqlx::query("UPDATE resources SET version=version+1,updated_at=now() WHERE id=$1")
        .bind(resource)
        .execute(&mut *tx)
        .await?;
    let mut result = store::project(&mut tx, resource).await?;
    result["evidenceId"] = json!(evidence);
    store::finish(&mut tx, ctx, "goals.evidence", &args, resource, &result).await?;
    tx.commit().await?;
    Ok(result)
}
