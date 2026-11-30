//! Durable source ceilings survive browser closes and permission changes.
use super::{ExecutionContext, knowledge};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
mod retained;

/// Most records one call's result, or one conversation, may cite as context sources.
const SOURCE_LIMIT: usize = 250;

fn references(value: &Value, ids: &mut std::collections::BTreeSet<Uuid>) {
    match value {
        Value::Array(items) => {
            for item in items {
                references(item, ids)
            }
        }
        Value::Object(object) => {
            for (key, value) in object {
                if [
                    "id",
                    "documentId",
                    "resourceId",
                    "sourceId",
                    "sourceResourceId",
                    "threadId",
                    "targetId",
                ]
                .contains(&key.as_str())
                    && let Some(id) = value.as_str().and_then(|s| s.parse().ok())
                {
                    ids.insert(id);
                }
                references(value, ids);
            }
        }
        _ => {}
    }
}

pub async fn capture(
    state: &AppState,
    context: &ExecutionContext,
    result: &Value,
) -> AppResult<()> {
    let Some(conversation) = context.conversation_id else {
        return Ok(());
    };
    let mut ids = std::collections::BTreeSet::new();
    references(result, &mut ids);
    if ids.len() > SOURCE_LIMIT {
        return Err(AppError::Invalid(format!(
            "This result cites {} records. One call can cite at most {SOURCE_LIMIT}. Ask for fewer records, for example one document, a smaller page or a narrower search.",
            ids.len()
        )));
    }
    let mut tx = state.pool.begin().await?;
    // One read of every cited record and one batched access check per person for the plain
    // ones; only knowledge records walk their provenance one at a time. Checking each record
    // alone re-proved a linked admin grant per record: seconds per call for a member whose
    // role another admin granted (Foundry, 2026-11-30).
    let ids: Vec<Uuid> = ids.into_iter().collect();
    let rows = sqlx::query("SELECT r.id,r.org_id,r.version,EXISTS(SELECT 1 FROM intelligence_records k WHERE k.resource_id=r.id) AS derived FROM resources r WHERE r.id=ANY($1)")
        .bind(&ids)
        .fetch_all(&mut *tx)
        .await?;
    if rows
        .iter()
        .any(|row| row.get::<Uuid, _>("org_id") != context.organization_id)
    {
        return Err(AppError::Forbidden);
    }
    let plain: Vec<Uuid> = rows
        .iter()
        .filter(|row| !row.get::<bool, _>("derived"))
        .map(|row| row.get("id"))
        .collect();
    if !knowledge::all_accessible(state, &mut tx, context, &plain).await? {
        return Err(AppError::Forbidden);
    }
    for row in &rows {
        let resource: Uuid = row.get("id");
        if row.get::<bool, _>("derived")
            && !knowledge::source_visible(state, &mut tx, context, resource).await?
        {
            return Err(AppError::Forbidden);
        }
        sqlx::query("INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(conversation_id,source_id) DO UPDATE SET source_version=excluded.source_version,actor_id=excluded.actor_id,policy_revision=excluded.policy_revision,observed_at=now()").bind(context.organization_id).bind(conversation).bind(resource).bind(row.get::<i64,_>("version")).bind(context.actor_id).bind(context.policy_revision).execute(&mut *tx).await?;
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM intelligence_context_sources WHERE conversation_id=$1",
    )
    .bind(conversation)
    .fetch_one(&mut *tx)
    .await?;
    if count > SOURCE_LIMIT as i64 {
        return Err(AppError::Invalid(format!(
            "This conversation now cites {count} records. One conversation can cite at most {SOURCE_LIMIT}. Start a new conversation to continue."
        )));
    }
    tx.commit().await?;
    Ok(())
}

pub async fn revalidate(state: &AppState, context: &ExecutionContext) -> AppResult<()> {
    let Some(conversation) = context.conversation_id else {
        return Ok(());
    };
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT source_id FROM intelligence_context_sources WHERE conversation_id=$1 AND org_id=$2",
    )
    .bind(conversation)
    .bind(context.organization_id)
    .fetch_all(&state.pool)
    .await?;
    if ids.is_empty() {
        let mut tx = state.pool.begin().await?;
        super::research::revalidate(state, &mut tx, context, conversation).await?;
        tx.commit().await?;
        return Ok(());
    }
    let ordinary = retained::ordinary(state, context).await?;
    let mut tx = state.pool.begin().await?;
    super::research::revalidate(state, &mut tx, context, conversation).await?;
    // Batch the common case (non-derived resources with no provenance ancestry) into
    // one metadata lookup + one set-based authorization check, and only walk ancestry
    // individually for the few intelligence_records that have it.
    let rows = sqlx::query(
        "SELECT r.id,k.resource_id IS NOT NULL AS knowledge,(k.source_resource_id IS NOT NULL OR k.supersedes_id IS NOT NULL) AS has_ancestry,COALESCE(k.tombstoned_at IS NOT NULL,false) AS deleted,EXISTS(SELECT 1 FROM intelligence_records n WHERE n.supersedes_id=r.id AND n.tombstoned_at IS NULL) AS superseded FROM resources r LEFT JOIN intelligence_records k ON k.resource_id=r.id WHERE r.id=ANY($1) AND r.org_id=$2",
    )
    .bind(&ids)
    .bind(context.organization_id)
    .fetch_all(&mut *tx)
    .await?;
    let meta: std::collections::HashMap<Uuid, (bool, bool, bool, bool)> = rows
        .into_iter()
        .map(|row| {
            (
                row.get::<Uuid, _>("id"),
                (
                    row.get::<bool, _>("knowledge"),
                    row.get::<bool, _>("has_ancestry"),
                    row.get::<bool, _>("deleted"),
                    row.get::<bool, _>("superseded"),
                ),
            )
        })
        .collect();
    let mut plain = Vec::with_capacity(ids.len());
    let mut derived = Vec::new();
    for resource in ids {
        if ordinary {
            let Some(&(_, has_ancestry, deleted, superseded)) = meta.get(&resource) else {
                return Err(AppError::Forbidden);
            };
            if deleted || superseded {
                return Err(AppError::Forbidden);
            }
            if has_ancestry {
                derived.push(resource);
            } else {
                plain.push(resource);
            }
        } else if meta
            .get(&resource)
            .is_some_and(|&(knowledge, _, _, _)| knowledge)
        {
            derived.push(resource);
        } else {
            plain.push(resource);
        }
    }
    if !knowledge::all_accessible(state, &mut tx, context, &plain).await? {
        return Err(AppError::Forbidden);
    }
    for resource in derived {
        let visible = if ordinary {
            retained::readable(state, &mut tx, context, resource).await?
        } else {
            knowledge::valid_source(state, &mut tx, context, resource).await?
        };
        if !visible {
            return Err(AppError::Forbidden);
        }
    }
    tx.commit().await?;
    Ok(())
}

pub async fn revalidate_conversation(
    state: &AppState,
    actor: Uuid,
    conversation: Uuid,
) -> AppResult<()> {
    let row =
        sqlx::query("SELECT org_id,thread_id,project_id FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_optional(&state.pool)
            .await?
            .ok_or(AppError::NotFound)?;
    let mut context =
        super::browser_context(state, actor, row.get("org_id"), row.get("thread_id")).await?;
    context.conversation_id = Some(conversation);
    context.project_id = context.project_id.or(row.get("project_id"));
    revalidate(state, &context).await
}

#[cfg(test)]
mod retained_smoke;
