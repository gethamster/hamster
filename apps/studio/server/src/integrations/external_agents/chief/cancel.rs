//! Cancelling a running Discovery ask: `update discovery/<invocationId>/cancellation` and
//! Studio's Stop in the Chief view. Chief's turn for that one conversation is cancelled in the
//! workspace through the agent harness's own per-session cancel (Adam's
//! `/eve/v1/session/<sessionId>/cancel`, with its tasks), so the workspace and every other
//! conversation keep running. Studio records the cancel against the ask's delivery
//! (`conversation_ask_cancellations`), which is what makes the ask read `cancelled`, and ends
//! the ask's open questions. What the turn already published and the threads it started stay.
use super::*;
use crate::integrations::conversations::questions;

/// Studio's sentence for an ask withdrawn before Chief's workspace received it.
const WITHDRAWN: &str = "This ask was cancelled before Chief received it.";
/// The refusal while the ask is being handed to Chief: a cancel now could miss the turn.
const HANDING_OVER: &str = "Chief is receiving this ask right now, so it cannot be cancelled yet.";
/// How long Studio waits for the harness to accept the cancel.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(20);

/// A recorded cancel of one ask.
pub(crate) struct Cancellation {
    pub at: chrono::DateTime<chrono::Utc>,
    pub by: Uuid,
    /// `sent` (the harness was asked to stop the turn) or `withdrawn` (it never received it).
    pub stop: String,
}

/// The cancel recorded for the ask whose delivery is `ask_operation`, if any.
pub(crate) async fn recorded(
    pool: &sqlx::PgPool,
    conversation: Uuid,
    ask_operation: &str,
) -> AppResult<Option<Cancellation>> {
    let row = sqlx::query("SELECT cancelled_at,cancelled_by,stop FROM conversation_ask_cancellations WHERE conversation_id=$1 AND ask_operation=$2")
        .bind(conversation)
        .bind(ask_operation)
        .fetch_optional(pool)
        .await?;
    Ok(row.map(|row| Cancellation {
        at: row.get("cancelled_at"),
        by: row.get("cancelled_by"),
        stop: row.get("stop"),
    }))
}

/// A cancelled ask's fields, from its turn so far: what Chief had done before it stopped
/// (`progress`), what it published, and whether its turn has stopped yet.
pub(super) fn fields(
    turn: &[Value],
    origin: &str,
    cancellation: &Cancellation,
    asker: Uuid,
) -> serde_json::Map<String, Value> {
    let (mut report, _) = stopped(turn, origin);
    // The turn ended (Chief confirmed the cancel, or it settled first), or never began.
    let ended = cancellation.stop == "withdrawn"
        || turn.is_empty()
        || turn.iter().any(|e| {
            matches!(
                e["type"].as_str(),
                Some(
                    "turn.cancelled"
                        | "turn.completed"
                        | "turn.failed"
                        | "session.failed"
                        | "session.completed"
                )
            )
        })
        || turn.last().is_some_and(|e| e["type"] == "session.waiting");
    let summary = if cancellation.stop == "withdrawn" {
        WITHDRAWN.to_owned()
    } else if ended {
        format!(
            "This ask was cancelled. {}",
            report["summary"].as_str().unwrap_or_default()
        )
    } else {
        "This ask was cancelled. Chief is stopping its work now and takes no further steps."
            .to_owned()
    };
    report["summary"] = json!(summary);
    let mut fields = serde_json::Map::new();
    fields.insert("status".into(), json!("cancelled"));
    fields.insert(
        "cancellation".into(),
        json!({
            "cancelledAt": cancellation.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "byAsker": cancellation.by == asker,
            "stopped": ended,
        }),
    );
    fields.insert("progress".into(), report);
    fields.insert("published".into(), json!(published(turn)));
    fields
}

/// Cancels the latest ask of conversation `id`, which `asker` started. `by` is who cancels:
/// the asker or an admin, already checked by the caller. `key` makes the cancel apply once.
/// Returns the ask as `read discovery/<invocationId>` reports it afterwards; an ask that had
/// already finished comes back unchanged.
pub(crate) async fn cancel(
    state: &AppState,
    asker: &Grant,
    by: Uuid,
    id: Uuid,
    key: Option<&str>,
) -> AppResult<Value> {
    if let Some(key) = key {
        crate::integrations::operations::validate_operation(key)?;
        let earlier: Option<String> = sqlx::query_scalar("SELECT ask_operation FROM conversation_ask_cancellations WHERE conversation_id=$1 AND operation_id=$2")
            .bind(id)
            .bind(key)
            .fetch_optional(&state.pool)
            .await?;
        if earlier.is_some() {
            // This key's cancel already applied: report the ask as it stands.
            return invocation(state, asker, id, None).await;
        }
    }
    let current = invocation(state, asker, id, None).await?;
    if !matches!(
        current["status"].as_str(),
        Some("working" | "input_required")
    ) {
        return Ok(current);
    }
    let deliveries = liveness::deliveries(state, id).await?;
    let Some(ask) = deliveries.ask(None).cloned() else {
        return Ok(current);
    };
    let stop = match ask.state.as_str() {
        "pending" if ask.queued => withdraw(state, asker, id, &ask.operation).await?,
        "complete" => stop_turn(state, asker.actor_id, id).await?,
        _ => {
            return Err(AppError::Unavailable(format!(
                "{HANDING_OVER} Cancel again in a few seconds."
            )));
        }
    };
    // A cancel of the same ask that raced this one already recorded it: either stands.
    sqlx::query("INSERT INTO conversation_ask_cancellations(conversation_id,ask_operation,cancelled_by,operation_id,stop) VALUES($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING")
        .bind(id)
        .bind(&ask.operation)
        .bind(by)
        .bind(key)
        .bind(stop)
        .execute(&state.pool)
        .await?;
    end_questions(&state.pool, id).await?;
    tracing::info!(target: "studio::chief", conversation_id=%id, ask=%ask.operation, stop, by_asker=(by == asker.actor_id), "Discovery ask cancelled");
    invocation(state, asker, id, None).await
}

