use super::*;
use serde_json::json;

fn step(tool: &str, input: Value, output: Value) -> [ModelMessage; 2] {
    let id = uuid::Uuid::new_v4().to_string();
    [
        serde_json::from_value(json!({"role":"assistant","content":[
            {"type":"tool-call","toolCallId":id,"toolName":tool,"input":input}]}))
        .unwrap(),
        serde_json::from_value(json!({"role":"tool","content":[
            {"type":"tool-result","toolCallId":id,"toolName":tool,"output":output}]}))
        .unwrap(),
    ]
}

fn text(value: &str) -> Value {
    json!({"type":"text","value":value})
}

fn refused(value: &str) -> Value {
    json!({"type":"error-text","value":value})
}

/// A turn's request with these steps after the person's message.
fn turn(steps: impl IntoIterator<Item = [ModelMessage; 2]>) -> ModelRequest {
    let mut messages = vec![ModelMessage::user_text("Find it.")];
    messages.extend(steps.into_iter().flatten());
    let mut request = ModelRequest::new(messages);
    request.tools = vec![ToolSpec::Function {
        name: "search".into(),
        description: None,
        input_schema: Default::default(),
        provider_options: None,
        strict: None,
    }];
    request
}

fn hinted(request: &ModelRequest) -> bool {
    matches!(
        request.messages.last(),
        Some(ModelMessage::User {
            kind: Some(UserMessageKind::ContextInstruction),
            ..
        })
    )
}

fn stops(mut request: ModelRequest) -> bool {
    check(&mut request).is_some()
}

async fn said(result: Option<ModelResult<ModelStream>>) -> String {
    result
        .expect("the turn ends")
        .expect("a reply")
        .filter_map(|part| async {
            match part.unwrap() {
                ModelStreamPart::TextDelta { delta, .. } => Some(delta),
                _ => None,
            }
        })
        .collect()
        .await
}

/// The first call is no repeat: 3 repeats bring the hint and 10 end the turn.
#[tokio::test]
async fn the_same_step_is_pointed_out_then_ends_the_turn() {
    let same = |times: usize| {
        turn((0..times).map(|_| step("search", json!({}), refused("The query is missing."))))
    };
    for times in [1, 3] {
        let mut request = same(times);
        assert!(check(&mut request).is_none());
        assert!(!hinted(&request), "{times} calls");
    }
    for times in [4, 10] {
        let mut request = same(times);
        assert!(check(&mut request).is_none());
        assert!(hinted(&request), "{times} calls");
    }
    let mut request = same(11);
    assert_eq!(said(check(&mut request)).await, STOPPED);
}

/// Long work is never stopped by its length: 500 different steps, and a check that runs
/// after each change with the same result.
#[test]
fn different_steps_never_stop() {
    let mut request = turn((0..500).map(|n| step("read", json!({"path": n}), text("same"))));
    assert!(check(&mut request).is_none());
    assert!(!hinted(&request));
    let edits = (0..100).flat_map(|n| {
        [
            step("edit", json!({"change": n}), text("ok")),
            step("bash", json!({"command":"make test"}), text("1 failed")),
        ]
    });
    assert!(!stops(turn(edits)));
}

/// The same call with a new result is progress, and one new step starts the count again.
#[test]
fn progress_resets_the_count() {
    let changing = (0..50).map(|n| step("status", json!({}), text(&format!("{n} done"))));
    assert!(!stops(turn(changing)));
    let again = || (0..10).map(|_| step("search", json!({}), refused("No query.")));
    let other = [step("read", json!({"path":"a"}), text("a"))];
    assert!(!stops(turn(again().chain(other).chain(again().take(9)))));
    assert!(stops(turn(again().chain(again().take(1)))));
}

/// Two calls in turn, a new operation ID each time, and an error worded differently are
/// still the same steps.
#[test]
fn variations_of_the_same_step_still_count() {
    let two = (0..12).map(|n| step("read", json!({"path": n % 2}), text("same")));
    assert!(stops(turn(two)));
    let ids = (0..11).map(|n| {
        let input = json!({"operationId": n, "title": "x"});
        step("threads", input, refused(&format!("Refused at {n}.")))
    });
    assert!(stops(turn(ids)));
}

/// A wait on work elsewhere repeats the same call on purpose.
#[test]
fn waiting_is_not_stuck() {
    let running = json!({"type":"json","value":{"state":"running","attemptId":"a"}});
    let session = (0..30).map(|_| step("delivery_run", json!({}), running.clone()));
    assert!(!stops(turn(session)));
    let command = json!({"command":"sleep 60; ./status"});
    let shell = (0..30).map(|_| step("bash", command.clone(), text("pending")));
    assert!(!stops(turn(shell)));
}

/// The count belongs to one turn: the person's next message starts again.
#[test]
fn a_new_turn_starts_again() {
    let mut request = turn((0..11).map(|_| step("search", json!({}), refused("No query."))));
    request
        .messages
        .push(ModelMessage::user_text("Try the other name."));
    assert!(!stops(request));
}

/// Calls that are no steps of a turn are left alone, and a program gets a failure.
#[test]
fn programs_never_read_the_sentence() {
    let stuck = || turn((0..11).map(|_| step("search", json!({}), refused("No query."))));
    let mut summary = stuck();
    summary.tools.clear();
    assert!(!stops(summary));
    let mut structured = stuck();
    structured.response_format = Some(serde_json::from_value(json!({"type":"json"})).unwrap());
    assert!(matches!(check(&mut structured), Some(Err(_))));
}
