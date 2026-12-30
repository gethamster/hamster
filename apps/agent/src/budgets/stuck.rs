//! An agent that repeats the same step without progress is told so, then stopped within its
//! turn. Nothing else limits how many model calls a turn makes: long work with different
//! steps goes on.
//!
//! Foundry, 18 December 2026: one turn sent the same incomplete thread start 38 times in a
//! row. Another sent 42 searches without a query, with 21 different inputs and one refusal,
//! between useful calls. No useful call of the two turns repeated an earlier one.
//! `stuck_turns.tsv` holds their order.
//!
//! A check on work elsewhere (a delivery, a change, a build) repeats on purpose, so it has its
//! own much higher limit. The check reads the request before it is sent, so it also covers a
//! tool call that was refused before its tool ran, and model calls that nobody bills.
use adam::model::{
    FinishReason, ModelRequest, ModelResult, ModelStream, ModelStreamPart, ToolSpec,
};
use adam_protocol::{
    AssistantContentPart, AssistantMessageContent, ModelMessage, ToolContentPart, ToolResultOutput,
    UserMessageKind,
};
use futures::StreamExt;
use opentelemetry::{
    KeyValue,
    trace::{Span, Tracer},
};
use regex::Regex;
use serde_json::Value;
use std::{cell::OnceCell, sync::LazyLock};

/// Repeats in the turn before each further one tells the model to change course.
const TELL_AFTER: usize = 3;
/// Repeats in a row before the turn ends.
const STOP_AFTER: usize = 10;
/// The same two limits for a check on work elsewhere that found nothing new.
const TELL_WAITING_AFTER: usize = 10;
const STOP_WAITING_AFTER: usize = 100;
/// What the person reads when the turn ends.
pub(super) const STOPPED: &str =
    "I stopped because I kept repeating the same step. Tell me what to try next.";
const HINT: &str = "You repeated an earlier tool call, or got the same refusal again, and it brought nothing new. Do not send it again like this. Correct what its result names, take another way, or tell the person what is missing.";
const WAITING_HINT: &str = "Your last checks all found the same thing. If you wait for something, wait longer before you check again. If it goes on without you, end the turn and tell the person what is still open.";
const BLOCK: &str = "stuck";
/// Tools whose answer other people, a coding session, a build or a service can change while
/// the agent waits. A tool that acts, or that reads what only the agent changes, is not here.
const WAITING_TOOLS: [&str; 24] = [
    "bash",
    "clock",
    "coding_session",
    "context",
    "decisions_list",
    "delivery_run",
    "feature_context",
    "fetch_url",
    "incident_get",
    "incidents_list",
    "knowledge_files",
    "media_files",
    "read_hit",
    "recent_work",
    "repositories_list",
    "search",
    "signals_inspect",
    "signals_investigate",
    "signals_lookup_error",
    "source_change_get",
    "source_changes_list",
    "source_readiness",
    "source_repositories_list",
    "team_status",
];
/// The parts of a result that differ although nothing happened: an ID, a time, a duration.
static CHANGES_ALONE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}",
        r"|\d{4}-\d\d-\d\d[T ]\d\d:\d\d(?::\d\d(?:\.\d+)?)?(?:Z|[+-]\d\d:?\d\d)?",
        r"|\d\d:\d\d:\d\d(?:\.\d+)?",
        r"|1\d{9}(?:\d{3})?\b",
        r"|(?:\d+(?:\.\d+)?\s?(?:ms|s|secs?|seconds?|m|mins?|minutes?|h|hours?))+\b",
    ))
    .expect("a valid pattern")
});

/// How long a command sleeps, in its lower-case text.
static SLEEPS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bsleep\s+\d+(?:\.\d+)?[smh]?\b").expect("a valid pattern"));

