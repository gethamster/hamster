use super::*;

const OPENROUTER: Route = Route::OpenRouter;

fn written(route: Route, events: &[Value]) -> Written {
    let mut written = Written::default();
    for event in events {
        written.read(event, route);
    }
    written
}

/// OpenRouter sends one piece of reasoning as `reasoning` and again in `reasoning_details`;
/// other compatible providers name it `reasoning_content`.
#[test]
fn a_repeated_piece_of_reasoning_counts_once() {
    for delta in [
        json!({"reasoning":"think"}),
        json!({"reasoning_content":"think"}),
        json!({"reasoning":"think","reasoning_content":"think"}),
        json!({"reasoning":"think",
            "reasoning_details":[{"type":"reasoning.text","text":"think","format":"unknown"}]}),
        json!({"reasoning":null,
            "reasoning_details":[{"type":"reasoning.summary","summary":"think"}]}),
    ] {
        let event = json!({"choices":[{"delta":delta}]});
        assert_eq!(written(OPENROUTER, &[event.clone()]).bytes(), 5, "{event}");
    }
}

#[test]
fn only_what_the_model_wrote_counts_on_every_route() {
    for (route, events, bytes) in [
        (
            OPENROUTER,
            vec![
                json!({"id":"gen-1","choices":[{"delta":{"content":"héllo"}}]}),
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call-1",
                    "function":{"name":"read","arguments":"{\"a\""}}]}}]}),
                json!({"choices":[],"usage":{"prompt_tokens":2,"completion_tokens":3}}),
            ],
            6 + 4 + 4,
        ),
        (
            Route::Anthropic,
            vec![
                json!({"type":"message_start","message":{"id":"m","usage":{"input_tokens":1}}}),
                json!({"type":"content_block_delta","index":0,
                    "delta":{"type":"thinking_delta","thinking":"hm"}}),
                json!({"type":"content_block_delta","index":1,
                    "delta":{"type":"text_delta","text":"done"}}),
                json!({"type":"content_block_start","index":2,
                    "content_block":{"type":"tool_use","id":"t","name":"read","input":{}}}),
                json!({"type":"content_block_delta","index":2,
                    "delta":{"type":"input_json_delta","partial_json":"{}"}}),
            ],
            2 + 4 + 4 + 2,
        ),
        (
            Route::OpenAiResponses,
            vec![
                json!({"type":"response.created","response":{"instructions":"long"}}),
                json!({"type":"response.output_text.delta","delta":"done"}),
                json!({"type":"response.output_text.done","text":"done"}),
                json!({"type":"response.reasoning_summary_text.delta","delta":"hm"}),
            ],
            4 + 2,
        ),
        (
            Route::Google,
            vec![json!({"candidates":[{"content":{"parts":[
                {"text":"done","thoughtSignature":"c2ln"},
                {"functionCall":{"name":"read","args":{"a":1}}}]}}]})],
            4 + 4 + 7,
        ),
    ] {
        assert_eq!(written(route, &events).bytes(), bytes, "{route:?}");
    }
}

/// The arguments with the marker behind them are JSON for no prefix, so no client runs the
/// call: also not one that reads blank arguments as an empty input.
#[test]
fn a_cut_tool_call_never_has_readable_arguments() {
    for arguments in [
        "",
        " ",
        "{",
        r#"{"path":"a"#,
        r#"{"path":"a\"#,
        r#"{"n":1"#,
        "{}",
    ] {
        let cut = format!("{arguments}{CUT_TOOL_CALL}");
        assert!(!cut.trim().is_empty());
        assert!(serde_json::from_str::<Value>(cut.trim()).is_err(), "{cut}");
    }
}

/// Every tool call a chat stream started gets the marker under its own index and id, also one
/// whose arguments look complete: the stream does not say so, and a call that ran on half of
/// its arguments is worse than one the model sends again.
#[test]
fn a_chat_stream_closes_each_started_tool_call() {
    let written = written(
        OPENROUTER,
        &[
            json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"call-a","function":{"name":"read","arguments":"{}"}},
                {"index":1,"id":"call-b","function":{"name":"read"}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[
                {"index":1,"function":{"arguments":"{\"a"}}]}}]}),
        ],
    );
    let ending = written.ending(OPENROUTER);
    let first: Value =
        serde_json::from_str(ending.lines().next().unwrap().trim_start_matches("data: ")).unwrap();
    let calls = first["choices"][0]["delta"]["tool_calls"].clone();
    assert_eq!(calls[0]["id"], "call-a");
    assert_eq!(calls[0]["function"]["arguments"], CUT_TOOL_CALL);
    assert_eq!(calls[1]["id"], "call-b");
    assert_eq!(calls[1]["index"], 1);
    assert_eq!(calls[1]["function"]["arguments"], CUT_TOOL_CALL);
    assert!(ending.contains(r#""finish_reason":"length""#));
    assert!(ending.ends_with("data: [DONE]\n\n"));
}

/// A call or block the provider already closed stays as it is.
#[test]
fn closed_blocks_are_not_closed_again() {
    let written = written(
        Route::Anthropic,
        &[
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,
                "content_block":{"type":"tool_use","id":"t","name":"read","input":{}}}),
        ],
    );
    let ending = written.ending(Route::Anthropic);
    assert!(!ending.contains(r#""index":0"#), "{ending}");
    assert_eq!(ending.matches("content_block_stop\ndata").count(), 1);
    assert!(ending.contains(CUT_TOOL_CALL));
}
