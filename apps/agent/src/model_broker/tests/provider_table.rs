//! Every installation provider ([`ModelProvider::ALL`]), in chat and in the built-in coding
//! session: a rate limit, a cut stream, a tool call, and the tool's result sent back. The
//! matches name every provider, so a new one does not compile until it has its rows here.
use super::*;
use crate::client::StudioClient;
use crate::execution::ModelProvider;
use crate::native_coding::{
    hosted::{self, Failure, Hosted, Relay},
    tests_support::assistant,
};
use adam::model::{GenerateResult, GeneratedPart, ToolSpec, collect_stream};
use adam_protocol::{ModelMessage, ToolContentPart, ToolResultOutput};

/// What the provider's fake answers, and what its calls must look like.
struct Wire {
    /// The transport name Studio and the broker know.
    transport: &'static str,
    model: &'static str,
    path: &'static str,
    /// A `bash {"command":"cat notes.md"}` call that uses 7 tokens in and 3 out.
    tool_call: String,
    answer: String,
    /// What the next request must carry from the call besides its input.
    replayed: &'static str,
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| match event["type"].as_str() {
            Some(kind) => format!("event: {kind}\ndata: {event}\n\n"),
            None => format!("data: {event}\n\n"),
        })
        .collect()
}

fn messages(model: &'static str) -> Wire {
    let start = json!({"type":"message_start","message":{"id":"m","type":"message","role":"assistant",
        "content":[],"usage":{"input_tokens":7,"output_tokens":0}}});
    let end = |reason: &str| {
        [
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"message_delta","delta":{"stop_reason":reason},"usage":{"output_tokens":3}}),
            json!({"type":"message_stop"}),
        ]
    };
    let [stop, delta, last] = end("tool_use");
    let tool_call = sse(&[
        start.clone(),
        json!({"type":"content_block_start","index":0,
            "content_block":{"type":"tool_use","id":"call-1","name":"bash","input":{}}}),
        json!({"type":"content_block_delta","index":0,
            "delta":{"type":"input_json_delta","partial_json":"{\"command\":"}}),
        json!({"type":"content_block_delta","index":0,
            "delta":{"type":"input_json_delta","partial_json":"\"cat notes.md\"}"}}),
        stop,
        delta,
        last,
    ]);
    let [stop, delta, last] = end("end_turn");
    let answer = sse(&[
        start,
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"done"}}),
        stop,
        delta,
        last,
    ]);
    Wire {
        transport: "anthropic.messages",
        model,
        path: "/anthropic/v1/messages",
        tool_call,
        answer,
        replayed: "call-1",
    }
}

fn chat_completions(transport: &'static str, model: &'static str, path: &'static str) -> Wire {
    let usage = json!({"id":"g","choices":[],
        "usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10}});
    let stream = |events: &[Value]| format!("{}data: [DONE]\n\n", sse(events));
    Wire {
        transport,
        model,
        path,
        tool_call: stream(&[
            json!({"id":"g","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[
                {"index":0,"id":"call-1","type":"function",
                    "function":{"name":"bash","arguments":"{\"command\":"}}]},"finish_reason":null}]}),
            json!({"id":"g","choices":[{"index":0,"delta":{"tool_calls":[
                {"index":0,"function":{"arguments":"\"cat notes.md\"}"}}]},"finish_reason":"tool_calls"}]}),
            usage.clone(),
        ]),
        answer: stream(&[
            json!({"id":"g","choices":[{"index":0,"delta":{"role":"assistant","content":"done"},
                "finish_reason":"stop"}]}),
            usage,
        ]),
        replayed: "call-1",
    }
}

fn responses(model: &'static str) -> Wire {
    let completed = json!({"type":"response.completed","response":{"id":"r",
        "usage":{"input_tokens":7,"output_tokens":3}}});
    let created = json!({"type":"response.created","response":{"id":"r","model":model}});
    Wire {
        transport: "openai.responses",
        model,
        path: "/openai/v1/responses",
        tool_call: sse(&[
            created.clone(),
            json!({"type":"response.output_item.added","item":{"id":"fc","type":"function_call",
                "call_id":"call-1","name":"bash","arguments":""}}),
            json!({"type":"response.function_call_arguments.delta","item_id":"fc",
                "delta":"{\"command\":\"cat notes.md\"}"}),
            json!({"type":"response.output_item.done","item":{"id":"fc","type":"function_call",
                "call_id":"call-1","name":"bash","arguments":"{\"command\":\"cat notes.md\"}"}}),
            completed.clone(),
        ]),
        answer: sse(&[
            created,
            json!({"type":"response.output_item.added","item":{"id":"m","type":"message"}}),
            json!({"type":"response.output_text.delta","item_id":"m","delta":"done"}),
            json!({"type":"response.output_item.done","item":{"id":"m","type":"message"}}),
            completed,
        ]),
        replayed: "call-1",
    }
}