/// Adds a hint to a request whose last steps repeat, and ends the turn once they keep
/// repeating: the stream says [`STOPPED`] and no model is called. Work so far stays.
pub(super) fn check(request: &mut ModelRequest) -> Option<ModelResult<ModelStream>> {
    // Calls without the agent's own tools (a summary, a title) are no steps of a turn.
    let turn = request
        .tools
        .iter()
        .any(|tool| matches!(tool, ToolSpec::Function { .. }));
    if !turn {
        return None;
    }
    let Repeats {
        stuck,
        all,
        so_far,
        tool,
    } = repeats(&request.messages);
    if stuck < STOP_AFTER && all < STOP_WAITING_AFTER {
        let hint = if stuck > 0 && so_far >= TELL_AFTER {
            HINT
        } else if all >= TELL_WAITING_AFTER {
            WAITING_HINT
        } else {
            return None;
        };
        request.messages.push(ModelMessage::framework_user(
            UserMessageKind::ContextInstruction,
            hint,
        ));
        return None;
    }
    record(tool, all);
    // A program reads a structured answer, so it gets the failure and not a sentence.
    if request.response_format.is_some() {
        return Some(Err(super::error(STOPPED)));
    }
    Some(Ok(sentence()))
}

/// How often this happens: the tool and the count, never the tool's input.
fn record(tool: &str, repeats: usize) {
    tracing::warn!(
        tool,
        repeats,
        "agent stopped: it repeated the same step without progress"
    );
    // These attribute names pass every Studio's filter, which refuses unknown ones.
    let count = i64::try_from(repeats).unwrap_or(i64::MAX);
    let tracer = opentelemetry::global::tracer("system.agent");
    tracer
        .span_builder("agent.stuck")
        .with_attributes([
            KeyValue::new("operation.name", "agent.stuck"),
            KeyValue::new("gen_ai.tool.name", tool.to_owned()),
            KeyValue::new("agent.usage.repeated_steps", count),
        ])
        .start(&tracer)
        .end();
}

fn sentence() -> ModelStream {
    let parts = [
        ModelStreamPart::TextStart {
            id: BLOCK.into(),
            provider_metadata: None,
        },
        ModelStreamPart::TextDelta {
            id: BLOCK.into(),
            delta: STOPPED.into(),
        },
        ModelStreamPart::TextEnd {
            id: BLOCK.into(),
            provider_metadata: None,
        },
        ModelStreamPart::Finish {
            finish_reason: FinishReason::Stop,
            usage: Default::default(),
            provider_metadata: None,
        },
    ];
    futures::stream::iter(parts.map(Ok)).boxed()
}

/// One tool call of the turn with its result.
struct Call<'a> {
    id: &'a str,
    tool: &'a str,
    input: &'a Value,
    output: Option<&'a ToolResultOutput>,
    /// The input as [`Self::words`] gives it, once it was compared.
    words: OnceCell<String>,
    /// The result without [`CHANGES_ALONE`], once it was compared.
    lasting: OnceCell<String>,
}

impl Call<'_> {
    /// The input without what a model changes when it tries the same again: the operation
    /// ID, capitals, spaces, punctuation, and how long a command sleeps first. Numbers and
    /// IDs stay: the next page or another item is new work.
    fn words(&self) -> &str {
        self.words.get_or_init(|| {
            let input = match self.input.as_object() {
                Some(fields) => fields
                    .iter()
                    .filter(|(name, _)| *name != "operationId")
                    .map(|(name, value)| format!("{name} {value} "))
                    .collect(),
                None => self.input.to_string(),
            };
            let input = input.to_lowercase();
            SLEEPS
                .replace_all(&input, " ")
                .split(|c: char| !c.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
    }

    fn lasting(&self) -> &str {
        self.lasting.get_or_init(|| {
            let output = serde_json::to_string(&self.output).unwrap_or_default();
            CHANGES_ALONE.replace_all(&output, "").into_owned()
        })
    }
}

/// The turn's last steps that each repeat an earlier one.
struct Repeats<'a> {
    /// Those that are no check on work elsewhere.
    stuck: usize,
    all: usize,
    /// Like `stuck`, in the whole turn: useful steps may stand between them.
    so_far: usize,
    /// The tool of the last step.
    tool: &'a str,
}

fn repeats(messages: &[ModelMessage]) -> Repeats<'_> {
    let steps = steps(messages);
    let all = (0..steps.len())
        .rev()
        .take_while(|&at| repeated(&steps, at))
        .count();
    let stuck = |from: usize| {
        (from..steps.len())
            .filter(|&at| !steps[at].iter().any(waits) && repeated(&steps, at))
            .count()
    };
    let tool = steps.last().and_then(|step| step.first());
    Repeats {
        stuck: stuck(steps.len() - all),
        all,
        so_far: if all > 0 { stuck(0) } else { 0 },
        tool: tool.map_or("", |call| call.tool),
    }
}

