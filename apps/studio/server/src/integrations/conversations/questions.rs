//! Questions Chief asked that ended before anyone answered them: the session that asked ended, or
//! the work they were about moved on (a change was raised or merged on their thread, the thread
//! was closed out or stopped, or what they asked about changed or is gone; see [`end_moot`]), or
//! the answer they got can never be sent ([`end_unsent`]).
//! Such a question no longer counts as waiting for the person. It is shown once as ended, with
//! its reason and Dismiss, until the person dismisses it or replies in the conversation (which
//! carries the conversation on). It is keyed by the question, not the session, so a later
//! session that shows the same question again does not make it answerable again.

use crate::error::{AppError, AppResult};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// SQL: the native input `i` belongs to a question that ended unanswered: its session ended, or
/// [`end_moot`] or [`end`] ended it. An answer the agent never took (still `pending`), for
/// example because it refused it, does not count as one.
pub(crate) const ENDED: &str = "(EXISTS(SELECT 1 FROM intelligence_native_inputs o JOIN conversation_sessions s ON s.conversation_id=o.conversation_id AND s.harness_session_id=o.session_id WHERE o.conversation_id=i.conversation_id AND o.input_request_id=i.input_request_id AND s.state='ended' AND (o.reply_operation_id IS NULL OR o.state='pending')) OR EXISTS(SELECT 1 FROM conversation_question_endings x WHERE x.conversation_id=i.conversation_id AND x.input_request_id=i.input_request_id))";

/// Why a question ended, as stored in `conversation_question_endings.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ending {
    SessionEnded,
    ChangeRaised,
    ChangeMerged,
    ThreadDone,
    ThreadStopped,
    SourceGone,
    AskCancelled,
    AnswerNotSent,
}

impl Ending {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::SessionEnded => "session_ended",
            Self::ChangeRaised => "change_raised",
            Self::ChangeMerged => "change_merged",
            Self::ThreadDone => "thread_done",
            Self::ThreadStopped => "thread_stopped",
            Self::SourceGone => "source_gone",
            Self::AskCancelled => "ask_cancelled",
            Self::AnswerNotSent => "answer_not_sent",
        }
    }

    fn from_code(code: Option<&str>) -> Self {
        match code {
            Some("change_raised") => Self::ChangeRaised,
            Some("change_merged") => Self::ChangeMerged,
            Some("thread_done") => Self::ThreadDone,
            Some("thread_stopped") => Self::ThreadStopped,
            Some("source_gone") => Self::SourceGone,
            Some("ask_cancelled") => Self::AskCancelled,
            Some("answer_not_sent") => Self::AnswerNotSent,
            _ => Self::SessionEnded,
        }
    }

    /// What happened, in one plain sentence the person reads under the question.
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::SessionEnded => {
                "This conversation ended, so this question can no longer be answered."
            }
            Self::ChangeRaised => {
                "A change was raised on its thread since, so this question no longer needs an answer."
            }
            Self::ChangeMerged => {
                "Its thread's change was merged since, so this question no longer needs an answer."
            }
            Self::ThreadDone => {
                "Its thread was closed out as done since, so this question no longer needs an answer."
            }
            Self::ThreadStopped => {
                "Its thread was marked done or stopped since, so this question no longer needs an answer."
            }
            Self::SourceGone => {
                "What this question was about changed or was removed, so it can no longer be answered."
            }
            Self::AskCancelled => {
                "This ask was stopped before the question was answered, so it can no longer be answered."
            }
            Self::AnswerNotSent => {
                "The answer to this question could not be sent, so it can no longer be answered."
            }
        }
    }
}

/// The one step the person can take on an ended question.
pub(crate) const ENDED_STEP: &str = "Reply below to carry on, or dismiss it.";

/// SQL: the threads conversation `c` is about: its own thread, the threads it opened, and the
/// threads its first ask links to (`…#thread=<id>`), as an ask from a local session does.
const SUBJECT_THREADS: &str = "SELECT c.thread_id AS id WHERE c.thread_id IS NOT NULL
  UNION SELECT o.target_id FROM agent_conversation_outputs o WHERE o.conversation_id=c.id AND o.kind='thread'
  UNION SELECT (m[1])::uuid FROM backend_operations b, regexp_matches(b.request->>'text','thread=([0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12})','g') m
    WHERE b.resource_id=c.id AND b.org_id=c.org_id AND b.action='agent_message' AND b.actor_id=c.creator_id";

