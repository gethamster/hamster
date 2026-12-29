use super::events::Events;
use super::history;
use super::hosted::{Failure, Hosted, NO_CREDIT, TOO_LARGE, TOO_LARGE_FOR_SMALL};
use super::tools::{self, Tools};
use super::transcript::Transcript;
use super::turn::{Outcome, Session};
use adam::model::{FinishReason, GenerateResult, GeneratedPart, ModelRequest};
use adam_protocol::{
    AssistantContentPart, AssistantMessageContent, ModelMessage, ToolContentPart, ToolResultOutput,
};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const SESSION: &str = "6f1c2a4e-0b7d-4c55-9a3e-2d8f1b6c7e90";

/// The hosted model, answering from a script and keeping every request it was sent.
#[derive(Default)]
struct Scripted {
    answers: Mutex<VecDeque<Result<GenerateResult, Failure>>>,
    requests: Mutex<Vec<ModelRequest>>,
    window: Option<u64>,
}

impl Scripted {
    fn new(answers: Vec<Result<GenerateResult, Failure>>) -> Self {
        Self {
            answers: Mutex::new(answers.into()),
            requests: Mutex::default(),
            window: None,
        }
    }
    /// A model whose server states that it reads `window` tokens.
    fn reading(window: u64, answers: Vec<Result<GenerateResult, Failure>>) -> Self {
        Self {
            window: Some(window),
            ..Self::new(answers)
        }
    }
    fn sizes(&self) -> Vec<usize> {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .map(|request| crate::budgets::request_bytes(request, None).unwrap().len())
            .collect()
    }
    fn sent(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

#[async_trait::async_trait]
impl Hosted for Scripted {
    fn model(&self) -> &str {
        "gemini-test"
    }
    fn window(&self) -> Option<u64> {
        self.window
    }
    async fn generate(&self, request: ModelRequest) -> Result<GenerateResult, Failure> {
        self.requests.lock().unwrap().push(request);
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Err(Failure::End("the script ran out".into())))
    }
}

fn call(id: &str, name: &str, input: Value) -> GeneratedPart {
    GeneratedPart::ToolCall {
        tool_call_id: id.into(),
        tool_name: name.into(),
        raw_input: input.to_string(),
        input,
        provider_executed: false,
        invalid: None,
        provider_metadata: Some(
            json!({"googleVertex":{"thoughtSignature":format!("sig-{id}")}})
                .as_object()
                .cloned()
                .unwrap(),
        ),
    }
}

fn reply(content: Vec<GeneratedPart>, finish: FinishReason) -> Result<GenerateResult, Failure> {
    Ok(GenerateResult {
        content,
        finish_reason: Some(finish),
        ..GenerateResult::default()
    })
}

fn text(text: &str) -> Result<GenerateResult, Failure> {
    reply(
        vec![GeneratedPart::Text {
            text: text.into(),
            provider_metadata: None,
        }],
        FinishReason::Stop,
    )
}

/// A workspace, the session's directory and the event file, all in one temporary directory.
struct Place {
    _root: tempfile::TempDir,
    workspace: PathBuf,
    state: PathBuf,
    events: PathBuf,
}

impl Place {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("app");
        std::fs::create_dir_all(&workspace).unwrap();
        Self {
            state: root.path().join("native").join(SESSION),
            events: root.path().join("turn.jsonl"),
            workspace,
            _root: root,
        }
    }

    fn tools(&self) -> Tools {
        let path = std::env::var("PATH").unwrap_or_default();
        Tools::new(self.workspace.clone(), vec![("PATH".into(), path)])
    }

    async fn run(&self, hosted: &Scripted, resume: bool, prompt: &str) -> Outcome {
        self.run_with(hosted, resume, prompt, adam::CancelToken::new())
            .await
    }

    async fn run_with(
        &self,
        hosted: &Scripted,
        resume: bool,
        prompt: &str,
        cancel: adam::CancelToken,
    ) -> Outcome {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.events)
            .unwrap();
        let events = Events::to(Box::new(file));
        let tools = self.tools();
        Session {
            hosted,
            tools: &tools,
            state: &self.state,
            events: &events,
            cancel,
        }
        .run(SESSION, resume, prompt)
        .await
    }

    fn events(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.events)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn transcript(&self) -> Transcript {
        Transcript::load(&self.state).unwrap().unwrap()
    }
}

