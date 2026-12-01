//! Jev routing for replies under a Slack DM teammate-message card (`kind = "message"`).
//!
//! Tier 0 (`prompts::is_seen`) marks short acknowledgements seen with zero model calls. For any
//! other reply under a teammate-message card, this module asks the configured decision model
//! (Jev by default, always through Studio -> model broker -> OpenRouter) whether the reply is:
//! - [`Route::Reply`]: a direct response intended for the teammate who sent the message, or
//! - [`Route::Chief`]: clearly addressing Chief or asking Chief to do work, research, or route
//!   the reply elsewhere.
//!
//! Any error, timeout, or unconfigured decision model falls back safely to [`Route::Reply`] so a
//! normal reply is never silently dropped and never unexpectedly triggers a full Chief turn.
//! Every judged reply (including fallbacks) is recorded once per `(install_id, last_event_id)` in
//! `chat_decisions` with `kind = 'message_reply'` and `excerpt = NULL` (never persisting private
//! DM message bodies).
use super::{
    Install, Message,
    addressee::is_unconfigured,
    ambient::{
        decide::{Answer, Answers, Question},
        provider, settings,
    },
};
use crate::{AppState, error::AppResult};
use serde_json::{Value, json};
use std::time::Instant;
use studio_core::PRODUCT_NAME;
use uuid::Uuid;

/// The question key in the decision model's request and response.
const QUESTION: &str = "route";
/// Choice id for a direct reply to the teammate.
pub(crate) const OPTION_REPLY: &str = "reply";
/// Choice id for handing the reply to Chief.
pub(crate) const OPTION_CHIEF: &str = "chief";
/// Cap on the state text sent to the decision model.
const STATE_MAX_CHARS: usize = 12_000;
/// Cap on a single message body inside the state text.
const BODY_MAX_CHARS: usize = 4_000;

/// Where a non-"seen" Slack reply under a teammate-message DM card goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Record the reply directly on the teammate's message as the replier.
    Reply,
    /// Hand off to Chief with the teammate message context.
    Chief,
}

