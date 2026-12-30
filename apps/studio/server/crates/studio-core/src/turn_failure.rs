//! A failed agent turn, as every reader shows it: one typed failure with a code, a plain
//! reason, the one next step, whether sending the message again can help, and an error id.
//!
//! The agent harness records a typed failure (ADR 0014's envelope) on `turn.failed`. Studio
//! reads it here, once, for every reader: a Discovery ask over MCP, Slack, the thread status
//! line and the operator log. Studio and the web app share the sentences in
//! `apps/studio/web/src/turn-failures.json`.
//!
//! The agent writes the event, and its free `message` may be a provider's upstream text, so it
//! is never shown. What is shown comes from Studio's own sentences, or from the envelope's
//! `reason` and `next`, which the harness takes from a closed set of fixed sentences.

use serde_json::{Value, json};

use crate::error::ModelRefusal;

#[derive(serde::Deserialize)]
struct Sentences {
    reason: String,
    next: String,
    /// The part of `next` that a person takes in Settings.
    settings: Option<SettingsStep>,
}

/// A step in Settings: the words that link to the page, and what a person who cannot change
/// it there reads in their place.
#[derive(serde::Deserialize)]
struct SettingsStep {
    link: String,
    ask: String,
}

#[derive(serde::Deserialize)]
struct Unknown {
    code: String,
    #[serde(flatten)]
    sentences: Sentences,
}

/// The sentences for a key the model server refused, by who can replace it.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefusedKeySentences {
    named: String,
    unnamed: String,
    replace: String,
    ask: String,
    own: String,
    member: String,
    member_next: String,
}

#[derive(serde::Deserialize)]
struct ReaderSentences {
    failures: std::collections::HashMap<String, Sentences>,
    #[serde(rename = "refusedKey")]
    refused_key: RefusedKeySentences,
    /// The words that fit a conversation with Chief, each with those for a failed thread.
    thread: Vec<(String, String)>,
    unknown: Unknown,
}

static READER: std::sync::LazyLock<ReaderSentences> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../web/src/turn-failures.json"))
        .expect("valid turn-failures.json")
});

/// The longest envelope sentence Studio passes on as written.
const MAX_SENTENCE: usize = 300;

/// A failed turn as its readers show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnFailure {
    /// Stable and machine-readable: the envelope's code, a refusal's code, or the harness
    /// code in lower case.
    pub code: String,
    /// What happened, in one plain sentence.
    pub reason: String,
    /// The one step the reader can take. Empty when `reason` already names it (a refusal).
    pub next: String,
    /// Whether the same message can succeed later without anyone changing anything.
    pub retryable: bool,
    /// Whether the failed action happened (`none`, `unknown`, `done`), when the agent said.
    pub effect: Option<String>,
    /// The harness's error id for the failure (else the event's id), shown to readers and
    /// logged by Studio and the agent, so an operator can find both log lines.
    pub error_id: Option<String>,
    /// The model the sentence names, as the turn's `step.started` recorded it with its
    /// router (`bedrock/us.anthropic.claude-sonnet-4-6`), so a reader that knows the
    /// model's display name can put it in place of the id ([`TurnFailure::name_model`]).
    pub model: Option<String>,
    /// Set when the model server refused the key of the call. The sentence stays the one for
    /// the code until a reader that can look up the connection names it
    /// ([`TurnFailure::name_refused_key`]).
    pub refused_key: Option<RefusedKey>,
}

/// A key a model server refused, as far as the agent's events tell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedKey {
    /// The router of the model the turn asked (`openai`), which is the place of its key in the
    /// sandbox.
    pub provider: String,
    /// When the turn failed, as the event says it.
    pub at: Option<String>,
}

/// The connection whose key was refused, by its name and by who can replace the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyConnection {
    /// The team's, and the reader can replace its key.
    Managed(String),
    /// The team's, and only an admin can replace its key.
    Shared(String),
    /// The reader's own.
    Own(String),
    /// Another member's own. Its name is theirs, so it is not shown.
    Member,
}

impl KeyConnection {
    /// What happened to the key, and where the reader or an admin can replace it.
    pub fn sentences(&self) -> (String, String) {
        let words = &READER.refused_key;
        let (name, next) = match self {
            Self::Managed(name) => (name, &words.replace),
            Self::Shared(name) => (name, &words.ask),
            Self::Own(name) => (name, &words.own),
            Self::Member => return (words.member.clone(), words.member_next.clone()),
        };
        let name = name.trim();
        let reason = if shows_plainly(name, 120, "<>`*[]|") {
            words.named.replacen("{name}", name, 1)
        } else {
            words.unnamed.clone()
        };
        (reason, next.clone())
    }
}

