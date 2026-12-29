//! Recovery copy when a model fails for a long time. For the team's model, an instance admin
//! gets a link to Instance Inference, Models, and anyone else is told which admins to ask.
//! For a person's own provider or model, that person gets a link to their own Inference.

use super::*;
use crate::auth::CurrentUser;
use axum::{
    Json, Router,
    extract::{Path, State},
    routing::{get, post},
};

pub(crate) const TRY_AGAIN: &str = "Try again";
/// How the operation of a resent message begins.
pub(crate) const RETRY: &str = "fallback-retry:";
pub(crate) const CHOOSE_ANOTHER: &str = "Choose another provider";

const LONG_LASTING: &[&str] = &[
    "team_model_out_of_credit",
    "team_model_key_invalid",
    "team_model_not_offered",
    "personal_model_out_of_credit",
    "personal_model_key_invalid",
    "personal_model_not_offered",
];

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/conversations/{id}/model-fallback",
            get(conversation_offer),
        )
        .route(
            "/api/v1/conversations/{id}/model-fallback/retry",
            post(conversation_retry),
        )
}

pub(crate) fn long_lasting_reason(reason: &str) -> bool {
    LONG_LASTING.contains(&reason)
}

/// Slack shows a Markdown link as `<url|label>`.
pub(crate) fn slack_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('[') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(mid) = after.find("](") else {
            out.push('[');
            rest = after;
            continue;
        };
        let label = &after[..mid];
        let after_url = &after[mid + 2..];
        let Some(end) = after_url.find(')') else {
            out.push('[');
            rest = after;
            continue;
        };
        let url = &after_url[..end];
        out.push_str(&format!("<{url}|{label}>"));
        rest = &after_url[end + 1..];
    }
    out.push_str(rest);
    out
}

#[derive(Clone, Debug)]
pub(crate) struct Offer {
    pub text: String,
    pub admin: bool,
}

/// Copy for this viewer after a long-lasting model failure. Does not send a DM.
/// `admin_only` says only the viewer sees it; otherwise an admin gets the member copy.
pub(crate) async fn offer(
    state: &AppState,
    conversation: Uuid,
    viewer: Uuid,
    reason: &str,
    slack: bool,
    admin_only: bool,
) -> AppResult<Option<Offer>> {
    let notice = crate::provider_models::outage::notice_for(
        state,
        conversation,
        viewer,
        reason,
        slack,
        admin_only,
    )
    .await?;
    Ok(notice.map(|(text, admin)| Offer { text, admin }))
}

/// `try_again` says the conversation takes a resend here.
fn offer_json(offer: Option<Offer>, try_again: bool) -> Value {
    match offer {
        Some(offer) => json!({
            "text": offer.text,
            "admin": offer.admin,
            "tryAgain": try_again.then_some(TRY_AGAIN),
        }),
        None => json!(null),
    }
}

/// Resend the last prompt. Only the person who sent it can. A Slack thread the conversation
/// began in posts the answer, or the new failure, as it does for a message typed in Hamster.
/// Returns the resend's operation, and its receipt carrying the resent `text` as the page shows
/// it while it waits.
pub(crate) async fn retry(
    state: &AppState,
    conversation: Uuid,
    actor: Uuid,
) -> AppResult<(String, Value)> {
    let (asker, chat) = last_ask(&state.pool, conversation).await?.unzip();
    if asker.is_some_and(|asker| asker != actor) {
        return Err(AppError::Forbidden);
    }
    let prompt = last_prompt(&state.pool, conversation).await?;
    let shown = crate::integrations::conversations::own_words::load(&state.pool, conversation)
        .await?
        .message(&prompt);
    let operation = format!("{RETRY}{}", Uuid::new_v4());
    let chat = chat
        .flatten()
        .filter(Value::is_object)
        .map(|chat| crate::chat::telemetry_guess::resent(chat, &format!("hamster:{operation}")));
    let mut receipt = crate::integrations::conversations::resend(
        state,
        actor,
        conversation,
        &operation,
        &prompt,
        chat.as_ref(),
    )
    .await?;
    // The message is already sent: failing to follow its answer is not a failed retry.
    if let Err(error) =
        crate::chat::worker::follow_hamster_turn(state, conversation, &operation).await
    {
        tracing::warn!(%error, %conversation, %operation, "the answer to a retry will not post in its Slack thread");
    }
    if let Some(receipt) = receipt.as_object_mut() {
        receipt.insert("text".into(), json!(shown));
    }
    Ok((operation, receipt))
}

/// Who sent the last message, and what Studio recorded about it when a chat app did.
async fn last_ask(
    pool: &sqlx::PgPool,
    conversation: Uuid,
) -> AppResult<Option<(Uuid, Option<Value>)>> {
    sqlx::query_as(
        "SELECT actor_id,request->'chat' FROM backend_operations \
         WHERE resource_id=$1 AND action='agent_message' \
           AND request->>'sourceKind' IN ('human','external_agent') \
         ORDER BY updated_at DESC, operation_id DESC LIMIT 1",
    )
    .bind(conversation)
    .fetch_optional(pool)
    .await
    .map_err(Into::into)
}

async fn last_prompt(pool: &sqlx::PgPool, conversation: Uuid) -> AppResult<String> {
    let text: Option<String> = sqlx::query_scalar(
        "SELECT event->'data'->>'message' FROM conversation_events \
         WHERE conversation_id=$1 AND event->>'type'='message.received' \
         ORDER BY generation DESC, harness_index DESC LIMIT 1",
    )
    .bind(conversation)
    .fetch_optional(pool)
    .await?;
    Ok(text
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "Continue.".into()))
}

