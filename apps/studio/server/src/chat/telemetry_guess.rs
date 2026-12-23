//! A question about sending telemetry that names no project is answered for a guessed one.
//! Studio, not the model, says how to correct the guess, and Studio repeats the question when
//! the reply only names the project: the guide is posted for that project and no work starts.

use serde_json::{Value, json};
use uuid::Uuid;

use super::{Install, project_routing::ProjectCandidate, project_routing::WRONG_PROJECT};
use crate::{AppState, agent_access::Grant, error::AppResult};

/// The turn's `chat` key with the earlier question this turn repeats.
pub(crate) const QUESTION: &str = "telemetryQuestion";
/// The turn's `chat` key with the chat event that started it.
pub(crate) const EVENT: &str = "eventId";
/// On a turn Try again sent: the chat event that holds the member's own words.
const ASKED: &str = "askedEventId";

/// The failed turn's `chat` for its resend, which `event` starts. The project, the guess and
/// the repeated question stay, so the resend is answered and guarded as the first turn was.
pub(crate) fn resent(mut chat: Value, event: &str) -> Value {
    if let Some(first) = chat[EVENT].as_str().map(str::to_owned) {
        if chat[ASKED].is_null() {
            chat[ASKED] = json!(first);
        }
        chat[EVENT] = json!(event);
    }
    chat
}

/// Most project names listed to correct an unknown one.
const NAMES_SHOWN: usize = 10;

/// What Studio recorded about the turn one chat event started. By event, because one direct
/// message conversation can hold the turns of several Slack threads.
pub(super) async fn turn(
    state: &AppState,
    org: Uuid,
    conversation: Uuid,
    event: &str,
) -> AppResult<Option<Value>> {
    Ok(sqlx::query_scalar(
        "SELECT request->'chat' FROM backend_operations \
         WHERE org_id=$1 AND resource_id=$2 AND action='agent_message' \
           AND request->'chat'->>'eventId'=$3 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(org)
    .bind(conversation)
    .bind(event)
    .fetch_optional(&state.pool)
    .await?)
}

/// Whether the turn of the ask on `event` read the telemetry guide.
async fn read_guide(state: &AppState, conversation: Uuid, event: &str) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_asks a JOIN conversation_events e \
           ON e.conversation_id=a.invocation_id AND e.recorded_at>=a.started_at \
           AND (a.state IN ('working','waiting','posting') OR e.recorded_at<=a.updated_at) \
         WHERE a.invocation_id=$1 AND a.last_event_id=$2 AND e.event->>'type'='action.result' \
           AND e.event->'data'->'result'->'output'->>'topic'='telemetry')",
    )
    .bind(conversation)
    .bind(event)
    .fetch_one(&state.pool)
    .await?)
}

