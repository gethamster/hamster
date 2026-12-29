use super::*;
use crate::contract::Route;
use serde_json::json;

#[test]
fn provider_requests_reject_external_state_tools_and_uncapped_generation() {
    let valid =
        json!({"model":"gpt-test","input":"hi","stream":true,"max_output_tokens":12,"store":false});
    assert!(policy::inspect("openai.responses", &serde_json::to_vec(&valid).unwrap()).is_ok());
    for patch in [
        json!({"previous_response_id":"other-tenant"}),
        json!({"background":true}),
        json!({"tools":[{"type":"web_search"}]}),
        json!({"max_output_tokens":0}),
        json!({"store":true}),
        json!({"input":[{"type":"input_image","image_url":"https://private"}]}),
    ] {
        let mut input = valid.clone();
        input
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(
            policy::inspect("openai.responses", &serde_json::to_vec(&input).unwrap()).is_err(),
            "{input}"
        );
    }
}

#[test]
fn native_search_is_a_separate_admission_and_never_admits_other_hosted_tools() {
    let base = json!({"model":"gpt-test","input":"hi","stream":true,
        "max_output_tokens":12,"store":false,"tools":[{"type":"web_search"}]});
    let inspect = |value: &serde_json::Value| {
        policy::inspect_web("openai.responses", &serde_json::to_vec(value).unwrap())
    };
    assert!(inspect(&base).unwrap().1);
    assert!(policy::inspect("openai.responses", &serde_json::to_vec(&base).unwrap()).is_err());
    for tool in [
        json!({"type":"computer_use_preview"}),
        json!({"type":"file_search","vector_store_ids":["other"]}),
        json!({"type":"mcp","server_url":"https://private"}),
        json!({"type":"web_search","file_url":"https://private"}),
    ] {
        let mut body = base.clone();
        body["tools"] = json!([tool]);
        assert!(inspect(&body).is_err(), "{body}");
    }
    let claude = json!({"model":"claude-test","messages":[],"stream":true,"max_tokens":12,
        "tools":[{"type":"web_search_20250305","name":"web_search","max_uses":20}]});
    assert!(
        policy::inspect_web("anthropic.messages", &serde_json::to_vec(&claude).unwrap())
            .unwrap()
            .1
    );
    let mut no_tool = base;
    no_tool["tools"] = json!([]);
    no_tool["input"] = json!([{"type":"web_search_call","id":"s1","status":"completed","action":{"type":"search","query":"past question"}}]);
    assert!(!inspect(&no_tool).unwrap().1);

    let mut openrouter = json!({"model":"any/model","messages":[],"stream":true,"max_completion_tokens":12,"stream_options":{"include_usage":true},
        "tools":[{"type":"openrouter:web_search","parameters":{"engine":"exa","max_results":10,"max_characters":1000,"max_uses":20}}]});
    assert!(
        policy::inspect_web("openrouter.chat", &serde_json::to_vec(&openrouter).unwrap())
            .unwrap()
            .1
    );
    assert!(policy::inspect("openrouter.chat", &serde_json::to_vec(&openrouter).unwrap()).is_err());
    openrouter["tools"][0]["parameters"]["engine"] = json!("auto");
    assert!(
        policy::inspect_web("openrouter.chat", &serde_json::to_vec(&openrouter).unwrap()).is_err()
    );
    openrouter["tools"][0]["type"] = json!("openrouter:web_fetch");
    assert!(
        policy::inspect_web("openrouter.chat", &serde_json::to_vec(&openrouter).unwrap()).is_err()
    );
}

#[test]
fn native_history_rejects_nested_remote_content() {
    for (route, block) in [
        (
            "anthropic.messages",
            json!({"type":"web_search_tool_result","tool_use_id":"s1","content":[{"type":"text","file_url":"https://private/file"}]}),
        ),
        (
            "anthropic.messages",
            json!({"type":"web_search_tool_result","tool_use_id":"s1","content":[{"type":"web_search_result","title":"Rust","url":"https://rust-lang.org","encrypted_content":{"file_url":"https://private/file"}}]}),
        ),
        (
            "anthropic.messages",
            json!({"type":"server_tool_use","id":"s1","name":"web_search","input":{"query":"Rust","image_url":"https://private/image"}}),
        ),
        (
            "openai.responses",
            json!({"type":"web_search_call","id":"s1","status":"completed","action":{"type":"search","query":"Rust","file_url":"https://private/file"}}),
        ),
        (
            "openrouter.chat",
            json!({"type":"url_citation","url_citation":{"url":"https://rust-lang.org","title":"Rust","content":{"file_url":"https://private/file"}}}),
        ),
    ] {
        let body = match route {
            "anthropic.messages" => {
                json!({"model":"claude-test","messages":[{"role":"assistant","content":[block]}],"stream":true,"max_tokens":12})
            }
            "openrouter.chat" => {
                json!({"model":"any/model","messages":[{"role":"assistant","content":"Rust","annotations":[block]}],"stream":true,"max_completion_tokens":12,"stream_options":{"include_usage":true}})
            }
            _ => {
                json!({"model":"gpt-test","input":[block],"stream":true,"store":false,"max_output_tokens":12})
            }
        };
        assert!(
            policy::inspect_web(route, &serde_json::to_vec(&body).unwrap()).is_err(),
            "{body}"
        );
    }
}

#[test]
fn native_history_keeps_text_citations_readable_without_enabling_search() {
    for (route, body) in [
        (
            "anthropic.messages",
            json!({"model":"claude-test","stream":true,"max_tokens":12,"messages":[{"role":"assistant","content":[
                {"type":"server_tool_use","id":"s1","name":"web_search","input":{"query":"Rust"}},
                {"type":"web_search_tool_result","tool_use_id":"s1","content":[{"type":"web_search_result","title":"Rust","url":"https://rust-lang.org","encrypted_content":"opaque","page_age":null}]},
                {"type":"web_search_tool_result","tool_use_id":"s2","content":{"type":"web_search_tool_result_error","error_code":"max_uses_exceeded"}}
            ]}]}),
        ),
        (
            "openai.responses",
            json!({"model":"gpt-test","stream":true,"store":false,"max_output_tokens":12,"input":[
                {"type":"web_search_call","id":"s1","status":"completed","action":{"type":"search","queries":["Rust"],"sources":[{"type":"url","url":"https://rust-lang.org"}]}},
                {"type":"web_search_call","id":"s2","status":"completed","action":{"type":"open_page","url":"https://rust-lang.org"}},
                {"type":"web_search_call","id":"s3","status":"completed","action":{"type":"find_in_page","url":"https://rust-lang.org","pattern":"Rust"}},
                {"type":"url_citation","url":"https://rust-lang.org","title":"Rust","start_index":0,"end_index":4}
            ]}),
        ),
        (
            "openrouter.chat",
            json!({"model":"any/model","stream":true,"stream_options":{"include_usage":true},"max_completion_tokens":12,"messages":[{"role":"assistant","content":"Rust","annotations":[{"type":"url_citation","url_citation":{"url":"https://rust-lang.org","title":"Rust","content":"Rust","start_index":0,"end_index":4}}]}]}),
        ),
    ] {
        assert!(
            !policy::inspect_web(route, &serde_json::to_vec(&body).unwrap())
                .unwrap()
                .1
        );
    }
}

#[test]
fn native_search_options_are_bounded_and_route_specific() {
    let base = json!({"model":"claude-test","messages":[],"stream":true,"max_tokens":12,
        "tools":[{"type":"web_search_20250305","name":"web_search","max_uses":20}]});
    for uses in [
        json!(0),
        json!(21),
        json!(-1),
        json!(1.5),
        json!("20"),
        json!(null),
    ] {
        let mut body = base.clone();
        body["tools"][0]["max_uses"] = uses;
        assert!(
            policy::inspect_web("anthropic.messages", &serde_json::to_vec(&body).unwrap()).is_err(),
            "{body}"
        );
    }
    for uses in [1, 20] {
        let mut body = base.clone();
        body["tools"][0]["max_uses"] = json!(uses);
        assert!(
            policy::inspect_web("anthropic.messages", &serde_json::to_vec(&body).unwrap()).is_ok()
        );
    }
    for key in ["filters", "user_location", "parameters"] {
        let mut body = base.clone();
        body["tools"][0][key] = json!({"file_url":"https://private/file"});
        assert!(
            policy::inspect_web("anthropic.messages", &serde_json::to_vec(&body).unwrap()).is_err(),
            "{body}"
        );
    }
}

#[test]
fn openrouter_search_keeps_every_parameter_except_uses_exact() {
    let base = json!({"model":"particle-ai/particle-1","messages":[],"stream":true,
        "stream_options":{"include_usage":true},"max_completion_tokens":12,
        "tools":[{"type":"openrouter:web_search","parameters":{
            "engine":"exa","max_results":10,"max_characters":1000,"max_uses":1}}]});
    let inspect = |body: &serde_json::Value| {
        policy::inspect_web("openrouter.chat", &serde_json::to_vec(body).unwrap())
    };
    for uses in 1..=20 {
        let mut body = base.clone();
        body["tools"][0]["parameters"]["max_uses"] = json!(uses);
        assert!(inspect(&body).unwrap().1);
    }
    for uses in [
        json!(0),
        json!(21),
        json!(-1),
        json!(1.5),
        json!("1"),
        json!(null),
    ] {
        let mut body = base.clone();
        body["tools"][0]["parameters"]["max_uses"] = uses;
        assert!(inspect(&body).is_err(), "{body}");
    }
    for (field, value) in [
        ("engine", json!("auto")),
        ("max_results", json!(9)),
        ("max_results", json!(11)),
        ("max_characters", json!(999)),
        ("max_characters", json!(1001)),
        ("extra", json!(true)),
    ] {
        let mut body = base.clone();
        body["tools"][0]["parameters"][field] = value;
        assert!(inspect(&body).is_err(), "{body}");
    }
    for field in ["engine", "max_results", "max_characters", "max_uses"] {
        let mut body = base.clone();
        body["tools"][0]["parameters"]
            .as_object_mut()
            .unwrap()
            .remove(field);
        assert!(inspect(&body).is_err(), "missing {field}");
    }
}

#[test]
fn service_headers_reject_duplicate_and_malformed_credentials() {
    let mut headers = axum::http::HeaderMap::new();
    assert!(proxy::bearer(&headers, "authorization").is_err());
    headers.insert("authorization", "Bearer abc".parse().unwrap());
    assert_eq!(proxy::bearer(&headers, "authorization").unwrap(), "abc");
    headers.append("authorization", "Bearer def".parse().unwrap());
    assert!(proxy::bearer(&headers, "authorization").is_err());
}

use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{header, method, path},
};

pub(crate) struct Fixture {
    pub(crate) broker: Broker,
    pub(crate) studio: MockServer,
    pub(crate) upstream: MockServer,
    call: Uuid,
    connection: Uuid,
}
impl Fixture {
    pub(crate) async fn new() -> Self {
        let studio = MockServer::start().await;
        let upstream = MockServer::start().await;
        let connection = Uuid::new_v4();
        let call = Uuid::new_v4();
        let mut tenant = super::config::Tenant::fixture("one", studio.uri());
        tenant
            .binding
            .connections
            .push(super::config::ConnectionBinding {
                platform_funded: false,
                id: connection,
                revision: 1,
                route: Route::OpenAiResponses,
                models: vec!["gpt-test".to_owned()],
                endpoint: format!("{}/v1/responses", upstream.uri()),
                source: super::config::SourceBinding::Fixed,
            });
        tenant
            .sources
            .push(Arc::new(super::config::CredentialSource::Fixed));
        Self {
            broker: Broker {
                telemetry: Default::default(),
                state: Arc::new(std::sync::RwLock::new(Arc::new(super::reload::State {
                    table: Arc::new(super::config::Table {
                        inputs: Default::default(),
                        tenants: vec![Arc::new(tenant)],
                        skipped: Vec::new(),
                    }),
                    rejected_sha256: None,
                }))),
                runtime: Arc::new(super::reload::Runtime::new(None)),
                client: reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .unwrap(),
            },
            studio,
            upstream,
            call,
            connection,
        }
    }
    pub(crate) fn lease(&self) -> serde_json::Value {
        json!({"tenant_id":"one","call_id":self.call,"lease_id":Uuid::new_v4(),"organization_id":Uuid::new_v4(),"actor_id":Uuid::new_v4(),"conversation_id":Uuid::new_v4(),"session_id":"session","invocation_id":null,"provider":"openai.responses","model_id":"gpt-test","connection_id":self.connection,"connection_revision":1,"budget_kind":"bounded_calls","deadline_unix_ms":super::proxy::now_ms()+60_000,"max_input_bytes":1024,"max_output_bytes":4096,"max_output_tokens":12})
    }
    pub(crate) async fn claim(&self, lease: serde_json::Value) {
        Mock::given(method("POST"))
            .and(path("/internal/models/claim"))
            .and(header("authorization", "Bearer authority-only"))
            .respond_with(ResponseTemplate::new(200).set_body_json(lease))
            .expect(1)
            .mount(&self.studio)
            .await;
    }
    pub(crate) async fn completion(&self) {
        Mock::given(path("/internal/models/complete"))
            .and(header("authorization", "Bearer authority-only"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"settled":true})))
            .mount(&self.studio)
            .await;
    }
    pub(crate) async fn upstream(&self, body: &str) {
        Mock::given(path("/v1/responses"))
            .and(header("authorization", "Bearer test-provider-token"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
            .mount(&self.upstream)
            .await;
    }
    pub(crate) fn request(&self) -> Request<Body> {
        request_as("one")
    }
    /// The settlement the broker posted for this fixture's call. A relayed body settles in
    /// the relay's own task after the body ends, so this waits for that request. A test
    /// must not end before it: wiremock pools its servers, so a settlement still in
    /// flight would land on a later test's server and show up as a stray request there.
    pub(crate) async fn receipt(&self) -> serde_json::Value {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Some(request) = self
                    .studio
                    .received_requests()
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|r| r.url.path() == "/internal/models/complete")
                {
                    break serde_json::from_slice(&request.body).unwrap();
                }
                // Polls without spinning a core beside the settlement it waits for.
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the broker settled the call")
    }
}

/// The only tenant of a fixture's broker, to change before the broker serves a request.
pub(crate) fn only_tenant(broker: &mut Broker) -> &mut super::config::Tenant {
    let state = Arc::get_mut(&mut broker.state).unwrap().get_mut().unwrap();
    let table = &mut Arc::get_mut(state).unwrap().table;
    Arc::get_mut(&mut Arc::get_mut(table).unwrap().tenants[0]).unwrap()
}

/// A local address nothing listens on, so a connection to it is refused. It is fixed and
/// below the ephemeral range, which no test server bound to port 0 is ever given. Binding
/// and dropping a listener instead frees an ephemeral port that a server another test
/// starts meanwhile can take, and the request meant to be refused reaches that test.
pub(crate) const REFUSED: &str = "127.0.0.1:1";
use sha2::Digest;
pub(crate) const TERMINAL: &str = "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":2,\"output_tokens\":3}}}\n\n";
const CHAT_REPLY: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n";

