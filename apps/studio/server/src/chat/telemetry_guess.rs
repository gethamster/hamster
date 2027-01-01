//! A question about sending telemetry that names no project is answered for a guessed one.
//! Studio, not the model, says how to correct the guess, and Studio repeats the question when
//! the reply only names the project: the guide is posted for that project and no work starts.
//! A message that only asks to set telemetry up in a known project is answered the same way.

use serde_json::{Value, json};
use uuid::Uuid;

use super::{Install, project_routing::ProjectCandidate, project_routing::WRONG_PROJECT};
use crate::{AppState, agent_access::Grant, error::AppResult};

/// The turn's `chat` key with the question Studio answers with the guide: the earlier one this
/// turn repeats, or this turn's own request to set telemetry up. No work starts in that turn.
pub(crate) const QUESTION: &str = "telemetryQuestion";
/// The key of the cancel that ends a question the guide takes the place of.
pub(super) const QUESTION_STOP: &str = "telemetry-guide";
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

/// Said when the guide itself does not offer the code change, so nobody loses that request.
/// The reply it asks for starts work as any other request does.
const CODE_CHANGE: &str =
    "To get the code change done, reply \"Open a thread that adds OpenTelemetry to my app\".";

/// Words that start a polite request and say nothing about it.
const POLITE: [&str; 7] = ["please", "can", "could", "you", "hey", "hi", "hamster"];
const TELEMETRY: [&str; 4] = ["telemetry", "opentelemetry", "otel", "otlp"];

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

pub(super) fn mentions_telemetry(text: &str) -> bool {
    let words = words(text);
    let has = |any: &[&str]| words.iter().any(|word| any.contains(&word.as_str()));
    has(&TELEMETRY)
        || (has(&["send", "sends", "sending"])
            && has(&["error", "errors", "logs", "traces"])
            && has(&["hamster"]))
}

/// A request that starts work is done again in the named project, as for any other request.
fn asks_for_work(text: &str) -> bool {
    let words = words(text);
    words
        .iter()
        .any(|word| word == "thread" || word == "delegate")
        || text.to_lowercase().contains("pull request")
        || words
            .iter()
            .find(|word| !POLITE.contains(&word.as_str()))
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

/// Whether `text` only asks to set telemetry up in `project`, the project of its turn. Studio
/// answers that with the guide and its button; every other message is for the model.
pub(super) async fn asks_to_set_up(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    text: &str,
) -> AppResult<bool> {
    let Some(place) = setup_place(text) else {
        return Ok(false);
    };
    let name: String = sqlx::query_scalar("SELECT name FROM projects WHERE id=$1 AND org_id=$2")
        .bind(project)
        .bind(org)
        .fetch_one(&state.pool)
        .await?;
    Ok(is_place(&place, &name))
}

/// Where a message that is nothing but a request to set telemetry up wants it: the words after
/// "for", "in" or "on", none when it names no place. One word more, such as a dashboard, another
/// tool or a second request, and the message is not this request.
fn setup_place(text: &str) -> Option<Vec<String>> {
    let words = words(text);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let mut rest = &words[..];
    while let [first, tail @ ..] = rest
        && POLITE.contains(first)
    {
        rest = tail;
    }
    if let ["how", "do" | "can", "i" | "we", tail @ ..] = rest {
        rest = tail;
    }
    let (["set", "up", what @ ..]
    | ["turn", "on", what @ ..]
    | ["setup" | "connect" | "enable", what @ ..]) = rest
    else {
        return None;
    };
    let what = match what {
        ["error" | "the", what @ ..] => what,
        what => what,
    };
    let place = match what {
        ["open", "telemetry", place @ ..] => place,
        [word, place @ ..] if TELEMETRY.contains(word) => place,
        _ => return None,
    };
    match place.strip_suffix(&["please"]).unwrap_or(place) {
        [] => Some(vec![]),
        ["for" | "in" | "on", place @ ..] if !place.is_empty() => {
            Some(place.iter().map(|word| (*word).to_owned()).collect())
        }
        _ => None,
    }
}

/// Whether the place is this project, by its name or as "this project" or "this app".
fn is_place(place: &[String], project: &str) -> bool {
    let place: Vec<&str> = place.iter().map(String::as_str).collect();
    let name = words(project);
    let name: Vec<&str> = name.iter().map(String::as_str).collect();
    if matches!(place[..], [] | ["this", "project" | "app"]) || place == name {
        return true;
    }
    let place = place.strip_prefix(&["the"]).unwrap_or(&place);
    let place = place
        .strip_prefix(&["project"])
        .or_else(|| place.strip_suffix(&["project"]))
        .unwrap_or(place);
    !name.is_empty() && place == name
}

/// Whether Studio answers the turn `event` started with the guide, whatever the model writes.
pub(super) async fn answered_by_guide(
    state: &AppState,
    org: Uuid,
    conversation: Uuid,
    event: &str,
) -> AppResult<bool> {
    Ok(turn(state, org, conversation, event)
        .await?
        .is_some_and(|chat| chat[QUESTION].is_string()))
}

/// Whether the guide took the place of the question that ended the turn `event` started
/// ([`QUESTION_STOP`]). That turn reads cancelled, but its person still gets the guide.
pub(super) async fn question_ended(
    state: &AppState,
    org: Uuid,
    conversation: Uuid,
    event: &str,
) -> AppResult<bool> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM backend_operations o \
           JOIN conversation_ask_cancellations c \
             ON c.conversation_id=o.resource_id AND c.ask_operation=o.operation_id \
         WHERE o.org_id=$1 AND o.resource_id=$2 AND o.action='agent_message' \
           AND o.request->'chat'->>'eventId'=$3 AND c.operation_id=$4)",
    )
    .bind(org)
    .bind(conversation)
    .bind(event)
    .bind(QUESTION_STOP)
    .fetch_one(&state.pool)
    .await?)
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
/// For a guess, that line names the project and says how to correct it. For a question Studio
/// answers ([`QUESTION`]), `result` becomes the project's guide and setup card, whatever the
/// model wrote or asked. `None` leaves an answer that is neither as it is.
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
    if !repeated && !matches!(result["status"].as_str(), Some("completed" | "failed")) {
        return Ok(None);
    }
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
    let new_application: Option<crate::telemetry::application::NewApplication> =
        serde_json::from_value(result["telemetrySetup"]["newApplication"].clone()).unwrap_or(None);
    let guide = crate::intelligence::workspace::setup_help::telemetry_help(
        state,
        grant.actor_id,
        &audience,
        org,
        project,
        false,
        asker,
        result["telemetrySetup"]["repository"].as_str(),
        new_application.as_ref(),
        only_asker,
    )
    .await?;
    result["status"] = json!("completed");
    result["inputRequests"] = Value::Null;
    result["result"]["text"] = json!(with_code_change(&guide));
    result["card"] = Value::Null;
    result["telemetrySetup"] =
        crate::integrations::external_agents::offered_setup(&guide).unwrap_or_default();
    Ok(Some(format!("Project: {name}")))
}