/// The telemetry question a reply that only names a project repeats: the thread's last turn,
/// started by `event`, answered it for a guessed project or repeated it itself. Anything else,
/// also a request to start work, is `None`.
pub(crate) async fn question(
    state: &AppState,
    install: &Install,
    org: Uuid,
    conversation: Uuid,
    event: &str,
) -> AppResult<Option<String>> {
    let Some(chat) = turn(state, org, conversation, event).await? else {
        return Ok(None);
    };
    if let Some(repeated) = chat[QUESTION].as_str() {
        return Ok(Some(repeated.to_owned()));
    }
    if chat["projectGuess"] != true {
        return Ok(None);
    }
    let asked = chat[ASKED].as_str().unwrap_or(event);
    let Some(text) = super::worker::ask_prompt_text(state, install, asked).await else {
        return Ok(None);
    };
    let asked = !asks_for_work(&text)
        && (mentions_telemetry(&text) || read_guide(state, conversation, event).await?);
    Ok(asked.then_some(text))
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn mentions_telemetry(text: &str) -> bool {
    let words = words(text);
    let has = |any: &[&str]| words.iter().any(|word| any.contains(&word.as_str()));
    has(&["telemetry", "opentelemetry", "otel", "otlp"])
        || (has(&["send", "sends", "sending"])
            && has(&["error", "errors", "logs", "traces"])
            && has(&["hamster"]))
}

/// A request that starts work is done again in the named project, as for any other request.
fn asks_for_work(text: &str) -> bool {
    let words = words(text);
    let polite = ["please", "can", "could", "you", "hey", "hi", "hamster"];
    words
        .iter()
        .any(|word| word == "thread" || word == "delegate")
        || text.to_lowercase().contains("pull request")
        || words
            .iter()
            .find(|word| !polite.contains(&word.as_str()))
            .is_some_and(|first| {
                [
                    "add",
                    "instrument",
                    "fix",
                    "build",
                    "implement",
                    "write",
                    "refactor",
                    "change",
                    "start",
                    "open",
                    "create",
                ]
                .contains(&first.as_str())
            })
}

/// The plain answer to "I meant NAME" when no project the person can read has that name. The
/// readable names are listed only in a direct message, where nobody else sees them. Only these
/// words count: any other reply is for the model, since a lone word may be no name at all.
pub(crate) fn unknown_name(
    text: &str,
    readable: &[ProjectCandidate],
    direct: bool,
) -> Option<String> {
    let name = meant_name(text)?;
    let mut answer = format!("I cannot find a project called {name} that you can read.");
    if direct {
        let mut names: Vec<&str> = readable.iter().map(|p| p.name.trim()).collect();
        names.sort_by_key(|name| name.to_lowercase());
        let more = names.len().saturating_sub(NAMES_SHOWN);
        names.truncate(NAMES_SHOWN);
        answer.push_str(&format!(" Reply with one of these: {}", names.join(", ")));
        if more > 0 {
            answer.push_str(&format!(" (and {more} more)"));
        }
        answer.push('.');
    } else {
        answer.push_str(" Reply with the project's exact name.");
    }
    Some(answer)
}

/// The one to three capitalized words after "I meant", when they are the whole reply.
fn meant_name(text: &str) -> Option<&str> {
    let text = text.trim().trim_end_matches(['.', '!']);
    let lead = "i meant ";
    let name = text
        .get(..lead.len())
        .filter(|start| start.eq_ignore_ascii_case(lead))
        .map(|_| text[lead.len()..].trim())?;
    let parts: Vec<&str> = name.split_whitespace().collect();
    let named = (1..=3).contains(&parts.len())
        && name.chars().count() <= 40
        && parts.iter().all(|part| {
            part.starts_with(char::is_uppercase)
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        });
    named.then_some(name)
}

/// `text` without the correction line and a "Project: NAME" line the model wrote itself:
/// Studio writes them once, at the end.
fn without_correction(text: &str, project: &str) -> String {
    let footer = format!("Project: {project}");
    let bare = |line: &str| line.trim_matches(|c: char| !c.is_alphanumeric()).to_owned();
    text.lines()
        .filter(|line| bare(line) != bare(WRONG_PROJECT) && bare(line) != bare(&footer))
        .collect::<Vec<_>>()
        .join("\n")
        .replace(WRONG_PROJECT, "")
        .trim()
        .to_owned()
}

/// Settles the completed answer to the turn `event` started and returns its last line.
/// For a guess, that line names the project and says how to correct it. For a repeated
/// question, `result` becomes the named project's guide and setup card, whatever the model
/// wrote. `None` leaves an answer that is neither as it is.
pub(crate) async fn settle(
    state: &AppState,
    install: &Install,
    grant: &Grant,
    channel: &str,
    conversation: Uuid,
    event: &str,
    result: &mut Value,
) -> AppResult<Option<String>> {
    let Some(chat) = turn(state, grant.org_id, conversation, event).await? else {
        return Ok(None);
    };
    let (org, project) = (grant.org_id, grant.project_id);
    let repeated = chat[QUESTION].is_string();
    if !repeated
        && question(state, install, org, conversation, event)
            .await?
            .is_none()
    {
        return Ok(None);
    }
    let name: String = sqlx::query_scalar("SELECT name FROM projects WHERE id=$1 AND org_id=$2")
        .bind(project)
        .bind(org)
        .fetch_one(&state.pool)
        .await?;
    if !repeated {
        if let Some(text) = result["result"]["text"].as_str() {
            result["result"]["text"] = json!(without_correction(text, &name));
        }
        return Ok(Some(format!("Project: {name}. {WRONG_PROJECT}")));
    }
    let audience = if install.provider.private_conversation(channel) {
        vec![grant.actor_id]
    } else {
        super::audience::TurnChannel::new()
            .readers_with_fallback(state, install, org, project, channel)
            .await?
            .readers
    };
    let asker = super::slack::views::telemetry_setup::asker(
        state,
        Some(conversation),
        grant.actor_id,
        org,
        project,
    )
    .await?;
    let only_asker = crate::integrations::conversations::readers::only_asker(
        &state.pool,
        grant.actor_id,
        org,
        Some(conversation),
    )
    .await?;
    let guide = crate::intelligence::workspace::setup_help::telemetry_help(
        state,
        grant.actor_id,
        &audience,
        org,
        project,
        false,
        asker,
        result["telemetrySetup"]["repository"].as_str(),
        only_asker,
    )
    .await?;
    result["result"]["text"] = guide["answer"].clone();
    result["card"] = Value::Null;
    result["telemetrySetup"] =
        crate::integrations::external_agents::offered_setup(&guide).unwrap_or_default();
    Ok(Some(format!("Project: {name}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_about_telemetry_is_not_a_request_to_start_work() {
        let asked = |text: &str| mentions_telemetry(text) && !asks_for_work(text);
        for text in [
            "What environment variables does my app need to send its errors to Hamster?",
            "Set up telemetry so we see errors",
            "how do I connect OpenTelemetry?",
        ] {
            assert!(asked(text), "{text}");
        }
        for text in [
            "Open a thread that adds OpenTelemetry to my app",
            "Please fix the telemetry parser",
            "Add OpenTelemetry to my app",
            "Can you instrument our app with OpenTelemetry?",
            "What changed this week?",
        ] {
            assert!(!asked(text), "{text}");
        }
    }

    #[test]
    fn an_unknown_name_gets_a_plain_answer_and_other_replies_do_not() {
        let project = |name: &str| ProjectCandidate {
            id: Uuid::new_v4(),
            name: name.into(),
            slug: name.to_lowercase(),
            description: None,
            repositories: vec![],
            recent_threads: vec![],
        };
        let readable = [project("System"), project("Platform")];
        assert_eq!(
            unknown_name("I meant Zephyr", &readable, true).as_deref(),
            Some(
                "I cannot find a project called Zephyr that you can read. Reply with one of these: Platform, System."
            )
        );
        let shared = unknown_name("I meant Zephyr", &readable, false).unwrap();
        assert!(!shared.contains("Platform"), "{shared}");
        for text in [
            "Thanks!",
            "ok",
            "Why?",
            "Interesting",
            "What does the project Billing need?",
            "I meant the login errors",
        ] {
            assert_eq!(unknown_name(text, &readable, true), None, "{text}");
        }
    }

    #[test]
    fn the_models_own_correction_line_is_not_shown_twice() {
        assert_eq!(
            without_correction(
                "Use the button.\n\n_Wrong project? Reply with the right one._\nProject: System",
                "System"
            ),
            "Use the button."
        );
    }
}