/// The code of the failure the conversation's latest turn ended on, as stored; `None` once
/// another turn started or completed after it.
async fn latest_failure(pool: &sqlx::PgPool, conversation: Uuid) -> AppResult<Option<String>> {
    let mut events: Vec<Value> = sqlx::query_scalar(
        "SELECT event FROM conversation_events \
         WHERE conversation_id=$1 AND event->>'type' IN \
           ('turn.started','turn.completed','turn.failed','session.failed') \
         ORDER BY generation DESC, harness_index DESC LIMIT 4",
    )
    .bind(conversation)
    .fetch_all(pool)
    .await?;
    if let Some(end) = events.iter().position(|event| {
        matches!(
            event["type"].as_str(),
            Some("turn.started" | "turn.completed")
        )
    }) {
        events.truncate(end);
    }
    events.reverse();
    Ok(studio_core::turn_failure::TurnFailure::latest(&events).map(|failure| failure.code))
}

/// After a failed Discovery ask, attach this viewer's recovery copy. Only reads: the admin
/// DM is sent where the failure is stored, never from a read of the ask.
pub(crate) async fn attach_to_failed_ask(
    state: &AppState,
    conversation: Uuid,
    viewer: Uuid,
    result: &mut Value,
) -> AppResult<()> {
    if result["status"] != "failed" {
        return Ok(());
    }
    let reason = result["error"]["failure"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let Some(offer) = offer(state, conversation, viewer, &reason, false, true).await? else {
        return Ok(());
    };
    result["modelFallback"] = offer_json(Some(offer.clone()), true);
    if let Some(text) = result["error"]["message"].as_str() {
        result["error"]["message"] = json!(format!("{text} {}", offer.text));
    } else {
        result["error"]["message"] = json!(offer.text);
    }
    Ok(())
}

async fn conversation_offer(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    use crate::integrations::conversations::{authorized, load_without_activity, transcripts};
    authorized(&state, user.user_id, id, "comment").await?;
    // The page hears of a failure seconds before the timer stores it, so store it now. That
    // also queues the admins' DM, so this answer can already name them. The copy needs the
    // conversation's own route: another agent's 404 would end a healthy session.
    let copied = async {
        let conversation = load_without_activity(&state, user.user_id, id, "comment").await?;
        transcripts::sync(&state, &conversation, user.user_id).await
    };
    if let Err(error) = copied.await {
        tracing::info!(%error, conversation = %id, "latest events not copied; answering from the stored ones");
    }
    let Some(reason) = latest_failure(&state.pool, id).await? else {
        return Ok(Json(Value::Null));
    };
    let offer = offer(&state, id, user.user_id, &reason, false, true).await?;
    // Team work continues through its own thread, so it takes no resend here.
    let team_work: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM team_work WHERE conversation_id=$1)")
            .bind(id)
            .fetch_one(&state.pool)
            .await?;
    Ok(Json(offer_json(offer, !team_work)))
}

async fn conversation_retry(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    crate::integrations::conversations::authorized(&state, user.user_id, id, "comment").await?;
    let (_, receipt) = retry(&state, id, user.user_id).await?;
    Ok(Json(receipt))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lasting_classes_are_the_ones_the_question_follows() {
        assert!(long_lasting_reason("team_model_out_of_credit"));
        assert!(long_lasting_reason("team_model_key_invalid"));
        assert!(long_lasting_reason("team_model_not_offered"));
        assert!(long_lasting_reason("personal_model_key_invalid"));
        assert!(!long_lasting_reason("team_model_busy"));
        assert!(!long_lasting_reason("installation_model_billing"));
        assert!(!long_lasting_reason("installation_billing_ended"));
    }

    #[test]
    fn slack_keeps_the_models_link_and_names_no_personal_key() {
        let text = "[Choose another provider](https://studio.example/#settings/instance-inference?tab=models)";
        let slack = slack_text(text);
        assert_eq!(
            slack,
            "<https://studio.example/#settings/instance-inference?tab=models|Choose another provider>"
        );
        assert!(!slack.contains("Use my"));
        assert!(!slack.contains("personal-inference"));
        assert!(!slack.contains("]("));
    }

    /// The reason comes from the latest stored failure, and a later turn clears it.
    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_the_latest_stored_failure_names_the_reason() -> anyhow::Result<()> {
        let scratch = studio_db::test_util::TestSchema::create("latest_failure", 2).await?;
        let pool = scratch.pool();
        let result = async {
            let id = Uuid::new_v4();
            let mut conn = pool.acquire().await?;
            sqlx::query("SET session_replication_role = replica").execute(&mut *conn).await?;
            let failed = json!({"type":"turn.failed","data":{"code":"MODEL_CALL_FAILED","message":"The model did not answer.",
                "details":{"personFacingReason":"team_model_key_invalid","retryable":false}}});
            for (index, event, expected) in [
                (0, json!({"type":"turn.started","data":{}}), None),
                (1, failed, Some("team_model_key_invalid")),
                (2, json!({"type":"session.waiting","data":{}}), Some("team_model_key_invalid")),
                (3, json!({"type":"turn.started","data":{}}), None),
            ] {
                sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,1,$2,$3)")
                    .bind(id).bind(index).bind(event).execute(&mut *conn).await?;
                assert_eq!(latest_failure(&pool, id).await?.as_deref(), expected, "after event {index}");
            }
            sqlx::query("RESET session_replication_role").execute(&mut *conn).await?;
            anyhow::Ok(())
        }
        .await;
        scratch.drop().await?;
        result
    }
}