fn tool_results(message: &ModelMessage) -> Vec<(String, ToolResultOutput)> {
    match message {
        ModelMessage::Tool { content, .. } => content
            .iter()
            .filter_map(|part| match part {
                ToolContentPart::ToolResult {
                    tool_call_id,
                    output,
                    ..
                } => Some((tool_call_id.clone(), output.clone())),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

#[test]
fn the_command_line_names_the_session_its_directory_and_the_task() {
    let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
    let parsed = super::parse(&args(&[
        "--resume",
        SESSION,
        "--state",
        "/sandbox/.coding/native/x",
        "--scope",
        r#"{"sessionId":"s"}"#,
        "--model",
        r#"{"provider":"openrouter","modelId":"m"}"#,
        "--",
        "Fix",
        "the tabs",
    ]))
    .unwrap();
    assert!(parsed.resume);
    assert_eq!(
        parsed.model,
        Some(json!({"provider":"openrouter","modelId":"m"}))
    );
    assert_eq!(parsed.prompt, "Fix the tabs");
    assert_eq!(parsed.scope, Some(json!({"sessionId":"s"})));
    assert!(
        super::parse(&args(&[
            "--session-id",
            "not-a-uuid",
            "--state",
            "/s",
            "--",
            "x"
        ]))
        .is_err()
    );
    assert!(
        super::parse(&args(&[
            "--session-id",
            SESSION,
            "--state",
            "relative",
            "--",
            "x"
        ]))
        .is_err()
    );
    assert!(
        super::parse(&args(&[
            "--session-id",
            SESSION,
            "--state",
            "/s",
            "--",
            " "
        ]))
        .is_err()
    );
}

/// The session sends its calls as the delivery agent's go: the relay, OpenShell's Vertex
/// provider, else the provider itself.
#[test]
fn the_route_follows_the_agents_own_model_calls() {
    let route = |pairs: &[(&str, &str)]| {
        super::route(|name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        })
    };
    let vertex = ("SYSTEM_AGENT_MODEL_PROVIDER", "vertex");
    assert_eq!(
        route(&[vertex, ("SYSTEM_AGENT_MODEL_BROKER_RELAY", "1")]),
        super::Route::Relay
    );
    assert_eq!(
        route(&[vertex, ("GOOGLE_VERTEX_AI_TOKEN", "placeholder")]),
        super::Route::Gateway
    );
    assert_eq!(
        route(&[vertex, ("GOOGLE_VERTEX_AI_TOKEN", "")]),
        super::Route::Direct
    );
    assert_eq!(
        route(&[("SYSTEM_AGENT_MODEL_PROVIDER", "chatgpt")]),
        super::Route::Direct
    );
}

/// Without the broker the session runs only on a provider whose credential the sandbox can
/// hold, and only at an endpoint the sandbox may reach.
#[test]
fn a_direct_model_needs_a_provider_the_sandbox_holds_a_key_for() {
    let error = |selection: Value| {
        format!(
            "{:#}",
            crate::model_selection::coding_model(&selection)
                .err()
                .unwrap()
        )
    };
    assert!(
        error(json!({"provider":"vertex","modelId":"gemini"})).contains("cannot run on the vertex")
    );
    assert!(
        error(json!({"provider":"chatgpt","modelId":"gpt"})).contains("cannot run on the chatgpt")
    );
    assert!(
        error(json!({"provider":"openai-compatible","modelId":"llama3","baseUrl":"http://127.0.0.1:11434/v1"}))
            .contains("endpoint")
    );
    assert!(error(json!({"provider":"openrouter","modelId":" "})).contains("Invalid"));
    assert!(error(json!({"modelId":"m"})).contains("not named"));
}

/// Every provider the team can choose for built-in coding becomes a broker call, on the wire
/// Studio reserves for it. A provider only a subscription or the installation has does not.
#[test]
fn the_teams_model_is_called_through_the_broker_on_its_own_wire() {
    let compatible = |transport: &str| {
        json!({"provider":"openai-compatible","modelId":"qwen","transport":transport,
            "baseUrl":"https://models.example.com/v1"})
    };
    for (selection, wire) in [
        (
            json!({"provider":"openrouter","modelId":"particle-ai/particle-1","chosen":true}),
            "openrouter.chat",
        ),
        (
            json!({"provider":"tuara","modelId":"org/model"}),
            "tuara.chat",
        ),
        (
            json!({"provider":"openai","modelId":"gpt-6"}),
            "openai.responses",
        ),
        (
            json!({"provider":"anthropic","modelId":"claude-sonnet-5"}),
            "anthropic.messages",
        ),
        (compatible("chat"), "openai.chat"),
        (compatible("responses"), "openai-compatible.responses"),
    ] {
        let model = crate::model_selection::brokered_coding_model(&selection).unwrap();
        assert_eq!(model.provider(), wire, "{selection}");
        assert_eq!(model.model_id(), selection["modelId"], "{selection}");
    }
    for provider in ["chatgpt", "vertex"] {
        let selection = json!({"provider":provider,"modelId":"m"});
        assert!(crate::model_selection::brokered_coding_model(&selection).is_err());
    }
}

/// Studio's reason why the team's model cannot run is what the thread reads, whatever this
/// sandbox could call instead.
#[test]
fn a_refused_model_starts_no_session_on_another_one() {
    let why = "The model `a/b` cannot call tools, so it cannot write code.";
    let error = super::hosted::from_environment(None, Some(&json!({ "refusal": why })))
        .err()
        .unwrap();
    assert_eq!(
        error
            .downcast_ref::<super::hosted::Refused>()
            .unwrap()
            .to_string(),
        why
    );
}

/// What a person can fix is said with what to do, by the broker's class or, without a
/// broker, by the provider's own status.
#[test]
fn a_lasting_provider_failure_says_what_to_do() {
    use super::hosted::{KEY_REFUSED, NOT_OFFERED, OUT_OF_CREDIT, classify};
    use adam::model::ModelError;
    let class = |reason: &str| ModelError::AdmissionRefused {
        reason: reason.into(),
        message: "The model did not answer.".into(),
        retryable: false,
    };
    let status = |status, message: &str| ModelError::ApiCall {
        provider: "openrouter.chat".into(),
        status,
        message: message.into(),
        body: String::new(),
        data: None,
        retryable: None,
    };
    for (error, sentence) in [
        (class("team_model_out_of_credit"), OUT_OF_CREDIT),
        (class("team_model_key_invalid"), KEY_REFUSED),
        (class("team_model_not_offered"), NOT_OFFERED),
        (status(402, "Insufficient credits"), OUT_OF_CREDIT),
        (status(401, "No auth credentials found"), KEY_REFUSED),
        (
            status(404, "No endpoints found that support tool use"),
            NOT_OFFERED,
        ),
    ] {
        assert_eq!(classify(error), Failure::End(sentence.into()));
    }
    let long = "This endpoint's maximum context length is 128000 tokens.";
    assert_eq!(classify(status(400, long)), Failure::TooLarge);
}

#[tokio::test]
async fn a_turn_runs_every_tool_call_of_a_response_and_returns_their_results_together() {
    let place = Place::new();
    let hosted = Scripted::new(vec![
        reply(
            vec![
                call(
                    "c1",
                    "write_file",
                    json!({"filePath":"notes.txt","content":"one\n"}),
                ),
                call(
                    "c2",
                    "bash",
                    json!({"command":"cat notes.txt; echo two >> notes.txt"}),
                ),
            ],
            FinishReason::ToolCalls,
        ),
        text("Wrote the notes."),
    ]);
    let outcome = place.run(&hosted, false, "Write the notes.").await;
    assert_eq!(outcome, Outcome::Done("Wrote the notes.".into()));
    assert_eq!(
        std::fs::read_to_string(place.workspace.join("notes.txt")).unwrap(),
        "one\ntwo\n"
    );
    // Both results went back in one message, and the signatures came back unchanged.
    let second = &hosted.requests.lock().unwrap()[1];
    let results = tool_results(second.messages.last().unwrap());
    assert_eq!(
        results
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<Vec<_>>(),
        ["c1", "c2"]
    );
    let ToolResultOutput::Json { value } = &results[1].1 else {
        panic!("{results:?}")
    };
    assert_eq!(value["stdout"], "one\n");
    let ModelMessage::Assistant {
        content: AssistantMessageContent::Parts(parts),
        ..
    } = &second.messages[1]
    else {
        panic!()
    };
    assert!(parts.iter().all(|part| matches!(part,
        AssistantContentPart::ToolCall { provider_options: Some(options), tool_call_id, .. }
            if options["googleVertex"]["thoughtSignature"] == format!("sig-{tool_call_id}"))));
    // Claude-style events: init, a line per tool call, the text, the result.
    let events = place.events();
    let kinds: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(
        kinds,
        ["system", "tool_use", "tool_use", "assistant", "result"]
    );
    assert_eq!(events[0]["session_id"], SESSION);
    assert_eq!(events[4]["is_error"], false);
    assert_eq!(events[4]["result"], "Wrote the notes.");
}

#[tokio::test]
async fn a_cut_off_reply_is_asked_again_and_a_truncated_text_continues() {
    let place = Place::new();
    let hosted = Scripted::new(vec![
        reply(Vec::new(), FinishReason::Length),
        reply(
            vec![GeneratedPart::Text {
                text: "Half".into(),
                provider_metadata: None,
            }],
            FinishReason::Length,
        ),
        text("Done."),
    ]);
    assert_eq!(
        place.run(&hosted, false, "Task.").await,
        Outcome::Done("Done.".into())
    );
    let requests = hosted.requests.lock().unwrap().clone();
    let last = |request: &ModelRequest| match request.messages.last().unwrap() {
        ModelMessage::User { content, .. } => serde_json::to_string(content).unwrap(),
        other => panic!("{other:?}"),
    };
    assert!(last(&requests[1]).contains("cut off at the output limit"));
    assert!(last(&requests[2]).contains("Continue where it stopped"));

    // Cut off again and again: the turn stops and says so.
    let place = Place::new();
    let hosted = Scripted::new(
        (0..4)
            .map(|_| reply(Vec::new(), FinishReason::Length))
            .collect(),
    );
    let Outcome::Failed(why) = place.run(&hosted, false, "Task.").await else {
        panic!()
    };
    assert!(why.contains("several times in a row"), "{why}");
}

#[tokio::test(start_paused = true)]
async fn a_used_budget_is_waited_out_visibly_and_the_turn_continues() {
    let place = Place::new();
    let hosted = Scripted::new(vec![
        Err(Failure::Budget),
        Err(Failure::Budget),
        text("Done."),
    ]);
    assert_eq!(
        place.run(&hosted, false, "Task.").await,
        Outcome::Done("Done.".into())
    );
    let waits: Vec<Value> = place
        .events()
        .into_iter()
        .filter(|event| event["subtype"] == "waiting")
        .collect();
    assert_eq!(waits.len(), 2);
    assert!(waits[0]["message"].as_str().unwrap().contains("budget"));
    assert_eq!(waits[0]["retry_in_seconds"], 15);
    assert_eq!(waits[1]["retry_in_seconds"], 30);
}

#[tokio::test]
async fn no_credit_and_a_refusal_end_the_turn_with_a_sentence_for_the_person() {
    let place = Place::new();
    let hosted = Scripted::new(vec![Err(Failure::End(NO_CREDIT.into()))]);
    let outcome = place.run(&hosted, false, "Task.").await;
    assert_eq!(outcome, Outcome::Failed(NO_CREDIT.into()));
    assert_eq!(outcome.exit_code(), 1);
    let result = place.events().pop().unwrap();
    assert_eq!(result["is_error"], true);
    assert_eq!(result["result"], NO_CREDIT);
}

#[tokio::test]
async fn a_request_too_large_is_trimmed_harder_once_then_ends_the_turn() {
    let place = Place::new();
    let hosted = Scripted::new(vec![Err(Failure::TooLarge), text("Done.")]);
    assert_eq!(
        place.run(&hosted, false, "Task.").await,
        Outcome::Done("Done.".into())
    );
    assert_eq!(hosted.sent(), 2);
    let place = Place::new();
    let hosted = Scripted::new(vec![Err(Failure::TooLarge), Err(Failure::TooLarge)]);
    assert_eq!(
        place.run(&hosted, false, "Task.").await,
        Outcome::Failed(TOO_LARGE.into())
    );
    assert_eq!(hosted.sent(), 2);
}

/// A call whose result is 30,000 bytes, near the most the history keeps of one.
fn long_output(id: &str) -> Result<GenerateResult, Failure> {
    let command = "head -c 30000 /dev/zero | tr '\\0' a";
    reply(
        vec![call(id, "bash", json!({ "command": command }))],
        FinishReason::ToolCalls,
    )
}

/// A server that reads 32,000 tokens: the work goes on past what fits at once, because older
/// steps make room, and the result the model just asked for is always whole.
#[tokio::test]
async fn a_small_model_works_on_with_a_shorter_history() {
    let place = Place::new();
    let answers = ["c1", "c2", "c3", "c4", "c5"].map(long_output);
    let hosted = Scripted::reading(32_000, answers.into_iter().chain([text("Done.")]).collect());
    assert_eq!(
        place.run(&hosted, false, "Task.").await,
        Outcome::Done("Done.".into())
    );
    let sizes = hosted.sizes();
    assert_eq!(sizes.len(), 6);
    assert!(sizes.iter().all(|bytes| *bytes <= 72_000), "{sizes:?}");
    let requests = hosted.requests.lock().unwrap();
    for request in requests.iter().skip(1) {
        let (_, output) = tool_results(request.messages.last().unwrap()).remove(0);
        let shown = serde_json::to_string(&output).unwrap();
        assert!(shown.len() > 30_000, "{}", shown.len());
    }
    // A short request asks for the same output as on any model; a long one for what is left.
    let asked: Vec<u64> = requests
        .iter()
        .map(|request| request.max_output_tokens.unwrap())
        .collect();
    assert_eq!(asked[0], 16_384);
    assert!(
        asked.iter().all(|tokens| (8_000..=16_384).contains(tokens)),
        "{asked:?}"
    );
}

/// The estimate never ends the work: only the server's refusal does, and only when nothing is
/// left to shorten.
#[tokio::test]
async fn a_small_model_stops_only_when_its_server_refuses_what_cannot_be_shorter() {
    let place = Place::new();
    let hosted = Scripted::reading(
        32_000,
        vec![
            long_output("c1"),
            long_output("c2"),
            Err(Failure::TooLarge),
            text("Done."),
        ],
    );
    assert_eq!(
        place.run(&hosted, false, "Task.").await,
        Outcome::Done("Done.".into())
    );
    let sizes = hosted.sizes();
    assert!(sizes[3] < sizes[2], "{sizes:?}");

    let place = Place::new();
    let task = "word ".repeat(40_000);
    let hosted = Scripted::reading(32_000, vec![text("Done.")]);
    assert_eq!(
        place.run(&hosted, false, &task).await,
        Outcome::Done("Done.".into())
    );
    let place = Place::new();
    let hosted = Scripted::reading(32_000, vec![Err(Failure::TooLarge)]);
    assert_eq!(
        place.run(&hosted, false, &task).await,
        Outcome::Failed(TOO_LARGE_FOR_SMALL.into())
    );
    assert_eq!(hosted.sent(), 1);
}

/// A model that reads 64,000 tokens or more, or does not say, works as before.
#[tokio::test]
async fn other_models_keep_their_history_and_their_output() {
    for window in [None, Some(64_000), Some(1_000_000)] {
        let place = Place::new();
        let answers = ["c1", "c2", "c3"].map(long_output);
        let hosted = Scripted {
            window,
            ..Scripted::new(answers.into_iter().chain([text("Done.")]).collect())
        };
        place.run(&hosted, false, "Task.").await;
        assert!(hosted.sizes()[3] > 90_000, "{window:?}");
        let requests = hosted.requests.lock().unwrap();
        assert!(
            requests
                .iter()
                .all(|request| request.max_output_tokens == Some(16_384))
        );
    }
}

#[tokio::test]
async fn a_steer_continues_the_same_session_and_a_new_start_never_overwrites_it() {
    let place = Place::new();
    let hosted = Scripted::new(vec![text("First."), text("Second.")]);
    place.run(&hosted, false, "First task.").await;
    assert_eq!(
        place.run(&hosted, true, "Also this.").await,
        Outcome::Done("Second.".into())
    );
    let messages = hosted.requests.lock().unwrap()[1].messages.clone();
    assert_eq!(messages.len(), 3, "task, answer, steer: {messages:?}");
    assert!(matches!(
        place.run(&hosted, false, "Again.").await,
        Outcome::Failed(why) if why.contains("already exists")
    ));
}

/// A process killed during a tool call: the written result stays, the running call is
/// reported interrupted, the call that never started is reported not run, and none of the
/// three runs again.
#[tokio::test]
async fn a_killed_session_resumes_without_running_any_tool_call_twice() {
    let place = Place::new();
    let marker = place.workspace.join("runs.txt");
    let bash = |id: &str| {
        call(
            id,
            "bash",
            json!({"command":format!("echo {id} >> runs.txt")}),
        )
    };
    let assistant = super::turn::tests_support::assistant(&[bash("c1"), bash("c2"), bash("c3")]);
    std::fs::write(&marker, "c1\nc2\n").unwrap();
    Transcript {
        session_id: SESSION.into(),
        messages: vec![ModelMessage::user_text("Task."), assistant],
        results: vec![ToolContentPart::ToolResult {
            tool_call_id: "c1".into(),
            tool_name: "bash".into(),
            output: ToolResultOutput::Json {
                value: json!({"exitCode":0}),
            },
            provider_options: None,
        }],
        running: Some("c2".into()),
        removed_steps: 0,
    }
    .save(&place.state)
    .unwrap();
    let hosted = Scripted::new(vec![text("Checked.")]);
    assert_eq!(
        place.run(&hosted, true, "Continue the task.").await,
        Outcome::Done("Checked.".into())
    );
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "c1\nc2\n");
    let sent = &hosted.requests.lock().unwrap()[0].messages;
    let results = tool_results(&sent[2]);
    assert!(matches!(&results[0].1, ToolResultOutput::Json { .. }));
    let error = |output: &ToolResultOutput| match output {
        ToolResultOutput::ErrorText { value } => value.clone(),
        other => panic!("{other:?}"),
    };
    assert!(error(&results[1].1).contains("interrupted"));
    assert!(error(&results[2].1).contains("did not run"));
    assert!(matches!(&sent[3], ModelMessage::User { .. }));
}

#[tokio::test]
async fn a_stop_ends_a_running_command_and_leaves_a_resumable_transcript() {
    let place = Place::new();
    let hosted = Scripted::new(vec![reply(
        vec![call("c1", "bash", json!({"command":"sleep 30"}))],
        FinishReason::ToolCalls,
    )]);
    let cancel = adam::CancelToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        stop.cancel();
    });
    let started = std::time::Instant::now();
    let outcome = place.run_with(&hosted, false, "Task.", cancel).await;
    assert_eq!(outcome, Outcome::Stopped);
    assert_eq!(outcome.exit_code(), 143);
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(place.transcript().running.as_deref(), Some("c1"));
    let hosted = Scripted::new(vec![text("Resumed.")]);
    assert_eq!(
        place.run(&hosted, true, "Continue.").await,
        Outcome::Done("Resumed.".into())
    );
}