#[tokio::test]
async fn compatible_endpoint_streams_chat_and_responses_and_settles_customer_usage() {
    for chat in [true, false] {
        let mut f = Fixture::new().await;
        only_tenant(&mut f.broker).binding.allow_loopback_endpoints = true;
        let mut lease = f.lease();
        lease["provider_credential"] = json!("endpoint-only-key");
        lease["provider_endpoint"] = json!(format!("{}/v1", f.upstream.uri()));
        let mut request = f.request();
        request
            .headers_mut()
            .insert("x-model-endpoint-capable", "1".parse().unwrap());
        let (path, body) = if chat {
            lease["provider"] = json!("openai.chat");
            *request.uri_mut() = "/openai/v1/chat/completions".parse().unwrap();
            *request.body_mut() = Body::from(json!({"model":"gpt-test","messages":[{"role":"user","content":"hello"}],"stream":true,"max_completion_tokens":12,"stream_options":{"include_usage":true}}).to_string());
            (
                "/v1/chat/completions",
                "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n",
            )
        } else {
            ("/v1/responses", TERMINAL)
        };
        f.claim(lease).await;
        f.completion().await;
        Mock::given(method("POST"))
            .and(wiremock::matchers::path(path))
            .and(header("authorization", "Bearer endpoint-only-key"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
            .expect(1)
            .mount(&f.upstream)
            .await;
        let response = f.broker.clone().router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(to_bytes(response.into_body(), 8192).await.unwrap(), body);
        let receipt = f.receipt().await;
        assert_eq!(receipt["outcome"], "completed");
        assert_eq!(receipt["input_tokens"], 2);
        assert_eq!(receipt["output_tokens"], 3);
        let requests = f.upstream.received_requests().await.unwrap();
        assert!(
            requests[0]
                .headers
                .get("x-model-service-authorization")
                .is_none()
        );
        assert!(
            requests[0]
                .headers
                .get("x-model-endpoint-capable")
                .is_none()
        );
    }
}

/// An agent from before it placed the identifier itself sends the harness's option name. The
/// call goes through: OpenAI gets its own field name, and a compatible server gets none.
#[tokio::test]
async fn an_older_agents_safety_identifier_never_refuses_the_call() {
    let digest = "a".repeat(64);
    let tools = r#""tools":[{"type":"function","name":"b","parameters":{"z":1,"a":2}}]"#;
    let chat_tools =
        r#""tools":[{"type":"function","function":{"name":"b","parameters":{"z":1,"a":2}}}]"#;
    for name in ["safetyIdentifier", "safety_identifier"] {
        for (chat, endpoint) in [(true, true), (false, true), (false, false)] {
            let mut f = Fixture::new().await;
            only_tenant(&mut f.broker).binding.allow_loopback_endpoints = true;
            let mut lease = f.lease();
            let mut request = f.request();
            if endpoint {
                lease["provider_credential"] = json!("endpoint-only-key");
                lease["provider_endpoint"] = json!(format!("{}/v1", f.upstream.uri()));
                request
                    .headers_mut()
                    .insert("x-model-endpoint-capable", "1".parse().unwrap());
            }
            let (path, reply, rest) = if chat {
                lease["provider"] = json!("openai.chat");
                *request.uri_mut() = "/openai/v1/chat/completions".parse().unwrap();
                (
                    "/v1/chat/completions",
                    CHAT_REPLY,
                    format!(
                        r#""model":"gpt-test","messages":[{{"role":"user","content":"hello"}}],{chat_tools},"stream":true,"max_completion_tokens":12,"stream_options":{{"include_usage":true}}"#
                    ),
                )
            } else {
                (
                    "/v1/responses",
                    TERMINAL,
                    format!(
                        r#""model":"gpt-test","input":"hello",{tools},"stream":true,"max_output_tokens":12,"store":false"#
                    ),
                )
            };
            *request.body_mut() = Body::from(format!(r#"{{"{name}":"{digest}",{rest}}}"#));
            f.claim(lease).await;
            f.completion().await;
            Mock::given(method("POST"))
                .and(wiremock::matchers::path(path))
                .respond_with(ResponseTemplate::new(200).set_body_raw(reply, "text/event-stream"))
                .mount(&f.upstream)
                .await;
            let response = f.broker.clone().router().oneshot(request).await.unwrap();
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "{name} chat={chat} endpoint={endpoint}"
            );
            to_bytes(response.into_body(), 8192).await.unwrap();
            f.receipt().await;
            let sent = f.upstream.received_requests().await.unwrap()[0]
                .body
                .clone();
            let sent = String::from_utf8(sent).unwrap();
            // The tool schema reaches the model exactly as the agent wrote it.
            assert!(sent.contains(r#"{"z":1,"a":2}"#), "{sent}");
            assert!(!sent.contains("safetyIdentifier"), "{sent}");
            let body: serde_json::Value = serde_json::from_str(&sent).unwrap();
            if endpoint {
                assert!(!sent.contains(&digest), "{sent}");
            } else {
                assert_eq!(body["safety_identifier"], digest);
            }
        }
    }
}

/// A conversation of three messages, with a tool call in the second and reasoning before it, as
/// the agent sends it with the fourth. OpenAI reads it as it is.
const EARLIER_ITEMS: &str = r#"[{"role":"user","content":[{"type":"input_text","text":"one"}]},{"role":"assistant","content":[{"type":"output_text","text":"first"}]},{"role":"user","content":[{"type":"input_text","text":"two"}]},{"type":"reasoning","summary":[{"type":"summary_text","text":"I need"},{"type":"summary_text","text":"the time"}],"encrypted_content":""},{"type":"function_call","call_id":"c1","name":"clock","arguments":"{\"z\":1, \"a\":2}"},{"type":"function_call_output","call_id":"c1","output":"noon"},{"role":"assistant","content":[{"type":"output_text","text":"noon"}],"phase":"final_answer"},{"role":"user","content":[{"type":"input_text","text":"three"}]}]"#;

/// The rules by which llama.cpp's `server-chat.cpp` takes an input item. It refuses the whole
/// call for one item it cannot name.
fn llama_cpp_takes(item: &serde_json::Value) -> bool {
    let text = |value: &serde_json::Value| value["text"].is_string();
    match (item["role"].as_str(), item["type"].as_str()) {
        (Some("user" | "system" | "developer"), _) => {
            item["content"].is_string() || item["content"].is_array()
        }
        (Some("assistant"), Some("message")) => item["content"]
            .as_array()
            .is_some_and(|parts| parts.iter().all(text)),
        (None, Some("function_call")) => ["arguments", "call_id", "name"]
            .iter()
            .all(|name| item[*name].is_string()),
        (None, Some("function_call_output")) => item["call_id"].is_string(),
        (None, Some("reasoning")) => {
            item["summary"].is_array()
                && item["content"].as_array().is_some_and(|c| !c.is_empty())
                && text(&item["content"][0])
        }
        _ => false,
    }
}

/// A conversation goes on after its first message on a server that only speaks OpenAI's API:
/// each earlier item says what it is. OpenAI itself gets the same request as before.
#[tokio::test]
async fn a_compatible_server_can_read_every_earlier_item() {
    for endpoint in [true, false] {
        let mut f = Fixture::new().await;
        only_tenant(&mut f.broker).binding.allow_loopback_endpoints = true;
        let mut lease = f.lease();
        // Studio's claim takes the size of the body the broker sends.
        lease["max_input_bytes"] = json!(4096);
        let mut request = f.request();
        if endpoint {
            lease["provider_credential"] = json!("endpoint-only-key");
            lease["provider_endpoint"] = json!(format!("{}/v1", f.upstream.uri()));
            request
                .headers_mut()
                .insert("x-model-endpoint-capable", "1".parse().unwrap());
        }
        let wrote = format!(
            r#"{{ "store":false,"stream":true,"max_output_tokens":12,"tools":[{{"type":"function","name":"clock","parameters":{{"z":1,"a":2}}}}],"input":{EARLIER_ITEMS},"model":"gpt-test"}}"#
        );
        *request.body_mut() = Body::from(wrote.clone());
        f.claim(lease).await;
        f.completion().await;
        Mock::given(method("POST"))
            .and(wiremock::matchers::path("/v1/responses"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(TERMINAL, "text/event-stream"))
            .mount(&f.upstream)
            .await;
        let response = f.broker.clone().router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        to_bytes(response.into_body(), 8192).await.unwrap();
        f.receipt().await;
        let sent = f.upstream.received_requests().await.unwrap()[0]
            .body
            .clone();
        let sent = String::from_utf8(sent).unwrap();
        if !endpoint {
            assert_eq!(sent, wrote);
            continue;
        }
        assert!(sent.contains(r#"{"z":1,"a":2}"#), "{sent}");
        let body: serde_json::Value = serde_json::from_str(&sent).unwrap();
        let items = body["input"].as_array().unwrap();
        for item in items {
            assert!(llama_cpp_takes(item), "{item}");
        }
        let mut expected: serde_json::Value = serde_json::from_str(EARLIER_ITEMS).unwrap();
        expected[1]["type"] = json!("message");
        expected[6]["type"] = json!("message");
        expected[3] = json!({"type":"reasoning","summary":[],"content":[{"type":"reasoning_text","text":"I need\nthe time"}]});
        assert_eq!(body["input"], expected);
    }
}

/// An ordinary OpenAI or OpenRouter connection gets the very bytes the agent wrote: the
/// broker rewrites a body only to place an identifier that would refuse the call.
#[tokio::test]
async fn an_ordinary_connection_gets_the_request_byte_for_byte() {
    let digest = "a".repeat(64);
    let openai = r#""store":false,  "stream":true,"max_output_tokens":12,"input":"hello","tools":[{"type":"function","name":"b","parameters":{"z":1,"a":2}}],"model":"gpt-test""#;
    for (route, path, sent) in [
        (Route::OpenAiResponses, "/openai/v1/responses", format!("{{ {openai}}}")),
        (
            Route::OpenAiResponses,
            "/openai/v1/responses",
            format!(r#"{{ "safety_identifier":"{digest}",{openai}}}"#),
        ),
        (
            Route::OpenRouter,
            "/openrouter/v1/chat/completions",
            r#"{ "stream_options":{"include_usage":true},  "stream":true,"max_completion_tokens":12,"tools":[{"type":"function","function":{"name":"b","parameters":{"z":1,"a":2}}}],"messages":[{"role":"user","content":"hello"}],"model":"gpt-test"}"#.into(),
        ),
    ] {
        let mut f = Fixture::new().await;
        let mut lease = f.lease();
        let mut reply = TERMINAL;
        if matches!(route, Route::OpenRouter) {
            lease["provider"] = json!("openrouter.chat");
            reply = CHAT_REPLY;
        }
        only_tenant(&mut f.broker).binding.connections[0].route = route;
        f.claim(lease).await;
        f.completion().await;
        f.upstream(reply).await;
        let mut request = f.request();
        *request.uri_mut() = path.parse().unwrap();
        *request.body_mut() = Body::from(sent.clone());
        let response = f.broker.clone().router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{sent}");
        to_bytes(response.into_body(), 8192).await.unwrap();
        f.receipt().await;
        let received = f.upstream.received_requests().await.unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(String::from_utf8_lossy(&received[0].body), sent);
    }
}

/// Placing the identifier must not hide a repeated key from the strict check.
#[tokio::test]
async fn a_repeated_safety_identifier_is_still_refused() {
    let f = Fixture::new().await;
    for body in [
        r#"{"safetyIdentifier":"a","safetyIdentifier":"b","model":"gpt-test","input":"hello","stream":true,"max_output_tokens":12,"store":false}"#,
        r#"{"safetyIdentifier":"a","model":"other","model":"gpt-test","input":"hello","stream":true,"max_output_tokens":12,"store":false}"#,
    ] {
        let mut request = f.request();
        *request.body_mut() = Body::from(body);
        let response = f.broker.clone().router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    assert!(f.upstream.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn hosted_endpoint_cannot_reach_loopback_and_settles_without_sending() {
    let f = Fixture::new().await;
    let mut lease = f.lease();
    lease["provider_credential"] = json!("endpoint-only-key");
    lease["provider_endpoint"] = json!(format!("{}/v1", f.upstream.uri()));
    f.claim(lease).await;
    f.completion().await;
    let mut request = f.request();
    request
        .headers_mut()
        .insert("x-model-endpoint-capable", "1".parse().unwrap());
    let response = f.broker.clone().router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(f.receipt().await["outcome"], "failed");
    assert!(f.upstream.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn endpoint_capabilities_require_the_tenants_studio_authority() {
    let f = Fixture::new().await;
    for (token, status) in [
        ("wrong", StatusCode::UNAUTHORIZED),
        ("authority-only", StatusCode::OK),
    ] {
        let response = f
            .broker
            .clone()
            .router()
            .oneshot(
                Request::builder()
                    .uri("/capabilities")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
        if status == StatusCode::OK {
            let value: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap())
                    .unwrap();
            assert_eq!(
                value["openaiCompatible"]["transports"],
                json!(["chat", "responses"])
            );
        }
    }
}

#[tokio::test]
async fn endpoint_models_are_bounded_and_redirects_never_forward_the_key() {
    let mut f = Fixture::new().await;
    only_tenant(&mut f.broker).binding.allow_loopback_endpoints = true;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", "Bearer endpoint-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[
            {"id":"local/model:1"},
            {"id":"bad model"},
            {"id":"llama","meta":{"n_ctx":40960,"n_ctx_train":131072}},
            {"id":"vllm","max_model_len":131072},
            {"id":"absurd","max_model_len":0},
        ]})))
        .expect(1)
        .mount(&f.upstream)
        .await;
    Mock::given(method("GET"))
        .and(path("/redirect/models"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/stolen", f.studio.uri())),
        )
        .expect(1)
        .mount(&f.upstream)
        .await;
    for base in ["v1", "redirect"] {
        let request = Request::builder()
            .method("POST")
            .uri("/endpoints/models")
            .header("authorization", "Bearer authority-only")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"base_url":format!("{}/{base}", f.upstream.uri()),"api_key":"endpoint-key"})
                    .to_string(),
            ))
            .unwrap();
        let response = f.broker.clone().router().oneshot(request).await.unwrap();
        assert_eq!(
            response.status(),
            if base == "v1" {
                StatusCode::OK
            } else {
                StatusCode::BAD_GATEWAY
            }
        );
        if base == "v1" {
            let value: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap())
                    .unwrap();
            assert_eq!(
                value,
                json!({"models":[
                    {"id":"local/model:1","name":"local/model:1"},
                    {"id":"llama","name":"llama","contextWindowTokens":40960},
                    {"id":"vllm","name":"vllm","contextWindowTokens":131072},
                    {"id":"absurd","name":"absurd"},
                ]})
            );
        }
    }
    assert!(f.studio.received_requests().await.unwrap().is_empty());
}

#[test]
fn endpoint_configuration_keeps_models_and_credentials_bound_to_the_tenant() {
    let authority = std::path::Path::new("/run/studio-authority");
    let key = std::path::Path::new("/run/endpoint-key");
    let mut value = config_value(authority);
    value["tenants"][0]["connections"][0]
        .as_object_mut()
        .unwrap()
        .remove("federation");
    value["tenants"][0]["connections"][0]["endpoint"] =
        json!({"base_url":"https://models.example/v1","api_key_file":key,"transport":"chat"});
    value.as_object_mut().unwrap().remove("google_subject");
    value.as_object_mut().unwrap().remove("google_email");
    value["tenants"][0]["connections"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id":Uuid::new_v4(), "revision":1, "verified":true,
            "models":["us.anthropic.claude-sonnet-4-6"], "bedrock":{"region":"us-west-2"}
        }));
    let config = config::Config::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(config.authority_files().contains(key));
    let authorities = [
        (
            authority.to_owned(),
            Ok(zeroize::Zeroizing::new(
                "studio-authority-for-endpoint-tests".into(),
            )),
        ),
        (
            key.to_owned(),
            Ok(zeroize::Zeroizing::new("endpoint-key".into())),
        ),
    ]
    .into();
    let checked = config.validate(&authorities, None).unwrap();
    assert!(checked.skipped.is_empty());
    assert!(checked.bindings[0].connections[1].platform_funded);
    value["tenants"][0]["connections"][0]["bedrock"] = json!({"region":"us-west-2"});
    let mixed = config::Config::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
    assert!(
        mixed
            .validate(&authorities, None)
            .unwrap()
            .bindings
            .is_empty()
    );
    let connection = &checked.bindings[0].connections[0];
    assert!(!connection.platform_funded);
    assert_eq!(connection.route, Route::OpenAiChat);
    assert_eq!(connection.models, ["gpt-test"]);
    assert_eq!(
        connection.endpoint,
        "https://models.example/v1/chat/completions"
    );
}

#[tokio::test]
async fn native_search_requires_studios_permission_before_provider_dispatch() {
    for enabled in [false, true] {
        let f = Fixture::new().await;
        let mut lease = f.lease();
        // Absent is the response from the previous Studio interface.
        if enabled {
            lease["web_search"] = json!(true);
        }
        f.claim(lease).await;
        f.completion().await;
        f.upstream(TERMINAL).await;
        let mut request = f.request();
        *request.body_mut() = Body::from(
            json!({"model":"gpt-test","input":"Search for Rust",
            "stream":true,"store":false,"max_output_tokens":12,"tools":[{"type":"web_search"}]})
            .to_string(),
        );
        let response = f.broker.clone().router().oneshot(request).await.unwrap();
        assert_eq!(
            response.status(),
            if enabled {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            }
        );
        let _ = to_bytes(response.into_body(), 8192).await.unwrap();
        f.receipt().await;
        assert_eq!(
            f.upstream.received_requests().await.unwrap().len(),
            usize::from(enabled)
        );
        let requests = f.studio.received_requests().await.unwrap();
        let claim = requests
            .iter()
            .find(|request| request.url.path() == "/internal/models/claim")
            .unwrap();
        let claim: serde_json::Value = serde_json::from_slice(&claim.body).unwrap();
        assert_eq!(claim["web_search_capable"], true);
    }
}

#[tokio::test]
async fn real_http_flow_claims_once_strips_credentials_and_settles_verified_usage() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    f.upstream(TERMINAL).await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 8192).await.unwrap(),
        TERMINAL
    );
    let receipt = f.receipt().await;
    let requests = f.studio.received_requests().await.unwrap();
    let claim: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(claim["tenant_id"], "one");
    assert_eq!(claim["permit"], "opaque-permit");
    // An ordinary call keeps the old claim shape for Studio releases without web support.
    assert!(claim.get("web_search_capable").is_none());
    assert!(claim.get("endpoint_capable").is_none());
    assert_eq!(claim["wire_sha256"].as_str().unwrap().len(), 64);
    assert_eq!(receipt["outcome"], "completed");
    assert_eq!(receipt["input_tokens"], 2);
    assert_eq!(receipt["output_tokens"], 3);
    let requests = f.upstream.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0]
            .headers
            .get("x-model-service-authorization")
            .is_none()
    );
    assert!(!String::from_utf8_lossy(&requests[0].body).contains("opaque-permit"));
}