impl TurnFailure {
    /// The failure a list of events ends on: the last `turn.failed`, or the last
    /// `session.failed` when the turn recorded none. A `session.failed` that follows a
    /// `turn.failed` carries no envelope, so the turn's event is the one that says why.
    pub fn latest(events: &[Value]) -> Option<Self> {
        if let Some(event) = events.iter().rev().find(|event| {
            matches!(
                event["type"].as_str(),
                Some("turn.failed" | "session.failed")
            )
        }) && let Some(failure) = Self::from_event(event)
            && failure.code == "session_effect_outcome_unknown"
        {
            return Some(failure);
        }
        let failed = |kind: &str| events.iter().rposition(|e| e["type"] == kind);
        let at = failed("turn.failed").or_else(|| failed("session.failed"))?;
        let mut failure = Self::from_event(&events[at])?;
        if failure.code == ModelRefusal::ModelProviderRateLimited.code()
            && let Some(reference) = turn_model(&events[..at], &events[at]["data"]["turnId"])
        {
            failure.reason = failure
                .reason
                .replacen(SELECTED_MODEL, model_id(&reference), 1);
            failure.model = Some(reference);
        }
        let data = &events[at]["data"];
        if matches!(
            failure.code.as_str(),
            "model_configuration_invalid" | "model_call_rejected"
        ) && crate::failed_event::key_refused(data)
        {
            failure.refused_key = turn_model(&events[..at], &data["turnId"])
                .as_deref()
                .and_then(|reference| reference.split_once('/'))
                .map(|(provider, _)| RefusedKey {
                    provider: provider.to_owned(),
                    at: events[at]["meta"]["at"].as_str().map(str::to_owned),
                });
        }
        Some(failure)
    }

    /// The provider and model id of the model the sentence names, for a reader that looks up
    /// its display name: `("bedrock", "us.anthropic.claude-sonnet-4-6")`.
    pub fn model_reference(&self) -> Option<(&str, &str)> {
        let reference = self.model.as_deref()?;
        Some(reference.split_once('/').unwrap_or(("", reference)))
    }

    /// Names the model by `name`, the display name Settings shows for it, in place of its id.
    /// The provider's part of a name (`Anthropic: Claude Sonnet 4.6`) is dropped, and a name
    /// that is not one short plain line leaves the id.
    pub fn name_model(&mut self, name: &str) {
        let Some(reference) = self.model.as_deref() else {
            return;
        };
        let name = name.split_once(": ").map_or(name, |(_, name)| name).trim();
        if !shows_plainly(name, 80, "<>`*_[]") {
            return;
        }
        self.reason = self.reason.replacen(model_id(reference), name, 1);
    }

    /// Says that the key of `connection` was refused and where to replace it, in place of the
    /// sentence for the code. Sending the message again helps only after that.
    pub fn name_refused_key(&mut self, connection: &KeyConnection) {
        (self.reason, self.next) = connection.sentences();
        self.retryable = false;
    }

    /// The failure one `turn.failed` or `session.failed` event records; `None` for any other
    /// event.
    pub fn from_event(event: &Value) -> Option<Self> {
        if !matches!(
            event["type"].as_str(),
            Some("turn.failed" | "session.failed")
        ) {
            return None;
        }
        let mut failure = Self::from_data(&event["data"]);
        failure.error_id = error_id(event);
        Some(failure)
    }

    /// The failure the `data` of a failed event records, without its error id.
    pub(crate) fn from_data(data: &Value) -> Self {
        refusal(data)
            .or_else(|| envelope(&data["failure"]))
            .unwrap_or_else(|| uncoded(data))
    }

    /// Names the step that works on a failed thread. Such a thread takes no message, so a next
    /// step that sends one, or starts a conversation, becomes what a person asks Chief for.
    pub fn on_thread(&mut self) {
        for (conversation, thread) in &READER.thread {
            self.reason = self.reason.replacen(conversation, thread, 1);
            self.next = self.next.replacen(conversation, thread, 1);
        }
    }

    /// What happened and what to do, as one or two short sentences.
    pub fn sentence(&self) -> String {
        if self.next.is_empty() {
            self.reason.clone()
        } else {
            format!("{} {}", self.reason, self.next)
        }
    }

    /// The sentence with the error id, for a person who may pass it on to an operator.
    pub fn sentence_with_id(&self) -> String {
        match &self.error_id {
            Some(id) => format!("{} (Error {id})", self.sentence()),
            None => self.sentence(),
        }
    }

    /// The words of `next` that link to the model choice in Settings, when it names that step.
    pub fn settings_words(&self) -> Option<&'static str> {
        self.settings_step().map(|step| step.link.as_str())
    }

    /// Names an administrator in place of the Settings step, for a reader whose own choice does
    /// not reach the model that failed.
    pub fn ask_administrator(&mut self) {
        if let Some(step) = self.settings_step() {
            self.next = self.next.replacen(&step.link, &step.ask, 1);
        }
    }

    fn settings_step(&self) -> Option<&'static SettingsStep> {
        READER
            .failures
            .get(&self.code)?
            .settings
            .as_ref()
            .filter(|step| self.next.contains(&step.link))
    }

    /// The machine fields every client reads.
    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "reason": self.reason,
            "next": self.next,
            "retryable": self.retryable,
            "errorId": self.error_id,
        })
    }

    /// Studio's sentences for `code`, if it has its own.
    pub fn known(code: &str) -> Option<(&'static str, &'static str)> {
        READER
            .failures
            .get(code)
            .map(|s| (s.reason.as_str(), s.next.as_str()))
    }
}

/// How a rate-limit sentence names the model when its reader has only the failed event.
const SELECTED_MODEL: &str = "the selected model";

/// Whether `name` is one short plain line that reads the same in every surface.
fn shows_plainly(name: &str, longest: usize, markup: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= longest
        && !name.chars().any(|c| c.is_control() || markup.contains(c))
}