#[test]
fn edit_replaces_exact_text_once_and_says_what_to_change_otherwise() {
    let edited = tools::replace("a b a", "b", "c", false).unwrap();
    assert_eq!((edited.text.as_str(), edited.count), ("a c a", 1));
    let all = tools::replace("a b a", "a", "x", true).unwrap();
    assert_eq!((all.text.as_str(), all.count), ("x b x", 2));
    let twice = tools::replace("a b a", "a", "x", false).err().unwrap();
    assert!(
        twice.contains("2 times") && twice.contains("replaceAll"),
        "{twice}"
    );
    let missing = tools::replace("a b a", "z", "x", false).err().unwrap();
    assert!(missing.contains("does not contain oldString"), "{missing}");
    assert!(
        tools::replace("a", "", "x", false)
            .err()
            .unwrap()
            .contains("write_file")
    );
    assert!(
        tools::replace("a", "a", "a", false)
            .err()
            .unwrap()
            .contains("the same")
    );
}

#[tokio::test]
async fn the_file_tools_edit_read_and_search_the_workspace() {
    let place = Place::new();
    let tools = place.tools();
    let cancel = adam::CancelToken::new();
    std::fs::write(place.workspace.join("lib.rs"), "fn a() {}\nfn b() {}\n").unwrap();
    let run = |name: &'static str, input: Value| {
        let (tools, cancel) = (&tools, &cancel);
        async move { tools.run(name, &input, cancel).await }
    };
    let edited = run(
        "edit_file",
        json!({"filePath":"lib.rs","oldString":"fn b() {}","newString":"fn c() {}"}),
    )
    .await;
    assert!(!edited.error, "{edited:?}");
    let missing = run(
        "edit_file",
        json!({"filePath":"lib.rs","oldString":"fn b() {}","newString":"x"}),
    )
    .await;
    assert!(missing.error);
    let absent = run(
        "edit_file",
        json!({"filePath":"none.rs","oldString":"a","newString":"b"}),
    )
    .await;
    assert!(absent.error && absent.value.as_str().unwrap().contains("none.rs"));
    let read = run("read_file", json!({"filePath":"lib.rs","offset":2})).await;
    assert_eq!(read.value["content"], "2: fn c() {}\n3: ");
    let found = run("glob", json!({"pattern":"*.rs"})).await;
    assert_eq!(found.value["count"], 1, "{found:?}");
    let grep = run("grep", json!({"pattern":"fn c"})).await;
    assert_eq!(grep.value["matches"], 1, "{grep:?}");
    let unknown = run("rm", json!({})).await;
    assert!(unknown.error);
}