#[tokio::test]
async fn mismatched_connection_revision_denies_before_credential_or_upstream_access_and_settles() {
    let f = Fixture::new().await;
    let mut lease = f.lease();
    lease["connection_revision"] = 2.into();
    f.claim(lease).await;
    f.completion().await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(f.upstream.received_requests().await.unwrap().is_empty());
    let requests = f.studio.received_requests().await.unwrap();
    let complete = requests
        .iter()
        .find(|r| r.url.path() == "/internal/models/complete")
        .unwrap();
    let receipt: serde_json::Value = serde_json::from_slice(&complete.body).unwrap();
    assert_eq!(receipt["outcome"], "failed");
}

/// Studio can lease a newly published connection before the configuration watcher
/// loads it. Only that lag may recover; a fresh binding still owns every allowance.
#[tokio::test]
async fn a_lease_waits_for_its_connection_before_sending_once() {
    for case in [
        "missing",
        "revision",
        "wrong_model",
        "wrong_route",
        "revoked",
        "trust_changed",
        "expired",
    ] {
        let missing = case != "revision";
        let mut f = Fixture::new().await;
        let mut lease = f.lease();
        lease["connection_revision"] = 2.into();
        if case == "expired" {
            lease["deadline_unix_ms"] = (super::proxy::now_ms() + 100).into();
        }
        f.claim(lease).await;
        f.completion().await;
        f.upstream(TERMINAL).await;
        Mock::given(path("/internal/models/authorize"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"authorized":case != "revoked"})),
            )
            .mount(&f.studio)
            .await;
        let connection = f.connection;
        let endpoint = format!("{}/v1/responses", f.upstream.uri());
        if missing {
            let tenant = only_tenant(&mut f.broker);
            tenant.binding.connections.clear();
            tenant.sources.clear();
        }
        let request = f.request();
        let broker = f.broker.clone();
        let call = tokio::spawn(async move { broker.router().oneshot(request).await.unwrap() });
        // Hold publication until the claim arrived, reproducing the order in production.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while f.studio.received_requests().await.unwrap().is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(if case == "expired" {
            150
        } else {
            50
        }))
        .await;
        assert!(f.upstream.received_requests().await.unwrap().is_empty());
        // The reload publishes a validated tenant. Authority and provider are local
        // HTTP fixtures; this test does not call a real model or run tenant-sync.
        let mut tenant = super::config::Tenant::fixture("one", f.studio.uri());
        tenant
            .binding
            .connections
            .push(super::config::ConnectionBinding {
                platform_funded: false,
                id: connection,
                revision: 2,
                route: if case == "wrong_route" {
                    Route::Anthropic
                } else {
                    Route::OpenAiResponses
                },
                models: vec![
                    if case == "wrong_model" {
                        "other-model"
                    } else {
                        "gpt-test"
                    }
                    .to_owned(),
                ],
                endpoint,
                source: super::config::SourceBinding::Fixed,
            });
        tenant
            .sources
            .push(Arc::new(super::config::CredentialSource::Fixed));
        if case == "trust_changed" {
            tenant.binding.ingress_hash = "0".repeat(64);
        }
        *f.broker.state.write().unwrap() = Arc::new(super::reload::State {
            table: Arc::new(super::config::Table {
                inputs: Default::default(),
                tenants: vec![Arc::new(tenant)],
                skipped: Vec::new(),
            }),
            rejected_sha256: None,
        });
        let response = call.await.unwrap();
        if !matches!(case, "missing" | "revision") {
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{case}");
            assert_eq!(f.receipt().await["outcome"], "failed", "{case}");
            assert!(
                f.upstream.received_requests().await.unwrap().is_empty(),
                "{case}"
            );
            continue;
        }
        assert_eq!(response.status(), StatusCode::OK, "{case}");
        assert_eq!(
            to_bytes(response.into_body(), 8192).await.unwrap(),
            TERMINAL
        );
        assert_eq!(f.receipt().await["outcome"], "completed");
        assert_eq!(f.upstream.received_requests().await.unwrap().len(), 1);
    }
}