/// The model the failed turn last asked, as its `step.started` recorded it with its outer
/// router (`openrouter/particle-ai/particle-1`). `None` when the turn recorded none or the
/// value is not a plain model id: the agent writes the event, so nothing else is shown.
fn turn_model(before: &[Value], turn: &Value) -> Option<String> {
    let step = before.iter().rev().find(|event| {
        event["type"] == "step.started" && (turn.is_null() || event["data"]["turnId"] == *turn)
    })?;
    let reference = step["data"]["modelId"].as_str()?;
    let model = model_id(reference);
    (!model.is_empty()
        && model != "dynamic"
        && reference.len() <= 160
        && reference
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:/@-".contains(c)))
    .then(|| reference.to_owned())
}

/// A model reference without its outer router (`openrouter/particle-ai/particle-1` is
/// `particle-ai/particle-1`), the same model id a reply shows under it.
fn model_id(reference: &str) -> &str {
    reference
        .split_once('/')
        .map_or(reference, |(_, model)| model)
}

fn failure(code: &str, reason: &str, next: &str, retryable: bool) -> TurnFailure {
    TurnFailure {
        code: code.to_owned(),
        reason: reason.to_owned(),
        next: next.to_owned(),
        retryable,
        effect: None,
        error_id: None,
        model: None,
        refused_key: None,
    }
}

/// A refusal Studio typed for the person keeps its code and sentence, as it always has: the
/// coded `personFacingReason`, the model access code the sandbox gateway answers with, or (from
/// an agent before `agent-harness` level 2) one of Studio's sentences as the `message`.
fn refusal(data: &Value) -> Option<TurnFailure> {
    let sentence = ModelRefusal::failed_turn_sentence(data)?;
    if let Some(refused) = data["details"]["personFacingReason"]
        .as_str()
        .and_then(ModelRefusal::from_code)
    {
        return Some(failure(refused.code(), sentence, "", refused.retryable()));
    }
    let (code, _) = ModelRefusal::MODEL_ACCESS_UNAVAILABLE;
    if data["message"] == code {
        let (reason, next) = TurnFailure::known(code)?;
        return Some(failure(code, reason, next, true));
    }
    if let Some(refused) = data["message"]
        .as_str()
        .and_then(ModelRefusal::from_sentence)
    {
        return Some(failure(refused.code(), sentence, "", refused.retryable()));
    }
    Some(failure("model_access_refused", sentence, "", false))
}

/// The harness's typed failure. Studio's sentences win for a code it knows; any other code
/// reads with the envelope's own fixed sentences.
fn envelope(envelope: &Value) -> Option<TurnFailure> {
    let code = envelope["code"].as_str().filter(|code| is_code(code))?;
    let (reason, next) = match TurnFailure::known(code) {
        Some((reason, next)) => (reason.to_owned(), next.to_owned()),
        None => (
            plain(&envelope["reason"]).unwrap_or_else(|| READER.unknown.sentences.reason.clone()),
            plain(&envelope["next"]).unwrap_or_else(|| READER.unknown.sentences.next.clone()),
        ),
    };
    Some(TurnFailure {
        code: code.to_owned(),
        reason,
        next,
        retryable: code != "session_effect_outcome_unknown"
            && envelope["retryable"].as_bool().unwrap_or(false),
        effect: envelope["effect"]
            .as_str()
            .filter(|effect| matches!(*effect, "none" | "unknown" | "done"))
            .map(str::to_owned),
        error_id: None,
        model: None,
        refused_key: None,
    })
}

/// A failed turn with no envelope: an older agent, or a step other than a model call that
/// ended the turn. Its harness code (`TOOL_EXECUTION_FAILED`) is the code, in lower case.
/// The session waits for the next message, so sending one is the step.
fn uncoded(data: &Value) -> TurnFailure {
    let code = data["code"]
        .as_str()
        .map(str::to_ascii_lowercase)
        .filter(|code| is_code(code))
        .unwrap_or_else(|| READER.unknown.code.clone());
    let (reason, next) = TurnFailure::known(&code).unwrap_or((
        &READER.unknown.sentences.reason,
        &READER.unknown.sentences.next,
    ));
    failure(
        &code,
        reason,
        next,
        code != "session_effect_outcome_unknown",
    )
}

fn is_code(code: &str) -> bool {
    (1..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// An envelope sentence passed on as written: one line, bounded, never empty.
fn plain(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    (!text.is_empty() && text.len() <= MAX_SENTENCE && !text.contains(['\n', '\r', '<', '>']))
        .then(|| text.to_owned())
}

/// The harness's own error id (`details.errorId`, which the agent's log line also carries),
/// else the event's sortable id, when it is a plain token.
fn error_id(event: &Value) -> Option<String> {
    let token = |value: &Value| {
        let id = value.as_str()?;
        ((1..=80).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')))
        .then(|| id.to_owned())
    };
    token(&event["data"]["details"]["errorId"]).or_else(|| token(&event["meta"]["id"]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn_failed(data: Value) -> Value {
        json!({"type":"turn.failed","meta":{"id":"01JDXV7Q2R9K"},"data":data})
    }

    /// People read these sentences in Slack and Studio: they name the product, never the
    /// internal agent name.
    #[test]
    fn no_failure_sentence_names_the_internal_agent() {
        let table: Value =
            serde_json::from_str(include_str!("../../../../web/src/turn-failures.json")).unwrap();
        let mut sentences = vec![&table["unknown"]];
        sentences.extend(table["failures"].as_object().unwrap().values());
        for sentence in sentences {
            for part in ["reason", "next"] {
                let text = sentence[part].as_str().unwrap();
                assert!(!text.contains("Chief"), "{text}");
            }
        }
    }

    #[test]
    fn a_stopped_workflow_offers_the_saved_conversation() {
        let event = json!({"type":"session.failed","data":{
            "code":"WORKFLOW_EXECUTION_FAILED",
            "message":"The prior Session usage handoff could not be verified.",
            "details":{"errorId":"9de8bf72-f777-4167-803b-000aaf8cf7ff"}
        }});
        let failure = TurnFailure::from_event(&event).unwrap();
        println!("restart failure replay: {}", failure.sentence_with_id());
        assert_eq!(
            failure.reason,
            "Hamster's conversation stopped unexpectedly."
        );
        assert_eq!(
            failure.next,
            "Send a message to continue from the saved conversation."
        );
        assert!(failure.retryable);
        assert!(!failure.sentence().contains("handoff"));
    }

    /// Foundry, 25 November 2026: the database pool refused model admission, and the
    /// agent reported a call that did not start. The reader learns Hamster failed, not the model.
    #[test]
    fn a_call_that_did_not_start_says_hamster_failed_not_the_model() {
        let event = turn_failed(json!({
            "code":"MODEL_CALL_FAILED",
            "message":"Hosted model broker is unavailable.",
            "failure":{"success":false,"code":"model_call_not_started",
                "reason":"The model call did not start.","effect":"none","retryable":false,
                "next":"Send a message to try again. If it fails again, ask an administrator."}
        }));
        let failure = TurnFailure::from_event(&event).unwrap();
        assert_eq!(failure.code, "model_call_not_started");
        assert_eq!(
            failure.reason,
            "Hamster could not start the model call, so the model was not asked."
        );
        assert!(!failure.retryable);
        assert_eq!(failure.effect.as_deref(), Some("none"));
        assert_eq!(failure.error_id.as_deref(), Some("01JDXV7Q2R9K"));
        assert!(failure.sentence_with_id().ends_with("(Error 01JDXV7Q2R9K)"));
        assert!(!failure.sentence().contains("broker"));
    }

    /// Foundry, 17 December 2026 (error 20384375-17d9-4942-819e-a9d0dd8b9db8): OpenRouter
    /// answered particle-1 with 429 until the agent's wait was used up. An agent before the
    /// typed reason reported a call that did not start, so the reader was told Hamster failed
    /// and to ask the operator, not retryable. The agent now passes the reason on, and the
    /// reader learns the provider is rate limiting and that a later message can succeed.
    #[test]
    fn a_rate_limited_call_says_the_provider_is_rate_limiting_and_can_be_retried() {
        let earlier = TurnFailure::from_event(&turn_failed(json!({
            "code":"MODEL_CALL_FAILED",
            "message":"The model provider is rate limiting calls, so the model call did not run. Try again in a few minutes.",
            "details":{"errorId":"20384375-17d9-4942-819e-a9d0dd8b9db8"},
            "failure":{"success":false,"code":"model_call_not_started",
                "reason":"The model call did not start.","effect":"none","retryable":false,
                "next":"Send a message to try again. If it fails again, ask an administrator."}
        })))
        .unwrap();
        assert_eq!(
            earlier.sentence(),
            "Hamster could not start the model call, so the model was not asked. Ask the people who run this Hamster installation to check Hamster, then send your message again."
        );
        assert!(!earlier.retryable);

        for (reason, sentence) in [
            (
                "model_provider_rate_limited",
                "The model provider is rate limiting the selected model, so the model was not asked. Try again in a few minutes, or choose another model in Settings.",
            ),
            (
                "team_model_calls_full",
                "I can't run this right now: too many questions are running at once in your team. Try again in a few minutes.",
            ),
            (
                "installation_credit_held",
                "I can't run this right now: the questions already running in your team are using the rest of your credit. Try again in a few minutes.",
            ),
        ] {
            let failure = TurnFailure::from_event(&turn_failed(json!({
                "code":"MODEL_CALL_FAILED",
                "message":"The model provider is rate limiting calls, so the model call did not run. Try again in a few minutes.",
                // The agent keeps it from the harness's retries; the reader may try again.
                "details":{"errorId":"20384375-17d9-4942-819e-a9d0dd8b9db8",
                    "personFacingReason":reason,"retryable":false},
                "failure":{"success":false,"code":"model_access_refused",
                    "reason":"The model call was refused.","effect":"none","retryable":false,
                    "next":"Send a message to continue."}
            })))
            .unwrap();
            assert_eq!(failure.code, reason);
            assert_eq!(
                failure.sentence_with_id(),
                format!("{sentence} (Error 20384375-17d9-4942-819e-a9d0dd8b9db8)")
            );
            assert!(failure.retryable, "{reason}");
            assert!(!failure.sentence().contains("people who run"), "{reason}");
        }
    }

    /// Rolling deploy: a Studio that does not know the agent's reason yet (before
    /// agent-harness level 7) reads the harness's own code for the refusal. It names a
    /// refused call and to send a message again, never an empty line or "ask the people who
    /// run this installation". Here an unknown reason stands for the new one.
    #[test]
    fn a_reason_studio_does_not_know_yet_reads_as_the_harness_refusal() {
        let failure = TurnFailure::from_event(&turn_failed(json!({
            "code":"MODEL_CALL_FAILED",
            "message":"The model provider is rate limiting calls, so the model call did not run. Try again in a few minutes.",
            "details":{"personFacingReason":"a_reason_this_studio_does_not_know","retryable":false},
            "failure":{"success":false,"code":"model_access_refused",
                "reason":"The model call was refused.","effect":"none","retryable":false,
                "next":"Send a message to continue."}
        })))
        .unwrap();
        assert_eq!(failure.code, "model_access_refused");
        assert_eq!(
            failure.sentence(),
            "Hamster did not permit the model call. Check the model access and its allowance, then send a message to continue."
        );
        assert!(!failure.sentence().contains("people who run"));
    }

    #[test]
    fn a_team_model_credit_failure_says_the_account_is_out_of_credit() {
        let failure = TurnFailure::from_event(&turn_failed(json!({
            "code":"MODEL_CALL_FAILED",
            "message":"The team's model did not answer.",
            "details":{"personFacingReason":"team_model_out_of_credit","retryable":false}
        })))
        .unwrap();
        assert_eq!(
            failure.reason,
            "I can't run this right now: the team's model account is out of credit."
        );
        assert!(!failure.reason.contains("OpenRouter"));
        assert!(!failure.retryable);
    }

    /// A reader with the turn's events names the model the turn asked, as a reply shows it;
    /// a model id that is not plain, or another turn's step, leaves "the selected model".
    #[test]
    fn a_rate_limit_names_the_model_its_turn_asked() {
        let step = |turn: &str, model: &str| json!({"type":"step.started","data":{"turnId":turn,"stepIndex":0,"modelId":model}});
        let failed = |reason: &str| {
            json!({"type":"turn.failed","data":{"turnId":"turn_1","code":"MODEL_CALL_FAILED",
                "details":{"personFacingReason":reason,"errorId":"e1"}}})
        };
        let read = |events: Vec<Value>| TurnFailure::latest(&events).unwrap().sentence();
        assert_eq!(
            read(vec![
                step("turn_1", "openrouter/particle-ai/particle-1"),
                failed("model_provider_rate_limited")
            ]),
            "The model provider is rate limiting particle-ai/particle-1, so the model was not asked. Try again in a few minutes, or choose another model in Settings."
        );
        let generic = ModelRefusal::ModelProviderRateLimited.sentence();
        for events in [
            vec![failed("model_provider_rate_limited")],
            vec![
                step("turn_0", "openrouter/other/model"),
                failed("model_provider_rate_limited"),
            ],
            vec![
                step("turn_1", "openrouter/<b>x</b>"),
                failed("model_provider_rate_limited"),
            ],
            vec![
                step("turn_1", "dynamic"),
                failed("model_provider_rate_limited"),
            ],
        ] {
            assert_eq!(read(events), generic);
        }
        assert_eq!(
            read(vec![
                step("turn_1", "openrouter/particle-ai/particle-1"),
                failed("team_model_calls_full")
            ]),
            ModelRefusal::TeamModelCallsFull.sentence()
        );

        // A reader that knows the display name shows it, without the provider's part.
        let mut named = TurnFailure::latest(&[
            step("turn_1", "bedrock/us.anthropic.claude-sonnet-4-6"),
            failed("model_provider_rate_limited"),
        ])
        .unwrap();
        assert_eq!(
            named.model_reference(),
            Some(("bedrock", "us.anthropic.claude-sonnet-4-6"))
        );
        let by_id = named.clone();
        named.name_model("Anthropic: Claude Sonnet 4.6");
        assert_eq!(
            named.sentence(),
            "The model provider is rate limiting Claude Sonnet 4.6, so the model was not asked. Try again in a few minutes, or choose another model in Settings."
        );
        for odd in ["", "Anthropic: ", "<b>x</b>", &"x".repeat(81)] {
            let mut kept = by_id.clone();
            kept.name_model(odd);
            assert_eq!(kept.sentence(), by_id.sentence(), "{odd}");
        }
    }

    /// Foundry, 16 December 2026: something on the route answered a model call with a bare 403.
    /// The reader learns the call was rejected, never the status the harness names.
    #[test]
    fn a_rejected_call_reads_in_plain_words_not_its_status() {
        let event = turn_failed(json!({
            "code":"MODEL_CALL_FAILED",
            "message":"HTTP 403",
            "details":{"errorId":"c6fe0ae5-c801-4344-85b3-b0918191996c"},
            "failure":{"success":false,"code":"model_call_rejected",
                "reason":"Model call failed: HTTP 403 Forbidden from the model route.",
                "effect":"none","retryable":false,"upstreamStatus":403,
                "next":"Send a message to try again. If it fails again, ask an administrator."}
        }));
        let failure = TurnFailure::from_event(&event).unwrap();
        assert_eq!(failure.code, "model_call_rejected");
        assert_eq!(
            failure.sentence_with_id(),
            "The model call was rejected before the model answered. Ask the people who run this Hamster installation to check the model connection, then send your message again. (Error c6fe0ae5-c801-4344-85b3-b0918191996c)"
        );
        assert!(!failure.retryable);
        for internal in ["403", "HTTP", "route"] {
            assert!(!failure.sentence().contains(internal), "{internal}");
        }
    }

    /// A code a later harness adds reads with the envelope's own sentences, no change here.
    #[test]
    fn a_new_code_surfaces_with_the_envelopes_sentences() {
        let event = turn_failed(json!({"code":"MODEL_CALL_FAILED","message":"upstream text",
            "failure":{"code":"model_route_closed","reason":"The model route is closed.",
                "next":"Select another model.","effect":"none","retryable":true}}));
        let failure = TurnFailure::from_event(&event).unwrap();
        assert_eq!(failure.code, "model_route_closed");
        assert_eq!(
            failure.sentence(),
            "The model route is closed. Select another model."
        );
        assert!(failure.retryable);
    }

    /// The agent's free text never reaches a reader, nor does an envelope sentence that is not
    /// one plain line.
    #[test]
    fn the_agents_own_text_is_never_shown() {
        let upstream = "Upstream 429 from api.provider.example: org-7f3a quota exceeded";
        let bare = TurnFailure::from_event(&turn_failed(
            json!({"code":"MODEL_CALL_FAILED","message":upstream}),
        ))
        .unwrap();
        assert_eq!(bare.code, "model_call_failed");
        assert!(!bare.sentence().contains("429"));
        let odd = TurnFailure::from_event(&turn_failed(json!({"code":"X","message":upstream,
            "failure":{"code":"model_new","reason":"line one\nline two","retryable":false}})))
        .unwrap();
        assert_eq!(odd.reason, READER.unknown.sentences.reason);
    }

    #[test]
    fn a_refusal_keeps_its_code_and_sentence() {
        let refused = ModelRefusal::InstanceModelBudgetUsed;
        let failure = TurnFailure::from_event(&turn_failed(json!({"code":"MODEL_CALL_FAILED",
            "details":{"personFacingReason":refused.code(),"retryable":true},
            "failure":{"code":"model_access_refused","retryable":true,"effect":"none"}})))
        .unwrap();
        assert_eq!(failure.code, refused.code());
        assert_eq!(failure.sentence(), refused.sentence());
        let logged = TurnFailure::from_event(&turn_failed(json!({"code":"MODEL_CALL_FAILED",
            "details":{"errorId":"err_7c1"}})))
        .unwrap();
        assert_eq!(logged.error_id.as_deref(), Some("err_7c1"));
        assert_eq!(failure.retryable, refused.retryable());
        let credential = TurnFailure::from_event(&turn_failed(
            json!({"code":"MODEL_CALL_FAILED","message":"credential_unavailable"}),
        ))
        .unwrap();
        assert_eq!(credential.code, "credential_unavailable");
    }

    /// A step that is not a model call, and a session that failed after its turn.
    #[test]
    fn other_failures_read_by_their_harness_code() {
        let events = [
            json!({"type":"message.received"}),
            turn_failed(json!({"code":"TOOL_EXECUTION_FAILED","message":"boom"})),
            json!({"type":"session.failed","data":{"code":"SESSION_FAILED","message":"x"}}),
        ];
        let failure = TurnFailure::latest(&events).unwrap();
        assert_eq!(failure.code, "tool_execution_failed");
        assert_eq!(
            failure.reason,
            "A tool that Hamster ran failed and stopped the turn."
        );
        let unknown = TurnFailure::latest(&[json!({"type":"session.failed","data":{}})]).unwrap();
        assert_eq!(unknown.code, "turn_failed");
        assert_eq!(unknown.error_id, None);
        assert_eq!(
            TurnFailure::latest(&[json!({"type":"turn.completed"})]),
            None
        );
    }

    /// Every sentence follows the user-messages rules: short sentences, no internals.
    #[test]
    fn sentences_are_short_and_plain() {
        for (code, sentences) in READER
            .failures
            .iter()
            .chain([(&READER.unknown.code, &READER.unknown.sentences)])
        {
            assert!(is_code(code), "{code}");
            for sentence in [&sentences.reason, &sentences.next] {
                assert!(sentence.ends_with('.'), "{code}: {sentence}");
                assert!(!sentence.contains('_'), "{code}: {sentence}");
                for part in sentence.split(". ") {
                    assert!(part.split_whitespace().count() <= 20, "{code}: {part}");
                }
            }
        }
    }

    /// An outside agent's message that Studio did not admit fails with its sentence as the
    /// `message`. A refusal is final; a check that got no answer can be tried again.
    #[test]
    fn an_outside_agent_that_was_not_admitted_reads_why_and_whether_to_try_again() {
        for refused in [
            ModelRefusal::OutsideAgentNotAllowed,
            ModelRefusal::OutsideAgentCheckFailed,
        ] {
            let failure = TurnFailure::from_event(&turn_failed(json!({
                "code": "MODEL_SELECTION_FAILED",
                "message": refused.sentence(),
                "failure": {"success": false, "code": "model_choice_failed",
                    "reason": "The model for this conversation could not be chosen.",
                    "effect": "none", "retryable": true, "next": "Send a message to continue."}
            })))
            .unwrap();
            assert_eq!(failure.code, refused.code());
            assert_eq!(failure.sentence(), refused.sentence());
            assert_eq!(
                failure.retryable,
                refused == ModelRefusal::OutsideAgentCheckFailed
            );
        }
    }

    /// A thread with no model it can use fails with that sentence as the `message`: it says which
    /// pages to check, and that sending again changes nothing.
    #[test]
    fn a_thread_without_a_model_reads_where_to_choose_one() {
        let refused = ModelRefusal::ThreadHasNoModel;
        let failure = TurnFailure::from_event(&turn_failed(json!({
            "code": "MODEL_SELECTION_FAILED",
            "message": refused.sentence(),
            "failure": {"success": false, "code": "model_choice_failed",
                "reason": "The model for this conversation could not be chosen.",
                "effect": "none", "retryable": true, "next": "Send a message to continue."}
        })))
        .unwrap();
        assert_eq!(failure.code, refused.code());
        assert_eq!(failure.sentence(), refused.sentence());
        assert!(!failure.retryable);
    }

    /// The agent could not settle its model, or could not write its own files, before a model
    /// call. The turn may already have done work, so the reader continues and does not resend.
    #[test]
    fn a_step_that_could_not_be_prepared_says_what_failed_and_that_the_work_stands() {
        for (harness_code, code, reason) in [
            (
                "MODEL_SELECTION_FAILED",
                "model_choice_failed",
                "Hamster could not choose the model for this conversation.",
            ),
            (
                "SANDBOX_PREPARATION_FAILED",
                "sandbox_files_not_written",
                "Hamster could not write its working files to its sandbox.",
            ),
        ] {
            let failure = TurnFailure::from_event(&turn_failed(json!({
                "code": harness_code,
                "message": "private detail",
                "failure": {"success": false, "code": code, "reason": "The agent's sentence.",
                    "effect": "none", "retryable": true, "next": "The agent's next step."}
            })))
            .unwrap();
            assert_eq!(failure.code, code);
            assert_eq!(
                failure.sentence(),
                format!("{reason} The work before it stands. Send a message to continue.")
            );
            assert!(failure.retryable);
        }
    }

    /// A request that did not fit was not refused by the model. The reader learns whether a new
    /// conversation helps, or only another model does.
    #[test]
    fn a_conversation_that_does_not_fit_says_what_helps() {
        for (code, sentence, asks) in [
            (
                "conversation_too_long",
                "This conversation does not fit in the model's context. Start a new conversation \
                 with a short message, or choose a model with a larger context in Settings.",
                Some(
                    "This conversation does not fit in the model's context. Start a new \
                     conversation with a short message, or ask an administrator to choose a model \
                     with a larger context.",
                ),
            ),
            (
                "model_context_too_small",
                "This model's context is too small for Hamster. Choose a model with a larger \
                 context in Settings.",
                Some(
                    "This model's context is too small for Hamster. Ask an administrator to choose \
                     a model with a larger context.",
                ),
            ),
            (
                "model_request_refused",
                "The model refused this request. Start a new conversation, or select another \
                 model.",
                None,
            ),
        ] {
            let mut failure = TurnFailure::from_event(&turn_failed(json!({
                "code": "COMPACTION_FAILED",
                "message": "private detail",
                "failure": {"success": false, "code": code, "reason": "The agent's sentence.",
                    "effect": "none", "retryable": false, "next": "The agent's next step."}
            })))
            .unwrap();
            assert_eq!(failure.code, code);
            assert_eq!(failure.sentence(), sentence);
            assert!(!failure.retryable);
            // The words that link to Settings give way to an administrator, and only there.
            assert_eq!(failure.settings_words().is_some(), asks.is_some());
            failure.ask_administrator();
            assert_eq!(failure.sentence(), asks.unwrap_or(sentence));
            assert_eq!(failure.settings_words(), None);
        }
    }

    /// A turn on `model` whose call failed with `code` and `details`.
    fn refused_call(model: &str, code: &str, details: Value, failure: Value) -> TurnFailure {
        let mut envelope = json!({"success":false,"code":code,"effect":"none","retryable":false});
        for (field, value) in failure.as_object().unwrap() {
            envelope[field] = value.clone();
        }
        TurnFailure::latest(&[
            json!({"type":"step.started","data":{"turnId":"t","stepIndex":0,"modelId":model}}),
            json!({"type":"turn.failed","meta":{"id":"e1","at":"2026-12-30T10:00:00.000Z"},
                "data":{"turnId":"t","code":"MODEL_CALL_FAILED","message":"private detail",
                    "details":details,"failure":envelope}}),
        ])
        .unwrap()
    }

    /// The agent records a wrong key in two ways, by the shape of the server's answer. A 403
    /// counts only when the answer names the key.
    #[test]
    fn a_refused_key_is_told_from_other_refusals() {
        let (settings, rejected) = ("model_configuration_invalid", "model_call_rejected");
        let model = "openai/stand-in-1";
        for (code, details, failure) in [
            (
                settings,
                json!({"statusCode":401,"upstreamType":"authentication_error"}),
                json!({}),
            ),
            (rejected, json!({}), json!({"upstreamStatus":401})),
            (
                settings,
                json!({"statusCode":403,"upstreamType":"authentication_error"}),
                json!({}),
            ),
            (
                rejected,
                json!({"statusCode":403,"upstreamType":"invalid_request_error",
                    "responseBodySnippet":"{\"error\":{\"code\":\"invalid_api_key\"}}"}),
                json!({"upstreamStatus":403}),
            ),
            (
                rejected,
                json!({"statusCode":403,"upstreamMessage":"Incorrect API key provided: sk-made-up"}),
                json!({"upstreamStatus":403}),
            ),
        ] {
            let failure = refused_call(model, code, details.clone(), failure);
            assert_eq!(
                failure.refused_key,
                Some(RefusedKey {
                    provider: "openai".into(),
                    at: Some("2026-12-30T10:00:00.000Z".into()),
                }),
                "{code} {details}"
            );
            // Until the connection is known, the sentence is the one for the code.
            let (reason, next) = TurnFailure::known(code).unwrap();
            assert_eq!(failure.sentence(), format!("{reason} {next}"));
        }
        for (model, code, details) in [
            // A permission, a region, or something else on the route.
            (
                model,
                rejected,
                json!({"statusCode":403,"upstreamType":"permission_error",
                    "upstreamMessage":"This key has no access to the model."}),
            ),
            (model, rejected, json!({"statusCode":403})),
            (model, settings, json!({"statusCode":400})),
            (model, settings, json!({})),
            // Another failure keeps its own way out.
            (model, "model_access_refused", json!({"statusCode":401})),
            // The turn does not say which provider it asked.
            ("dynamic", settings, json!({"statusCode":401})),
        ] {
            let failure = refused_call(model, code, details.clone(), json!({}));
            assert_eq!(failure.refused_key, None, "{code} {details}");
        }
    }

    /// A failed thread takes no message, so no step on it sends one or starts a conversation, a
    /// step the harness wrote for a code Studio does not know included.
    #[test]
    fn no_step_on_a_failed_thread_sends_a_message() {
        let words = &READER.refused_key;
        let own = READER.failures.values().map(|s| (&*s.reason, &*s.next));
        let key = [&words.replace, &words.ask, &words.own, &words.member_next];
        let harness = [
            "The work done before the call stands. Send a message to continue.",
            "Send a message to try again. If it fails again, ask an administrator.",
            "Check the model access and its budget, then send a message to continue.",
            "Change the request, then send it again.",
            "Start a new conversation, or select another model.",
            "Start a new conversation with a short message, or select a model with a larger context.",
        ];
        let step = |next: &str| {
            let next = next.to_lowercase();
            next.contains("send") || next.contains("new conversation")
        };
        for (reason, next) in own
            .chain([(
                &*READER.unknown.sentences.reason,
                &*READER.unknown.sentences.next,
            )])
            .chain(key.map(|next| ("It failed.", next.as_str())))
            .chain(harness.map(|next| ("It failed.", next)))
        {
            let mut failed = failure("any", reason, next, true);
            failed.on_thread();
            assert!(!step(&failed.next), "{next} -> {}", failed.next);
            assert_eq!(step(next), failed.next != next, "{next}");
            let asks = failed.next.to_lowercase().contains("ask chief to");
            assert_eq!(step(next), asks, "{next} -> {}", failed.next);
        }
        let on_thread = |code: &str, reason: &str, next: &str| {
            let mut failed = failure(code, reason, next, false);
            failed.on_thread();
            failed.sentence()
        };
        let known = |code: &str| {
            let (reason, next) = TurnFailure::known(code).unwrap();
            on_thread(code, reason, next)
        };
        assert_eq!(
            on_thread("any", "It failed.", &words.ask),
            "It failed. An admin can replace the key in Settings → Instance → Inference → Connections. Then ask Chief to retry this thread."
        );
        assert_eq!(
            known("model_request_refused"),
            "The model refused this request. Ask Chief to start a new thread with a changed request."
        );
        assert_eq!(
            known("conversation_too_long"),
            "This thread does not fit in the model's context. Ask Chief to start a new thread with a smaller request, or choose a model with a larger context in Settings."
        );
    }

    #[test]
    fn a_refused_key_names_its_connection_and_the_page() {
        let refused = || {
            refused_call(
                "openai/stand-in-1",
                "model_call_rejected",
                json!({"statusCode":401,"errorId":"e1",
                    "upstreamMessage":"Incorrect API key provided: sk-made-up"}),
                json!({"retryable":true}),
            )
        };
        for (connection, sentence) in [
            (
                KeyConnection::Managed("Lab server".into()),
                "The model server refused the key of the connection \"Lab server\". Replace the key in Settings → Instance → Inference → Connections, then send your message again.",
            ),
            (
                KeyConnection::Shared("Lab server".into()),
                "The model server refused the key of the connection \"Lab server\". An admin can replace the key in Settings → Instance → Inference → Connections. Then send your message again.",
            ),
            (
                KeyConnection::Own("Lab server".into()),
                "The model server refused the key of the connection \"Lab server\". Replace the key in Settings → Personal → Inference → Connections, then send your message again.",
            ),
            (
                KeyConnection::Member,
                "The model server refused the key of a member's own connection. Only the person who connected it can replace the key, in Settings → Personal → Inference → Connections.",
            ),
            // A name that would not read the same everywhere is left out.
            (
                KeyConnection::Managed("<b>Lab</b>".into()),
                "The model server refused the key of this connection. Replace the key in Settings → Instance → Inference → Connections, then send your message again.",
            ),
        ] {
            let mut failure = refused();
            failure.name_refused_key(&connection);
            assert_eq!(failure.sentence_with_id(), format!("{sentence} (Error e1)"));
            assert!(!failure.retryable, "only a new key helps");
            assert_eq!(failure.code, "model_call_rejected");
            assert!(!failure.to_json().to_string().contains("sk-made-up"));
            for part in sentence.split(". ") {
                assert!(part.split_whitespace().count() <= 20, "{part}");
            }
        }
        for odd in ["", " ", "a\nb", "[x](y)", "a|b", &"x".repeat(121)] {
            let (reason, _) = KeyConnection::Shared(odd.into()).sentences();
            assert_eq!(
                reason, "The model server refused the key of this connection.",
                "{odd}"
            );
        }
    }

    #[test]
    fn unconfirmed_effect_overrides_an_earlier_retryable_turn_failure() {
        for data in [
            json!({"code":"SESSION_EFFECT_OUTCOME_UNKNOWN"}),
            json!({"code":"session_effect_outcome_unknown"}),
            json!({"code":"SESSION_FAILED", "failure":{"code":"session_effect_outcome_unknown","retryable":true}}),
        ] {
            let mut data = data;
            data["message"] = json!("private provider detail");
            data["details"] = json!({"errorId":"interrupted-operation"});
            let event = json!({"type":"session.failed","data":data});
            let failure =
                TurnFailure::latest(&[turn_failed(json!({"code":"MODEL_CALL_FAILED"})), event])
                    .unwrap();
            assert_eq!(failure.code, "session_effect_outcome_unknown");
            assert!(!failure.retryable);
            assert!(failure.next.contains("check the interrupted operation"));
            assert!(!failure.sentence().contains("private provider detail"));
        }
    }
}
