//! A reply that reached its output limit. The model stopped in the middle, whether the
//! provider ended it at the call's output tokens or the model broker at its output bytes;
//! both end the stream with a length finish.
use adam::model::{
    FinishReason, ModelRequest, ModelResult, ModelStream, ModelStreamPart, ToolSpec,
};
use futures::{StreamExt, stream};

/// What the person reads under a reply that was cut.
const CUT_REPLY: &str =
    "This reply reached its length limit, so ask me to continue if you need the rest.";
/// The model's error for a tool call that was cut before its first argument.
const CUT_TOOL_CALL: &str = "The reply reached its length limit before this tool call was complete, so the call did not run.";
const BLOCK: &str = "reply_limit";

/// Whether a person reads this request's text. A turn's calls always carry the agent's own
/// tools. Calls without them (a summary, a title, a web search) and calls for structured
/// output feed the program, which must get the model's text alone.
pub(super) fn answers_a_person(request: &ModelRequest) -> bool {
    let turn = request
        .tools
        .iter()
        .any(|tool| matches!(tool, ToolSpec::Function { .. }));
    turn && request.response_format.is_none()
}

/// Ends a cut reply clearly: one sentence under its text, and no run of a tool call whose
/// arguments never arrived. Every part is passed on as it comes; only a tool call without
/// arguments waits for the next part, which says whether the reply was cut there.
pub(super) fn finish(stream: ModelStream, answers_a_person: bool) -> ModelStream {
    let mut reply = Reply {
        answers_a_person,
        ..Reply::default()
    };
    stream
        .flat_map(move |part| stream::iter(reply.read(part)))
        .boxed()
}

#[derive(Default)]
struct Reply {
    answers_a_person: bool,
    text: String,
    called_a_tool: bool,
    /// Tool calls with no arguments, until the next part.
    blank_calls: Vec<ModelStreamPart>,
}

impl Reply {
    fn read(&mut self, part: ModelResult<ModelStreamPart>) -> Vec<ModelResult<ModelStreamPart>> {
        if let Ok(ModelStreamPart::ToolCall {
            raw_input,
            provider_executed: false,
            invalid: None,
            ..
        }) = &part
            && raw_input.trim().is_empty()
        {
            self.called_a_tool = true;
            self.blank_calls.extend(part);
            return Vec::new();
        }
        let cut = matches!(
            &part,
            Ok(ModelStreamPart::Finish {
                finish_reason: FinishReason::Length,
                ..
            })
        );
        match &part {
            Ok(ModelStreamPart::TextDelta { delta, .. }) => self.text.push_str(delta),
            Ok(ModelStreamPart::ToolCall { .. }) => self.called_a_tool = true,
            _ => {}
        }
        // Adam reads blank arguments as an empty input, which would run the call.
        let calls = std::mem::take(&mut self.blank_calls)
            .into_iter()
            .map(|call| if cut { refused(call) } else { call })
            .map(Ok);
        let sentence = (cut && self.stops_in_its_text())
            .then(|| sentence(&self.text))
            .into_iter()
            .flatten()
            .map(Ok);
        calls.chain(sentence).chain([part]).collect()
    }

    /// The turn ends with this text. After a tool call the model goes on, and with no text
    /// the harness asks it for a shorter answer.
    fn stops_in_its_text(&self) -> bool {
        self.answers_a_person && !self.called_a_tool && !self.text.trim().is_empty()
    }
}

fn refused(mut call: ModelStreamPart) -> ModelStreamPart {
    if let ModelStreamPart::ToolCall { invalid, .. } = &mut call {
        *invalid = Some(CUT_TOOL_CALL.into());
    }
    call
}

fn sentence(text: &str) -> [ModelStreamPart; 3] {
    // Inside an open code block the sentence would read as code.
    let close = open_fence(text)
        .map(|fence| format!("\n{fence}"))
        .unwrap_or_default();
    [
        ModelStreamPart::TextStart {
            id: BLOCK.into(),
            provider_metadata: None,
        },
        ModelStreamPart::TextDelta {
            id: BLOCK.into(),
            delta: format!("{close}\n\n{CUT_REPLY}"),
        },
        ModelStreamPart::TextEnd {
            id: BLOCK.into(),
            provider_metadata: None,
        },
    ]
}

/// The fence of a Markdown code block that `text` opens and does not close.
fn open_fence(text: &str) -> Option<String> {
    let mut open: Option<String> = None;
    for line in text.lines().map(str::trim) {
        let mark = match line.chars().next() {
            Some(mark @ ('`' | '~')) => mark,
            _ => continue,
        };
        let length = line.chars().take_while(|c| *c == mark).count();
        let bare = line.chars().all(|c| c == mark);
        match &open {
            Some(fence) if bare && fence.starts_with(mark) && length >= fence.len() => open = None,
            None if length >= 3 => open = Some(mark.to_string().repeat(length)),
            _ => {}
        }
    }
    open
}

#[cfg(test)]
#[path = "reply_limit_tests.rs"]
mod tests;