/// Withdraws an ask still queued for a starting workspace, so the dispatcher never sends it.
/// Refused while a dispatcher holds it: it may be reaching Chief right now.
async fn withdraw(
    state: &AppState,
    asker: &Grant,
    id: Uuid,
    operation: &str,
) -> AppResult<&'static str> {
    let withdrawn = sqlx::query("UPDATE backend_operations SET state='rejected',result=jsonb_build_object('error',$5::text,'reason','cancelled'),lease_until=NULL,updated_at=now() WHERE org_id=$1 AND resource_id=$2 AND actor_id=$3 AND operation_id=$4 AND action='agent_message' AND state='pending' AND (lease_until IS NULL OR lease_until<=now())")
        .bind(asker.org_id)
        .bind(id)
        .bind(asker.actor_id)
        .bind(operation)
        .bind(WITHDRAWN)
        .execute(&state.pool)
        .await?
        .rows_affected();
    if withdrawn != 1 {
        return Err(AppError::Unavailable(format!(
            "{HANDING_OVER} Cancel again in a few seconds."
        )));
    }
    Ok("withdrawn")
}

/// Asks the harness to cancel the conversation's running turn and the tasks it owns. A turn
/// that already ended makes this a no-op on the harness side.
async fn stop_turn(state: &AppState, asker: Uuid, id: Uuid) -> AppResult<&'static str> {
    let conversation =
        crate::integrations::conversations::load(state, asker, id, "comment").await?;
    let Some(session) = conversation.session.clone() else {
        // Delivered, but no session holds it: nothing runs.
        return Ok("sent");
    };
    let request = crate::integrations::clients::Clients::configured(conversation.org)?
        .conversation_request(
            reqwest::Method::POST,
            &["eve", "v1", "session", session.as_str(), "cancel"],
            &conversation,
            asker,
            state.authz.external_grant_id(),
        )?
        .timeout(CANCEL_TIMEOUT)
        .json(&json!({"tasks": true}));
    let response = request.send().await.map_err(|error| {
        tracing::warn!(conversation_id=%id, %error, "Chief cancel did not reach the harness");
        AppError::Unavailable("Chief's workspace did not receive the cancel. Cancel again.".into())
    })?;
    let status = response.status();
    // A session the harness no longer holds runs nothing either.
    if status.is_success() || status == reqwest::StatusCode::NOT_FOUND {
        return Ok("sent");
    }
    tracing::warn!(conversation_id=%id, %status, "Chief cancel refused by the harness");
    Err(AppError::Unavailable(
        "Chief's workspace did not accept the cancel. Cancel again.".into(),
    ))
}

/// Ends the conversation's open questions: the ask they belong to was cancelled.
async fn end_questions(pool: &sqlx::PgPool, id: Uuid) -> AppResult<()> {
    let open: Vec<String> = sqlx::query_scalar(&format!("SELECT DISTINCT i.input_request_id FROM intelligence_native_inputs i WHERE i.conversation_id=$1 AND i.state='pending' AND i.reply_operation_id IS NULL AND {}", questions::open()))
        .bind(id)
        .fetch_all(pool)
        .await?;
    for request in open {
        questions::end(pool, id, &request, questions::Ending::AskCancelled).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cancelled(stop: &str) -> Cancellation {
        Cancellation {
            at: chrono::Utc::now(),
            by: Uuid::nil(),
            stop: stop.into(),
        }
    }

    fn stopped(turn: &[Value], stop: &str) -> Value {
        let fields = fields(
            turn,
            "https://studio.example",
            &cancelled(stop),
            Uuid::nil(),
        );
        assert_eq!(fields["status"], "cancelled");
        fields["cancellation"]["stopped"].clone()
    }

    /// Edwin's review: a turn that completed as the cancel landed has stopped, even before its
    /// `session.waiting` arrives.
    #[test]
    fn a_turn_that_completed_reads_stopped() {
        let turn = [
            json!({"type":"message.received"}),
            json!({"type":"action.input.appended","data":{"toolName":"bash"}}),
            json!({"type":"step.completed"}),
            json!({"type":"turn.completed"}),
        ];
        assert_eq!(stopped(&turn, "sent"), true);
    }

    #[test]
    fn a_running_turn_reads_stopping_until_chief_confirms() {
        let mut turn = vec![
            json!({"type":"message.received"}),
            json!({"type":"action.input.appended","data":{"toolName":"bash"}}),
        ];
        assert_eq!(stopped(&turn, "sent"), false);
        turn.push(json!({"type":"turn.cancelled"}));
        assert_eq!(stopped(&turn, "sent"), true);
    }

    /// A queued ask withdrawn before Chief received it has no turn: it reads stopped, and its
    /// summary says it was cancelled before Chief received it.
    #[test]
    fn a_withdrawn_ask_reads_stopped_by_its_asker() {
        let fields = fields(
            &[],
            "https://studio.example",
            &cancelled("withdrawn"),
            Uuid::nil(),
        );
        assert_eq!(fields["cancellation"]["stopped"], true);
        assert_eq!(fields["cancellation"]["byAsker"], true);
        assert_eq!(fields["progress"]["summary"], WITHDRAWN);
    }
}