fn gemini() -> Wire {
    let reply = |part: Value| {
        sse(&[
            json!({"candidates":[{"content":{"role":"model","parts":[part]},
            "finishReason":"STOP"}],
            "usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":3,"totalTokenCount":10}}),
        ])
    };
    Wire {
        transport: "google.vertex.chat",
        model: "gemini-4-hydrogen",
        path: "/google/v1/models/gemini-4-hydrogen:streamGenerateContent",
        tool_call: reply(json!({"functionCall":{"id":"call-1","name":"bash",
            "args":{"command":"cat notes.md"}},"thoughtSignature":"c2lnbmF0dXJl"})),
        answer: reply(json!({"text":"done"})),
        // Gemini refuses a history whose call lost its thought signature.
        replayed: "c2lnbmF0dXJl",
    }
}

/// `None`: the hosted transport carries no call of this provider.
fn wire(provider: ModelProvider) -> Option<Wire> {
    match provider {
        ModelProvider::Anthropic => Some(messages("claude-sonnet-5")),
        ModelProvider::Bedrock => Some(messages("us.anthropic.claude-sonnet-5-5")),
        ModelProvider::OpenAi => Some(responses("gpt-6.1-sol")),
        ModelProvider::OpenRouter => Some(chat_completions(
            "openrouter.chat",
            "particle-ai/particle-1",
            "/openrouter/v1/chat/completions",
        )),
        ModelProvider::Tuara => Some(chat_completions(
            "tuara.chat",
            "google/gemini-4-argon",
            "/tuara/v1/chat/completions",
        )),
        ModelProvider::Vertex => Some(gemini()),
        ModelProvider::ChatGpt => None,
    }
}

/// Whether the built-in coding session runs on this provider's hosted model when the team
/// chose none.
fn codes(provider: ModelProvider) -> bool {
    match provider {
        ModelProvider::Vertex | ModelProvider::Bedrock | ModelProvider::OpenRouter => true,
        ModelProvider::Anthropic
        | ModelProvider::OpenAi
        | ModelProvider::ChatGpt
        | ModelProvider::Tuara => false,
    }
}

/// Whether the team can choose a model of this provider for built-in coding. Bedrock and
/// Vertex are only ever the installation's own; a ChatGPT sign-in is for Codex.
fn chosen(provider: ModelProvider) -> bool {
    match provider {
        ModelProvider::Anthropic
        | ModelProvider::OpenAi
        | ModelProvider::OpenRouter
        | ModelProvider::Tuara => true,
        ModelProvider::Vertex | ModelProvider::Bedrock | ModelProvider::ChatGpt => false,
    }
}