#[tokio::test]
async fn shell_commands_never_get_the_signing_key_or_the_relay_settings() {
    let session: Vec<(String, String)> = tools::SESSION_ONLY
        .iter()
        .map(|key| (key.to_string(), "secret".to_string()))
        .chain(
            [
                ("HOME", "/sandbox/.coding/home"),
                ("PATH", "/usr/local/bin:/usr/bin:/bin"),
                ("GIT_CONFIG_GLOBAL", "/sandbox/.gitconfig"),
                ("GITHUB_INSTALLATION_TOKEN", "openshell:resolve:env:x"),
                ("CLAUDE_CODE_OAUTH_TOKEN", "openshell:resolve:env:y"),
                ("HTTPS_PROXY", "http://egress:3128"),
            ]
            .map(|(key, value)| (key.to_string(), value.to_string())),
        )
        .collect();
    let environment = tools::shell_environment(session);
    let get = |key: &str| {
        environment
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    };
    for key in tools::SESSION_ONLY {
        assert_eq!(get(key), None, "{key}");
    }
    assert_eq!(get("CLAUDE_CODE_OAUTH_TOKEN"), None);
    assert_eq!(get("HOME"), Some("/sandbox/.coding/home"));
    assert_eq!(get("GIT_CONFIG_GLOBAL"), Some("/sandbox/.gitconfig"));
    assert_eq!(
        get("GITHUB_INSTALLATION_TOKEN"),
        Some("openshell:resolve:env:x")
    );
    assert_eq!(get("HTTPS_PROXY"), Some("http://egress:3128"));
    // And a command run with it sees none of the session's own variables.
    let dir = tempfile::tempdir().unwrap();
    let tools = Tools::new(dir.path().into(), environment);
    let ran = tools
        .run("bash", &json!({"command":"env"}), &adam::CancelToken::new())
        .await;
    let printed = ran.value["stdout"].as_str().unwrap();
    assert!(
        !printed.contains("SYSTEM_CALLBACK_SIGNING_KEY"),
        "{printed}"
    );
    assert!(printed.contains("GIT_CONFIG_GLOBAL"), "{printed}");
}