#[tokio::test]
async fn tenant_mismatch_strict_tokens_expiry_and_model_forgery_fail_closed() {
    for patch in [
        json!({"tenant_id":"two"}),
        json!({"budget_kind":"strict_tokens"}),
        json!({"deadline_unix_ms":1}),
        json!({"model_id":"gpt-other"}),
        json!({"max_output_tokens":1}),
        json!({"max_input_bytes":1}),
    ] {
        let f = Fixture::new().await;
        let mut lease = f.lease();
        lease
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        f.claim(lease).await;
        assert_eq!(
            f.broker
                .clone()
                .router()
                .oneshot(f.request())
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN,
            "{patch}"
        );
        assert!(f.upstream.received_requests().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn missing_or_cross_tenant_service_auth_never_reaches_studio() {
    for token in [None, Some("b".repeat(64)), Some("short".to_owned())] {
        let f = Fixture::new().await;
        let mut request = f.request();
        request
            .headers_mut()
            .remove("x-model-service-authorization");
        if let Some(token) = token {
            request.headers_mut().insert(
                "x-model-service-authorization",
                format!("Bearer {token}").parse().unwrap(),
            );
        }
        assert_eq!(
            f.broker
                .clone()
                .router()
                .oneshot(request)
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert!(f.studio.received_requests().await.unwrap().is_empty());
    }
}

/// Studio rolls its single replica with `Recreate`: while it restarts, a claim gets no
/// connection or the proxy's 502-504. That is unavailability the caller can wait out, not
/// a denial. Studio's own refusal stays 403, and so do Studio's own 500 and a claim with no
/// reply in time: Studio may have committed that lease (a 500 can come from a failed
/// commit), so a retry would strand its reservation. No branch reaches the provider.
/// The caller reads only the status, and Studio's request log is silent for a refusal, so
/// the broker writes one line that names the reason: `studio_unreachable` for a 503,
/// `claim_refused` for a 403.
#[tokio::test]
async fn studio_down_during_claim_is_unavailable_and_a_refusal_or_late_reply_is_denied() {
    enum Studio {
        Answers(u16),
        AnswersLate,
        AnswersWithoutALease,
        RefusesConnection,
    }
    let unavailable = StatusCode::SERVICE_UNAVAILABLE;
    let refused = StatusCode::FORBIDDEN;
    for (studio, expected, reason) in [
        (
            Studio::Answers(503),
            unavailable,
            "Studio or its proxy answered 503",
        ),
        (
            Studio::Answers(502),
            unavailable,
            "Studio or its proxy answered 502",
        ),
        (Studio::RefusesConnection, unavailable, "connection refused"),
        (Studio::Answers(403), refused, "Studio answered 403"),
        (Studio::Answers(409), refused, "Studio answered 409"),
        (Studio::Answers(500), refused, "Studio answered 500"),
        (Studio::AnswersLate, refused, "no reply within 5 seconds"),
        (
            Studio::AnswersWithoutALease,
            refused,
            "the reply was not a lease",
        ),
    ] {
        let mut f = Fixture::new().await;
        let case = match studio {
            Studio::Answers(status) => {
                Mock::given(path("/internal/models/claim"))
                    .respond_with(ResponseTemplate::new(status))
                    .expect(1)
                    .mount(&f.studio)
                    .await;
                format!("Studio answers {status}")
            }
            // Studio takes the claim but its reply outlasts the 5-second claim deadline.
            Studio::AnswersLate => {
                Mock::given(path("/internal/models/claim"))
                    .respond_with(
                        ResponseTemplate::new(200)
                            .set_delay(std::time::Duration::from_secs(6))
                            .set_body_json(f.lease()),
                    )
                    .expect(1)
                    .mount(&f.studio)
                    .await;
                "Studio answers late".to_owned()
            }
            // A success whose body is not a lease, as from a server that is not Studio.
            Studio::AnswersWithoutALease => {
                Mock::given(path("/internal/models/claim"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
                    .expect(1)
                    .mount(&f.studio)
                    .await;
                "Studio answers without a lease".to_owned()
            }
            // A port nothing listens on refuses the connection, as Studio's proxy did
            // mid-restart.
            Studio::RefusesConnection => {
                only_tenant(&mut f.broker).authority.base = format!("http://{REFUSED}");
                "Studio refuses the connection".to_owned()
            }
        };
        let logs = Logs::capture();
        let response = f
            .broker
            .clone()
            .router()
            .oneshot(f.request())
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{case}");
        assert!(f.upstream.received_requests().await.unwrap().is_empty());
        let (line, field, other) = if expected == refused {
            ("claim_refused", "reason", "studio_unreachable")
        } else {
            ("studio_unreachable", "failure", "claim_refused")
        };
        let lines = logs.lines(line);
        assert_eq!(lines.len(), 1, "{case}: {lines:#?}");
        assert!(
            lines[0].contains(" WARN ")
                && lines[0].contains("tenant=one")
                && lines[0].contains(&format!("{field}="))
                && lines[0].contains(reason),
            "{case}: {lines:#?}"
        );
        assert!(logs.lines(other).is_empty(), "{case}");
        logs.assert_no_secret();
    }
}

/// A platform-funded call reserves payment after its claim. A billing authority that is
/// down at that moment (a restart landing between the two hops) is a 503 like Studio
/// down during the claim, and so is one that fails or refuses for a fault of ours. Only a
/// lack of credit is a 402, which tells the person to add credit. Any other refusal is a 403;
/// one because billing has ended says so in its class, and nothing else of its body is passed.
/// In every case the claimed lease settles as failed and nothing reaches the provider.
#[tokio::test]
async fn a_customer_without_credit_is_stopped_before_the_provider_and_a_billing_failure_is_unavailable()
 {
    enum Billing {
        Answers(u16, &'static str),
        RefusesConnection,
    }
    let oversized: &'static str = format!(
        "{{\"code\":\"no_credit\",\"x\":\"{}\"}}",
        "x".repeat(20_000)
    )
    .leak();
    let oversized_ended = oversized.replace("no_credit", "billing_ended").leak();
    let ended = r#"{"error":"private text","code":"billing_ended"}"#;
    let gone = StatusCode::PAYMENT_REQUIRED;
    let down = StatusCode::SERVICE_UNAVAILABLE;
    let refused = StatusCode::FORBIDDEN;
    for (billing, expected) in [
        (Billing::Answers(503, ""), down),
        (Billing::RefusesConnection, down),
        (Billing::Answers(500, r#"{"code":"no_credit"}"#), down),
        (Billing::Answers(503, ended), down),
        (Billing::Answers(500, ended), down),
        (Billing::Answers(403, ""), refused),
        (Billing::Answers(403, r#"{"code":"another"}"#), refused),
        (Billing::Answers(403, oversized_ended), refused),
        (Billing::Answers(403, ended), refused),
        (Billing::Answers(400, ""), refused),
        (Billing::Answers(402, ended), gone),
        (Billing::Answers(402, ""), gone),
        (Billing::Answers(409, r#"{"code":"no_credit"}"#), gone),
        // An account site from before the code.
        (
            Billing::Answers(409, r#"{"error":"Add funds before starting paid work."}"#),
            gone,
        ),
        (
            Billing::Answers(409, r#"{"error":"Add funds.","code":"credit_held"}"#),
            StatusCode::TOO_MANY_REQUESTS,
        ),
        // The same status for a reservation number it already has.
        (
            Billing::Answers(409, r#"{"error":"Reservation request was already used."}"#),
            down,
        ),
        (
            Billing::Answers(409, r#"{"error":"Add funds.","code":"other"}"#),
            down,
        ),
        (Billing::Answers(409, oversized), down),
        (Billing::Answers(409, ""), down),
        // Our credential, our address, our pace.
        (Billing::Answers(401, ""), down),
        (Billing::Answers(404, ""), down),
        (Billing::Answers(408, ""), down),
        (Billing::Answers(429, ""), down),
    ] {
        let class = match &billing {
            Billing::Answers(402, _) => Some("billing"),
            Billing::Answers(409, _) if expected == gone => Some("billing"),
            Billing::Answers(409, _) if expected == StatusCode::TOO_MANY_REQUESTS => {
                Some("credit_held")
            }
            Billing::Answers(403, body) if *body == ended => Some("billing_ended"),
            _ => None,
        };
        let mut f = Fixture::new().await;
        let authority = MockServer::start().await;
        let (base, case) = match billing {
            Billing::Answers(status, body) => {
                Mock::given(path("/api/internal/billing/reservations"))
                    .respond_with(ResponseTemplate::new(status).set_body_string(body))
                    .expect(1)
                    .mount(&authority)
                    .await;
                (
                    authority.uri(),
                    format!("billing answers {status} {body:.60}"),
                )
            }
            Billing::RefusesConnection => (
                format!("http://{REFUSED}"),
                "billing refuses the connection".to_owned(),
            ),
        };
        let outbox = tempfile::tempdir().unwrap();
        let tenant = only_tenant(&mut f.broker);
        tenant.binding.connections[0].platform_funded = true;
        tenant.billing = Some(Arc::new(super::billing::Billing {
            authority: super::authority::Authority {
                client: reqwest::Client::new(),
                base,
                token: zeroize::Zeroizing::new("billing-only".to_owned()),
            },
            outbox: Arc::new(
                super::outbox::Outbox::open(
                    outbox.path().to_path_buf(),
                    super::outbox::Settled::Archive,
                )
                .unwrap(),
            ),
            tenant: "one".to_owned(),
        }));
        f.claim(f.lease()).await;
        Mock::given(path("/internal/models/complete"))
            .and(wiremock::matchers::body_partial_json(
                json!({"outcome":"failed"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"settled":true})))
            .expect(1)
            .mount(&f.studio)
            .await;
        let response = f
            .broker
            .clone()
            .router()
            .oneshot(f.request())
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{case}");
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(body["error"]["class"].as_str(), class, "{case}");
        assert!(!body.to_string().contains("private text"), "{case}");
        assert!(f.upstream.received_requests().await.unwrap().is_empty());
        f.studio.verify().await;
    }
}

/// A request over the model's context keeps the class an old agent knows and adds the code a
/// new one reads. The server's own words, which may quote the request, stay here.
#[tokio::test]
async fn a_request_over_the_models_context_carries_its_code() {
    for (message, code) in [
        (
            "request (33012 tokens) exceeds the available context size (32768 tokens), try increasing it",
            Some(contract::CODE_OVER_CONTEXT),
        ),
        ("Cannot determine type of 'item'", None),
    ] {
        let f = Fixture::new().await;
        f.claim(f.lease()).await;
        f.completion().await;
        Mock::given(path("/v1/responses"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({
                "error":{"code":400,"message":message,"type":"exceed_context_size_error"}
            })))
            .mount(&f.upstream)
            .await;
        let response = f
            .broker
            .clone()
            .router()
            .oneshot(f.request())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(body["error"]["type"], "model_broker_error", "{message}");
        assert_eq!(body["error"]["class"], "other", "{message}");
        assert_eq!(body["error"]["code"].as_str(), code, "{message}");
        assert!(!body.to_string().contains(message), "{message}");
    }
}

/// A provider 402 for used-up credit stays a 502 with class `credit`, separate from the
/// broker's own billing 402.
#[tokio::test]
async fn a_provider_402_is_class_credit_and_billing_402_stays_billing() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    Mock::given(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(402))
        .mount(&f.upstream)
        .await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(body["error"]["class"], "credit");
    assert_eq!(body["error"]["type"], "model_broker_error");
}

#[tokio::test]
async fn provider_failures_are_sanitized_and_unknown_usage_is_not_fabricated() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    Mock::given(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(500).set_body_string("secret-provider-diagnostic"))
        .mount(&f.upstream)
        .await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(
        !String::from_utf8_lossy(&to_bytes(response.into_body(), 8192).await.unwrap())
            .contains("secret-provider")
    );
    let requests = f.studio.received_requests().await.unwrap();
    let receipt: serde_json::Value = serde_json::from_slice(
        &requests
            .iter()
            .find(|r| r.url.path() == "/internal/models/complete")
            .unwrap()
            .body,
    )
    .unwrap();
    assert!(receipt["input_tokens"].is_null());
    assert_eq!(receipt["outcome"], "failed");
}

/// A provider that answers with an error status did not complete the call, which settles
/// as failed. A rate limit (a 429, or a 503 with `Retry-After`) is a 429 typed
/// `PROVIDER_RATE_LIMITED`, with the provider's wait when it gave one; any other error
/// status, an overload or a 503 without a wait, is a plain 502 a client may retry. A request the provider may
/// have received without answering, or answered with a success this broker cannot relay (no
/// event stream), is marked `OUTCOME_UNKNOWN` and settles unknown, so no client replays a
/// possibly paid call. A connection never made reached nobody: plain, and failed.
#[tokio::test]
async fn only_a_send_the_provider_may_have_received_is_marked_outcome_unknown() {
    use tokio::io::AsyncReadExt;
    enum Provider {
        Answers(u16),
        AnswersWithWait(u16, &'static str),
        AnswersSuccessWithoutStream,
        DropsTheRequest,
        RefusesConnection,
    }
    // Reads each request, then closes the connection without a response.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent = format!("http://{}/v1/responses", listener.local_addr().unwrap());
    let dropper = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0u8; 8192]).await;
        }
    });
    const LIMITED: &str = super::contract::PROVIDER_RATE_LIMITED;
    const GATEWAY: StatusCode = StatusCode::BAD_GATEWAY;
    const TOO_MANY: StatusCode = StatusCode::TOO_MANY_REQUESTS;
    for (provider, status, error_type, wait_ms, outcome) in [
        (Provider::Answers(429), TOO_MANY, LIMITED, None, "failed"),
        (
            Provider::AnswersWithWait(429, "7"),
            TOO_MANY,
            LIMITED,
            Some(7_000),
            "failed",
        ),
        (
            Provider::AnswersWithWait(503, "2"),
            TOO_MANY,
            LIMITED,
            Some(2_000),
            "failed",
        ),
        (
            Provider::Answers(529),
            GATEWAY,
            "model_broker_error",
            None,
            "failed",
        ),
        (
            Provider::Answers(503),
            GATEWAY,
            "model_broker_error",
            None,
            "failed",
        ),
        (
            Provider::AnswersWithWait(502, "2"),
            GATEWAY,
            "model_broker_error",
            None,
            "failed",
        ),
        (
            Provider::AnswersSuccessWithoutStream,
            GATEWAY,
            super::contract::OUTCOME_UNKNOWN,
            None,
            "unknown",
        ),
        (
            Provider::DropsTheRequest,
            GATEWAY,
            super::contract::OUTCOME_UNKNOWN,
            None,
            "unknown",
        ),
        (
            Provider::RefusesConnection,
            GATEWAY,
            "model_broker_error",
            None,
            "failed",
        ),
    ] {
        let mut f = Fixture::new().await;
        f.claim(f.lease()).await;
        f.completion().await;
        let case = match provider {
            Provider::Answers(status) => {
                Mock::given(path("/v1/responses"))
                    .respond_with(ResponseTemplate::new(status))
                    .mount(&f.upstream)
                    .await;
                format!("provider answers {status}")
            }
            Provider::AnswersWithWait(status, wait) => {
                Mock::given(path("/v1/responses"))
                    .respond_with(ResponseTemplate::new(status).insert_header("retry-after", wait))
                    .mount(&f.upstream)
                    .await;
                format!("provider answers {status} with Retry-After {wait}")
            }
            Provider::AnswersSuccessWithoutStream => {
                Mock::given(path("/v1/responses"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(json!({"output":[]})))
                    .mount(&f.upstream)
                    .await;
                "provider answers 200 without an event stream".to_owned()
            }
            Provider::DropsTheRequest => {
                only_tenant(&mut f.broker).binding.connections[0].endpoint = silent.clone();
                "provider drops the request".to_owned()
            }
            Provider::RefusesConnection => {
                only_tenant(&mut f.broker).binding.connections[0].endpoint =
                    format!("http://{REFUSED}/v1/responses");
                "provider refuses the connection".to_owned()
            }
        };
        let response = f
            .broker
            .clone()
            .router()
            .oneshot(f.request())
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{case}");
        assert_eq!(
            response
                .headers()
                .get("retry-after")
                .map(|v| v.to_str().unwrap().to_owned()),
            wait_ms.map(|ms: u64| (ms / 1000).to_string()),
            "{case}"
        );
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(body["error"]["type"], error_type, "{case}");
        assert_eq!(body["error"]["retryAfterMs"].as_u64(), wait_ms, "{case}");
        if error_type == LIMITED {
            assert_eq!(body["error"]["class"], "busy", "{case}");
        } else if status == GATEWAY && error_type == "model_broker_error" {
            assert!(
                body["error"]["class"].as_str().is_some(),
                "{case}: missing class"
            );
        }
        let requests = f.studio.received_requests().await.unwrap();
        let receipt: serde_json::Value = serde_json::from_slice(
            &requests
                .iter()
                .find(|r| r.url.path() == "/internal/models/complete")
                .unwrap()
                .body,
        )
        .unwrap();
        assert_eq!(receipt["outcome"], outcome, "{case}");
    }
    dropper.abort();
}

/// OpenRouter's own 429, as its limits page shows it: the documented body and the
/// `X-RateLimit-*` headers, reset in milliseconds since the epoch, and no `Retry-After`. The
/// client gets the provider's wait until the reset, in `retryAfterMs` and `Retry-After`, so
/// the agent waits for what the provider says, not its own back-off.
#[tokio::test]
async fn an_openrouter_rate_limit_reset_reaches_the_client_as_its_wait() {
    let logs = Logs::capture();
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    Mock::given(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("x-ratelimit-limit", "20")
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset", (now_ms + 30_000).to_string().as_str())
                .set_body_json(json!({"error":{"code":429,"message":"Rate limit exceeded",
                    "metadata":{"error_type":"rate_limit_exceeded","provider_name":"particle-ai"}}})),
        )
        .mount(&f.upstream)
        .await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let header: u64 = response.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((25..=30).contains(&header), "Retry-After {header}");
    let body: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(
        body["error"]["type"],
        super::contract::PROVIDER_RATE_LIMITED
    );
    let wait = body["error"]["retryAfterMs"].as_u64().unwrap();
    assert!((25_000..=30_000).contains(&wait), "retryAfterMs {wait}");
    // The log says whose limit it was: the headers and the provider's short message.
    let lines = logs.lines("provider_error");
    assert_eq!(lines.len(), 1, "{lines:#?}");
    for field in [
        "status=429",
        "provider_name=\"particle-ai\"",
        "upstream_message=\"Rate limit exceeded\"",
        "new_account_limit=false",
        "ratelimit_limit=20",
        "ratelimit_remaining=0",
        "retry_after=-",
    ] {
        assert!(lines[0].contains(field), "{field} in {}", lines[0]);
    }
}

/// A 402 for credit used up stays a provider error even with OpenRouter's rate-limit
/// headers: the client is not told to wait, and the call records no wait.
#[tokio::test]
async fn a_402_for_credits_with_rate_limit_headers_is_not_a_rate_limit() {
    let logs = Logs::capture();
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    Mock::given(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(402)
                .insert_header("x-ratelimit-limit", "20")
                .insert_header("x-ratelimit-remaining", "0")
                .insert_header("x-ratelimit-reset", (now_ms + 30_000).to_string().as_str())
                .set_body_json(json!({"error":{"code":402,"message":"Insufficient credits",
                    "metadata":{"error_type":"insufficient_credits"}}})),
        )
        .mount(&f.upstream)
        .await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(response.headers().get("retry-after").is_none());
    let calls = logs.lines("model_call ");
    assert!(
        calls
            .iter()
            .any(|line| line.contains("error=\"provider_error\"")),
        "{calls:#?}"
    );
    assert!(
        calls.iter().all(|line| !line.contains("retry_after_ms=2")),
        "{calls:#?}"
    );
}

#[tokio::test]
async fn a_reply_above_its_output_limit_ends_as_a_length_finish_and_settles_failed() {
    let f = Fixture::new().await;
    let mut lease = f.lease();
    lease["max_output_bytes"] = 10.into();
    f.claim(lease).await;
    f.completion().await;
    let text = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"more than ten\"}\n\n";
    f.upstream(&format!("{text}{text}{TERMINAL}")).await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    let body = to_bytes(response.into_body(), 8192).await.unwrap();
    let body = std::str::from_utf8(&body).unwrap();
    let ending = body.strip_prefix(text).unwrap();
    assert!(
        ending.starts_with("event: response.incomplete\n"),
        "{ending}"
    );
    assert!(ending.contains("max_output_tokens"), "{ending}");
    let receipt = f.receipt().await;
    assert_eq!(receipt["outcome"], "failed");
    assert_eq!(receipt["output_bytes"], 13);
    assert!(receipt["output_tokens"].is_null());
}

/// A failure the provider reports in its own event is a known outcome: the client
/// receives that event and a cleanly finished body, so it classifies the failure as the
/// provider reported it, and the call settles failed. Only a body with no end of its own is
/// interrupted, because its outcome is unknown and the client must not replay it.
#[tokio::test]
async fn a_provider_failure_event_reaches_the_client_and_settles_failed() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    let failed = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\n\ndata: {\"type\":\"response.failed\",\"response\":{\"error\":{\"code\":\"server_error\",\"message\":\"failed\"}}}\n\n";
    f.upstream(failed).await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(to_bytes(response.into_body(), 8192).await.unwrap(), failed);
    let receipt = f.receipt().await;
    assert_eq!(receipt["outcome"], "failed");
    assert!(receipt["output_tokens"].is_null());
}

/// An OpenAI response that stops at the output-token limit is a finished, billed call:
/// the client reads `response.incomplete` as a length finish, so the body ends cleanly
/// and the call settles completed with the usage the provider reported.
#[tokio::test]
async fn an_incomplete_response_settles_its_usage_receipt() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    let incomplete = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"x\"}\n\ndata: {\"type\":\"response.incomplete\",\"response\":{\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":2,\"output_tokens\":12}}}\n\n";
    f.upstream(incomplete).await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 8192).await.unwrap(),
        incomplete
    );
    let receipt = f.receipt().await;
    assert_eq!(receipt["outcome"], "completed");
    assert_eq!(receipt["input_tokens"], 2);
    assert_eq!(receipt["output_tokens"], 12);
}

/// The native client ignores a Google chunk whose `error` is null. Were it a failure
/// here, the broker would end the body cleanly and the client would accept the partial
/// output as a finished call; as a plain chunk, a body with no terminal receipt is
/// interrupted instead.
#[test]
fn a_null_google_error_is_not_a_provider_failure() {
    let mut usage = super::stream::Usage::default();
    usage
        .push(
            b"data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"x\"}]}}],\"error\":null}\n\n",
            Route::Google,
        )
        .unwrap();
    assert!(!usage.failed);
    assert_eq!(usage.receipt(), None);
    usage
        .push(
            b"data: {\"error\":{\"code\":503,\"status\":\"UNAVAILABLE\"}}\n\n",
            Route::Google,
        )
        .unwrap();
    assert!(usage.failed);
}

#[test]
fn event_parser_handles_split_receipts_and_anthropic_cached_input() {
    let mut usage = super::stream::Usage::default();
    for byte in TERMINAL.as_bytes() {
        usage.push(&[*byte], Route::OpenAiResponses).unwrap();
    }
    assert_eq!(usage.receipt(), Some((2, 3)));
    assert!(
        usage
            .push(TERMINAL.as_bytes(), Route::OpenAiResponses)
            .is_err()
    );
    let mut usage = super::stream::Usage::default();
    usage.push(b"data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":2,\"cache_read_input_tokens\":4,\"cache_creation_input_tokens\":3}}}\r\n\r\n",Route::Anthropic).unwrap();
    assert_eq!(usage.receipt(), None);
    usage.push(b"data: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":9}}\n\ndata: {\"type\":\"message_stop\"}\n\n",Route::Anthropic).unwrap();
    assert_eq!(usage.receipt(), Some((9, 9)));
}

#[test]
fn openai_storage_must_be_explicitly_disabled() {
    for store in [None, Some(serde_json::Value::Null), Some(json!(true))] {
        let mut body =
            json!({"model":"gpt-test","input":"hi","stream":true,"max_output_tokens":12});
        if let Some(store) = store {
            body["store"] = store;
        }
        assert!(policy::inspect("openai.responses", &serde_json::to_vec(&body).unwrap()).is_err());
    }
}

#[tokio::test]
async fn terminal_without_valid_usage_keeps_the_reservation_unknown() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    f.upstream(
        "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":2}}}\n\n",
    )
    .await;
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert!(to_bytes(response.into_body(), 8192).await.is_err());
    let receipt = f.receipt().await;
    assert_eq!(receipt["outcome"], "unknown");
    assert!(receipt["input_tokens"].is_null());
    assert!(receipt["output_tokens"].is_null());
}

pub(crate) const TEST_CA: &str = r#"-----BEGIN CERTIFICATE-----
MIICtDCCAZwCCQDq6fVF6hkE7DANBgkqhkiG9w0BAQsFADAcMRowGAYDVQQDDBFN
b2RlbEJyb2tlclRlc3RDQTAeFw0yNjEwMjgxNDU0MDBaFw0zNjEwMjUxNDU0MDBa
MBwxGjAYBgNVBAMMEU1vZGVsQnJva2VyVGVzdENBMIIBIjANBgkqhkiG9w0BAQEF
AAOCAQ8AMIIBCgKCAQEAtrOtEO8fMFLi44XmWUDx9240Uyod0UKoyVejtF2LPdfs
O+M/bzvbtxlH3eFVJ73kgkX4OvgL7raybJrQsVg0VUPwe/r1JPY9ni3NHrJIKUXE
TtuZVWWc/Fd6qxByB38Kbj6qSja16FJDsIPykAn51sDsAe8jSt8NU5ihyiftWCKT
vBj98A/MQa77BFTcWOXQVAfOpwgMHPp2fwvyOJ2gxXx29rvptSTueDbCxHzBR0v+
1tpygJxNp+DZ8ksEahU7S1/JDPa4HdW9vW/AXiQGHsfeOfHFhYM6AuMpYI/6ynhx
Ds7nqlqgrRgAZqF0CBuXxDRwAlDAmwuLJZFFdFvTrQIDAQABMA0GCSqGSIb3DQEB
CwUAA4IBAQA2ULMQ21U7ubAJpUNegZmlKPaw9i9gH3PeDai+APnzMKjNwh9DWQCK
LyeZnUeaQ3dlU0JL/NIROLRMDz8PlEYNHnrsqEFcnXbbYBLiQhvjDT497kG+w75F
Ze/vkyeQKYDG0iA0e+WtNntss6wnvU/Aiuw8G4f82xnxDefU30haGb0t2vGOgeBx
8wwSdqcWkfJck8QrKM/W0tbPLHoc3aDDewvKd3dfFllWVbjL2kJfjbYn+1wkBwsv
xWi6JbJ11yn/Wm/NCWw7n1t5R6K2rpiEtozVXsudKSMmTih5vMiJkDseJBK635pN
6Hl8VVfK+X4V3dERkGSD0CGx3PdPUW/T
-----END CERTIFICATE-----
"#;

pub(crate) fn config_value(authority: &std::path::Path) -> serde_json::Value {
    json!({"google_subject":"103490330938874148670","google_email":"platform-models@project.iam.gserviceaccount.com","tenants":[{"tenant_id":"one","ingress_token_sha256":hex::encode(sha2::Sha256::digest("a".repeat(64).as_bytes())),"studio_url":"https://studio.test/","studio_ca_pem":TEST_CA,"studio_authority_file":authority,"connections":[{"id":Uuid::new_v4(),"revision":1,"verified":true,"models":["gpt-test"],"federation":{"tenant":"one","owner":{"kind":"platform"},"google_subject":"103490330938874148670","google_email":"platform-models@project.iam.gserviceaccount.com","provider":{"kind":"openai","identity_provider_id":"idp_test","service_account_id":"sa_test"}}}]}]})
}
#[test]
fn private_configuration_rejects_symlinks_shared_files_and_oversize_reads() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("config.json");
    std::fs::write(&file, "{}").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(Broker::load(&file).is_err());
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(super::config::private_file(&file, 1).is_err());
    let link = directory.path().join("symlink");
    symlink(&file, &link).unwrap();
    assert!(super::config::private_file(&link, 16).is_err());
    assert!(super::config::private_file(std::path::Path::new("relative"), 16).is_err());
}

#[tokio::test]
async fn per_tenant_burst_limit_precedes_any_authority_or_provider_work() {
    let f = Fixture::new().await;
    for _ in 0..super::config::CALLS_PER_MINUTE {
        let mut request = f.request();
        request.headers_mut().remove("authorization");
        assert_eq!(
            f.broker
                .clone()
                .router()
                .oneshot(request)
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        f.broker
            .clone()
            .router()
            .oneshot(f.request())
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert!(f.studio.received_requests().await.unwrap().is_empty());
}

/// A tenant that uses every place it has is refused its next call, and another tenant goes
/// on as if it were alone. A finished call gives its place back.
#[test]
fn one_tenants_full_share_holds_up_no_other() {
    use super::{config, proxy::throttle};
    let full = config::Tenant::fixture("one", "http://studio".to_owned());
    let other = config::Tenant::fixture("two", "http://studio".to_owned());
    let mut running = Vec::new();
    for _ in 0..config::CALLS_AT_ONCE {
        running.push(throttle(&full).unwrap());
    }
    assert_eq!(throttle(&full).unwrap_err(), StatusCode::TOO_MANY_REQUESTS);
    let mut others = Vec::new();
    for _ in 0..config::CALLS_AT_ONCE {
        others.push(throttle(&other).unwrap());
    }
    running.pop();
    assert!(throttle(&full).is_ok());
}

/// An account site without codes says only that too little credit is free. While another
/// call of the tenant holds some, that is no lack of credit.
#[test]
fn credit_that_a_running_call_holds_is_not_used_up() {
    let tenant = super::config::Tenant::fixture("one", "http://studio".to_owned());
    assert!(!tenant.limits.holding());
    let unpaid = super::proxy::throttle(&tenant).unwrap();
    assert!(!tenant.limits.holding(), "a call on a key of its own");
    let mut paid = super::proxy::throttle(&tenant).unwrap();
    paid.hold();
    paid.hold();
    assert!(tenant.limits.holding());
    drop(paid);
    assert!(!tenant.limits.holding());
    drop(unpaid);
}

#[tokio::test]
async fn customer_identity_token_is_generated_only_for_enrolled_target_and_audience() {
    use system_model_federation::IdentitySource;
    let server = MockServer::start().await;
    Mock::given(path("/token"))
        .and(header("metadata-flavor", "Google"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("metadata-flavor", "Google")
                .set_body_json(json!({"access_token":"cloud-access-token"})),
        )
        .mount(&server)
        .await;
    Mock::given(path(
        "/iam/customer@project.iam.gserviceaccount.com:generateIdToken",
    ))
    .and(header("authorization", "Bearer cloud-access-token"))
    .respond_with(
        ResponseTemplate::new(200).set_body_json(json!({"token":"signed-customer-identity"})),
    )
    .mount(&server)
    .await;
    let mut source = super::identity::GoogleIdentity::new(Some(
        "customer@project.iam.gserviceaccount.com".into(),
    ))
    .unwrap();
    source.metadata_url = format!("{}/token", server.uri());
    source.iam_base = format!("{}/iam", server.uri());
    let token = source
        .token(
            "https://api.anthropic.com",
            &tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(token, "signed-customer-identity");
    let requests = server.received_requests().await.unwrap();
    let iam = &requests[1];
    let body: serde_json::Value = serde_json::from_slice(&iam.body).unwrap();
    assert_eq!(
        body,
        json!({"audience":"https://api.anthropic.com","includeEmail":true})
    );
    let cancel = tokio_util::sync::CancellationToken::new();
    cancel.cancel();
    assert!(
        source
            .token("https://api.anthropic.com", &cancel)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn missing_metadata_proof_fails_before_customer_impersonation() {
    use system_model_federation::IdentitySource;
    let server = MockServer::start().await;
    Mock::given(path("/token"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"access_token":"must-not-use"})),
        )
        .mount(&server)
        .await;
    let mut source = super::identity::GoogleIdentity::new(Some(
        "customer@project.iam.gserviceaccount.com".into(),
    ))
    .unwrap();
    source.metadata_url = format!("{}/token", server.uri());
    source.iam_base = format!("{}/iam", server.uri());
    assert!(
        source
            .token(
                "https://api.openai.com/v1",
                &tokio_util::sync::CancellationToken::new()
            )
            .await
            .is_err()
    );
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn revocation_interrupts_stalled_provider_headers_within_thirty_seconds() {
    let f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    Mock::given(path("/internal/models/authorize"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&f.studio)
        .await;
    Mock::given(path("/v1/responses"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(std::time::Duration::from_secs(60))
                .set_body_raw(TERMINAL, "text/event-stream"),
        )
        .mount(&f.upstream)
        .await;
    let started = std::time::Instant::now();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(29),
        f.broker.clone().router().oneshot(f.request()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
}

#[tokio::test]
async fn revocation_closes_a_stalled_established_stream() {
    let mut f = Fixture::new().await;
    f.claim(f.lease()).await;
    f.completion().await;
    Mock::given(path("/internal/models/authorize"))
        .respond_with(ResponseTemplate::new(403))
        .expect(1)
        .mount(&f.studio)
        .await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app=axum::Router::new().route("/v1/responses",axum::routing::post(||async {
        let stream=async_stream::stream! {yield Ok::<_,std::io::Error>(bytes::Bytes::from_static(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n"));std::future::pending::<()>().await;};
        ([("content-type","text/event-stream")],Body::from_stream(stream))
    }));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    only_tenant(&mut f.broker).binding.connections[0].endpoint =
        format!("http://{address}/v1/responses");
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_secs(29),
            to_bytes(response.into_body(), 8192)
        )
        .await
        .unwrap()
        .is_err()
    );
    assert_eq!(f.receipt().await["outcome"], "cancelled");
    task.abort();
}

#[tokio::test]
async fn dropping_an_unread_backpressured_body_cancels_and_settles() {
    let mut f = Fixture::new().await;
    let mut lease = f.lease();
    lease["max_output_bytes"] = (16 * 1024 * 1024).into();
    f.claim(lease).await;
    f.completion().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app=axum::Router::new().route("/v1/responses",axum::routing::post(||async {
        let stream=async_stream::stream! {for _ in 0..64 {yield Ok::<_,std::io::Error>(bytes::Bytes::from(format!("data: {{\"type\":\"response.output_text.delta\",\"delta\":\"{}\"}}\n\n","a".repeat(1000))));}std::future::pending::<()>().await;};
        ([("content-type","text/event-stream")],Body::from_stream(stream))
    }));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    only_tenant(&mut f.broker).binding.connections[0].endpoint =
        format!("http://{address}/v1/responses");
    let response = f
        .broker
        .clone()
        .router()
        .oneshot(f.request())
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        !f.studio
            .received_requests()
            .await
            .unwrap()
            .iter()
            .any(|r| r.url.path() == "/internal/models/complete")
    );
    drop(response);
    let receipt = f.receipt().await;
    assert_eq!(receipt["outcome"], "cancelled");
    assert!(receipt["input_tokens"].is_null());
    task.abort();
}

/// The native client reads every Google finish reason as a finished response, a safety
/// or recitation filter included, and the provider bills it. Each settles completed
/// with its usage and reaches the client as written, never as an interrupted body.
#[tokio::test]
async fn google_stream_uses_tenant_permit_and_settles_every_finish_with_its_usage() {
    for (model, reason) in [
        ("gemini-4-hydrogen", "STOP"),
        ("gemini-4-carbon", "STOP"),
        ("gemini-4-argon", "STOP"),
        ("gemini-4-argon", "SAFETY"),
        ("gemini-4-argon", "RECITATION"),
        ("gemini-4-argon", "BLOCKLIST"),
        ("gemini-4-argon", "MALFORMED_FUNCTION_CALL"),
        // The first part of a long decode; the request for the rest is refused (below).
        ("gemini-4-argon", "CONTINUATION"),
    ] {
        let mut f = Fixture::new().await;
        let tenant = only_tenant(&mut f.broker);
        tenant.binding.connections[0].route = Route::Google;
        tenant.binding.connections[0].models = vec![model.into()];
        tenant.binding.connections[0].endpoint = f.upstream.uri();
        let mut lease = f.lease();
        lease["provider"] = json!("google.vertex.chat");
        lease["model_id"] = json!(model);
        f.claim(lease).await;
        f.completion().await;
        let terminal = format!(
            "data: {{\"candidates\":[{{\"finishReason\":\"{reason}\"}}],\"usageMetadata\":{{\"promptTokenCount\":2,\"candidatesTokenCount\":3,\"thoughtsTokenCount\":4}}}}\n\n"
        );
        Mock::given(path(format!("/models/{model}:streamGenerateContent")))
            .and(header("authorization", "Bearer test-provider-token"))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(terminal.clone(), "text/event-stream"),
            )
            .expect(1)
            .mount(&f.upstream)
            .await;
        let request = Request::post(format!("/google/v1/models/{model}:streamGenerateContent?alt=sse"))
            .header("authorization", "Bearer opaque-permit")
            .header("x-model-service-authorization", format!("Bearer {}", "a".repeat(64)))
            .header("content-type", "application/json")
            .body(Body::from(json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}],"generationConfig":{"maxOutputTokens":12}}).to_string())).unwrap();
        let response = f.broker.clone().router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), 8192).await.unwrap(),
            terminal,
            "{reason}"
        );
        let receipt = f.receipt().await;
        assert_eq!(receipt["input_tokens"], 2, "{reason}");
        assert_eq!(receipt["output_tokens"], 7, "{reason}");
        assert_eq!(receipt["outcome"], "completed", "{reason}");
        let requests = f.upstream.received_requests().await.unwrap();
        assert!(
            requests[0]
                .headers
                .get("x-model-service-authorization")
                .is_none()
        );
        assert!(requests[0].url.query().unwrap().contains("alt=sse"));
    }
}

/// A prompt Google blocked before any candidate is finished too, as the native client
/// reads it (a safety finish); an unspecified block reason is not. Google sends no
/// `candidatesTokenCount` for it (a recorded live payload: vercel/ai#19758); its total
/// proves nothing was generated, so the receipt is the billed prompt with no output.
#[test]
fn a_blocked_google_prompt_is_a_terminal_receipt() {
    let blocked = |reason: &str, total: u64| {
        let mut usage = super::stream::Usage::default();
        usage
            .push(
                format!("data: {{\"promptFeedback\":{{\"blockReason\":\"{reason}\"}},\"usageMetadata\":{{\"promptTokenCount\":13,\"totalTokenCount\":{total}}}}}\n\n").as_bytes(),
                Route::Google,
            )
            .unwrap();
        usage.receipt()
    };
    assert_eq!(blocked("PROHIBITED_CONTENT", 13), Some((13, 0)));
    assert_eq!(blocked("BLOCK_REASON_UNSPECIFIED", 13), None);
    // A total the counts do not add up to proves nothing: no receipt.
    assert_eq!(blocked("PROHIBITED_CONTENT", 20), None);
}

/// After a `CONTINUATION` finish Adam's Google client sends the same request again with
/// `continuationToken`, on the permit the first part already spent. The Google policy
/// admits no `continuationToken`, so it is refused with 400 before the claim: Studio and
/// the provider never see it.
#[tokio::test]
async fn a_google_continuation_request_is_refused_before_its_claim() {
    let f = Fixture::new().await;
    let request = Request::post("/google/v1/models/gemini-4-argon:streamGenerateContent?alt=sse")
        .header("authorization", "Bearer opaque-permit")
        .header("x-model-service-authorization", format!("Bearer {}", "a".repeat(64)))
        .header("content-type", "application/json")
        .body(Body::from(json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}],"generationConfig":{"maxOutputTokens":12},"continuationToken":"next"}).to_string())).unwrap();
    let response = f.broker.clone().router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(f.studio.received_requests().await.unwrap().is_empty());
    assert!(f.upstream.received_requests().await.unwrap().is_empty());
}

