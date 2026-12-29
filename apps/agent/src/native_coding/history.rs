//! Keeps the session's requests small: every call resends the whole history, and a hosted
//! call takes at most 1 MiB of input. Tool output is capped when it is recorded; older tool
//! output is removed first, then the oldest steps.
use adam_protocol::{ModelMessage, ToolContentPart, ToolResultOutput, UserMessageKind};

/// Most bytes of one tool result the history keeps.
pub(crate) const RESULT_BYTES: usize = 32 * 1024;
/// The largest request the session sends. The broker takes 1 MiB of input per call; this
/// leaves room for the system prompt, tool schemas and the wire's own framing.
pub(crate) const REQUEST_BYTES: usize = 768 * 1024;
/// The history size compaction keeps under, so most requests are well below the limit.
pub(crate) const TARGET_BYTES: usize = 512 * 1024;
/// Tool messages kept whole at the end of the history.
const KEEP_RECENT: usize = 6;
pub(crate) const REMOVED_OUTPUT: &str =
    "[This output was removed to keep the conversation small. Run the tool again if you need it.]";

/// `text` within `limit` bytes: its start and its end, with how much was left out.
pub(crate) fn cap(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let part = limit.saturating_sub(64) / 2;
    let boundary = |mut index: usize, down: bool| {
        while !text.is_char_boundary(index) {
            index = if down { index - 1 } else { index + 1 };
        }
        index
    };
    let head = boundary(part, true);
    let tail = boundary(text.len() - part, false);
    format!(
        "{}\n[{} bytes left out]\n{}",
        &text[..head],
        tail - head,
        &text[tail..]
    )
}

pub(crate) fn size(messages: &[ModelMessage]) -> usize {
    messages
        .iter()
        .map(|message| serde_json::to_vec(message).map_or(0, |bytes| bytes.len()))
        .sum()
}

fn elided(part: &ToolContentPart) -> ToolContentPart {
    match part {
        ToolContentPart::ToolResult {
            tool_call_id,
            tool_name,
            provider_options,
            ..
        } => ToolContentPart::ToolResult {
            tool_call_id: tool_call_id.clone(),
            tool_name: tool_name.clone(),
            output: ToolResultOutput::Text {
                value: REMOVED_OUTPUT.into(),
            },
            provider_options: provider_options.clone(),
        },
        other => other.clone(),
    }
}

/// The history kept under `target` bytes, and how many steps were removed in all (`removed_before`
/// counts earlier compactions). Tool output older
/// than the last [`KEEP_RECENT`] tool messages goes first; then whole steps (a model response
/// and its tool results) from the oldest, never a member's or the supervisor's message.
pub(crate) fn compact(
    messages: Vec<ModelMessage>,
    target: usize,
    removed_before: usize,
) -> (Vec<ModelMessage>, usize) {
    compact_to(messages, target, removed_before, KEEP_RECENT)
}

/// [`compact`] for a model that reads little: when the last [`KEEP_RECENT`] tool messages do
/// not fit, fewer are kept whole, down to the last one.
pub(crate) fn shorten(
    messages: &[ModelMessage],
    target: usize,
    removed_before: usize,
) -> (Vec<ModelMessage>, usize) {
    let mut keep = KEEP_RECENT;
    loop {
        let (kept, removed) = compact_to(messages.to_vec(), target, removed_before, keep);
        if keep == 1 || size(&kept) <= target {
            return (kept, removed);
        }
        keep /= 2;
    }
}

fn compact_to(
    messages: Vec<ModelMessage>,
    target: usize,
    removed_before: usize,
    keep_recent: usize,
) -> (Vec<ModelMessage>, usize) {
    if size(&messages) <= target {
        return (messages, removed_before);
    }
    // The note is written again below with the new total.
    let messages: Vec<ModelMessage> = messages
        .into_iter()
        .filter(|message| message.user_kind() != Some(UserMessageKind::ContextCompaction))
        .collect();
    let tools: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| matches!(message, ModelMessage::Tool { .. }))
        .map(|(index, _)| index)
        .collect();
    let recent = tools.len().saturating_sub(keep_recent);
    let old: std::collections::HashSet<usize> = tools[..recent].iter().copied().collect();
    let mut messages: Vec<ModelMessage> = messages
        .into_iter()
        .enumerate()
        .map(|(index, message)| match message {
            ModelMessage::Tool {
                content,
                provider_options,
            } if old.contains(&index) => ModelMessage::Tool {
                content: content.iter().map(elided).collect(),
                provider_options,
            },
            other => other,
        })
        .collect();
    let mut removed = removed_before;
    while size(&messages) > target {
        let keep_from = messages.len().saturating_sub(keep_recent * 2);
        let Some(start) =
            (0..keep_from).find(|index| matches!(messages[*index], ModelMessage::Assistant { .. }))
        else {
            break;
        };
        let end = match messages.get(start + 1) {
            Some(ModelMessage::Tool { .. }) => start + 2,
            _ => start + 1,
        };
        messages = messages[..start]
            .iter()
            .chain(&messages[end..])
            .cloned()
            .collect();
        removed += 1;
    }
    if removed > 0 {
        // Said once, after the task, so the model knows earlier work happened.
        let note = ModelMessage::framework_user(
            UserMessageKind::ContextCompaction,
            format!(
                "[{removed} earlier steps of this session were removed to keep the conversation \
                 small. Their changes are in the files: read them again when you need them.]"
            ),
        );
        let at = messages
            .iter()
            .position(|message| !matches!(message, ModelMessage::User { .. }))
            .unwrap_or(messages.len());
        messages.insert(at, note);
    }
    (messages, removed)
}