#[test]
fn old_tool_output_goes_first_then_the_oldest_steps() {
    let big = "x".repeat(40 * 1024);
    let step = |n: usize| {
        let id = format!("c{n}");
        [
            super::turn::tests_support::assistant(&[call(&id, "bash", json!({}))]),
            ModelMessage::Tool {
                content: vec![ToolContentPart::ToolResult {
                    tool_call_id: id,
                    tool_name: "bash".into(),
                    output: ToolResultOutput::Text { value: big.clone() },
                    provider_options: None,
                }],
                provider_options: None,
            },
        ]
    };
    let messages: Vec<ModelMessage> = std::iter::once(ModelMessage::user_text("Task."))
        .chain((0..20).flat_map(step))
        .collect();
    let (kept, removed) = history::compact(messages.clone(), history::TARGET_BYTES, 0);
    assert_eq!(removed, 0, "eliding old output was enough");
    let size = serde_json::to_vec(&kept).unwrap().len();
    assert!(size <= history::TARGET_BYTES, "{size}");
    assert!(
        serde_json::to_string(&kept[2])
            .unwrap()
            .contains(history::REMOVED_OUTPUT)
    );
    assert!(
        !serde_json::to_string(kept.last().unwrap())
            .unwrap()
            .contains(history::REMOVED_OUTPUT)
    );
    // A smaller target removes whole steps and says how many, once.
    let (kept, removed) = history::compact(messages, 64 * 1024, 0);
    assert!(removed > 0);
    assert!(matches!(kept[0], ModelMessage::User { .. }));
    let notes = kept
        .iter()
        .filter(|m| m.user_kind() == Some(adam_protocol::UserMessageKind::ContextCompaction))
        .count();
    assert_eq!(notes, 1);
    // Every remaining tool message still follows its call.
    for (index, message) in kept.iter().enumerate() {
        if matches!(message, ModelMessage::Tool { .. }) {
            assert!(matches!(kept[index - 1], ModelMessage::Assistant { .. }));
        }
    }
    assert_eq!(history::cap(&"y".repeat(100), 1000), "y".repeat(100));
    assert!(history::cap(&"y".repeat(5000), 1000).len() <= 1000);
}

/// The production model path against a fake Studio and a fake broker: the reservation
/// names the `coding` class, and each refusal means what the session does with it.
#[tokio::test]
#[ignore = "mutates isolated process environment; run this HTTP smoke alone"]
async fn the_relay_reserves_in_the_coding_class_and_reads_studios_refusals() {
    use super::hosted::{Adapter, Relay};
    use wiremock::{Mock, MockServer, Respond, ResponseTemplate, matchers::path_regex};
    let studio = MockServer::start().await;
    let broker = MockServer::start().await;
    let _environment = crate::budgets::smoke::StudioEnvironment::start(&studio.uri()).await;
    struct Answer(Mutex<VecDeque<ResponseTemplate>>);
    impl Respond for Answer {
        fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body["capability"], "budget.reserve");
            assert_eq!(body["arguments"]["class"], "coding");
            assert_eq!(body["arguments"]["modelId"], "gemini-4-hydrogen");
            self.0.lock().unwrap().pop_front().unwrap_or_else(|| {
                ResponseTemplate::new(200).set_body_json(json!({
                    "callId": body["arguments"]["callId"], "callPermit": "p".repeat(64),
                    "connectionId": uuid::Uuid::new_v4(), "connectionRevision": 1,
                    "outputTokens": 512, "outputBytes": 4096,
                    "policy": {"kind": "bounded_calls",
                        "deadlineUnixMs": now_ms() + 60_000,
                        "maxInputBytes": 1_048_576, "maxOutputBytes": 524_288},
                }))
            })
        }
    }
    let refused = |status: u16, code: &str| {
        ResponseTemplate::new(status)
            .set_body_json(json!({"error":"Refused.","code":code,"retryable":false}))
    };
    Mock::given(path_regex("/internal/agent/conversations/.*/operations"))
        .respond_with(Answer(Mutex::new(
            [
                refused(409, "conversation_model_budget_used"),
                refused(409, "model_request_too_large"),
                refused(402, "credit_exhausted"),
            ]
            .into(),
        )))
        .mount(&studio)
        .await;
    Mock::given(path_regex(".*:streamGenerateContent"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"done\"}]},\"finishReason\":\"STOP\"}]}\n\n",
            "text/event-stream",
        ))
        .mount(&broker)
        .await;
    let scope = json!({"organizationId":uuid::Uuid::new_v4(),"conversationId":uuid::Uuid::new_v4(),
        "actorId":uuid::Uuid::new_v4(),"sessionId":"session-1"});
    let client = crate::client::StudioClient::for_coding_session(&scope).unwrap();
    let config = crate::model_broker::Config::plain(broker.uri(), String::new());
    let relay = Relay::new(&config, client, "gemini-4-hydrogen", Adapter::Gemini);
    let request = || ModelRequest::new(vec![ModelMessage::user_text("Task.")]);
    assert_eq!(relay.generate(request()).await.err(), Some(Failure::Budget));
    assert_eq!(
        relay.generate(request()).await.err(),
        Some(Failure::TooLarge)
    );
    assert_eq!(
        relay.generate(request()).await.err(),
        Some(Failure::End(NO_CREDIT.into()))
    );
    let answered = relay.generate(request()).await.unwrap();
    assert_eq!(answered.text(), "done");
    assert_eq!(broker.received_requests().await.unwrap().len(), 1);
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