/// Exercises the actual broker and a disposable Dashboard over authenticated TLS.
/// Provider/Studio fixtures supply deterministic terminal evidence, never credentials.
/// A `.settled` entry says only that the Dashboard answered: that a hold is free is read from
/// the Dashboard's own reservation of the call id each line prints.
#[tokio::test]
#[ignore = "requires local BILLING_QUALIFICATION_CONFIG and BILLING_QUALIFICATION_RESOURCE"]
async fn local_dashboard_records_only_verified_platform_usage() {
    let config_file = std::env::var("BILLING_QUALIFICATION_CONFIG").unwrap();
    let resource = std::env::var("BILLING_QUALIFICATION_RESOURCE").unwrap();
    assert!(resource.starts_with("billing-local-"));
    // Set when billing has ended for the resource: its paid calls are refused by name.
    let ended = std::env::var_os("BILLING_QUALIFICATION_ENDED").is_some();
    for (label, platform_funded, terminal, units) in [
        ("verified", true, TERMINAL, Some(5)),
        (
            "unknown",
            true,
            "data: {\"type\":\"response.completed\",\"response\":{}}\n\n",
            None,
        ),
        ("customer-funded", false, TERMINAL, None),
    ] {
        let mut f = Fixture::new().await;
        let config: crate::billing::Config =
            serde_json::from_slice(&std::fs::read(&config_file).unwrap()).unwrap();
        let url = url::Url::parse(&config.url).unwrap();
        assert!(matches!(url.host_str(), Some("localhost" | "127.0.0.1")));
        let outbox = config.outbox_dir.clone();
        let authorities: super::config::Authorities = [(
            config.authority_file.clone(),
            super::config::private_text(&config.authority_file, 256).map_err(|e| e.to_string()),
        )]
        .into();
        let binding = config.validate(&authorities).unwrap();
        let tenant = only_tenant(&mut f.broker);
        tenant.binding.id = resource.clone();
        tenant.binding.connections[0].platform_funded = platform_funded;
        tenant.billing = Some(
            super::billing::Billing::start(
                &binding,
                &resource,
                &super::outbox::Outboxes::default(),
            )
            .unwrap(),
        );
        let mut lease = f.lease();
        lease["tenant_id"] = json!(resource);
        f.claim(lease).await;
        f.completion().await;
        f.upstream(terminal).await;
        let response = f
            .broker
            .clone()
            .router()
            .oneshot(f.request())
            .await
            .unwrap();
        if ended && platform_funded {
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            let body: serde_json::Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap())
                    .unwrap();
            assert_eq!(body["error"]["class"], contract::CLASS_BILLING_ENDED);
            assert!(f.upstream.received_requests().await.unwrap().is_empty());
            eprintln!("billing qualification {label}: {} refused: {body}", f.call);
            continue;
        }
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 8192).await;
        if label == "unknown" {
            assert!(
                body.is_err(),
                "unverified terminal usage interrupts the stream"
            );
        } else {
            assert_eq!(body.unwrap(), terminal);
        }
        // The relay bills, then settles with Studio, in its own task: wait for both before
        // this iteration's servers go back to wiremock's pool.
        f.receipt().await;
        let settled = outbox.join(format!("{}.settled", f.call));
        if platform_funded {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                while !settled.exists() {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("Dashboard acknowledged the usage, or the release of the hold");
            let receipt: serde_json::Value =
                serde_json::from_slice(&std::fs::read(settled).unwrap()).unwrap();
            assert_eq!(receipt["resourceId"], resource);
            assert_eq!(receipt["units"].as_u64(), units);
            assert_eq!(receipt["reservationId"], json!(f.call));
        } else {
            assert!(!settled.exists());
            assert!(!outbox.join(format!("{}.json", f.call)).exists());
        }
        eprintln!("billing qualification {label}: {}", f.call);
    }
}

#[test]
fn selected_provider_uses_only_fixed_endpoints_and_one_usable_key() {
    let value = json!({"tenant_id":"one","call_id":Uuid::new_v4(),"lease_id":Uuid::new_v4(),
        "organization_id":Uuid::new_v4(),"actor_id":Uuid::new_v4(),"conversation_id":Uuid::new_v4(),
        "session_id":"session","invocation_id":null,"provider":"openrouter.chat","model_id":"particle-ai/particle-1",
        "connection_id":Uuid::new_v4(),"connection_revision":1,"budget_kind":"bounded_calls",
        "deadline_unix_ms":proxy::now_ms()+60_000,"max_input_bytes":1024,"max_output_bytes":4096,"max_output_tokens":12,
        "provider_credential":"private-fixture-key"});
    let lease: contract::Lease = serde_json::from_value(value).unwrap();
    let credential = lease.provider_credential.as_ref().unwrap();
    let connection = proxy::selected_connection("openrouter.chat", credential).unwrap();
    assert_eq!(
        connection.endpoint,
        "https://openrouter.ai/api/v1/chat/completions"
    );
    assert!(!connection.platform_funded);
    assert!(proxy::selected_connection("google.vertex.chat", credential).is_err());
}

#[test]
fn chat_requests_are_stateless_capped_and_meter_terminal_usage() {
    let body = json!({"model":"particle-ai/particle-1","messages":[{"role":"user","content":"hello"}],
        "stream":true,"stream_options":{"include_usage":true},"max_completion_tokens":12,
        "tools":[{"type":"function","function":{"name":"test","parameters":{"type":"object"}}}]});
    assert!(policy::inspect("openrouter.chat", &serde_json::to_vec(&body).unwrap()).is_ok());
    let mut suffix = body.clone();
    suffix["model"] = json!("openai/test-model:free");
    assert!(policy::inspect("openrouter.chat", &serde_json::to_vec(&suffix).unwrap()).is_ok());
    for patch in [
        json!({"max_completion_tokens":0}),
        json!({"stream_options":{}}),
        json!({"tools":[{"type":"web_search"}]}),
        json!({"messages":[{"role":"user","content":[{"type":"image_url","image_url":"https://private"}]}]}),
        json!({"provider":{"order":["other-account"]}}),
    ] {
        let mut request = body.clone();
        request
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(
            policy::inspect("openrouter.chat", &serde_json::to_vec(&request).unwrap()).is_err()
        );
    }
    let mut usage = stream::Usage::default();
    usage
        .push(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
            Route::OpenRouter,
        )
        .unwrap();
    usage
        .push(
            b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2}}\n\n",
            Route::OpenRouter,
        )
        .unwrap();
    assert!(usage.receipt().is_none());
    usage.push(b"data: [DONE]\n\n", Route::OpenRouter).unwrap();
    assert_eq!(usage.receipt(), Some((4, 2)));
}

