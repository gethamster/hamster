//! A rate-limited turn's way out: the display name of the model the provider limited, as
//! Settings shows it, and the link to the model choice where the person can pick another.
//!
//! The sentence (`ModelRefusal::ModelProviderRateLimited`) names the model by its id, the only
//! name the agent's events carry. Each surface asks here for the name and the link: the web
//! app through `GET /api/v1/models/rate-limit-hint`, a Discovery ask's error and its Slack
//! reply on the server. An administrator's link opens the instance's choice; anyone else's
//! opens their own. This failure comes only from the hosted broker, where a member's own
//! choice serves their Chief, their asks and their thread deliveries
//! ([`super::selection::selected`]), so the personal link always reaches the model in use.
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

/// A rate-limited failure's link for `actor`, absolute on `origin`, as the failure's `settings`
/// field carries it (`{"label","url"}`); `None` for any other failure.
pub(crate) async fn settings_link(
    state: &AppState,
    actor: Uuid,
    origin: &str,
    failure: &TurnFailure,
) -> Option<Value> {
    if !links_to_settings(failure) {
        return None;
    }
    // A failed check reads as a member: their own choice always serves them.
    let admin = studio_identity::auth::identity::installation_administrator(&state.pool, actor)
        .await
        .unwrap_or(false);
    Some(link_on(origin, admin))
}

/// Whether the failure's sentence offers the model choice: a provider rate limit does; a full
/// team share does not, because another model shares the same limit.
fn links_to_settings(failure: &TurnFailure) -> bool {
    failure.code == ModelRefusal::ModelProviderRateLimited.code()
        && failure.reason.contains(LINK_TEXT)
}

/// The link to the model choice, absolute on `origin`.
pub(crate) fn link_on(origin: &str, admin: bool) -> Value {
    json!({
        "label": LINK_TEXT,
        "url": format!("{}/{}", origin.trim_end_matches('/'), settings_path(admin)),
    })
}

#[derive(Deserialize)]
pub(super) struct Hint {
    model: Option<String>,
}

/// `GET /api/v1/models/rate-limit-hint?model=<reference>`: the display name of the model a
/// rate-limited turn named (`null` when no catalog names it) and the Settings page the
/// person's link opens.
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
    Ok(settings::response(json!({
        "name": name,
        "settings": settings_path(admin),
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
    fn only_a_provider_rate_limit_links_to_the_model_choice() {
        assert!(links_to_settings(&failed("model_provider_rate_limited")));
        assert!(!links_to_settings(&failed("team_model_calls_full")));
        assert!(!links_to_settings(&failed("installation_credit_held")));
        assert_eq!(
            link_on("https://studio.example/", false),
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