#[test]
fn a_session_directory_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let place = Place::new();
    Transcript::new(SESSION).save(&place.state).unwrap();
    let mode = std::fs::metadata(place.state.join("transcript.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o077, 0);
    assert!(Path::new(&place.state).is_dir());
}

#[tokio::test]
async fn a_resume_with_no_transcript_starts_the_session_fresh() {
    let place = Place::new();
    let hosted = Scripted::new(vec![text("Done.")]);
    assert_eq!(
        place.run(&hosted, true, "Task.").await,
        Outcome::Done("Done.".into())
    );
    assert_eq!(place.transcript().session_id, SESSION);
}

#[tokio::test]
async fn an_unreadable_or_foreign_transcript_is_kept_aside_and_the_session_starts_fresh() {
    for (resume, bad) in [
        (true, "{not json".to_owned()),
        (
            true,
            serde_json::to_string(&Transcript::new("8c1d0e2f-0000-4000-8000-000000000000"))
                .unwrap(),
        ),
        (
            false,
            serde_json::to_string(&Transcript::new("8c1d0e2f-0000-4000-8000-000000000000"))
                .unwrap(),
        ),
    ] {
        let place = Place::new();
        std::fs::create_dir_all(&place.state).unwrap();
        std::fs::write(place.state.join("transcript.json"), &bad).unwrap();
        // A temporary file a killed process left.
        std::fs::write(place.state.join(".transcript.json.0a1b"), "{").unwrap();
        let hosted = Scripted::new(vec![text("Done.")]);
        assert_eq!(
            place.run(&hosted, resume, "Task.").await,
            Outcome::Done("Done.".into()),
            "{bad}"
        );
        assert_eq!(place.transcript().session_id, SESSION);
        let names: Vec<String> = std::fs::read_dir(&place.state)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            !names
                .iter()
                .any(|name| name.starts_with(".transcript.json.")),
            "{names:?}"
        );
        let kept: Vec<&String> = names
            .iter()
            .filter(|n| n.starts_with("transcript.json.bad-"))
            .collect();
        assert_eq!(kept.len(), 1, "{names:?}");
        assert_eq!(
            std::fs::read_to_string(place.state.join(kept[0])).unwrap(),
            bad
        );
        assert!(
            place
                .events()
                .iter()
                .any(|event| event["subtype"] == "notice"
                    && event["message"].as_str().unwrap().contains("started again")),
            "{:?}",
            place.events()
        );
    }
}

/// Lines a background loop appends to `file` every 50 ms, from a grandchild of the command.
const TICKER: &str = "(while true; do echo t >> ticks.txt; sleep 0.05; done) & ";

async fn still_ticking(file: &Path) -> bool {
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let before = std::fs::read_to_string(file).unwrap_or_default().len();
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    std::fs::read_to_string(file).unwrap_or_default().len() != before
}

#[tokio::test]
async fn a_timed_out_or_stopped_command_ends_with_every_process_it_started() {
    let place = Place::new();
    let tools = place.tools();
    let ran = tools
        .run(
            "bash",
            &json!({"command":format!("{TICKER} sleep 30"),"timeoutSeconds":1}),
            &adam::CancelToken::new(),
        )
        .await;
    assert_eq!(ran.value["timedOut"], true, "{:?}", ran.value);
    assert!(!still_ticking(&place.workspace.join("ticks.txt")).await);

    let place = Place::new();
    let tools = place.tools();
    let cancel = adam::CancelToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        stop.cancel();
    });
    tools
        .run(
            "bash",
            &json!({"command":format!("{TICKER} sleep 30")}),
            &cancel,
        )
        .await;
    assert!(!still_ticking(&place.workspace.join("ticks.txt")).await);
}

/// A background process left holding the output open: what the command printed is kept.
#[tokio::test]
async fn a_command_that_leaves_a_background_process_keeps_its_output() {
    let place = Place::new();
    let ran = place
        .tools()
        .run(
            "bash",
            &json!({"command":"echo hello; sleep 5 &"}),
            &adam::CancelToken::new(),
        )
        .await;
    assert_eq!(ran.value["exitCode"], 0);
    assert_eq!(ran.value["stdout"], "hello\n", "{:?}", ran.value);
}

