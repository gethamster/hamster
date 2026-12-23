use super::*;
use adam::model::{GeneratedPart, ModelError, ToolSpec, collect_stream};
use serde_json::{Value, json};

fn text(delta: &str) -> ModelStreamPart {
    ModelStreamPart::TextDelta {
        id: "text_0".into(),
        delta: delta.into(),
    }
}

fn call(raw_input: &str) -> ModelStreamPart {
    let parsed = serde_json::from_str(raw_input);
    ModelStreamPart::ToolCall {
        tool_call_id: "call-1".into(),
        tool_name: "write".into(),
        invalid: (!raw_input.is_empty())
            .then(|| parsed.as_ref().err().map(ToString::to_string))
            .flatten(),
        input: parsed.unwrap_or_else(|_| json!({})),
        raw_input: raw_input.into(),
        provider_executed: false,
        provider_metadata: None,
    }
}

fn end(finish_reason: FinishReason) -> ModelStreamPart {
    ModelStreamPart::Finish {
        finish_reason,
        usage: Default::default(),
        provider_metadata: None,
    }
}

async fn finished(parts: Vec<ModelStreamPart>, answers: bool) -> Vec<ModelStreamPart> {
    finish(stream::iter(parts.into_iter().map(Ok)).boxed(), answers)
        .map(Result::unwrap)
        .collect()
        .await
}