/// The guide's answer, which always says how to get the code change done. A question about
/// another application comes first: its setup offers the code change.
fn with_code_change(guide: &Value) -> String {
    let answer = guide["answer"].as_str().unwrap_or_default();
    let offered = (guide["offerThread"] == true || guide["chooseRepository"] == true)
        && crate::telemetry::full_answer_if_short(guide).is_none();
    if offered || guide["another"].is_string() {
        answer.to_owned()
    } else {
        format!("{answer}\n\n{CODE_CHANGE}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_request_to_set_telemetry_up_in_this_project_gets_the_guide() {
        let asks = |text: &str, project: &str| {
            setup_place(text).is_some_and(|place| is_place(&place, project))
        };
        for text in [
            "Set up telemetry",
            "Set up error telemetry for this project",
            "Set up error telemetry for the control project",
            "set up telemetry for control",
            "Hey Hamster, can you please set up the telemetry in project Control?",
            "How do I set up OpenTelemetry for this app?",
            "Setup OTel on control please",
            "Connect OpenTelemetry",
            "Enable telemetry in this project!",
            "Turn on Open Telemetry",
        ] {
            assert!(asks(text, "control"), "{text}");
        }
        assert!(asks("Set up telemetry for Foundry copy", "Foundry copy"));
        for text in [
            // About telemetry, or about its threads.
            "Is the telemetry thread done?",
            "What do our telemetry threads do?",
            "Who set up telemetry?",
            "Did we set up telemetry?",
            "Why does set up telemetry fail?",
            "Don't set up telemetry",
            // Something else is set up.
            "Set up a telemetry dashboard",
            "Set up telemetry alerts for Bob",
            "Set up telemetry alerts",
            "Connect telemetry to PagerDuty",
            "Enable telemetry debug logs",
            "Set up the project",
            // A second request, or a place that is not this project.
            "Set up telemetry and fix the login",
            "Set up telemetry for control. Then rename the project",
            "Fix the login. Set up telemetry",
            "Set up telemetry for Atlas",
            "Set up telemetry for control staging",
            "Set up telemetry for",
            "Connect OpenTelemetry for a new app in control",
            "Our second app in control needs telemetry too, like the first one. Please set it up",
            "Our second app needs telemetry too, please set it up",
            // Code work, or no telemetry word.
            "Open a thread that adds OpenTelemetry to my app",
            "Add telemetry for our checkout service",
            "I want alerts when our app throws errors. How do we get that?",
            "can you help me get errors and logs from our checkout service into control?",
            "",
        ] {
            assert!(!asks(text, "control"), "{text}");
        }
    }

    #[test]
    fn the_guide_always_says_how_to_get_the_code_change() {
        let guide = |answer: &str, offer: bool| json!({"summary":"S","steps":["one"],"answer":answer,"offerThread":offer});
        let full = "S\n1. one";
        assert_eq!(with_code_change(&guide(full, true)), full);
        for said in [guide(full, false), guide("Use the button below.", true)] {
            assert!(with_code_change(&said).ends_with(CODE_CHANGE), "{said}");
        }
        let mut another = guide("Do you want to add `jobs`?", false);
        another["another"] = json!("offer");
        assert_eq!(with_code_change(&another), "Do you want to add `jobs`?");
        assert!(asks_for_work(
            "Open a thread that adds OpenTelemetry to my app"
        ));
    }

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
