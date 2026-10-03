//! Frozen source ceilings reused by decisions and native input callbacks.
use crate::{
    AppState,
    error::{AppError, AppResult},
    intelligence::{ExecutionContext, knowledge},
};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Row, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;
pub(crate) async fn snapshot_valid(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    snapshot: &Value,
) -> AppResult<bool> {
    let Some(entries) = snapshot.as_array().filter(|entries| entries.len() <= 250) else {
        return Ok(false);
    };
    for entry in entries {
        let Some(id) = entry["sourceId"]
            .as_str()
            .and_then(|id| id.parse::<Uuid>().ok())
        else {
            return Ok(false);
        };
        let Some(version) = entry["sourceVersion"].as_i64() else {
            return Ok(false);
        };
        if !knowledge::valid_source(state, conn, context, id).await? {
            return Ok(false);
        }
        let current: Option<i64> =
            sqlx::query_scalar("SELECT version FROM resources WHERE id=$1 AND org_id=$2 FOR SHARE")
                .bind(id)
                .bind(context.organization_id)
                .fetch_optional(&mut *conn)
                .await?;
        if current != Some(version) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) async fn snapshot_readable(
    state: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    context: &ExecutionContext,
    snapshot: &Value,
) -> AppResult<bool> {
    let Some(entries) = snapshot.as_array().filter(|entries| entries.len() <= 250) else {
        return Ok(false);
    };
    for entry in entries {
        let Some(id) = entry["sourceId"].as_str().and_then(|id| id.parse().ok()) else {
            return Ok(false);
        };
        if !knowledge::valid_source(state, tx, context, id).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Freeze source identities from the invocation and its already-observed conversation ceiling.
pub(crate) async fn capture_source_snapshot(
    state: &AppState,
    conn: &mut PgConnection,
    context: &ExecutionContext,
    arguments: &Value,
) -> AppResult<Value> {
    let mut ids = BTreeSet::new();
    source_ids(arguments, &mut ids);
    let mut expected = BTreeMap::new();
    if let Some(conversation) = context.conversation_id {
        let known=sqlx::query("SELECT source_id,source_version FROM intelligence_context_sources WHERE org_id=$1 AND conversation_id=$2").bind(context.organization_id).bind(conversation).fetch_all(&mut *conn).await?;
        for row in known {
            let id: Uuid = row.get("source_id");
            ids.insert(id);
            expected.insert(id, row.get::<i64, _>("source_version"));
        }
    }
    if ids.len() > 250 {
        return Err(AppError::Invalid(
            "Narrow the continuation source context.".into(),
        ));
    }
    let mut result = vec![];
    for id in ids {
        let source = sqlx::query("SELECT version,org_id FROM resources WHERE id=$1 FOR SHARE")
            .bind(id)
            .fetch_optional(&mut *conn)
            .await?;
        let Some(source) = source else { continue };
        if source.get::<Uuid, _>("org_id") != context.organization_id
            || expected
                .get(&id)
                .is_some_and(|version| *version != source.get::<i64, _>("version"))
            || !knowledge::valid_source(state, conn, context, id).await?
        {
            return Err(AppError::Forbidden);
        }
        result.push(json!({"sourceId":id,"sourceVersion":source.get::<i64,_>("version")}));
    }
    Ok(json!(result))
}

fn source_ids(value: &Value, ids: &mut BTreeSet<Uuid>) {
    match value {
        Value::Array(values) => {
            for value in values {
                source_ids(value, ids);
            }
        }
        Value::Object(object) => {
            for (key, value) in object {
                if [
                    "sourceId",
                    "sourceResourceId",
                    "resourceId",
                    "documentId",
                    "targetId",
                    "threadId",
                    "id",
                ]
                .contains(&key.as_str())
                {
                    if let Some(id) = value.as_str().and_then(|id| id.parse().ok()) {
                        ids.insert(id);
                    }
                }
                source_ids(value, ids);
            }
        }
        _ => {}
    }
}
