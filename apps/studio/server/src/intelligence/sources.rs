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
    for resource in ids {
        let row = sqlx::query("SELECT org_id,version FROM resources WHERE id=$1")
            .bind(resource)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else { continue };
        if row.get::<Uuid, _>("org_id") != context.organization_id {
            return Err(AppError::Forbidden);
        }
        if !knowledge::valid_source(state, &mut tx, context, resource).await? {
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
    let ordinary = retained::ordinary(state, context).await?;
    let mut tx = state.pool.begin().await?;
    super::research::revalidate(state, &mut tx, context, conversation).await?;
    for resource in ids {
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