#[tokio::test]
async fn openrouter_search_with_an_instance_connection_reaches_the_provider() {
    for enabled in [false, true] {
        let mut fixture = Fixture::new().await;
        let tenant = only_tenant(&mut fixture.broker);
        let connection = &mut tenant.binding.connections[0];
        connection.route = Route::OpenRouter;
        connection.models = vec!["particle-ai/particle-1".into()];
        tenant.sources[0] = Arc::new(config::CredentialSource::Selected(
            contract::ProviderCredential("test-provider-token".into()),
        ));
        let mut lease = fixture.lease();
        lease["provider"] = json!("openrouter.chat");
        lease["model_id"] = json!("particle-ai/particle-1");
        lease["web_search"] = json!(enabled);
        fixture.claim(lease).await;
        fixture.completion().await;
        let terminal = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2,\"server_tool_use_details\":{\"web_search_requests\":1}}}\n\ndata: [DONE]\n\n";
        fixture.upstream(terminal).await;
        let tool = json!({"type":"openrouter:web_search","parameters":{"engine":"exa","max_results":10,"max_characters":1000,"max_uses":20}});
        let body = json!({"model":"particle-ai/particle-1","messages":[{"role":"user","content":"Search the web for the latest stable Rust release"}],"tools":[tool],"stream":true,"stream_options":{"include_usage":true},"max_completion_tokens":12});
        let request = Request::post("/openrouter/v1/chat/completions")
            .header("authorization", "Bearer opaque-permit")
            .header(
                "x-model-service-authorization",
                format!("Bearer {}", "a".repeat(64)),
            )
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = fixture
            .broker
            .clone()
            .router()
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            if enabled {
                StatusCode::OK
            } else {
                StatusCode::FORBIDDEN
            }
        );
        let returned = to_bytes(response.into_body(), 4096).await.unwrap();
        let receipt = fixture.receipt().await;
        let upstream = fixture.upstream.received_requests().await.unwrap();
        assert_eq!(upstream.len(), usize::from(enabled));
        if enabled {
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&upstream[0].body).unwrap(),
                body
            );
            assert_eq!(returned.as_ref(), terminal.as_bytes());
            assert_eq!(receipt["outcome"], "completed");
        }
        let requests = fixture.studio.received_requests().await.unwrap();
        let claim = requests
            .iter()
            .find(|r| r.url.path() == "/internal/models/claim")
            .unwrap();
        let claim: serde_json::Value = serde_json::from_slice(&claim.body).unwrap();
        assert_eq!(claim["web_search_capable"], true);
        println!(
            "OpenRouter instance connection: web_search={enabled}, provider requests={}, search declaration and response preserved",
            upstream.len()
        );
    }
}

#[tokio::test]
async fn refused_search_logs_the_check_without_claiming_or_disclosing_content() {
    let fixture = Fixture::new().await;
    let logs = Logs::capture();
    let body = json!({"model":"particle-ai/particle-1","messages":[{"role":"user","content":"private-query-marker"}],
        "tools":[{"type":"openrouter:web_search","parameters":{"engine":"exa","max_results":10,"max_characters":1000,"max_uses":21}}],
        "stream":true,"stream_options":{"include_usage":true},"max_completion_tokens":12});
    let request = Request::post("/openrouter/v1/chat/completions")
        .header("authorization", "Bearer private-permit-marker")
        .header(
            "x-model-service-authorization",
            format!("Bearer {}", ingress("one")),
        )
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = fixture
        .broker
        .clone()
        .router()
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(fixture.studio.received_requests().await.unwrap().is_empty());
    assert!(
        fixture
            .upstream
            .received_requests()
            .await
            .unwrap()
            .is_empty()
    );
    let lines = logs.lines("model_request_refused");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("openrouter.chat"));
    assert!(lines[0].contains("particle-ai/particle-1"));
    assert!(lines[0].contains("max_uses must be an integer from 1 to 20"));
    assert!(!lines[0].contains("private-query-marker"));
    assert!(!lines[0].contains("private-permit-marker"));
    logs.assert_no_secret();
    println!("{}", lines[0]);
}

#[tokio::test]
async fn chat_route_forwards_the_host_credential_and_settles_usage() {
    let mut fixture = Fixture::new().await;
    let tenant = only_tenant(&mut fixture.broker);
    let connection = &mut tenant.binding.connections[0];
    connection.route = Route::OpenRouter;
    connection.models = vec!["particle-ai/particle-1".into()];
    tenant.sources[0] = Arc::new(config::CredentialSource::Selected(
        contract::ProviderCredential("test-provider-token".into()),
    ));
    let mut lease = fixture.lease();
    lease["provider"] = json!("openrouter.chat");
    lease["model_id"] = json!("particle-ai/particle-1");
    fixture.claim(lease).await;
    fixture.completion().await;
    fixture.upstream("data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":2}}\n\ndata: [DONE]\n\n").await;
    let request = Request::post("/openrouter/v1/chat/completions")
        .header("authorization","Bearer opaque-permit")
        .header("x-model-service-authorization",format!("Bearer {}","a".repeat(64)))
        .header("content-type","application/json")
        .body(Body::from(json!({"model":"particle-ai/particle-1","messages":[{"role":"user","content":"hello"}],"stream":true,"stream_options":{"include_usage":true},"max_completion_tokens":12}).to_string())).unwrap();
    let response = fixture
        .broker
        .clone()
        .router()
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    assert!(!String::from_utf8_lossy(&body).contains("test-provider-token"));
    let receipt = fixture.receipt().await;
    assert_eq!(receipt["outcome"], "completed");
    assert_eq!(receipt["input_tokens"], 4);
    assert_eq!(receipt["output_tokens"], 2);
}

#[tokio::test]
async fn selected_credential_owner_does_not_bill_colliding_platform_uuid() {
    let mut fixture = Fixture::new().await;
    only_tenant(&mut fixture.broker).binding.connections[0].platform_funded = true;
    let tenant = fixture.broker.table().tenants[0].clone();
    let mut lease: contract::Lease = serde_json::from_value(fixture.lease()).unwrap();
    assert!(stream::platform_funded(&tenant, &lease));
    lease.selected_provider = true;
    assert!(!stream::platform_funded(&tenant, &lease));
}

#[tokio::test]
async fn selected_anthropic_key_uses_api_key_header() {
    let mut fixture = Fixture::new().await;
    let tenant = only_tenant(&mut fixture.broker);
    let connection = &mut tenant.binding.connections[0];
    connection.route = Route::Anthropic;
    connection.models = vec!["claude-test".into()];
    tenant.sources[0] = Arc::new(config::CredentialSource::Selected(
        contract::ProviderCredential("selected-key".into()),
    ));
    let mut lease = fixture.lease();
    lease["provider"] = json!("anthropic.messages");
    lease["model_id"] = json!("claude-test");
    fixture.claim(lease).await;
    fixture.completion().await;
    Mock::given(path("/v1/responses"))
        .and(header("x-api-key", "selected-key"))
        .and(|request: &wiremock::Request| request.headers.get("authorization").is_none())
        .respond_with(ResponseTemplate::new(200).set_body_raw("data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":2}}}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":1}}\n\ndata: {\"type\":\"message_stop\"}\n\n", "text/event-stream"))
        .expect(1).mount(&fixture.upstream).await;
    let request = Request::post("/anthropic/v1/messages")
        .header("authorization", "Bearer opaque-permit")
        .header("x-model-service-authorization", format!("Bearer {}", "a".repeat(64)))
        .header("content-type", "application/json")
        .body(Body::from(json!({"model":"claude-test","messages":[{"role":"user","content":"hello"}],"stream":true,"max_tokens":12}).to_string())).unwrap();
    let response = fixture
        .broker
        .clone()
        .router()
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(fixture.receipt().await["outcome"], "completed");
}

/// The tenant model ingress credential of tenant `id` in these configurations.
pub(crate) fn ingress(id: &str) -> String {
    match id {
        "one" => "a",
        "two" => "c",
        _ => "d",
    }
    .repeat(64)
}

/// Collects what the broker logs on this thread while it lives.
pub(crate) struct Logs {
    written: Arc<std::sync::Mutex<Vec<u8>>>,
    _guard: tracing::subscriber::DefaultGuard,
}
struct LogWriter(Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for LogWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Logs {
    pub(crate) fn capture() -> Self {
        // With one subscriber alive, a log line that another test's thread reaches first is
        // switched off for all threads. A second one makes tracing ask every subscriber.
        static SECOND: std::sync::LazyLock<tracing::Dispatch> = std::sync::LazyLock::new(|| {
            tracing::Dispatch::new(
                tracing_subscriber::fmt()
                    .with_writer(std::io::sink)
                    .finish(),
            )
        });
        std::sync::LazyLock::force(&SECOND);
        let written = Arc::new(std::sync::Mutex::new(Vec::new()));
        let writer = written.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || LogWriter(writer.clone()))
            .finish();
        Self {
            written,
            _guard: tracing::subscriber::set_default(subscriber),
        }
    }
    pub(crate) fn lines(&self, message: &str) -> Vec<String> {
        String::from_utf8(self.written.lock().unwrap().clone())
            .unwrap()
            .lines()
            .filter(|line| line.contains(message))
            .map(str::to_owned)
            .collect()
    }
    /// No line carries a credential or an authority.
    pub(crate) fn assert_no_secret(&self) {
        let all = self.lines("");
        assert!(
            all.iter().all(|line| !line.contains("authority-")
                && !line.contains(&ingress("one"))
                && !line.contains(&ingress("two"))),
            "{all:#?}"
        );
    }
}

/// Writes `bytes` as the private file `path`, replacing it whole.
pub(crate) fn write_private(path: &std::path::Path, bytes: &[u8]) {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let temporary = path.with_extension("tmp");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .unwrap()
        .write_all(bytes)
        .unwrap();
    std::fs::rename(temporary, path).unwrap();
}
/// Writes `config` as the broker's configuration file in `directory`.
pub(crate) fn write_config(
    directory: &std::path::Path,
    config: &serde_json::Value,
) -> std::path::PathBuf {
    let path = directory.join("config.json");
    write_private(&path, &serde_json::to_vec(config).unwrap());
    path
}
/// A model call from tenant `id`, with a call permit.
pub(crate) fn request_as(id: &str) -> Request<Body> {
    Request::post("/openai/v1/responses")
        .header("authorization", "Bearer opaque-permit")
        .header("x-model-service-authorization", format!("Bearer {}", ingress(id)))
        .header("content-type", "application/json")
        .body(Body::from(json!({"model":"gpt-test","input":"hello","stream":true,"max_output_tokens":12,"store":false}).to_string()))
        .unwrap()
}

#[tokio::test]
async fn vertex_session_checks_credit_once_and_returns_expiring_credentials() {
    for (credit_status, code, expected, error) in [
        (200, "", StatusCode::OK, ""),
        (
            402,
            "",
            StatusCode::PAYMENT_REQUIRED,
            "model_session_unavailable",
        ),
        (
            409,
            "no_credit",
            StatusCode::PAYMENT_REQUIRED,
            "model_session_unavailable",
        ),
        (
            409,
            "credit_held",
            StatusCode::TOO_MANY_REQUESTS,
            "model_session_unavailable",
        ),
        (
            409,
            "",
            StatusCode::SERVICE_UNAVAILABLE,
            "model_session_unavailable",
        ),
        (403, "", StatusCode::FORBIDDEN, "model_session_unavailable"),
        (403, "billing_ended", StatusCode::FORBIDDEN, "billing_ended"),
    ] {
        let mut f = Fixture::new().await;
        let billing = MockServer::start().await;
        let metadata = MockServer::start().await;
        let outbox = tempfile::tempdir().unwrap();
        let tenant = only_tenant(&mut f.broker);
        tenant.billing = Some(Arc::new(super::billing::Billing {
            authority: super::authority::Authority {
                client: reqwest::Client::new(),
                base: billing.uri(),
                token: zeroize::Zeroizing::new("billing-only".into()),
            },
            outbox: Arc::new(
                super::outbox::Outbox::open(
                    outbox.path().to_path_buf(),
                    super::outbox::Settled::Archive,
                )
                .unwrap(),
            ),
            tenant: "one".into(),
        }));
        tenant.sources = vec![Arc::new(super::config::CredentialSource::Google(Arc::new(
            super::google::Source::for_test(metadata.uri()),
        )))];
        Mock::given(path("/api/internal/billing/model-session"))
            .and(wiremock::matchers::body_json(json!({"resourceId":"one"})))
            .respond_with(
                ResponseTemplate::new(credit_status)
                    .set_body_json(json!({"allowed":true,"code":code})),
            )
            .expect(1)
            .mount(&billing)
            .await;
        if credit_status == 200 {
            Mock::given(path("/email"))
                .respond_with(
                    ResponseTemplate::new(200)
                        .insert_header("metadata-flavor", "Google")
                        .set_body_string("models@project.iam.gserviceaccount.com"),
                )
                .expect(1)
                .mount(&metadata)
                .await;
            Mock::given(path("/token")).respond_with(ResponseTemplate::new(200)
                .insert_header("metadata-flavor","Google").set_body_json(json!({"access_token":"test-token","token_type":"Bearer","expires_in":600})))
                .expect(1).mount(&metadata).await;
        }
        let request = Request::builder()
            .method("POST")
            .uri("/sessions/vertex")
            .header("authorization", "Bearer authority-only")
            .body(Body::empty())
            .unwrap();
        let response = f.broker.router().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        if credit_status == 200 {
            assert_eq!(body["access_token"], "test-token");
            assert_eq!(body["expires_in"], 600);
        } else {
            assert_eq!(body, json!({ "error": error }));
            assert!(metadata.received_requests().await.unwrap().is_empty());
        }
        assert!(f.studio.received_requests().await.unwrap().is_empty());
    }
}

#[test]
fn bedrock_configuration_needs_no_google_identity() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "b".repeat(64)).unwrap();
    let mut value = config_value(file.path());
    value.as_object_mut().unwrap().remove("google_subject");
    value.as_object_mut().unwrap().remove("google_email");
    let connection = &mut value["tenants"][0]["connections"][0];
    connection.as_object_mut().unwrap().remove("federation");
    connection["bedrock"] = json!({"region":"us-west-2"});
    connection["models"] = json!(["us.anthropic.claude-sonnet-5-5"]);
    let loaded = config::Config::parse(&serde_json::to_vec(&value).unwrap()).unwrap();
    let authorities = [(
        file.path().to_owned(),
        Ok(zeroize::Zeroizing::new("b".repeat(64))),
    )]
    .into();
    let validated = loaded.validate(&authorities, None).unwrap();
    assert!(validated.skipped.is_empty());
    assert!(validated.bindings[0].connections[0].platform_funded);
    assert_eq!(validated.bindings[0].connections[0].route, Route::Anthropic);
    assert!(matches!(
        validated.bindings[0].connections[0].source,
        config::SourceBinding::Bedrock(_)
    ));
}

#[tokio::test]
async fn bedrock_stream_uses_signed_workload_credentials_and_retains_usage() {
    for outcome in ["completed", "failed", "unknown"] {
        let mut fixture = Fixture::new().await;
        let tenant = only_tenant(&mut fixture.broker);
        tenant.binding.connections[0].route = Route::Anthropic;
        tenant.binding.connections[0].models = vec!["us.anthropic.claude-sonnet-5-5".into()];
        tenant.sources[0] = Arc::new(config::CredentialSource::Bedrock(Arc::new(
            crate::bedrock::Source::fixture(),
        )));
        let mut lease = fixture.lease();
        lease["provider"] = json!("anthropic.messages");
        lease["model_id"] = json!("us.anthropic.claude-sonnet-5-5");
        fixture.claim(lease).await;
        fixture.completion().await;
        let mut native = crate::bedrock::fixture_stream(&[
            json!({"type":"message_start","message":{"usage":{"input_tokens":2,"cache_read_input_tokens":4}}}),
            json!({"type":"message_delta","usage":{"output_tokens":1}}),
        ]);
        if outcome == "failed" {
            native.extend(crate::bedrock::fixture_exception());
        } else {
            native.extend(crate::bedrock::fixture_stream(&[
                json!({"type":"message_stop"}),
            ]));
            if outcome == "unknown" {
                *native.last_mut().unwrap() ^= 1;
            }
        }
        Mock::given(path(
            "/model/us.anthropic.claude-sonnet-5-5/invoke-with-response-stream",
        ))
        .and(header("x-amz-security-token", "test-session"))
        .and(header("x-amzn-bedrock-accept", "application/json"))
        .and(|request: &wiremock::Request| {
            request
                .headers
                .get("authorization")
                .is_some_and(|value| value.to_str().unwrap().starts_with("AWS4-HMAC-SHA256 "))
                && request.headers.get("x-api-key").is_none()
        })
        .and(|request: &wiremock::Request| {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            body["anthropic_version"] == "bedrock-2023-05-31"
                && body.get("model").is_none()
                && body.get("stream").is_none()
        })
        .respond_with(
            ResponseTemplate::new(200).set_body_raw(native, "application/vnd.amazon.eventstream"),
        )
        .expect(1)
        .mount(&fixture.upstream)
        .await;
        let request = Request::post("/anthropic/v1/messages")
        .header("authorization", "Bearer opaque-permit")
        .header("x-model-service-authorization", format!("Bearer {}", "a".repeat(64)))
        .header("content-type", "application/json")
        .body(Body::from(json!({"model":"us.anthropic.claude-sonnet-5-5","messages":[{"role":"user","content":"hello"}],"stream":true,"max_tokens":12}).to_string())).unwrap();
        let response = fixture
            .broker
            .clone()
            .router()
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 4096).await;
        if outcome == "unknown" {
            if let Ok(body) = body {
                assert!(!String::from_utf8_lossy(&body).contains("message_stop"));
            }
        } else {
            let body = body.unwrap();
            assert!(!String::from_utf8_lossy(&body).contains("test-session"));
            assert!(!String::from_utf8_lossy(&body).contains("private provider detail"));
        }
        let receipt = fixture.receipt().await;
        assert_eq!(receipt["outcome"], outcome);
        if outcome == "completed" {
            assert_eq!(receipt["input_tokens"], 6);
            assert_eq!(receipt["output_tokens"], 1);
        }
    }
}

