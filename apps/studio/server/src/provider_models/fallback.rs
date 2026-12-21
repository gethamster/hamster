//! Recovery copy when the team's model fails for a long time. An instance admin
//! gets a link to Instance Inference, Models. Anyone else is told which admins
//! to ask. Nobody's personal key is offered or used.

use super::*;
use crate::auth::CurrentUser;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::{get, post},
};
use serde::Deserialize;

pub(crate) const TRY_AGAIN: &str = "Try again";
pub(crate) const CHOOSE_ANOTHER: &str = "Choose another provider";

const LONG_LASTING: &[&str] = &[
    "team_model_out_of_credit",
    "team_model_key_invalid",
    "team_model_not_offered",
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
        .route(
            "/api/v1/conversations/{id}/model-outage",
            get(conversation_outage),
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

/// Copy for this viewer after a long-lasting team-model failure. Does not send a DM.
/// `admin_only` says only the viewer sees it; otherwise an admin gets the member copy.
pub(crate) async fn offer(
    state: &AppState,
    org: Uuid,
    viewer: Uuid,
    reason: &str,
    slack: bool,
    admin_only: bool,
) -> AppResult<Option<Offer>> {
    let Some(text) =
        crate::provider_models::outage::notice_for(state, org, viewer, reason, slack, admin_only)
            .await?
    else {
        return Ok(None);
    };
    let admin = admin_only
        && crate::auth::identity::installation_administrator(&state.pool, viewer)
            .await
            .unwrap_or(false);
    Ok(Some(Offer { text, admin }))
}

pub(crate) async fn offer_for_conversation(
    state: &AppState,
    conversation: Uuid,
    viewer: Uuid,
    reason: &str,
) -> AppResult<Option<Offer>> {
    let org: Uuid = sqlx::query_scalar("SELECT org_id FROM agent_conversations WHERE id=$1")
        .bind(conversation)
        .fetch_one(&state.pool)
        .await?;
    offer(state, org, viewer, reason, false, true).await
}

pub(crate) fn offer_json(offer: Option<Offer>) -> Value {
    match offer {
        Some(offer) => json!({
            "text": offer.text,
            "admin": offer.admin,
            "tryAgain": TRY_AGAIN,
            "chooseAnother": if offer.admin { Some(CHOOSE_ANOTHER) } else { None },
        }),
        None => json!(null),
    }
}

/// Resend the last prompt. Only the person who sent it can.
pub(crate) async fn retry(state: &AppState, conversation: Uuid, actor: Uuid) -> AppResult<Value> {
    let asker = last_asker(&state.pool, conversation).await?;
    if asker.is_some_and(|asker| asker != actor) {
        return Err(AppError::Forbidden);
    }
    let prompt = last_prompt(&state.pool, conversation).await?;
    crate::integrations::conversations::send(
        state,
        actor,
        conversation,
        &format!("fallback-retry:{}", Uuid::new_v4()),
        &prompt,
    )
    .await
}

async fn last_asker(pool: &sqlx::PgPool, conversation: Uuid) -> AppResult<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT actor_id FROM backend_operations \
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
    let org: Uuid = sqlx::query_scalar("SELECT org_id FROM agent_conversations WHERE id=$1")
        .bind(conversation)
        .fetch_one(&state.pool)
        .await?;
    let Some(offer) = offer(state, org, viewer, &reason, false, true).await? else {
        return Ok(());
    };
    result["modelFallback"] = offer_json(Some(offer.clone()));
    if let Some(text) = result["error"]["message"].as_str() {
        result["error"]["message"] = json!(format!("{text} {}", offer.text));
    } else {
        result["error"]["message"] = json!(offer.text);
    }
    Ok(())
}

#[derive(Deserialize)]
struct OfferQuery {
    reason: String,
}

async fn conversation_offer(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<OfferQuery>,
) -> AppResult<Json<Value>> {
    crate::integrations::conversations::authorized(&state, user.user_id, id, "comment").await?;
    Ok(Json(offer_json(
        offer_for_conversation(&state, id, user.user_id, &query.reason).await?,
    )))
}

async fn conversation_retry(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    crate::integrations::conversations::authorized(&state, user.user_id, id, "comment").await?;
    Ok(Json(retry(&state, id, user.user_id).await?))
}

async fn conversation_outage(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Query(query): Query<OfferQuery>,
) -> AppResult<Json<Value>> {
    crate::integrations::conversations::authorized(&state, user.user_id, id, "comment").await?;
    let org: Uuid = sqlx::query_scalar("SELECT org_id FROM agent_conversations WHERE id=$1")
        .bind(id)
        .fetch_one(&state.pool)
        .await?;
    let notice = crate::provider_models::outage::notice_for(
        &state,
        org,
        user.user_id,
        &query.reason,
        false,
        true,
    )
    .await?
    .unwrap_or_default();
    Ok(Json(json!({ "notice": notice })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lasting_classes_are_the_ones_the_question_follows() {
        assert!(long_lasting_reason("team_model_out_of_credit"));
        assert!(long_lasting_reason("team_model_key_invalid"));
        assert!(long_lasting_reason("team_model_not_offered"));
        assert!(!long_lasting_reason("team_model_busy"));
        assert!(!long_lasting_reason("installation_model_billing"));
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
}
