//! Questions Chief asked in a session that has since ended. Such a question can no longer be
//! answered: its session will never read the answer. It is shown once as ended, with Dismiss,
//! until the person dismisses it or replies in the conversation (which carries the conversation
//! on in a new session). It is keyed by the question, not the session, so a later session that
//! shows the same question again does not make it answerable again.

use crate::error::{AppError, AppResult};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// SQL: the native input `i` belongs to a question that went unanswered in an ended session.
pub(crate) const ENDED: &str = "EXISTS(SELECT 1 FROM intelligence_native_inputs o JOIN conversation_sessions s ON s.conversation_id=o.conversation_id AND s.harness_session_id=o.session_id WHERE o.conversation_id=i.conversation_id AND o.input_request_id=i.input_request_id AND s.state='ended' AND o.reply_operation_id IS NULL)";
/// SQL: the native input `i` belongs to a question the person dismissed or replied past.
pub(crate) const DISMISSED: &str = "EXISTS(SELECT 1 FROM conversation_question_dismissals d WHERE d.conversation_id=i.conversation_id AND d.input_request_id=i.input_request_id)";

/// SQL condition that keeps only inputs that can still be answered.
pub(crate) fn open() -> String {
    format!("NOT {ENDED} AND NOT {DISMISSED}")
}

/// The conversation's ended questions for `respondent`, not yet dismissed, oldest first:
/// `requestId`, `prompt` and `endedAt`.
pub(crate) async fn ended(
    pool: &PgPool,
    conversation: Uuid,
    respondent: Uuid,
) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(&format!("SELECT i.input_request_id,min(i.native_request->>'prompt') AS prompt,min(s.ended_at) AS ended_at FROM intelligence_native_inputs i JOIN conversation_sessions s ON s.conversation_id=i.conversation_id AND s.harness_session_id=i.session_id WHERE i.conversation_id=$1 AND i.respondent_id=$2 AND s.state='ended' AND i.reply_operation_id IS NULL AND i.native_request->>'kind'='question' AND NOT {DISMISSED} GROUP BY i.input_request_id ORDER BY min(s.ended_at),i.input_request_id"))
        .bind(conversation)
        .bind(respondent)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            json!({
                "requestId": row.get::<String, _>("input_request_id"),
                "prompt": row.get::<Option<String>, _>("prompt").unwrap_or_else(|| "Chief asked a question.".to_owned()),
                "endedAt": row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("ended_at"),
            })
        })
        .collect())
}

/// Whether the question can no longer be answered: it ended, or the person dismissed it.
pub(crate) async fn closed(pool: &PgPool, conversation: Uuid, request: &str) -> AppResult<bool> {
    Ok(sqlx::query_scalar(&format!("SELECT EXISTS(SELECT 1 FROM intelligence_native_inputs i WHERE i.conversation_id=$1 AND i.input_request_id=$2 AND ({ENDED} OR {DISMISSED}))"))
        .bind(conversation)
        .bind(request)
        .fetch_one(pool)
        .await?)
}

/// Dismisses one ended question. A question that can still be answered is not dismissed.
pub(crate) async fn dismiss(
    pool: &PgPool,
    conversation: Uuid,
    request: &str,
    actor: Uuid,
) -> AppResult<Value> {
    let ended = ended(pool, conversation, actor).await?;
    let already: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM conversation_question_dismissals WHERE conversation_id=$1 AND input_request_id=$2)")
        .bind(conversation)
        .bind(request)
        .fetch_one(pool)
        .await?;
    if !already && !ended.iter().any(|q| q["requestId"] == request) {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id=$2 AND respondent_id=$3)")
            .bind(conversation)
            .bind(request)
            .bind(actor)
            .fetch_one(pool)
            .await?;
        if !exists {
            return Err(AppError::NotFound);
        }
        return Err(AppError::ConflictWithRecovery {
            message: "This question can still be answered, so it was not dismissed.".into(),
            recovery: format!(
                "Answer it: update discovery/{conversation}/requests/{request} with the answer as body."
            ),
        });
    }
    sqlx::query("INSERT INTO conversation_question_dismissals(conversation_id,input_request_id,reason,dismissed_by) VALUES($1,$2,'dismissed',$3) ON CONFLICT DO NOTHING")
        .bind(conversation)
        .bind(request)
        .bind(actor)
        .execute(pool)
        .await?;
    Ok(json!({"invocationId": conversation, "requestId": request, "dismissed": true}))
}

/// A reply in the conversation answers its ended questions: they leave the person's list.
pub(crate) async fn clear_on_reply(
    pool: &PgPool,
    conversation: Uuid,
    actor: Uuid,
) -> AppResult<()> {
    for question in ended(pool, conversation, actor).await? {
        sqlx::query("INSERT INTO conversation_question_dismissals(conversation_id,input_request_id,reason,dismissed_by) VALUES($1,$2,'replied',$3) ON CONFLICT DO NOTHING")
            .bind(conversation)
            .bind(question["requestId"].as_str())
            .bind(actor)
            .execute(pool)
            .await?;
    }
    Ok(())
}
