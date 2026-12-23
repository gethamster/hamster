//! An agent that repeats the same step without progress is told so, then stopped within its
//! turn. Nothing else limits how many model calls a turn makes: long work with different
//! steps goes on.
//!
//! Foundry, 18 December 2026: one turn sent the same incomplete thread start 38 times, and
//! another the same search without a query 42 times. In the turns that ended with a useful
//! answer, no call was sent twice with the same input.
//!
//! The check reads the request before it is sent, so it also covers a tool call that was
//! refused before its tool ran, and model calls that nobody bills.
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
use serde_json::Value;

/// Repeats in a row before the model is told to change course.
const TELL_AFTER: usize = 3;
/// Repeats in a row before the turn ends.
const STOP_AFTER: usize = 10;
/// What the person reads when the turn ends.
pub(super) const STOPPED: &str =
    "I stopped because I kept repeating the same step. Tell me what to try next.";
const HINT: &str = "Your last steps repeated an earlier tool call with the same input and brought nothing new. Do not send it again unchanged. Correct what its result names, take another way, or tell the person what is missing.";
const BLOCK: &str = "stuck";
/// Tools that wait on a coding session and are called again while it works.
const WAITING_TOOLS: [&str; 2] = ["delivery_run", "coding_session"];

/// Adds [`HINT`] to a request whose last steps repeat, and ends the turn once they keep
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
    let (repeats, tool) = repeats(&request.messages);
    if repeats < TELL_AFTER {
        return None;
    }
    if repeats < STOP_AFTER {
        request.messages.push(ModelMessage::framework_user(
            UserMessageKind::ContextInstruction,
            HINT,
        ));
        return None;
    }
    record(tool, repeats);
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
}

/// How many of the turn's last steps repeat an earlier one, and the tool they called.
fn repeats(messages: &[ModelMessage]) -> (usize, &str) {
    let steps = steps(messages);
    let count = (0..steps.len())
        .rev()
        .take_while(|&at| repeated(&steps, at))
        .count();
    let tool = steps.last().and_then(|step| step.first());
    (count, tool.map_or("", |call| call.tool))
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
            });
        }
    }
    calls
}

/// Whether every call of the step was made in an earlier step of the turn with the same
/// input, and brought the same result or failed again.
fn repeated(steps: &[Vec<Call>], at: usize) -> bool {
    let step = &steps[at];
    !step.is_empty()
        && step.iter().all(|call| {
            !waits(call)
                && steps[..at]
                    .iter()
                    .flatten()
                    .any(|earlier| same(earlier, call))
        })
}

fn same(earlier: &Call, call: &Call) -> bool {
    let (Some(before), Some(now)) = (earlier.output, call.output) else {
        return false;
    };
    earlier.tool == call.tool
        && same_input(earlier.input, call.input)
        && (before == now || (failed(before) && failed(now)))
}

/// The model writes a new operation ID for each attempt of the same call.
fn same_input(a: &Value, b: &Value) -> bool {
    let (Some(a), Some(b)) = (a.as_object(), b.as_object()) else {
        return a == b;
    };
    let compared = |key: &&String| *key != "operationId";
    a.keys().filter(compared).count() == b.keys().filter(compared).count()
        && a.iter()
            .filter(|(key, _)| compared(key))
            .all(|(key, value)| b.get(key) == Some(value))
}

fn failed(output: &ToolResultOutput) -> bool {
    matches!(
        output,
        ToolResultOutput::ErrorText { .. }
            | ToolResultOutput::ErrorJson { .. }
            | ToolResultOutput::ExecutionDenied { .. }
    )
}

/// A call that waits on work elsewhere is meant to be sent again: a coding session that still
/// runs, or a shell command that sleeps before it looks.
fn waits(call: &Call) -> bool {
    let running = WAITING_TOOLS.contains(&call.tool)
        && matches!(call.output, Some(ToolResultOutput::Json { value }) if value["state"] == "running");
    let sleeps = call.input["command"]
        .as_str()
        .is_some_and(|command| command.split_whitespace().any(|word| word == "sleep"));
    running || sleeps
}

#[cfg(test)]
#[path = "stuck_tests.rs"]
mod tests;