/// Ends `respondent`'s open questions in `org` whose thread moved on after they were asked: a
/// change was merged or raised on it, or it was closed out as done, or marked done or stopped.
/// Returns how many ended. Run before a list counts what waits for the person; no timer.
pub(crate) async fn end_moot(pool: &PgPool, org: Uuid, respondent: Uuid) -> AppResult<u64> {
    let sql = format!(
        "INSERT INTO conversation_question_endings(conversation_id,input_request_id,reason)
         SELECT DISTINCT ON (i.conversation_id,i.input_request_id) i.conversation_id,i.input_request_id,m.reason
         FROM intelligence_native_inputs i
         JOIN agent_conversations c ON c.id=i.conversation_id AND c.org_id=i.org_id
         CROSS JOIN LATERAL ({SUBJECT_THREADS}) t
         CROSS JOIN LATERAL (
           SELECT 'change_merged' AS reason,1 AS rank FROM source_submissions s WHERE s.thread_id=t.id AND s.state='merged' AND s.updated_at>i.created_at
           UNION ALL SELECT 'change_raised',2 FROM source_submissions s WHERE s.thread_id=t.id AND s.state<>'rejected' AND s.created_at>i.created_at
           UNION ALL SELECT 'thread_done',3 FROM thread_closeouts k WHERE k.thread_id=t.id AND k.kind='done' AND k.set_at>i.created_at
           UNION ALL SELECT 'thread_stopped',4 FROM thread_status_overrides v WHERE v.thread_id=t.id AND v.status IN ('done','stopped') AND v.set_at>i.created_at
         ) m
         WHERE i.org_id=$1 AND i.respondent_id=$2 AND i.state='pending' AND i.reply_operation_id IS NULL
           AND i.native_request->>'kind'='question' AND NOT {ENDED} AND NOT {DISMISSED}
         ORDER BY i.conversation_id,i.input_request_id,m.rank
         ON CONFLICT DO NOTHING"
    );
    Ok(sqlx::query(&sql)
        .bind(org)
        .bind(respondent)
        .execute(pool)
        .await?
        .rows_affected())
}