/// The turn's steps in order: the tool calls of each model answer. An answer without tool
/// calls is an empty step.
fn steps(messages: &[ModelMessage]) -> Vec<Vec<Call<'_>>> {
    let start = messages
        .iter()
        .rposition(starts_a_turn)
        .map_or(0, |at| at + 1);
    let mut steps: Vec<Vec<Call>> = Vec::new();
    for message in &messages[start..] {
        match message {
            ModelMessage::Assistant { content, .. } => steps.push(calls(content)),
            ModelMessage::Tool { content, .. } => {
                for part in content {
                    let ToolContentPart::ToolResult {
                        tool_call_id,
                        output,
                        ..
                    } = part
                    else {
                        continue;
                    };
                    if let Some(call) = steps
                        .last_mut()
                        .and_then(|step| step.iter_mut().find(|call| call.id == tool_call_id))
                    {
                        call.output = Some(output);
                    }
                }
            }
            _ => {}
        }
    }
    steps
}

fn starts_a_turn(message: &ModelMessage) -> bool {
    matches!(
        message,
        ModelMessage::User {
            kind: None
                | Some(
                    UserMessageKind::User
                        | UserMessageKind::ExecutionBackgroundTask
                        | UserMessageKind::ExecutionContinuation
                ),
            ..
        }
    )
}

/// An answer in which the provider ran a tool itself counts as no repeat: its step is empty.
fn calls(content: &AssistantMessageContent) -> Vec<Call<'_>> {
    let AssistantMessageContent::Parts(parts) = content else {
        return Vec::new();
    };
    let mut calls = Vec::new();
    for part in parts {
        if let AssistantContentPart::ToolCall {
            tool_call_id,
            tool_name,
            input,
            provider_executed,
            ..
        } = part
        {
            if *provider_executed == Some(true) {
                return Vec::new();
            }
            calls.push(Call {
                id: tool_call_id,
                tool: tool_name,
                input,
                output: None,
                words: OnceCell::new(),
                lasting: OnceCell::new(),
            });
        }
    }
    calls
}

/// Whether every call of the step repeats one of an earlier step of the turn.
fn repeated(steps: &[Vec<Call>], at: usize) -> bool {
    let step = &steps[at];
    !step.is_empty()
        && step.iter().all(|call| {
            steps[..at]
                .iter()
                .flatten()
                .any(|earlier| same(earlier, call))
        })
}

/// The same input that brought the same result or failed again, or the same refusal
/// whatever the input: the model changed something else than what the refusal names.
fn same(earlier: &Call, call: &Call) -> bool {
    let (Some(before), Some(now)) = (earlier.output, call.output) else {
        return false;
    };
    if earlier.tool != call.tool {
        return false;
    }
    let refused = failed(before) && failed(now);
    // A command fails with the same bare exit code for many reasons.
    let same_refusal = refused && call.tool != "bash" && earlier.lasting() == call.lasting();
    same_refusal
        || ((earlier.input == call.input || earlier.words() == call.words())
            && (refused || before == now || earlier.lasting() == call.lasting()))
}

fn failed(output: &ToolResultOutput) -> bool {
    matches!(
        output,
        ToolResultOutput::ErrorText { .. }
            | ToolResultOutput::ErrorJson { .. }
            | ToolResultOutput::ExecutionDenied { .. }
    )
}

/// Whether the call checks on work elsewhere. A refused call finds nothing out.
fn waits(call: &Call) -> bool {
    WAITING_TOOLS.contains(&call.tool) && call.output.is_some_and(|output| !failed(output))
}

#[cfg(test)]
#[path = "stuck_tests.rs"]
mod tests;