#[test]
fn anthropic_metadata_accepts_only_a_bounded_safety_digest() {
    let request = |metadata| {
        serde_json::to_vec(&json!({
            "model":"us.anthropic.claude-sonnet-4-6", "messages":[],
            "stream":true, "max_tokens":16, "metadata":metadata
        }))
        .unwrap()
    };
    assert!(
        policy::inspect(
            "anthropic.messages",
            &request(json!({"user_id":"a".repeat(64)}))
        )
        .is_ok()
    );
    for metadata in [
        json!({"user_id":"arbitrary"}),
        json!({"user_id":null}),
        json!({"userId":"a".repeat(64)}),
        json!({}),
        json!({"user_id":"a".repeat(64),"extra":"value"}),
    ] {
        assert!(policy::inspect("anthropic.messages", &request(metadata)).is_err());
    }
}

#[test]
fn anthropic_prompt_cache_markers_preserve_stateless_tool_boundaries() {
    let request = |cache| {
        serde_json::to_vec(&json!({
            "model":"us.anthropic.claude-sonnet-4-6", "stream":true, "max_tokens":16,
            "system":[{"type":"text","text":"hello","cache_control":cache}],
            "messages":[{"role":"user","content":"hi"}]
        }))
        .unwrap()
    };
    for cache in [
        json!({"type":"ephemeral"}),
        json!({"type":"ephemeral","ttl":"1h"}),
    ] {
        assert!(policy::inspect("anthropic.messages", &request(cache)).is_ok());
    }
    for cache in [
        json!({"type":"persistent"}),
        json!({"type":"ephemeral","ttl":"1d"}),
        json!({"type":"ephemeral","source":"external"}),
    ] {
        assert!(policy::inspect("anthropic.messages", &request(cache)).is_err());
    }
}

#[test]
fn inline_base64_images_are_admitted_only_with_strict_mime_magic_and_structure() {
    const PNG_B64: &str = "iVBORw0KGgo=";
    const JPEG_B64: &str = "/9j/4AAQ";
    const GIF_B64: &str = "R0lGODlh";
    const WEBP_B64: &str = "UklGRgAAAABXRUJQ";
    const SVG_B64: &str = "PHN2Zy8+";
    const HTML_B64: &str = "PGh0bWw+";

    let png_uri = format!("data:image/png;base64,{PNG_B64}");
    let jpeg_uri = format!("data:image/jpeg;base64,{JPEG_B64}");
    let gif_uri = format!("data:image/gif;base64,{GIF_B64}");
    let webp_uri = format!("data:image/webp;base64,{WEBP_B64}");

    // 1. Positive: Chat Completions routes (user + tool messages, all 4 safe raster MIME types, optional detail)
    for route in ["openrouter.chat", "tuara.chat", "openai.chat"] {
        for (uri, detail) in [
            (&png_uri, None),
            (&jpeg_uri, Some("low")),
            (&gif_uri, Some("high")),
            (&webp_uri, Some("auto")),
        ] {
            let mut image_url = json!({"url": uri});
            if let Some(detail) = detail {
                image_url["detail"] = json!(detail);
            }
            for role in ["user", "tool"] {
                let body = json!({
                    "model": "particle-ai/particle-1",
                    "messages": [{
                        "role": role,
                        "content": [
                            {"type": "text", "text": "describe this"},
                            {"type": "image_url", "image_url": image_url}
                        ]
                    }],
                    "stream": true,
                    "stream_options": {"include_usage": true},
                    "max_completion_tokens": 12
                });
                let bytes = serde_json::to_vec(&body).unwrap();
                assert!(
                    policy::inspect(route, &bytes).is_ok(),
                    "expected {route} {role} to admit valid inline image"
                );
                assert!(
                    policy::inspect_web(route, &bytes).is_ok(),
                    "expected inspect_web {route} {role} to admit valid inline image"
                );
            }
        }
    }

    // 2. Positive: OpenAI Responses (user message + function_call_output)
    for input in [
        json!([{"role":"user","content":[{"type":"input_text","text":"hi"},{"type":"input_image","image_url":png_uri,"detail":"high"}]}]),
        json!([{"type":"message","role":"user","content":[{"type":"input_image","image_url":webp_uri}]}]),
        json!([{"type":"function_call_output","call_id":"c1","output":[{"type":"input_image","image_url":jpeg_uri}]}]),
    ] {
        let body = json!({"model":"gpt-test","input":input,"stream":true,"store":false,"max_output_tokens":12});
        assert!(
            policy::inspect_web("openai.responses", &serde_json::to_vec(&body).unwrap()).is_ok(),
            "{body}"
        );
    }

    // 3. Positive: Anthropic Messages (user direct image + 1-level tool_result image)
    for content in [
        json!([{"type":"image","source":{"type":"base64","media_type":"image/png","data":PNG_B64}}]),
        json!([{"type":"tool_result","tool_use_id":"t1","content":[{"type":"image","source":{"type":"base64","media_type":"image/webp","data":WEBP_B64}}]}]),
    ] {
        let body = json!({"model":"claude-test","messages":[{"role":"user","content":content}],"stream":true,"max_tokens":12});
        assert!(
            policy::inspect_web("anthropic.messages", &serde_json::to_vec(&body).unwrap()).is_ok(),
            "{body}"
        );
    }

    // 4. Negative: Chat Completions remote URLs, bad schemes, bad MIME, magic spoofing, bad base64, bad placement
    let chat_base = |messages: serde_json::Value| {
        json!({
            "model": "particle-ai/particle-1",
            "messages": messages,
            "stream": true,
            "stream_options": {"include_usage": true},
            "max_completion_tokens": 12
        })
    };
    for bad_messages in [
        // Remote URLs & non-data schemes
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.com/a.png"}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"http://169.254.169.254/latest/meta-data/"}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"file:///etc/passwd"}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"javascript:alert(1)"}}]}]),
        // Disallowed MIME / uppercase scheme / extra data-URI params / non-base64
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":format!("data:text/html;base64,{HTML_B64}")}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":format!("data:image/svg+xml;base64,{SVG_B64}")}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":format!("data:image/jpg;base64,{JPEG_B64}")}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":format!("data:image/png;charset=utf-8;base64,{PNG_B64}")}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":format!("DATA:image/png;base64,{PNG_B64}")}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png,rawbytes"}}]}]),
        // Magic-byte spoofing
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":format!("data:image/png;base64,{SVG_B64}")}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":format!("data:image/jpeg;base64,{PNG_B64}")}}]}]),
        // Malformed / non-canonical base64
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,"}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,===="}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgp="}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0K\nGgo="}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgo"}}]}]),
        // Structural / extra-field / role smuggling
        json!([{"role":"assistant","content":[{"type":"image_url","image_url":{"url":png_uri}}]}]),
        json!([{"role":"system","content":[{"type":"image_url","image_url":{"url":png_uri}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":png_uri}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":png_uri,"detail":"ultra"}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":png_uri,"detail":null}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":png_uri,"file_url":"https://evil"}}]}]),
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":png_uri},"url":"https://evil"}]}]),
        json!([{"role":"user","content":[{"type":"text","text":"hi","url":"https://evil"}]}]),
    ] {
        let body = chat_base(bad_messages);
        assert!(
            policy::inspect_web("openrouter.chat", &serde_json::to_vec(&body).unwrap()).is_err(),
            "expected refusal for {body}"
        );
    }

    // 5. Negative: OpenAI Responses smuggling
    for bad_input in [
        json!([{"role":"user","content":[{"type":"input_image","image_url":"https://evil.com/a.png"}]}]),
        json!([{"role":"user","content":[{"type":"input_image","file_id":"file-123"}]}]),
        json!([{"role":"user","content":[{"type":"input_image","image_url":png_uri,"file_id":"file-123"}]}]),
        json!([{"role":"assistant","content":[{"type":"input_image","image_url":png_uri}]}]),
        json!([{"type":"other","role":"user","content":[{"type":"input_image","image_url":png_uri}]}]),
        json!([{"role":"user","content":[{"type":"input_image","image_url":png_uri,"detail":"ultra"}]}]),
    ] {
        let body = json!({"model":"gpt-test","input":bad_input,"stream":true,"store":false,"max_output_tokens":12});
        assert!(
            policy::inspect_web("openai.responses", &serde_json::to_vec(&body).unwrap()).is_err(),
            "expected refusal for {body}"
        );
    }

    // 6. Negative: Anthropic Messages smuggling
    for bad_messages in [
        json!([{"role":"user","content":[{"type":"image","source":{"type":"url","url":"https://evil.com/a.png"}}]}]),
        json!([{"role":"user","content":[{"type":"image","source":{"type":"file","file_id":"file-123"}}]}]),
        json!([{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/svg+xml","data":SVG_B64}}]}]),
        json!([{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":PNG_B64,"url":"https://evil"}}]}]),
        json!([{"role":"user","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":PNG_B64},"cache_control":{"type":"ephemeral"}}]}]),
        json!([{"role":"assistant","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":PNG_B64}}]}]),
        // 2-level nested tool_result must not admit images
        json!([{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":[{"type":"tool_result","tool_use_id":"t2","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":PNG_B64}}]}]}]}]),
    ] {
        let body =
            json!({"model":"claude-test","messages":bad_messages,"stream":true,"max_tokens":12});
        assert!(
            policy::inspect_web("anthropic.messages", &serde_json::to_vec(&body).unwrap()).is_err(),
            "expected refusal for {body}"
        );
    }

    // 7. Negative: Duplicate JSON key smuggling (literal and unicode-escaped)
    for raw in [
        format!(
            r#"{{"model":"particle-ai/particle-1","messages":[{{"role":"user","content":[{{"type":"image_url","image_url":{{"url":"https://169.254.169.254/","url":"{png_uri}"}}}}]}}],"stream":true,"stream_options":{{"include_usage":true}},"max_completion_tokens":12}}"#
        ),
        format!(
            r#"{{"model":"particle-ai/particle-1","messages":[{{"role":"user","content":[{{"type":"image_url","image_url":{{"\u0075rl":"https://evil.example/","url":"{png_uri}"}}}}]}}],"stream":true,"stream_options":{{"include_usage":true}},"max_completion_tokens":12}}"#
        ),
        r#"{"model":"particle-ai/particle-1","messages":[{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://evil"}}]}],"messages":[{"role":"user","content":"hi"}],"stream":true,"stream_options":{"include_usage":true},"max_completion_tokens":12}"#.to_owned(),
    ] {
        let err = policy::inspect_web("openrouter.chat", raw.as_bytes()).unwrap_err();
        assert_eq!(err.to_string(), "duplicate JSON key");
    }
}

fn anthropic_body(messages: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(
        &json!({"model":"claude-test","messages":messages,"stream":true,"max_tokens":12}),
    )
    .unwrap()
}

#[test]
fn tool_arguments_in_history_are_data_on_every_route() {
    // A question with links, answered by a member, comes back in the next turn's history.
    let arguments = json!({
        "prompt": "Which page should we use?",
        "links": [{"label": "Pricing", "url": "https://example.com/pricing"}],
        "options": [{"label": "Pricing"}, {"label": "Docs"}],
        "source": {"type": "url", "url": "https://example.com/docs"},
        "type": "page"
    });
    let result = json!({"answer": "Pricing", "url": "https://example.com/pricing"}).to_string();
    let encoded = arguments.to_string();

    let anthropic = anthropic_body(json!([
        {"role":"user","content":"Help me choose a page"},
        {"role":"assistant","content":[
            {"type":"text","text":"One question first."},
            {"type":"tool_use","id":"t1","name":"ask_question","input":arguments}
        ]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":result}]}
    ]));
    policy::inspect_web("anthropic.messages", &anthropic).unwrap();
    // A `type` that names web evidence is still only an argument.
    let mut evidence: serde_json::Value = serde_json::from_slice(&anthropic).unwrap();
    evidence["messages"][1]["content"][1]["input"]["type"] = json!("web_search_tool_result");
    policy::inspect_web(
        "anthropic.messages",
        &serde_json::to_vec(&evidence).unwrap(),
    )
    .unwrap();

    let responses = json!({"model":"gpt-test","stream":true,"store":false,"max_output_tokens":12,"input":[
        {"type":"function_call","call_id":"t1","name":"ask_question","arguments":encoded},
        {"type":"function_call_output","call_id":"t1","output":result}
    ]});
    policy::inspect_web("openai.responses", &serde_json::to_vec(&responses).unwrap()).unwrap();

    let chat = json!({"model":"any/model","stream":true,"stream_options":{"include_usage":true},"max_completion_tokens":12,"messages":[
        {"role":"assistant","content":null,"tool_calls":[{"id":"t1","type":"function","function":{"name":"ask_question","arguments":encoded}}]},
        {"role":"tool","tool_call_id":"t1","content":result}
    ]});
    for route in ["openrouter.chat", "tuara.chat", "openai.chat"] {
        policy::inspect_web(route, &serde_json::to_vec(&chat).unwrap()).unwrap();
    }

    let gemini = json!({"generationConfig":{"maxOutputTokens":12},"contents":[
        {"role":"model","parts":[{"functionCall":{"name":"ask_question","args":arguments}}]},
        {"role":"user","parts":[{"functionResponse":{"name":"ask_question","response":{"url":"https://example.com/pricing","source":"docs"}}}]}
    ]});
    google::inspect("gemini-4-argon", &serde_json::to_vec(&gemini).unwrap()).unwrap();
}

#[test]
fn only_an_assistant_tool_use_input_is_exempt_from_the_remote_content_guard() {
    let image = json!({"type":"image","source":{"type":"url","url":"https://evil.example/a.png"}});
    let document =
        json!({"type":"document","source":{"type":"url","url":"https://evil.example/a.pdf"}});
    let links = json!({"url":"https://example.com"});
    let tool_use = json!({"type":"tool_use","id":"t1","name":"ask_question","input":links});
    let with = |key: &str, value: &serde_json::Value| {
        let mut block = tool_use.clone();
        block[key] = value.clone();
        block
    };
    let user = |content: serde_json::Value| json!([{"role":"user","content":content}]);
    let assistant = |content: serde_json::Value| json!([{"role":"assistant","content":content}]);
    // The baseline passes, so each refusal below comes from what it adds.
    policy::inspect_web(
        "anthropic.messages",
        &anthropic_body(assistant(json!([tool_use]))),
    )
    .unwrap();

    for remote in [&image, &document] {
        for messages in [
            json!([remote]),
            user(json!([remote])),
            user(json!([{"type":"tool_result","tool_use_id":"t1","content":[remote]}])),
            // Beside, on, or around a tool_use block.
            assistant(json!([tool_use, remote])),
            assistant(json!([with("source", &remote["source"])])),
            assistant(json!([with("content", &json!([remote]))])),
            assistant(json!([{"type":"text","text":"x","content":[tool_use, remote]}])),
            // An `input` that is not the arguments object of an assistant tool_use block.
            assistant(json!([with("input", &json!([remote]))])),
            assistant(json!([{"type":"text","text":"x","input":remote}])),
            assistant(json!([{"type":"tool_result","tool_use_id":"t1","input":remote}])),
            assistant(json!([{"type":"text","text":"x","content":[with("input", remote)]}])),
            assistant(json!(with("input", remote))),
            user(json!([with("input", remote)])),
            user(
                json!([{"type":"tool_result","tool_use_id":"t1","content":[with("input", remote)]}]),
            ),
            json!([{"role":"assistant","type":"tool_use","input":remote,"content":"x"}]),
        ] {
            assert!(
                policy::inspect_web("anthropic.messages", &anthropic_body(messages.clone()))
                    .is_err(),
                "expected refusal for {messages}"
            );
        }
        // The same block shape means nothing on another route.
        let chat = json!({"model":"any/model","stream":true,"stream_options":{"include_usage":true},"max_completion_tokens":12,
            "messages":assistant(json!([with("input", remote)]))});
        assert!(
            policy::inspect_web("openrouter.chat", &serde_json::to_vec(&chat).unwrap()).is_err()
        );
    }
    let mut system: serde_json::Value = serde_json::from_slice(&anthropic_body(json!([]))).unwrap();
    system["system"] = json!([with("input", &image)]);
    assert!(
        policy::inspect_web("anthropic.messages", &serde_json::to_vec(&system).unwrap()).is_err()
    );
}

#[test]
fn tool_use_input_keeps_the_request_depth_limit() {
    let nested = |levels: usize| {
        let mut input = json!("leaf");
        for _ in 0..levels {
            input = json!({"nested": input});
        }
        anthropic_body(
            json!([{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"x","input":input}]}]),
        )
    };
    // The input sits at depth 5 of the request, and depth 32 is the last one allowed.
    assert!(policy::inspect_web("anthropic.messages", &nested(27)).is_ok());
    assert!(policy::inspect_web("anthropic.messages", &nested(28)).is_err());
}

#[tokio::test]
async fn openrouter_inline_png_passes_proxy_while_remote_image_url_is_refused() {
    let mut fixture = Fixture::new().await;
    let tenant = only_tenant(&mut fixture.broker);
    let connection = &mut tenant.binding.connections[0];
    connection.route = Route::OpenRouter;
    connection.models = vec!["particle-ai/particle-1".into()];
    tenant.sources[0] = Arc::new(config::CredentialSource::Selected(
        contract::ProviderCredential("test-provider-token".into()),
    ));
    let mut lease = fixture.lease();
    lease["provider"] = json!("openrouter.chat");
    lease["model_id"] = json!("particle-ai/particle-1");
    fixture.claim(lease).await;
    fixture.completion().await;
    let terminal = "data: {\"choices\":[{\"delta\":{\"content\":\"I see a PNG\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":4}}\n\ndata: [DONE]\n\n";
    fixture.upstream(terminal).await;

    let valid_body = json!({
        "model": "particle-ai/particle-1",
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "What is in this image?"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBORw0KGgo="}}
            ]
        }],
        "stream": true,
        "stream_options": {"include_usage": true},
        "max_completion_tokens": 12
    });
    let request = Request::post("/openrouter/v1/chat/completions")
        .header("authorization", "Bearer opaque-permit")
        .header(
            "x-model-service-authorization",
            format!("Bearer {}", "a".repeat(64)),
        )
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&valid_body).unwrap()))
        .unwrap();
    let response = fixture
        .broker
        .clone()
        .router()
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body =
        String::from_utf8(to_bytes(response.into_body(), 4096).await.unwrap().to_vec()).unwrap();
    assert!(body.contains("I see a PNG"));

    let remote_body = json!({
        "model": "particle-ai/particle-1",
        "messages": [{
            "role": "user",
            "content": [
                {"type": "image_url", "image_url": {"url": "https://169.254.169.254/secret.png"}}
            ]
        }],
        "stream": true,
        "stream_options": {"include_usage": true},
        "max_completion_tokens": 12
    });
    let refused_request = Request::post("/openrouter/v1/chat/completions")
        .header("authorization", "Bearer opaque-permit")
        .header(
            "x-model-service-authorization",
            format!("Bearer {}", "a".repeat(64)),
        )
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&remote_body).unwrap()))
        .unwrap();
    let refused_response = fixture
        .broker
        .router()
        .oneshot(refused_request)
        .await
        .unwrap();
    assert_eq!(refused_response.status(), StatusCode::BAD_REQUEST);
}