#[test]
fn a_model_error_is_retried_only_when_a_later_call_can_succeed() {
    use super::hosted::classify;
    use adam::model::ModelError;
    let api = |status| ModelError::ApiCall {
        provider: "google.vertex.chat".into(),
        status,
        message: "Function call is missing a thought_signature".into(),
        body: String::new(),
        data: None,
        retryable: None,
    };
    assert!(matches!(classify(api(400)), Failure::End(why) if why.contains("refused")));
    assert!(matches!(classify(api(429)), Failure::Transient(_)));
    assert!(matches!(classify(api(503)), Failure::Transient(_)));
    // The relay waited out a rate limit and the provider or the team's broker share still
    // limits calls: a throttle, not the model refusing the request.
    for limiter in [
        crate::model_rate_limit::Limiter::Provider,
        crate::model_rate_limit::Limiter::Broker,
        crate::model_rate_limit::Limiter::Credit,
    ] {
        let exhausted = crate::model_rate_limit::exhausted(limiter, None);
        assert!(
            matches!(classify(exhausted), Failure::Transient(why) if why.contains("Try again")),
            "{limiter:?}"
        );
    }
    assert!(matches!(
        classify(ModelError::Network {
            provider: "relay".into(),
            message: "reset".into()
        }),
        Failure::Transient(_)
    ));
    // The model may have the call: sent again, but not as often as one that did nothing.
    assert!(matches!(
        classify(ModelError::call_failed(
            "cut",
            adam_protocol::FailureEffect::Unknown,
            true,
            None
        )),
        Failure::Interrupted(_)
    ));
    assert!(
        matches!(classify(ModelError::other("bad")), Failure::End(why) if why.contains("refused"))
    );
    // Hamster stopped the call: its own reason and advice reach the person.
    let own = crate::budgets::RESERVATION_FAILED;
    assert_eq!(
        classify(crate::budgets::error(own)),
        Failure::End(own.into())
    );
}

/// An interrupted call may be paid for twice, so it is sent again at most twice in a row.
#[tokio::test(start_paused = true)]
async fn an_interrupted_call_is_sent_again_at_most_twice() {
    let cut = || Err(Failure::Interrupted("cut".into()));
    let place = Place::new();
    let hosted = Scripted::new(vec![cut(), cut(), text("Done.")]);
    assert_eq!(
        place.run(&hosted, false, "Task.").await,
        Outcome::Done("Done.".into())
    );
    let place = Place::new();
    let hosted = Scripted::new(vec![cut(), cut(), cut(), text("Done.")]);
    let Outcome::Failed(why) = place.run(&hosted, false, "Task.").await else {
        panic!("the third interruption ends the turn");
    };
    assert!(why.contains("did not answer"), "{why}");
    assert!(why.contains("Settings → Personal → Inference"), "{why}");
    assert_eq!(hosted.sent(), 3);
}

/// Answers between interruptions do not lift the turn's own limit.
#[tokio::test(start_paused = true)]
async fn a_turn_sends_at_most_ten_interrupted_calls_again() {
    let answers = |cuts: usize| {
        (0..cuts)
            .flat_map(|cut| {
                let step = call(&format!("c{cut}"), "read_file", json!({"path":"absent"}));
                [
                    Err(Failure::Interrupted("cut".into())),
                    reply(vec![step], FinishReason::Stop),
                ]
            })
            .chain([text("Done.")])
            .collect()
    };
    let place = Place::new();
    let hosted = Scripted::new(answers(10));
    assert_eq!(
        place.run(&hosted, false, "Task.").await,
        Outcome::Done("Done.".into())
    );
    let place = Place::new();
    let hosted = Scripted::new(answers(11));
    let Outcome::Failed(why) = place.run(&hosted, false, "Task.").await else {
        panic!("the eleventh interruption ends the turn");
    };
    assert!(why.contains("did not answer"), "{why}");
    assert_eq!(hosted.sent(), 21);
}

#[tokio::test]
async fn an_empty_reply_is_asked_again_and_never_saved() {
    let place = Place::new();
    let hosted = Scripted::new(vec![reply(Vec::new(), FinishReason::Stop), text("Done.")]);
    assert_eq!(
        place.run(&hosted, false, "Task.").await,
        Outcome::Done("Done.".into())
    );
    let empty = |message: &ModelMessage| {
        matches!(message, ModelMessage::Assistant {
            content: AssistantMessageContent::Parts(parts), ..
        } if parts.is_empty())
    };
    assert!(!place.transcript().messages.iter().any(empty));
    // Empty again and again: the turn stops and says so.
    let place = Place::new();
    let hosted = Scripted::new(
        (0..4)
            .map(|_| reply(Vec::new(), FinishReason::Stop))
            .collect(),
    );
    assert!(matches!(
        place.run(&hosted, false, "Task.").await,
        Outcome::Failed(_)
    ));
}

#[tokio::test]
async fn a_reply_cut_off_again_and_again_ends_the_turn() {
    let place = Place::new();
    let half = || {
        reply(
            vec![GeneratedPart::Text {
                text: "Half".into(),
                provider_metadata: None,
            }],
            FinishReason::Length,
        )
    };
    let hosted = Scripted::new((0..10).map(|_| half()).collect());
    let Outcome::Failed(why) = place.run(&hosted, false, "Task.").await else {
        panic!()
    };
    assert!(why.contains("cut off"), "{why}");
    assert_eq!(hosted.sent(), 6);
}

/// A long budget wait reports itself at least every minute, stops at once when asked, and
/// ends the turn when the budget stays used for two hours.
#[tokio::test(start_paused = true)]
async fn a_long_budget_wait_reports_itself_stops_when_asked_and_ends_after_two_hours() {
    let used = || (0..1000).map(|_| Err(Failure::Budget)).collect::<Vec<_>>();
    let place = Place::new();
    let hosted = Scripted::new(used());
    let cancel = adam::CancelToken::new();
    let stop = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(20 * 60)).await;
        stop.cancel();
    });
    let started = tokio::time::Instant::now();
    assert_eq!(
        place.run_with(&hosted, false, "Task.", cancel).await,
        Outcome::Stopped
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(20 * 60 + 1));
    // At least one line a minute over the 20 minutes.
    let waits = place
        .events()
        .iter()
        .filter(|event| event["subtype"] == "waiting")
        .count();
    assert!(waits >= 20, "{waits}");

    let place = Place::new();
    let hosted = Scripted::new(used());
    let started = tokio::time::Instant::now();
    let Outcome::Failed(why) = place.run(&hosted, false, "Task.").await else {
        panic!()
    };
    assert!(why.contains("budget"), "{why}");
    let waited = started.elapsed();
    assert!(
        waited >= std::time::Duration::from_secs(2 * 3600)
            && waited < std::time::Duration::from_secs(2 * 3600 + 400),
        "{waited:?}"
    );
}

/// Studio refuses a coding reservation with 403 when a newer session or generation replaced
/// this one: final for the turn, never waited out.
#[test]
fn a_reservation_studio_forbids_ends_the_turn() {
    let refused = anyhow::Error::new(crate::client::CapabilityError {
        capability: "budget.reserve".into(),
        status: reqwest::StatusCode::FORBIDDEN,
        message: "Forbidden".into(),
        code: None,
        retryable: None,
    });
    let error = crate::model_broker::coding_refusal(refused);
    assert!(
        matches!(super::hosted::classify(error), Failure::End(why) if why.contains("replaced")),
    );
}

