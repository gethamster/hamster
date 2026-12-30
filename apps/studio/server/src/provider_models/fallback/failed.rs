//! The message a conversation's latest turn failed on, which Try again repeats.
//!
//! The words, the files and the person all come from that one stored message. The agent's own
//! events name it: the failed turn names the deliveries it took in, and each delivery is one
//! message Studio recorded. A turn that cannot be tied to exactly one message has none.
use super::{AppResult, AppState, Uuid, Value};
use crate::integrations::conversations::{Conversation, turns::message_delivery};
use sqlx::Row;
use std::collections::BTreeSet;

/// A failure the conversation ended on.
pub(super) struct Failure {
    pub code: String,
    /// Which failure it is, so a button pressed later never repeats another message.
    pub id: String,
    generation: i64,
    index: i64,
    event: Value,
}

pub(super) struct FailedMessage {
    /// The one person who may send it again.
    pub writer: Uuid,
    pub text: String,
    /// What Studio recorded about it when it came from a chat app.
    pub chat: Option<Value>,
    pub files: Vec<Uuid>,
}

/// The failure the conversation's latest turn ended on, as stored; `None` once another turn
/// started or completed after it.
pub(super) async fn latest_failure(
    pool: &sqlx::PgPool,
    conversation: Uuid,
) -> AppResult<Option<Failure>> {
    let mut rows: Vec<(i64, i64, Value)> = sqlx::query_as(
        "SELECT generation,harness_index,event FROM conversation_events \
         WHERE conversation_id=$1 AND event->>'type' IN \
           ('turn.started','turn.completed','turn.failed','session.failed') \
         ORDER BY generation DESC, harness_index DESC LIMIT 4",
    )
    .bind(conversation)
    .fetch_all(pool)
    .await?;
    if let Some(end) = rows.iter().position(|(_, _, event)| {
        matches!(
            event["type"].as_str(),
            Some("turn.started" | "turn.completed")
        )
    }) {
        rows.truncate(end);
    }
    rows.reverse();
    let events: Vec<Value> = rows.iter().map(|(_, _, event)| event.clone()).collect();
    let Some(failure) = studio_core::turn_failure::TurnFailure::latest(&events) else {
        return Ok(None);
    };
    let last = |kind: &str| rows.iter().rposition(|(_, _, event)| event["type"] == kind);
    let Some(at) = last("turn.failed").or_else(|| last("session.failed")) else {
        return Ok(None);
    };
    let (generation, index, event) = rows.swap_remove(at);
    Ok(Some(Failure {
        code: failure.code,
        id: format!("{generation}.{index}"),
        generation,
        index,
        event,
    }))
}

/// The latest failure's id and message, when the conversation ended on one that has a message.
pub(super) async fn latest(
    state: &AppState,
    conversation: &Conversation,
) -> AppResult<Option<(String, FailedMessage)>> {
    let Some(failure) = latest_failure(&state.pool, conversation.id).await? else {
        return Ok(None);
    };
    let message = message(state, conversation, &failure).await?;
    Ok(message.map(|message| (failure.id, message)))
}

/// The message `failure`'s turn took in. `None` when it took in none or several, or when
/// Studio did not record it as a person's message.
pub(super) async fn message(
    state: &AppState,
    conversation: &Conversation,
    failure: &Failure,
) -> AppResult<Option<FailedMessage>> {
    let Some(delivery) = delivery(&state.pool, conversation.id, failure).await? else {
        return Ok(None);
    };
    let principal = crate::agent_access::local_principal().map_err(|_| {
        super::AppError::Unavailable("Studio's own identity is unavailable.".into())
    })?;
    let sent: Vec<(Uuid, String, Option<String>)> = sqlx::query_as(
        "SELECT actor_id,operation_id,request->>'eventDeliveryId' FROM backend_operations \
         WHERE org_id=$1 AND resource_id=$2 AND action='agent_message'",
    )
    .bind(conversation.org)
    .bind(conversation.id)
    .fetch_all(&state.pool)
    .await?;
    let mut found = sent.into_iter().filter(|(sender, operation, queued)| {
        queued.as_ref() == Some(&delivery)
            || message_delivery(
                &principal,
                conversation.org,
                conversation.id,
                conversation.session_actor(*sender),
                *sender,
                operation,
            ) == delivery
    });
    let (Some((writer, operation, _)), None) = (found.next(), found.next()) else {
        return Ok(None);
    };
    let row = sqlx::query(
        "SELECT request->>'text' AS text,request->'chat' AS chat,request->'attachments' AS files \
         FROM backend_operations WHERE org_id=$1 AND resource_id=$2 AND actor_id=$3 \
           AND operation_id=$4 AND action='agent_message' \
           AND request->>'sourceKind' IN ('human','external_agent')",
    )
    .bind(conversation.org)
    .bind(conversation.id)
    .bind(writer)
    .bind(operation)
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let files = row.get::<Option<Value>, _>("files").unwrap_or_default();
    Ok(Some(FailedMessage {
        writer,
        text: row.get::<Option<String>, _>("text").unwrap_or_default(),
        chat: row.get::<Option<Value>, _>("chat").filter(Value::is_object),
        files: serde_json::from_value(files).unwrap_or_default(),
    }))
}

/// The one delivery the failed turn took in. A turn id is the session's own, so only events of
/// the same session count.
async fn delivery(
    pool: &sqlx::PgPool,
    conversation: Uuid,
    failure: &Failure,
) -> AppResult<Option<String>> {
    let turn = &failure.event["data"]["turnId"];
    let taken_in: Vec<Option<Value>> = if turn.is_null() {
        vec![Some(failure.event["meta"]["deliveryIds"].clone())]
    } else {
        sqlx::query_scalar(
            "SELECT event->'meta'->'deliveryIds' FROM conversation_events \
             WHERE conversation_id=$1 AND generation=$2 AND harness_index<$3 \
               AND event->>'type'='message.received' AND event->'data'->>'kind' IS NULL \
               AND event->'data'->'turnId'=$4",
        )
        .bind(conversation)
        .bind(failure.generation)
        .bind(failure.index)
        .bind(turn)
        .fetch_all(pool)
        .await?
    };
    let mut deliveries = BTreeSet::new();
    for ids in taken_in {
        let ids: Vec<String> = serde_json::from_value(ids.unwrap_or_default()).unwrap_or_default();
        // A message that names no delivery cannot be told apart from another person's.
        if ids.is_empty() {
            return Ok(None);
        }
        deliveries.extend(ids);
    }
    Ok(match deliveries.len() {
        1 => deliveries.pop_first(),
        _ => None,
    })
}