#[test]
fn platform_openrouter_requires_exact_model_one_source_and_billing_outbox() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut value = config_value(file.path());
    let authorities = [(
        file.path().to_owned(),
        Ok(zeroize::Zeroizing::new("b".repeat(64))),
    )]
    .into();
    let connection = &mut value["tenants"][0]["connections"][0];
    connection.as_object_mut().unwrap().remove("federation");
    connection["openrouter"] = json!(true);
    connection["models"] = json!(["particle-ai/particle-1"]);
    let validate = |value: &serde_json::Value, root: Option<&std::path::Path>| {
        config::Config::parse(&serde_json::to_vec(value).unwrap())
            .unwrap()
            .validate(&authorities, root)
            .unwrap()
    };
    let root = Some(std::path::Path::new("/run/outbox"));
    let loaded = validate(&value, root);
    assert!(loaded.skipped.is_empty());
    let binding = &loaded.bindings[0];
    let source = &binding.connections[0];
    assert!(source.platform_funded);
    assert_eq!(source.route, Route::OpenRouter);
    assert_eq!(
        source.endpoint,
        "https://openrouter.ai/api/v1/chat/completions"
    );
    assert!(
        binding
            .shared_billing_dir
            .as_ref()
            .unwrap()
            .starts_with("/run/outbox/inference")
    );
    assert!(validate(&value, None).bindings.is_empty());
    let connection = &mut value["tenants"][0]["connections"][0];
    connection["bedrock"] = json!({"region":"us-west-2"});
    assert!(validate(&value, root).bindings.is_empty());
    let connection = &mut value["tenants"][0]["connections"][0];
    connection.as_object_mut().unwrap().remove("bedrock");
    connection["models"] = json!(["other/model"]);
    assert!(validate(&value, root).bindings.is_empty());
}

#[tokio::test]
async fn platform_openrouter_reserves_and_settles_the_tenants_actual_tokens() {
    let mut f = Fixture::new().await;
    let authority = MockServer::start().await;
    let outbox = tempfile::tempdir().unwrap();
    let tenant = only_tenant(&mut f.broker);
    let binding = &mut tenant.binding.connections[0];
    binding.platform_funded = true;
    binding.route = Route::OpenRouter;
    binding.models = vec!["particle-ai/particle-1".into()];
    binding.endpoint = format!("{}/api/v1/chat/completions", f.upstream.uri());
    tenant.sources[0] = Arc::new(config::CredentialSource::OpenRouter(
        crate::contract::ProviderCredential("fixture-only".into()),
    ));
    tenant.binding.shared_billing_dir = Some(outbox.path().to_path_buf());
    assert!(!tenant.billing_enabled(Route::Anthropic));
    tenant.billing = Some(Arc::new(super::billing::Billing {
        authority: super::authority::Authority {
            client: reqwest::Client::new(),
            base: authority.uri(),
            token: zeroize::Zeroizing::new("billing-only".to_owned()),
        },
        outbox: Arc::new(
            super::outbox::Outbox::open(
                outbox.path().to_path_buf(),
                super::outbox::Settled::Archive,
            )
            .unwrap(),
        ),
        tenant: "one".to_owned(),
    }));
    let mut lease = f.lease();
    lease["provider"] = json!("openrouter.chat");
    lease["model_id"] = json!("particle-ai/particle-1");
    let mut request = f.request();
    *request.uri_mut() = "/openrouter/v1/chat/completions".parse().unwrap();
    *request.body_mut() = Body::from(json!({"model":lease["model_id"],"messages":[{"role":"user","content":"hello"}],"stream":true,"max_completion_tokens":12,"stream_options":{"include_usage":true}}).to_string());
    for (route, payload) in [
        ("reservations", json!({"requestId":f.call,"units":1036})),
        (
            "usage",
            json!({"eventId":f.call,"reservationId":f.call,"units":5}),
        ),
    ] {
        Mock::given(path(format!("/api/internal/billing/{route}")))
            .and(wiremock::matchers::body_partial_json(
                json!({"resourceId":"one","meter":"inference","connectionOwnership":"platform"}),
            ))
            .and(wiremock::matchers::body_partial_json(payload))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&authority)
            .await;
    }
    f.claim(lease).await;
    f.completion().await;
    let body = "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n";
    Mock::given(path("/api/v1/chat/completions"))
        .and(header("authorization", "Bearer fixture-only"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .expect(1)
        .mount(&f.upstream)
        .await;
    let response = f.broker.clone().router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(to_bytes(response.into_body(), 8192).await.unwrap(), body);
    assert_eq!(f.receipt().await["outcome"], "completed");
    for req in authority.received_requests().await.unwrap() {
        println!("{} {}", req.url.path(), String::from_utf8_lossy(&req.body));
    }
}

/// Every paid call that ends without usage tells billing once to give its hold back, and no
/// such call is charged: a failed or refused provider answer, a success that is no stream, a
/// provider error event, a body that breaks off, a client that goes away, and a hold billing
/// answered with an error, which it may have taken all the same.
#[tokio::test]
async fn a_paid_call_that_ends_without_usage_releases_its_hold() {
    const PART: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n";
    const FAILED: &str = "data: {\"type\":\"response.failed\"}\n\n";
    let stream = |body: &str| ResponseTemplate::new(200).set_body_raw(body, "text/event-stream");
    for (case, reserve, answer) in [
        ("provider error status", 200, ResponseTemplate::new(500)),
        ("provider refuses", 200, ResponseTemplate::new(429)),
        ("success without a stream", 200, ResponseTemplate::new(200)),
        ("provider error event", 200, stream(FAILED)),
        ("the body breaks off", 200, stream(PART)),
        (
            "the client goes away",
            200,
            stream(TERMINAL).set_delay(std::time::Duration::from_secs(30)),
        ),
        ("billing failed to answer", 500, stream(TERMINAL)),
        ("a proxy gave up waiting", 408, stream(TERMINAL)),
    ] {
        let mut f = Fixture::new().await;
        let authority = MockServer::start().await;
        let outbox = tempfile::tempdir().unwrap();
        let tenant = only_tenant(&mut f.broker);
        tenant.binding.connections[0].platform_funded = true;
        tenant.billing = Some(Arc::new(super::billing::Billing {
            authority: super::authority::Authority {
                client: reqwest::Client::new(),
                base: authority.uri(),
                token: zeroize::Zeroizing::new("billing-only".to_owned()),
            },
            outbox: Arc::new(
                super::outbox::Outbox::open(
                    outbox.path().to_path_buf(),
                    super::outbox::Settled::Archive,
                )
                .unwrap(),
            ),
            tenant: "one".to_owned(),
        }));
        Mock::given(path("/api/internal/billing/reservations"))
            .respond_with(ResponseTemplate::new(reserve).set_body_json(json!({})))
            .mount(&authority)
            .await;
        Mock::given(path("/api/internal/billing/reservations/release"))
            .and(header("authorization", "Bearer billing-only"))
            .and(wiremock::matchers::body_json(
                json!({"resourceId":"one","reservationId":f.call}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"released":true})))
            .mount(&authority)
            .await;
        f.claim(f.lease()).await;
        f.completion().await;
        Mock::given(path("/v1/responses"))
            .respond_with(answer)
            .mount(&f.upstream)
            .await;
        let call = f.broker.clone().router().oneshot(f.request());
        if case == "the client goes away" {
            // The provider has the request and the client stops waiting for it.
            let gone = tokio::time::timeout(std::time::Duration::from_millis(500), call).await;
            assert!(gone.is_err(), "{case}");
        } else {
            let _ = to_bytes(call.await.unwrap().into_body(), 8192).await;
        }
        let settled = outbox.path().join(format!("{}.settled", f.call));
        for _ in 0..200 {
            if settled.exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        let sent: Vec<_> = authority
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|request| request.url.path().to_owned())
            .filter(|path| path != "/api/internal/billing/reservations")
            .collect();
        assert_eq!(
            sent,
            ["/api/internal/billing/reservations/release"],
            "{case}"
        );
    }
}

/// Billing frees the credit of a call it heard nothing about 35 minutes after it was held.
/// That is safe only because no paid call outlives its lease, and because no lease runs
/// longer than 30 minutes from before the hold. So wherever a call stands when its lease
/// ends, it ends too, and a longer lease is refused before anything is held.
#[tokio::test]
async fn a_paid_call_never_outlives_its_lease_and_a_longer_lease_holds_nothing() {
    use std::time::Duration;
    const LEASE_MS: u64 = 1_500;
    const PART: &[u8] = b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"Hi\"}\n\n";
    for case in [
        "the provider never answers",
        "the provider never stops sending",
        "the provider goes silent",
        "the client reads nothing",
        "the lease is longer than 30 minutes",
    ] {
        let mut f = Fixture::new().await;
        let authority = MockServer::start().await;
        let outbox = tempfile::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let provider = axum::Router::new().route(
            "/v1/responses",
            axum::routing::post(move || async move {
                if case == "the provider never answers" {
                    std::future::pending::<()>().await;
                }
                let stream = async_stream::stream! {
                    loop {
                        yield Ok::<_, std::io::Error>(bytes::Bytes::from_static(PART));
                        if case == "the provider goes silent" {
                            std::future::pending::<()>().await;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                };
                (
                    [("content-type", "text/event-stream")],
                    Body::from_stream(stream),
                )
            }),
        );
        let provider = tokio::spawn(async move { axum::serve(listener, provider).await });
        let tenant = only_tenant(&mut f.broker);
        tenant.binding.connections[0].platform_funded = true;
        tenant.binding.connections[0].endpoint = format!("http://{address}/v1/responses");
        tenant.billing = Some(Arc::new(super::billing::Billing {
            authority: super::authority::Authority {
                client: reqwest::Client::new(),
                base: authority.uri(),
                token: zeroize::Zeroizing::new("billing-only".to_owned()),
            },
            outbox: Arc::new(
                super::outbox::Outbox::open(
                    outbox.path().to_path_buf(),
                    super::outbox::Settled::Archive,
                )
                .unwrap(),
            ),
            tenant: "one".to_owned(),
        }));
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&authority)
            .await;
        Mock::given(path("/internal/models/authorize"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"authorized":true})))
            .mount(&f.studio)
            .await;
        let mut lease = f.lease();
        lease["max_output_bytes"] = (16 * 1024 * 1024).into();
        let long = case == "the lease is longer than 30 minutes";
        let lasts = if long {
            super::policy::MAX_LEASE_MS + 60_000
        } else {
            LEASE_MS
        };
        lease["deadline_unix_ms"] = (super::proxy::now_ms() + lasts).into();
        f.claim(lease).await;
        f.completion().await;

        let started = std::time::Instant::now();
        let answer = f.broker.clone().router().oneshot(f.request());
        let response = tokio::time::timeout(Duration::from_secs(10), answer)
            .await
            .unwrap_or_else(|_| panic!("{case}: the call outlived its lease"))
            .unwrap();
        if long {
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            let asked = authority.received_requests().await.unwrap();
            assert!(asked.is_empty(), "{case}: billing was asked for a hold");
            provider.abort();
            continue;
        }
        // The client keeps its side open, so only the lease can end the call.
        let (parts, body) = response.into_parts();
        let _unread = if case == "the client reads nothing" {
            Some(body)
        } else {
            let _ = tokio::time::timeout(Duration::from_secs(10), to_bytes(body, 1 << 20)).await;
            None
        };
        let released = outbox.path().join(format!("{}.settled", f.call));
        while !released.exists() && started.elapsed() < Duration::from_secs(10) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let ended = started.elapsed();
        println!("{case}: {} ended after {ended:?}", parts.status);
        assert!(released.exists(), "{case}: the call outlived its lease");
        assert!(ended >= Duration::from_millis(LEASE_MS - 100), "{case}");
        assert!(ended < Duration::from_millis(LEASE_MS + 1_000), "{case}");
        provider.abort();
    }
}

/// A provider's 401 for a key someone entered says the key is refused. Hamster's own OpenRouter
/// key is not the team's to fix, so its 401 is a provider problem. Neither is tried again.
#[tokio::test]
async fn only_a_refused_entered_key_is_class_key() {
    let key = || contract::ProviderCredential("refused-key".into());
    for (source, class) in [
        (config::CredentialSource::Selected(key()), "key"),
        (config::CredentialSource::OpenRouter(key()), "provider"),
    ] {
        let mut f = Fixture::new().await;
        only_tenant(&mut f.broker).sources[0] = Arc::new(source);
        f.claim(f.lease()).await;
        f.completion().await;
        Mock::given(path("/v1/responses"))
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&f.upstream)
            .await;
        let response = f
            .broker
            .clone()
            .router()
            .oneshot(f.request())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(body["error"]["class"], class);
        assert_eq!(f.receipt().await["outcome"], "failed");
    }
}

/// Today's token charges: each hosted wire's terminal stream yields the same receipt.
#[test]
fn todays_broker_usage_charges_stay_on_their_provider() {
    let cases: &[(Route, &str, (u64, u64))] = &[
        (Route::OpenAiResponses, TERMINAL, (2, 3)),
        (
            Route::OpenAiChat,
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n",
            (2, 3),
        ),
        (
            Route::OpenRouter,
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n",
            (2, 3),
        ),
        (
            Route::Tuara,
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":3}}\n\ndata: [DONE]\n\n",
            (2, 3),
        ),
        (
            Route::Anthropic,
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":2}}}\n\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":3}}\n\ndata: {\"type\":\"message_stop\"}\n\n",
            (2, 3),
        ),
        (
            Route::Google,
            "data: {\"candidates\":[{\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":2,\"candidatesTokenCount\":3}}\n\n",
            (2, 3),
        ),
        // Google counts the prompt tokens of its own tool use apart; they are charged input.
        (
            Route::Google,
            "data: {\"candidates\":[{\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":2,\"toolUsePromptTokenCount\":4,\"candidatesTokenCount\":3}}\n\n",
            (6, 3),
        ),
    ];
    for (route, stream, receipt) in cases {
        let mut usage = super::stream::Usage::default();
        usage.push(stream.as_bytes(), *route).unwrap();
        assert_eq!(usage.receipt(), Some(*receipt), "{route:?}");
    }
}

/// Shared billing still charges only OpenRouter; every other route stays on the tenant bill
/// only when the tenant has no shared directory.
#[test]
fn todays_billing_enabled_charges_stay_on_their_route() {
    let mut tenant = config::Tenant::fixture("one", "http://studio".into());
    let routes = [
        Route::OpenRouter,
        Route::Tuara,
        Route::OpenAiChat,
        Route::OpenAiResponses,
        Route::Anthropic,
        Route::Google,
    ];
    for route in routes {
        assert!(tenant.billing_enabled(route), "{route:?}");
    }
    tenant.binding.shared_billing_dir = Some("/tmp/shared-billing".into());
    assert!(tenant.billing_enabled(Route::OpenRouter));
    for route in [
        Route::Tuara,
        Route::OpenAiChat,
        Route::OpenAiResponses,
        Route::Anthropic,
        Route::Google,
    ] {
        assert!(!tenant.billing_enabled(route), "{route:?}");
    }
}