/// Ends one question for `ending`: it can no longer be answered. Ending it again does nothing.
pub(crate) async fn end(
    db: impl sqlx::PgExecutor<'_>,
    conversation: Uuid,
    request: &str,
    ending: Ending,
) -> AppResult<()> {
    debug_assert_ne!(
        ending,
        Ending::SessionEnded,
        "a session's end is read from its session"
    );
    sqlx::query("INSERT INTO conversation_question_endings(conversation_id,input_request_id,reason) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
        .bind(conversation)
        .bind(request)
        .bind(ending.code())
        .execute(db)
        .await?;
    Ok(())
}

/// Ends the questions the agent asked together in `event`, whose answers can never be sent:
/// they go to the agent together, and a question takes one answer. One the agent took stays.
pub(crate) async fn end_unsent(
    pool: &PgPool,
    conversation: Uuid,
    session: &str,
    event: &str,
) -> AppResult<()> {
    sqlx::query("INSERT INTO conversation_question_endings(conversation_id,input_request_id,reason) SELECT conversation_id,input_request_id,$4 FROM intelligence_native_inputs WHERE conversation_id=$1 AND session_id=$2 AND input_event_id=$3 AND state='pending' AND native_request->>'kind'='question' ON CONFLICT DO NOTHING")
        .bind(conversation)
        .bind(session)
        .bind(event)
        .bind(Ending::AnswerNotSent.code())
        .execute(pool)
        .await?;
    Ok(())
}

/// Ends the questions of `session` whose recorded answer was refused, with those asked together
/// with them. An earlier Studio left them neither open nor ended, so nobody saw that they waited.
/// A teammate's refused private answer changes nothing for the person who asked.
pub(crate) async fn end_refused(pool: &PgPool, conversation: Uuid, session: &str) -> AppResult<()> {
    // The refused batches are collected once: a cached plan would look for them again for each
    // open question of a long conversation.
    sqlx::query("WITH refused AS MATERIALIZED (
           SELECT DISTINCT r.input_event_id FROM intelligence_native_inputs r JOIN backend_operations o ON o.org_id=r.org_id AND o.actor_id=r.replied_by AND o.operation_id=r.reply_operation_id
           WHERE r.conversation_id=$1 AND r.session_id=$2 AND r.state='pending'
             AND NOT coalesce(r.native_request->'action'->'input' ? 'teammateRouteId',false)
             AND o.action='agent_input' AND o.state='rejected' AND o.updated_at<=now()-interval '30 seconds')
         INSERT INTO conversation_question_endings(conversation_id,input_request_id,reason)
         SELECT i.conversation_id,i.input_request_id,$3 FROM intelligence_native_inputs i JOIN refused USING (input_event_id)
         WHERE i.conversation_id=$1 AND i.session_id=$2 AND i.state='pending' AND i.native_request->>'kind'='question'
         ON CONFLICT DO NOTHING")
        .bind(conversation)
        .bind(session)
        .bind(Ending::AnswerNotSent.code())
        .execute(pool)
        .await?;
    Ok(())
}

/// SQL: the native input `i` belongs to a question the person dismissed or replied past.
pub(crate) const DISMISSED: &str = "EXISTS(SELECT 1 FROM conversation_question_dismissals d WHERE d.conversation_id=i.conversation_id AND d.input_request_id=i.input_request_id)";

/// SQL condition that keeps only inputs that can still be answered.
pub(crate) fn open() -> String {
    format!("NOT {ENDED} AND NOT {DISMISSED}")
}

/// The conversation's ended questions for `respondent`, not yet dismissed, oldest first:
/// `requestId`, `prompt`, `question` (its first line), `ending` (the reason's code), `reason`
/// (what happened, in plain words), `step` (what the person can do) and `endedAt`.
pub(crate) async fn ended(
    pool: &PgPool,
    conversation: Uuid,
    respondent: Uuid,
) -> AppResult<Vec<Value>> {
    let rows = sqlx::query(&format!("SELECT i.input_request_id,min(i.native_request->>'prompt') AS prompt,min(x.reason) AS reason,least(min(x.ended_at),min(s.ended_at)) AS ended_at FROM intelligence_native_inputs i LEFT JOIN conversation_sessions s ON s.conversation_id=i.conversation_id AND s.harness_session_id=i.session_id AND s.state='ended' LEFT JOIN conversation_question_endings x ON x.conversation_id=i.conversation_id AND x.input_request_id=i.input_request_id WHERE i.conversation_id=$1 AND i.respondent_id=$2 AND (s.conversation_id IS NOT NULL OR x.conversation_id IS NOT NULL) AND (i.reply_operation_id IS NULL OR i.state='pending') AND i.native_request->>'kind'='question' AND NOT {DISMISSED} GROUP BY i.input_request_id ORDER BY 4,i.input_request_id"))
        .bind(conversation)
        .bind(respondent)
        .fetch_all(pool)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let prompt = row
                .get::<Option<String>, _>("prompt")
                .unwrap_or_else(|| "Chief asked a question.".to_owned());
            let ending = Ending::from_code(row.get::<Option<String>, _>("reason").as_deref());
            json!({
                "requestId": row.get::<String, _>("input_request_id"),
                "question": super::summary::question_line(&prompt),
                "prompt": prompt,
                "ending": ending.code(),
                "reason": ending.reason(),
                "step": ENDED_STEP,
                "endedAt": row.get::<Option<chrono::DateTime<chrono::Utc>>, _>("ended_at"),
            })
        })
        .collect())
}

/// Whether one of `requests` was ended (`conversation_question_endings`) and is not dismissed,
/// whoever was asked: the turn that asked it waits for nobody.
pub(crate) async fn any_ended(
    pool: &PgPool,
    conversation: Uuid,
    requests: &[&str],
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(&format!("SELECT EXISTS(SELECT 1 FROM intelligence_native_inputs i JOIN conversation_question_endings x ON x.conversation_id=i.conversation_id AND x.input_request_id=i.input_request_id WHERE i.conversation_id=$1 AND i.input_request_id=ANY($2) AND i.native_request->>'kind'='question' AND (i.reply_operation_id IS NULL OR i.state='pending') AND NOT {DISMISSED})"))
        .bind(conversation)
        .bind(requests)
        .fetch_one(pool)
        .await?)
}

/// Whether a session of the conversation that has since ended asked the question.
pub(crate) async fn asked_by_ended_session(
    pool: &PgPool,
    conversation: Uuid,
    request: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM intelligence_native_inputs i JOIN conversation_sessions s ON s.conversation_id=i.conversation_id AND s.harness_session_id=i.session_id WHERE i.conversation_id=$1 AND i.input_request_id=$2 AND s.state='ended')")
        .bind(conversation)
        .bind(request)
        .fetch_one(pool)
        .await?)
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