/// Studio keys a permit by the request's hash: a call sent again after a failure names the
/// same request, and every new request (after a cut-off, empty or continued reply) differs.
#[tokio::test(start_paused = true)]
async fn only_a_resent_call_reuses_its_request_hash() {
    let place = Place::new();
    let hosted = Scripted::new(vec![
        Err(Failure::Transient("reset".into())),
        reply(Vec::new(), FinishReason::Stop),
        reply(Vec::new(), FinishReason::Length),
        reply(
            vec![GeneratedPart::Text {
                text: "Half".into(),
                provider_metadata: None,
            }],
            FinishReason::Length,
        ),
        text("Done."),
    ]);
    place.run(&hosted, false, "Task.").await;
    let hashes: Vec<Vec<u8>> = hosted
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| crate::budgets::request_bytes(request, None).unwrap())
        .collect();
    assert_eq!(hashes.len(), 5);
    assert_eq!(hashes[0], hashes[1], "the resent call");
    for later in 2..5 {
        assert!(
            hashes[..later]
                .iter()
                .all(|earlier| *earlier != hashes[later]),
            "request {later}"
        );
    }
}

/// Particle-1, the hosted default, uses the same permit and coding-budget path on the
/// broker's OpenRouter route. The tool call and its arguments arrive in pieces. An error
/// inside the stream and an unknown outcome are interruptions, not the model's refusal.
#[tokio::test]
#[ignore = "mutates isolated process environment; run this HTTP smoke alone"]
async fn openrouter_relay_reserves_coding_and_streams_chat_completions() {
    use super::hosted::{Adapter, Relay};
    use wiremock::{Mock, MockServer, Respond, ResponseTemplate, matchers::path};
    let studio = MockServer::start().await;
    let broker = MockServer::start().await;
    let _environment = crate::budgets::smoke::StudioEnvironment::start(&studio.uri()).await;
    struct Admission;
    impl Respond for Admission {
        fn respond(&self, request: &wiremock::Request) -> ResponseTemplate {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body["capability"], "budget.reserve");
            assert_eq!(body["arguments"]["class"], "coding");
            assert_eq!(body["arguments"]["provider"], "openrouter.chat");
            assert_eq!(body["arguments"]["modelId"], "particle-ai/particle-1");
            ResponseTemplate::new(200).set_body_json(json!({
                "callId":body["arguments"]["callId"],"callPermit":"p".repeat(64),
                "connectionId":uuid::Uuid::new_v4(),"connectionRevision":1,
                "outputTokens":512,"outputBytes":4096,
                "policy":{"kind":"bounded_calls","deadlineUnixMs":now_ms()+60_000,"maxInputBytes":1_048_576,"maxOutputBytes":524_288}
            }))
        }
    }
    Mock::given(wiremock::matchers::path_regex(
        "/internal/agent/conversations/.*/operations",
    ))
    .respond_with(Admission)
    .expect(4)
    .mount(&studio)
    .await;
    let events = [
        json!({"id":"g","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call-1","type":"function","function":{"name":"bash","arguments":"{\"command\":"}}]},"finish_reason":null}]}),
        json!({"id":"g","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"ls\"}"}}]},"finish_reason":"tool_calls"}]}),
        json!({"id":"g","choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3,"total_tokens":10}}),
    ]
    .map(|event| format!("data: {event}\n\n"))
    .concat();
    // As the broker answers OpenRouter's used daily limit.
    let limited = ResponseTemplate::new(429).set_body_json(json!({"error":{
        "type":crate::model_broker::PROVIDER_RATE_LIMITED,"message":"limited","retryAfterMs":121_000}}));
    let answers = [
        limited,
        ResponseTemplate::new(200).set_body_raw(
            "data: {\"id\":\"g\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hal\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"g\",\"error\":{\"code\":502,\"message\":\"Provider overloaded\"},\"choices\":[]}\n\n",
            "text/event-stream",
        ),
        ResponseTemplate::new(502).set_body_json(
            json!({"error":{"type":crate::model_broker::OUTCOME_UNKNOWN,"message":"unknown"}}),
        ),
    ];
    for answer in answers {
        Mock::given(path("/openrouter/v1/chat/completions"))
            .respond_with(answer)
            .up_to_n_times(1)
            .expect(1)
            .mount(&broker)
            .await;
    }
    Mock::given(path("/openrouter/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(format!("{events}data: [DONE]\n\n"), "text/event-stream"),
        )
        .expect(1)
        .mount(&broker)
        .await;
    let scope = json!({"organizationId":uuid::Uuid::new_v4(),"conversationId":uuid::Uuid::new_v4(),"actorId":uuid::Uuid::new_v4(),"sessionId":"session-1"});
    let client = crate::client::StudioClient::for_coding_session(&scope).unwrap();
    let config = crate::model_broker::Config::plain(broker.uri(), String::new());
    let relay = Relay::new(
        &config,
        client,
        "particle-ai/particle-1",
        Adapter::OpenRouterChat,
    );
    // The person reads who limited the call, not that nobody took it.
    let limited = relay
        .generate(ModelRequest::new(vec![ModelMessage::user_text("Task.")]))
        .await
        .unwrap_err();
    assert!(
        matches!(&limited, Failure::Transient(why) if why.contains("busy") && why.contains("121 seconds")),
        "{limited:?}"
    );
    for reason in ["broke off its answer", "interrupted"] {
        let failure = relay
            .generate(ModelRequest::new(vec![ModelMessage::user_text("Task.")]))
            .await
            .unwrap_err();
        assert!(
            matches!(&failure, Failure::Interrupted(why) if why.contains(reason)),
            "{failure:?}"
        );
    }
    let result = relay
        .generate(ModelRequest::new(vec![ModelMessage::user_text("Task.")]))
        .await
        .unwrap();
    let calls: Vec<_> = result
        .content
        .iter()
        .filter_map(|part| match part {
            GeneratedPart::ToolCall {
                tool_name, input, ..
            } => Some((tool_name.as_str(), input.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(calls, [("bash", json!({"command":"ls"}))]);
    assert_eq!(result.usage.input_tokens, 7);
    assert_eq!(result.usage.output_tokens, 3);
    let sent = broker.received_requests().await.unwrap();
    let sent: Value = serde_json::from_slice(&sent[3].body).unwrap();
    assert_eq!(sent["model"], "particle-ai/particle-1");
    assert_eq!(sent["max_completion_tokens"], 512);
    assert_eq!(sent["stream_options"], json!({"include_usage":true}));
}