impl Route {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Reply => OPTION_REPLY,
            Self::Chief => OPTION_CHIEF,
        }
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn format_recipients(read: &Value) -> String {
    read["to"]
        .as_array()
        .map(|to| {
            to.iter()
                .filter_map(|p| p["name"].as_str().map(str::trim).filter(|n| !n.is_empty()))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

/// Builds the state text sent to Jev: the parent teammate message (sender, recipients, body),
/// any earlier messages grouped on the same card, and the user's Slack reply.
pub fn state(target: &Value, earlier: &[Value], user_reply: &str) -> String {
    let sender = target["from"]["name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("A teammate");
    let recipients = format_recipients(target);
    let mut parts = vec![format!(
        "A person received a teammate message in {PRODUCT_NAME} and typed a reply under its Slack DM card. \
         Decide whether their reply is a direct response intended for the teammate who sent the message, \
         or an instruction or question clearly addressed to Chief (the team assistant)."
    )];
    if !earlier.is_empty() {
        let lines: Vec<String> = earlier
            .iter()
            .map(|m| {
                let from = m["from"]["name"].as_str().unwrap_or(sender);
                let body = truncate_chars(m["body"].as_str().unwrap_or_default(), BODY_MAX_CHARS);
                format!("- {from}: {body}")
            })
            .collect();
        parts.push(format!(
            "Earlier messages on the same card (oldest first):\n{}",
            lines.join("\n")
        ));
    }
    let body = truncate_chars(target["body"].as_str().unwrap_or_default(), BODY_MAX_CHARS);
    let mut parent = format!("Teammate message:\nFrom: {sender}");
    if !recipients.is_empty() {
        parent.push_str(&format!("\nTo: {recipients}"));
    }
    parent.push_str(&format!("\nBody:\n{body}"));
    parts.push(parent);
    let reply = truncate_chars(user_reply.trim(), BODY_MAX_CHARS);
    parts.push(format!("User's Slack reply:\n{reply}"));
    truncate_chars(&parts.join("\n\n"), STATE_MAX_CHARS)
}

/// The single choice question sent to the decision model.
pub fn questions() -> Vec<Question> {
    vec![Question::Choice {
        key: QUESTION.into(),
        instructions: "Should this Slack reply be sent directly as a reply to the teammate's message, or routed to Chief (the team assistant)?".into(),
        options: vec![
            (
                OPTION_REPLY.into(),
                "A direct answer, pushback, clarification, status update, or response intended for the teammate who sent the message.".into(),
            ),
            (
                OPTION_CHIEF.into(),
                "Clearly addresses Chief or asks Chief to do work, research, look something up, open a thread, or forward/route to someone else (for example: 'check where these came from', 'tell Andrew instead', 'ask Chief...', 'open a thread for this').".into(),
            ),
        ],
    }]
}

/// Extracts `P(chief)` from the decision model's answers. Returns `None` if missing or malformed.
pub fn chief_p(answers: &Answers) -> Option<f64> {
    match answers.get(QUESTION) {
        Some(Answer::Choice(probs)) => probs.get(OPTION_CHIEF).copied().filter(|p| p.is_finite()),
        _ => None,
    }
}

/// Maps the decision model's answers to [`Route`] using `threshold` for `P(chief)`.
/// Defaults to [`Route::Reply`] when below threshold or when the answer is missing/malformed.
pub fn route_from_answers(answers: &Answers, threshold: f64) -> Route {
    match chief_p(answers) {
        Some(p) if p >= threshold => Route::Chief,
        _ => Route::Reply,
    }
}

/// Classifies a non-"seen" Slack reply under an open teammate-message card into [`Route::Reply`]
/// or [`Route::Chief`]. Cached in `chat_decisions` by `(install_id, last_event_id)` so retries
/// never make a second model call. Any error or unconfigured model falls back to [`Route::Reply`].
pub(crate) async fn classify(
    state: &AppState,
    install: &Install,
    message: &Message,
    event_id: &str,
    target: &Value,
    earlier: &[Value],
) -> AppResult<Route> {
    if let Some(to_chief) = sqlx::query_scalar::<_, bool>(
        "SELECT should_engage FROM chat_decisions WHERE install_id=$1 AND last_event_id=$2 AND kind='message_reply'",
    )
    .bind(install.id)
    .bind(event_id)
    .fetch_optional(&state.pool)
    .await?
    {
        return Ok(if to_chief { Route::Chief } else { Route::Reply });
    }
    let org: Uuid = sqlx::query_scalar("SELECT org_id FROM chat_installs WHERE id=$1")
        .bind(install.id)
        .fetch_one(&state.pool)
        .await?;
    let resolved = settings::resolve(&state.pool, org, install.project_id).await;
    let prompt_state = self::state(target, earlier, &message.text);
    let qs = questions();
    let mut detail = json!({
        "message_id": target["messageId"],
        "card_messages": earlier.len() + 1,
    });
    let started = Instant::now();
    let (mut who, result) = match &resolved {
        Ok(r) => (
            (
                r.provider.kind().as_str().to_owned(),
                r.provider.model().to_owned(),
            ),
            provider::decide(
                r.provider.as_ref(),
                r.key.as_ref().map(|k| k.as_str()),
                &prompt_state,
                &qs,
                json!({
                    "organization": org,
                    "project": install.project_id,
                    "channel": message.conversation,
                    "tier": "message_reply",
                }),
            )
            .await
            .map(|d| (d, r.provider.thresholds().addressee)),
        ),
        Err(f) => (
            (
                f.provider.clone().unwrap_or_default(),
                f.model.clone().unwrap_or_default(),
            ),
            Err(f.message.clone()),
        ),
    };
    let latency = started.elapsed().as_millis().min(i64::MAX as u128) as i64;
    let mut cost = None;
    let (outcome, route, p_chief, tokens, failure) = match result {
        Ok((decision, threshold)) => {
            let p = chief_p(&decision.answers);
            let route = route_from_answers(&decision.answers, threshold);
            let mut named = Some(who);
            super::ambient::billed(&mut named, &mut detail, &decision);
            who = named.unwrap_or_default();
            cost = decision.cost_usd;
            detail["answers"] = super::ambient::decide::answers_json(&decision.answers);
            detail["chief_p"] = json!(p);
            detail["threshold"] = json!(threshold);
            detail["route"] = json!(route.as_str());
            ("decided", route, p, decision.input_tokens, None)
        }
        Err(error) => {
            let fallback = if is_unconfigured(&error) {
                "unconfigured"
            } else {
                "error"
            };
            detail["route"] = json!(Route::Reply.as_str());
            detail["fallback"] = json!(fallback);
            tracing::warn!(
                install = %install.id,
                fallback,
                %error,
                "message reply routing unavailable; falling back to direct reply"
            );
            (
                "failed",
                Route::Reply,
                None,
                None,
                Some(error.chars().take(500).collect::<String>()),
            )
        }
    };
    let to_chief = route == Route::Chief;
    sqlx::query(
        "INSERT INTO chat_decisions(id,install_id,conversation_id,thread_id,last_event_id,kind,outcome,should_engage,suggested_mode,posted,provider,model,latency_ms,input_tokens,detail,excerpt,failure,project_id,cost_usd) \
         VALUES($1,$2,$3,$4,$5,'message_reply',$6,$7,$8,false,$9,$10,$11,$12,$13,NULL,$14,$15,$16) ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .bind(install.id)
    .bind(&message.conversation)
    .bind(&message.thread)
    .bind(event_id)
    .bind(outcome)
    .bind(to_chief)
    .bind(if to_chief { "reply" } else { "stay_silent" })
    .bind(&who.0)
    .bind(&who.1)
    .bind(latency)
    .bind(tokens)
    .bind(&detail)
    .bind(&failure)
    .bind(install.project_id)
    .bind(cost)
    .execute(&state.pool)
    .await?;
    tracing::info!(
        install = %install.id,
        outcome,
        route = route.as_str(),
        ?p_chief,
        "message reply routing decision recorded"
    );
    Ok(route)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::ambient::provider::{DecisionProvider, jev};
    use std::collections::BTreeMap;

    #[test]
    fn state_includes_sender_recipients_earlier_messages_and_reply() {
        let target = json!({
            "messageId": "m2",
            "from": {"name": "Alice", "memberId": "a1"},
            "to": [{"name": "Bob", "memberId": "b1"}, {"name": "Carol", "memberId": "c1"}],
            "body": "Why did we pick those prices?",
        });
        let earlier = vec![json!({
            "messageId": "m1",
            "from": {"name": "Alice", "memberId": "a1"},
            "body": "Looking at the pricing sheet now.",
        })];
        let text = state(
            &target,
            &earlier,
            "i didn't make the decision for those prices — all i'm doing is surfacing them",
        );
        assert!(text.contains("From: Alice"), "{text}");
        assert!(text.contains("To: Bob, Carol"), "{text}");
        assert!(text.contains("Looking at the pricing sheet now."), "{text}");
        assert!(text.contains("Why did we pick those prices?"), "{text}");
        assert!(
            text.contains("i didn't make the decision for those prices"),
            "{text}"
        );
        assert!(
            !text.contains("Studio") && !text.contains("Supabuild"),
            "{text}"
        );
    }

    #[test]
    fn jev_wire_request_and_response_parse_reply_vs_chief() {
        let provider = jev::Jev {
            model: jev::MODEL.into(),
            thresholds: jev::DEFAULT_THRESHOLDS,
        };
        let qs = questions();
        let req = provider.request("state", &qs).expect("request");
        assert_eq!(req.body["model"], jev::MODEL);
        assert_eq!(req.body["questions"]["route"]["type"], "choice");
        assert!(req.body["questions"]["route"]["criteria"]["reply"].is_string());
        assert!(req.body["questions"]["route"]["criteria"]["chief"].is_string());

        let reply_body = json!({
            "model": jev::MODEL,
            "answers": {
                "route": {
                    "type": "choice",
                    "choice": "reply",
                    "probabilities": {"reply": 0.91, "chief": 0.09}
                }
            },
            "usage": {"input_tokens": 310, "cost": 0.000012}
        });
        let parsed = provider.parse(&reply_body, &qs).expect("parse reply");
        assert_eq!(chief_p(&parsed.answers), Some(0.09));
        assert_eq!(
            route_from_answers(&parsed.answers, provider.thresholds().addressee),
            Route::Reply
        );

        let chief_body = json!({
            "model": jev::MODEL,
            "answers": {
                "route": {
                    "type": "choice",
                    "choice": "chief",
                    "probabilities": {"reply": 0.14, "chief": 0.86}
                }
            },
            "usage": {"input_tokens": 325, "cost": 0.000013}
        });
        let parsed = provider.parse(&chief_body, &qs).expect("parse chief");
        assert_eq!(chief_p(&parsed.answers), Some(0.86));
        assert_eq!(
            route_from_answers(&parsed.answers, provider.thresholds().addressee),
            Route::Chief
        );
    }

    #[test]
    fn borderline_or_missing_answers_default_to_reply() {
        let mut borderline = Answers::new();
        borderline.insert(
            QUESTION.into(),
            Answer::Choice(BTreeMap::from([
                (OPTION_REPLY.into(), 0.31),
                (OPTION_CHIEF.into(), 0.69),
            ])),
        );
        assert_eq!(route_from_answers(&borderline, 0.70), Route::Reply);

        let mut exact = Answers::new();
        exact.insert(
            QUESTION.into(),
            Answer::Choice(BTreeMap::from([
                (OPTION_REPLY.into(), 0.30),
                (OPTION_CHIEF.into(), 0.70),
            ])),
        );
        assert_eq!(route_from_answers(&exact, 0.70), Route::Chief);

        assert_eq!(route_from_answers(&Answers::new(), 0.70), Route::Reply);
    }
}