/// The model a conversation calls on this provider.
fn chat_model(provider: ModelProvider, model: &str) -> SharedModel {
    let auth = descriptor_auth();
    match provider {
        ModelProvider::Anthropic | ModelProvider::Bedrock => {
            Arc::new(AnthropicModel::new(model, auth))
        }
        ModelProvider::OpenAi => Arc::new(OpenAiResponsesModel::new(model, auth)),
        ModelProvider::OpenRouter | ModelProvider::Tuara => Arc::new(
            OpenAiChatModel::new(model, auth)
                .with_provider(format!("{}.chat", provider.name()), provider.name()),
        ),
        ModelProvider::Vertex => Arc::new(
            GoogleModel::new(model, auth).with_vertex_base_url("https://unused.example/google/v1"),
        ),
        ModelProvider::ChatGpt => {
            Arc::new(adam::model::MockModel::default().with_provider("codex.responses"))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Class {
    Chat,
    /// Built-in coding on the installation's own model.
    Coding,
    /// Built-in coding on the model the team chose for it.
    Chosen,
}

#[derive(Debug, PartialEq)]
enum Failed {
    /// Rate limited, with the wait the provider asked for.
    Limited,
    /// The model may have received the call.
    Cut,
    Other(String),
}

async fn call(
    class: Class,
    provider: ModelProvider,
    model: &str,
    broker: String,
    request: ModelRequest,
) -> Result<GenerateResult, Failed> {
    let config = &Config::plain(broker, String::new());
    if class != Class::Chat {
        let scope = json!({"organizationId":uuid::Uuid::new_v4(),"conversationId":uuid::Uuid::new_v4(),
            "actorId":uuid::Uuid::new_v4(),"sessionId":"session-1"});
        let client = StudioClient::for_coding_session(&scope).unwrap();
        let relay = match class {
            Class::Chosen => {
                let selection = json!({"provider":provider.name(),"modelId":model});
                Relay::chosen(config, client, &selection).unwrap()
            }
            _ => Relay::new(config, client, model, hosted::adapter(provider).unwrap()),
        };
        return relay
            .generate(request)
            .await
            .map_err(|failure| match failure {
                Failure::Transient(why) if why.contains("121 seconds") => Failed::Limited,
                Failure::Interrupted(_) => Failed::Cut,
                other => Failed::Other(format!("{other:?}")),
            });
    }
    let model = chat_model(provider, model);
    sendable(&model, &request).map_err(|error| Failed::Other(error.to_string()))?;
    let bytes = budgets::request_bytes(&request, None).unwrap();
    let stream = reserve_and_send(config, &model, &request, &json!({}), &bytes)
        .await
        .map_err(|attempt| match attempt {
            Attempt::RateLimited {
                asked: Some(asked), ..
            } if asked == Duration::from_secs(121) => Failed::Limited,
            Attempt::Failed(error)
            | Attempt::Unavailable(error)
            | Attempt::RateLimited { error, .. }
            | Attempt::Brief { error, .. } => Failed::Other(error.to_string()),
        })?;
    collect_stream(stream).await.map_err(|error| match error {
        ModelError::CallFailed {
            effect: FailureEffect::Unknown,
            ..
        } => Failed::Cut,
        other => Failed::Other(other.to_string()),
    })
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "mutates isolated process environment; run this HTTP smoke alone"]
async fn every_provider_carries_chat_and_coding_or_says_why_not() {
    let studio = MockServer::start().await;
    let broker = MockServer::start().await;
    let _environment = studio_environment(&studio).await;
    let user = || ModelMessage::user_text("Task.");
    let request = |messages| ModelRequest {
        tools: vec![ToolSpec::Function {
            name: "bash".into(),
            description: None,
            strict: None,
            input_schema: json!({"type":"object","properties":{"command":{"type":"string"}}})
                .as_object()
                .unwrap()
                .clone(),
            provider_options: None,
        }],
        ..ModelRequest::new(messages)
    };
    for &provider in ModelProvider::ALL {
        assert_eq!(
            hosted::adapter(provider).is_ok(),
            codes(provider),
            "{provider:?}"
        );
        let Some(wire) = wire(provider) else {
            let refused = sendable(&chat_model(provider, "any"), &request(vec![user()]));
            assert!(not_started(&refused.unwrap_err()), "{provider:?}");
            assert!(!codes(provider), "{provider:?}");
            continue;
        };
        for class in [Class::Chat, Class::Coding, Class::Chosen] {
            if (class == Class::Coding && !codes(provider))
                || (class == Class::Chosen && !chosen(provider))
            {
                continue;
            }
            let case = format!("{provider:?} {class:?}");
            studio.reset().await;
            broker.reset().await;
            Mock::given(wiremock::matchers::path_regex(
                "^/internal/agent/(broker|conversations/.*/operations)$",
            ))
            .respond_with(Admit)
            .mount(&studio)
            .await;
            let stream =
                |body: &str| ResponseTemplate::new(200).set_body_raw(body, "text/event-stream");
            // Answered in this order, one call each.
            for answer in [
                ResponseTemplate::new(429).set_body_json(json!({"error":{
                    "type":PROVIDER_RATE_LIMITED,"message":"limited","retryAfterMs":121_000}})),
                stream(&wire.tool_call),
                stream(&wire.answer),
            ] {
                Mock::given(path(wire.path))
                    .respond_with(answer)
                    .up_to_n_times(1)
                    .mount(&broker)
                    .await;
            }
            let send = |url, messages| call(class, provider, wire.model, url, request(messages));

            let limited = send(broker.uri(), vec![user()]).await;
            assert_eq!(limited.unwrap_err(), Failed::Limited, "{case}");

            let end = wire.tool_call.find("\n\n").unwrap() + 2;
            let cut = super::super::stream_fixture::cut(wire.tool_call[..end].to_owned()).await;
            let cut = send(cut, vec![user()]).await;
            assert_eq!(cut.unwrap_err(), Failed::Cut, "{case}");

            let called = send(broker.uri(), vec![user()])
                .await
                .unwrap_or_else(|failed| panic!("{case}: {failed:?}"));
            let calls: Vec<_> = called
                .content
                .iter()
                .filter_map(|part| match part {
                    GeneratedPart::ToolCall {
                        tool_call_id,
                        tool_name,
                        input,
                        ..
                    } => Some((tool_call_id.clone(), tool_name.as_str(), input.clone())),
                    _ => None,
                })
                .collect();
            let [(id, "bash", input)] = calls.as_slice() else {
                panic!("{case}: {calls:?}");
            };
            assert_eq!(*input, json!({"command":"cat notes.md"}), "{case}");
            assert_eq!(
                (called.usage.input_tokens, called.usage.output_tokens),
                (7, 3),
                "{case}"
            );

            let result = ModelMessage::Tool {
                content: vec![ToolContentPart::ToolResult {
                    tool_call_id: id.clone(),
                    tool_name: "bash".into(),
                    output: ToolResultOutput::Text {
                        value: "file.txt".into(),
                    },
                    provider_options: None,
                }],
                provider_options: None,
            };
            let history = vec![user(), assistant(&called.content), result];
            let answered = send(broker.uri(), history)
                .await
                .unwrap_or_else(|failed| panic!("{case}: {failed:?}"));
            assert_eq!(answered.text(), "done", "{case}");

            // Each call was reserved in its own class, for the transport the broker claims.
            let reserved = studio.received_requests().await.unwrap();
            assert_eq!(reserved.len(), 4, "{case}");
            for reserved in &reserved {
                let body: Value = serde_json::from_slice(&reserved.body).unwrap();
                assert_eq!(body["capability"], "budget.reserve", "{case}");
                let arguments = &body["arguments"];
                let coding = class != Class::Chat;
                assert_eq!(arguments["class"] == "coding", coding, "{case}");
                let marked = class == Class::Chosen;
                assert_eq!(arguments["codingModel"] == true, marked, "{case}");
                assert_eq!(arguments["provider"], wire.transport, "{case}");
                assert_eq!(arguments["modelId"], wire.model, "{case}");
            }
            // Each call used Studio's permit and output limit, on a path the relay carries.
            let sent = broker.received_requests().await.unwrap();
            assert_eq!(sent.len(), 3, "{case}");
            for sent in &sent {
                let query = sent.url.query().map(|query| format!("?{query}"));
                let target = format!("{}{}", sent.url.path(), query.unwrap_or_default());
                assert!(crate::model_relay::allowed_path(&target), "{case} {target}");
                let permit = format!("Bearer {}", "p".repeat(64));
                assert_eq!(sent.headers["authorization"], permit.as_str(), "{case}");
                let body = String::from_utf8_lossy(&sent.body);
                assert!(body.contains(":512"), "{case} {body}");
                assert!(!body.contains("AWS_"), "{case}");
            }
            let first = String::from_utf8_lossy(&sent[0].body);
            let last = String::from_utf8_lossy(&sent[2].body);
            for part in ["cat notes.md", "file.txt", wire.replayed] {
                assert!(!first.contains(part), "{case} {part}: {first}");
                assert!(last.contains(part), "{case} {part}: {last}");
            }
        }
    }

    // A model the relay does not carry: the member reads a sentence of Hamster, not the
    // transport's cause, and nothing is reserved.
    studio.reset().await;
    let refused = call(
        Class::Coding,
        ModelProvider::Vertex,
        "gemini-other",
        broker.uri(),
        request(vec![user()]),
    )
    .await;
    let expected = format!("{:?}", Failure::End(CODING_NOT_SENDABLE.into()));
    assert_eq!(refused.unwrap_err(), Failed::Other(expected));
    assert!(studio.received_requests().await.unwrap().is_empty());
}

/// The session shows why a call failed, never the provider's own words.
#[test]
fn a_coding_failure_keeps_its_reason_in_plain_words() {
    use system_model_federation as class;
    let shown = |status, class: &str| {
        let answer = ModelError::ApiCall {
            provider: "openrouter.chat".into(),
            status,
            message: "sk-secret".into(),
            body: "sk-secret".into(),
            data: Some(json!({"error":{"class":class,"message":"sk-secret"}})),
            retryable: None,
        };
        match coding_failure(broker_error(answer, true)) {
            CodingFailure::Failed(error) => hosted::classify(error),
            CodingFailure::Unavailable(why) => Failure::Transient(why),
        }
    };
    for (status, class, part) in [
        (502, class::CLASS_PROVIDER, "having problems"),
        (502, class::CLASS_OTHER, "did not accept"),
        (502, class::CLASS_BUSY, "busy"),
        (503, "", "unavailable"),
        (502, "", "status 502"),
    ] {
        let Failure::Transient(why) = shown(status, class) else {
            panic!("{status} {class} is sent again");
        };
        assert!(why.contains(part) && !why.contains("secret"), "{why}");
    }
    for (class, part) in [
        (class::CLASS_CREDIT, "out of credit"),
        (class::CLASS_KEY, "key"),
        (class::CLASS_MODEL_NOT_FOUND, "no longer offered"),
    ] {
        let Failure::End(why) = shown(502, class) else {
            panic!("{class} ends the session");
        };
        assert!(why.contains(part) && !why.contains("secret"), "{why}");
        assert!(why.contains("Settings → Personal → Inference"), "{why}");
    }
}