fn shown(parts: &[ModelStreamPart]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            ModelStreamPart::TextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_cut_reply_keeps_its_text_and_ends_with_one_sentence() {
    let parts = finished(
        vec![text("Half an "), text("answer"), end(FinishReason::Length)],
        true,
    )
    .await;
    assert_eq!(shown(&parts), format!("Half an answer\n\n{CUT_REPLY}"));
    assert!(matches!(
        parts.last(),
        Some(ModelStreamPart::Finish {
            finish_reason: FinishReason::Length,
            ..
        })
    ));
}

/// Only a reply a person reads, that stopped in its own text, gets the sentence.
#[tokio::test]
async fn nothing_is_added_to_any_other_reply() {
    for (parts, answers) in [
        (vec![text("Done."), end(FinishReason::Stop)], true),
        (vec![text("Done."), end(FinishReason::ContentFilter)], true),
        // Adam asks for a shorter answer when the model only reasoned.
        (vec![end(FinishReason::Length)], true),
        (vec![text(" \n"), end(FinishReason::Length)], true),
        // The model goes on after a tool call.
        (
            vec![text("I will write."), call("{}"), end(FinishReason::Length)],
            true,
        ),
        // A summary, a title or structured output.
        (vec![text("{\"a\":"), end(FinishReason::Length)], false),
    ] {
        assert_eq!(finished(parts.clone(), answers).await, parts);
    }
}

#[tokio::test]
async fn the_sentence_is_never_inside_an_open_code_block() {
    for (cut, close) in [
        ("```rust\nfn main() {", "\n```"),
        ("```\na\n```\nDone", ""),
        ("````md\n```\ninner\n```\n", "\n````"),
        ("~~~\na", "\n~~~"),
        ("Use `a` and ``b``", ""),
    ] {
        let parts = finished(vec![text(cut), end(FinishReason::Length)], true).await;
        assert_eq!(shown(&parts), format!("{cut}{close}\n\n{CUT_REPLY}"));
    }
}

/// A call without arguments is an empty input to Adam, so it would run. At a length finish
/// its arguments never arrived; otherwise it is a tool that takes none.
#[tokio::test]
async fn a_tool_call_cut_before_its_arguments_does_not_run() {
    for (reason, runs) in [
        (FinishReason::Length, false),
        (FinishReason::ToolCalls, true),
        (FinishReason::Stop, true),
    ] {
        let parts = finished(vec![call(""), end(reason)], true).await;
        let [ModelStreamPart::ToolCall { invalid, .. }, _] = parts.as_slice() else {
            panic!("{parts:?}");
        };
        assert_eq!(invalid.is_none(), runs, "{reason:?}");
    }
    // A later part shows the call was complete.
    let parts = vec![call(""), text("Next."), end(FinishReason::Length)];
    assert_eq!(finished(parts.clone(), false).await, parts);
}

#[tokio::test]
async fn a_broken_stream_stays_broken() {
    let parts = vec![Ok(text("Half")), Err(ModelError::Aborted)];
    let read: Vec<_> = finish(stream::iter(parts).boxed(), true).collect().await;
    assert_eq!(read.len(), 2);
    assert!(read[1].is_err());
}

#[test]
fn only_a_turns_own_calls_answer_a_person() {
    let tool = ToolSpec::Function {
        name: "write".into(),
        description: None,
        strict: None,
        input_schema: Default::default(),
        provider_options: None,
    };
    let turn = ModelRequest {
        tools: vec![tool],
        ..Default::default()
    };
    assert!(answers_a_person(&turn));
    assert!(!answers_a_person(&ModelRequest::default()));
}

/// The bodies the model broker writes when it stops a stream at a limit, read by each
/// provider's own client: the text stays, the finish is a length finish, and a tool call the
/// limit cut is never one that runs. After a tool call the model goes on, so no sentence is
/// added. A chat stream does not say that a call is complete, so a complete one does not run
/// either and the model sends it again. These clients are the same in an agent without this
/// module, so such an agent is served too.
#[tokio::test]
async fn every_client_reads_the_brokers_end_of_a_cut_stream_as_a_length_finish() {
    use adam::model::{
        LanguageModel,
        model_auth::transport::ModelAuth,
        providers::{AnthropicModel, OpenAiChatModel, OpenAiResponsesModel},
    };
    use std::sync::Arc;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};
    const MARK: &str = " This reply reached its length limit before the tool call was complete so the call did not run";
    let sse = |events: &[Value]| -> String {
        events
            .iter()
            .map(|event| match event["type"].as_str() {
                Some(kind) => format!("event: {kind}\ndata: {event}\n\n"),
                None => format!("data: {event}\n\n"),
            })
            .collect()
    };
    let auth = || ModelAuth::ApiKey("fixture".into());
    for (arguments, form) in [
        ("", "chat"),
        ("", "messages"),
        ("", "responses"),
        ("{\"path\":\"a", "chat"),
        ("{\"path\":\"a", "messages"),
        ("{\"path\":\"a", "responses"),
        ("{\"path\":\"a\"}", "chat"),
    ] {
        let server = MockServer::start().await;
        let (model, body): (Arc<dyn LanguageModel>, String) = match form {
            "chat" => (
                Arc::new(
                    OpenAiChatModel::new("particle-ai/particle-1", auth())
                        .with_provider("openrouter.chat", "openrouter")
                        .with_base_url(server.uri()),
                ),
                sse(&[
                    json!({"id":"g","choices":[{"index":0,"delta":{"content":"Half"}}]}),
                    json!({"id":"g","choices":[{"index":0,"delta":{"tool_calls":[
                            {"index":0,"id":"call-1","type":"function",
                                "function":{"name":"write","arguments":arguments}}]}}]}),
                    json!({"choices":[{"index":0,"delta":{"tool_calls":[
                            {"index":0,"id":"call-1","function":{"arguments":MARK}}]},
                            "finish_reason":null}]}),
                    json!({"choices":[{"index":0,"delta":{},"finish_reason":"length"}]}),
                ]) + "data: [DONE]\n\n",
            ),
            "messages" => (
                Arc::new(
                    AnthropicModel::new("claude-sonnet-5", auth()).with_base_url(server.uri()),
                ),
                sse(&[
                    json!({"type":"message_start","message":{"id":"m","usage":{"input_tokens":7}}}),
                    json!({"type":"content_block_start","index":0,
                            "content_block":{"type":"text","text":""}}),
                    json!({"type":"content_block_delta","index":0,
                            "delta":{"type":"text_delta","text":"Half"}}),
                    json!({"type":"content_block_stop","index":0}),
                    json!({"type":"content_block_start","index":1,
                            "content_block":{"type":"tool_use","id":"call-1","name":"write","input":{}}}),
                    json!({"type":"content_block_delta","index":1,
                            "delta":{"type":"input_json_delta","partial_json":arguments}}),
                    json!({"type":"content_block_delta","index":1,
                            "delta":{"type":"input_json_delta","partial_json":MARK}}),
                    json!({"type":"content_block_stop","index":1}),
                    json!({"type":"message_delta",
                            "delta":{"stop_reason":"max_tokens","stop_sequence":null},"usage":{}}),
                    json!({"type":"message_stop"}),
                ]),
            ),
            _ => (
                Arc::new(
                    OpenAiResponsesModel::new("gpt-6.1-sol", auth()).with_base_url(server.uri()),
                ),
                sse(&[
                    json!({"type":"response.output_item.added","item":{"id":"m","type":"message"}}),
                    json!({"type":"response.output_text.delta","item_id":"m","delta":"Half"}),
                    json!({"type":"response.output_item.added","item":{"id":"fc",
                            "type":"function_call","call_id":"call-1","name":"write","arguments":""}}),
                    json!({"type":"response.function_call_arguments.delta","item_id":"fc",
                            "delta":arguments}),
                    json!({"type":"response.output_item.done","item":{"id":"fc",
                            "type":"function_call","status":"incomplete","call_id":"call-1",
                            "name":"write","arguments":MARK}}),
                    json!({"type":"response.incomplete","response":{"status":"incomplete",
                            "incomplete_details":{"reason":"max_output_tokens"}}}),
                ]),
            ),
        };
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
            .mount(&server)
            .await;
        let request = ModelRequest::new(vec![adam_protocol::ModelMessage::user_text("Go")]);
        let result = collect_stream(finish(model.stream(request).await.unwrap(), true))
            .await
            .unwrap_or_else(|error| panic!("{form}: {error}"));
        assert_eq!(result.text(), "Half", "{form}");
        assert_eq!(result.finish_reason, Some(FinishReason::Length), "{form}");
        let calls: Vec<_> = result
            .content
            .iter()
            .filter(|part| matches!(part, GeneratedPart::ToolCall { .. }))
            .collect();
        assert!(
            matches!(
                calls.as_slice(),
                [GeneratedPart::ToolCall {
                    invalid: Some(_),
                    ..
                }]
            ),
            "{form}: {calls:?}"
        );
    }
}
