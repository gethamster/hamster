//! A failed turn's way out when another model helps: the link to the model choice where the
//! person can pick one, and for a rate limit also the display name of the model the provider
//! limited, as Settings shows it.
//!
//! The sentence (`ModelRefusal::ModelProviderRateLimited`) names the model by its id, the only
//! name the agent's events carry. Each surface asks here for the name and the link: the web
//! app through `GET /api/v1/models/rate-limit-hint`, a Discovery ask's error and its Slack
//! reply on the server. An administrator's link opens the instance's choice; anyone else's
//! opens their own. A rate limit comes only from the hosted broker, where a member's own
//! choice serves their Chief, their asks and their thread deliveries
//! ([`super::selection::selected`]), so the personal link always reaches the model in use. A
//! conversation that does not fit can come from any connection: where a member's own choice
//! does not serve it, the sentence asks an administrator and has no link.
use super::*;
use axum::extract::{Query, State};
use serde::Deserialize;
use studio_core::turn_failure::TurnFailure;

/// The words of the sentence that link to the model choice.
pub(crate) const LINK_TEXT: &str = "choose another model in Settings";

/// The Settings page with the model choice the person can change: the instance's for an
/// installation administrator, their own for anyone else.
pub(crate) fn settings_path(admin: bool) -> &'static str {
    if admin {
        "#settings/instance-inference?tab=models"
    } else {
        "#settings/personal-inference?tab=models"
    }
}

/// The display name of a model reference (`bedrock/us.anthropic.claude-sonnet-4-6`), as
/// Settings shows it; `None` when no catalog names it.
async fn display_name(reference: &str) -> Option<String> {
    let (provider, model) = reference.split_once('/')?;
    catalog::advertised_name(provider, model).await
}

/// Names a rate-limited failure's model by its display name, where a catalog knows it.
pub(crate) async fn name_model(failure: &mut TurnFailure) {
    let Some(reference) = failure.model.clone() else {
        return;
    };
    if let Some(name) = display_name(&reference).await {
        failure.name_model(&name);
    }
}

/// The link of `actor`'s failure in `conversation`, absolute on `origin`, as the failure's
/// `settings` field carries it (`{"label","url"}`); `None` for a failure another model does not
/// help, and for one only an administrator can help, which then says so.
pub(crate) async fn settings_link(
    state: &AppState,
    actor: Uuid,
    origin: &str,
    conversation: Uuid,
    failure: &mut TurnFailure,
) -> Option<Value> {
    let label = link_text(failure)?;
    // A failed check reads as a member: their own choice always serves them.
    let admin = studio_identity::auth::identity::installation_administrator(&state.pool, actor)
        .await
        .unwrap_or(false);
    if failure.settings_words().is_some()
        && asks_administrator(state, actor, admin, conversation).await
    {
        failure.ask_administrator();
        return None;
    }
    Some(link_on(origin, admin, label))
}

/// Whether only an administrator can change the model `actor` uses in `conversation`. A failed
/// check says yes: an administrator can always help.
async fn asks_administrator(
    state: &AppState,
    actor: Uuid,
    admin: bool,
    conversation: Uuid,
) -> bool {
    !admin
        && !selection::own_choice_serves(&state.pool, conversation, actor)
            .await
            .unwrap_or(false)
}

/// The words of the failure's sentence that offer the model choice: a provider rate limit's,
/// and those of a conversation that does not fit. A full team share offers none, because
/// another model shares the same limit.
pub(crate) fn link_text(failure: &TurnFailure) -> Option<&'static str> {
    if failure.code == ModelRefusal::ModelProviderRateLimited.code() {
        return failure.reason.contains(LINK_TEXT).then_some(LINK_TEXT);
    }
    failure.settings_words()
}

/// The link to the model choice, absolute on `origin`.
pub(crate) fn link_on(origin: &str, admin: bool, label: &str) -> Value {
    json!({
        "label": label,
        "url": format!("{}/{}", origin.trim_end_matches('/'), settings_path(admin)),
    })
}

#[derive(Deserialize)]
pub(super) struct Hint {
    model: Option<String>,
    conversation: Option<Uuid>,
}

/// `GET /api/v1/models/rate-limit-hint?model=<reference>&conversation=<id>`: the display name of
/// the model a rate-limited turn named (`null` when no catalog names it), the Settings page the
/// person's link opens, and whether only an administrator can change the conversation's model.
pub(super) async fn hint(
    State(state): State<AppState>,
    user: CurrentUser,
    Query(input): Query<Hint>,
) -> AppResult<axum::response::Response> {
    let reference = input.model.filter(|reference| {
        reference.len() <= 160
            && reference
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._:/@-".contains(c))
    });
    let name = match reference {
        Some(reference) => display_name(&reference).await,
        None => None,
    };
    let admin = instance_admin(&state, &user).await.unwrap_or(false);
    let ask = match input.conversation {
        Some(conversation) => asks_administrator(&state, user.user_id, admin, conversation).await,
        None => false,
    };
    Ok(settings::response(json!({
        "name": name,
        "settings": settings_path(admin),
        "askAdministrator": ask,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(reason: &str) -> TurnFailure {
        TurnFailure::latest(&[
            json!({"type":"step.started","data":{"turnId":"t","modelId":"bedrock/us.anthropic.claude-sonnet-4-6"}}),
            json!({"type":"turn.failed","data":{"turnId":"t","code":"MODEL_CALL_FAILED",
                "details":{"personFacingReason":reason}}}),
        ])
        .unwrap()
    }

    #[test]
    fn a_failure_another_model_helps_links_to_the_model_choice() {
        assert_eq!(
            link_text(&failed("model_provider_rate_limited")),
            Some(LINK_TEXT)
        );
        assert_eq!(link_text(&failed("team_model_calls_full")), None);
        assert_eq!(link_text(&failed("installation_credit_held")), None);
        for (code, words) in [
            (
                "conversation_too_long",
                Some("choose a model with a larger context in Settings"),
            ),
            (
                "model_context_too_small",
                Some("Choose a model with a larger context in Settings"),
            ),
            ("model_reply_empty", None),
        ] {
            let failure = TurnFailure::from_event(&json!({"type":"turn.failed","data":{
                "failure":{"code":code,"retryable":false}}}))
            .unwrap();
            assert_eq!(link_text(&failure), words, "{code}");
        }
        assert_eq!(
            link_on("https://studio.example/", false, LINK_TEXT),
            json!({"label":"choose another model in Settings",
                "url":"https://studio.example/#settings/personal-inference?tab=models"})
        );
    }

    #[test]
    fn an_administrator_opens_the_instance_choice_and_a_member_their_own() {
        assert_eq!(
            settings_path(true),
            "#settings/instance-inference?tab=models"
        );
        assert_eq!(
            settings_path(false),
            "#settings/personal-inference?tab=models"
        );
    }
}
