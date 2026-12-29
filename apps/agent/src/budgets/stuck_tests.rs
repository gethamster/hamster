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

/// The hint that these steps bring, if any.
fn hint(steps: impl IntoIterator<Item = [ModelMessage; 2]>) -> Option<&'static str> {
    let mut request = turn(steps);
    assert!(check(&mut request).is_none(), "the turn goes on");
    let last = serde_json::to_string(request.messages.last().unwrap()).unwrap();
    [HINT, WAITING_HINT]
        .into_iter()
        .find(|hint| last.contains(hint))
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

/// The same input in other capitals, spaces or punctuation, or behind another sleep, is no
/// new try. Another number, ID or word is: that can be the next page or another item.
#[test]
fn small_input_changes_are_no_new_step() {
    let spelled = |n: usize| {
        [
            "billing page",
            "Billing  Page",
            "billing-page.",
            " \"billing\" page?",
        ][n % 4]
            .to_owned()
    };
    let paged = |n: usize| format!("billing page {n}");
    let worded = |n: usize| {
        format!(
            "billing {}",
            ["page", "screen", "view"][n % 3].repeat(n + 1)
        )
    };
    let tries = |input: &dyn Fn(usize) -> String| {
        turn((0..11).map(|n| step("grep", json!({"pattern": input(n)}), text("no match"))))
    };
    assert!(stops(tries(&spelled)));
    assert!(!stops(tries(&paged)));
    assert!(!stops(tries(&worded)));
    let slept = |times: usize| {
        turn((0..times).map(|n| {
            let command = format!("sleep {n}; ./status");
            step("bash", json!({"command": command}), text("pending"))
        }))
    };
    assert!(!stops(slept(100)));
    assert!(stops(slept(101)));
}

/// The same refusal ten times more ends the turn, whatever the input. A shell command that
/// fails says only its exit code, so there the input decides.
#[test]
fn the_same_refusal_counts_whatever_the_input() {
    let tries = |tool: &'static str, refusal: &dyn Fn(usize) -> String| {
        turn((0..11).map(|n| step(tool, json!({"mode": n}), refused(&refusal(n)))))
    };
    assert!(stops(tries("grep", &|_| "The query is missing.".into())));
    assert!(!stops(tries("grep", &|n| format!("Field {n} is unknown."))));
    assert!(!stops(tries("bash", &|_| "exit code 1".into())));
}

/// One of the two real turns, as its model steps.
fn recorded(turn: &str) -> Vec<Vec<ModelMessage>> {
    let mut steps: Vec<Vec<(String, Value, Value)>> = Vec::new();
    for line in include_str!("stuck_turns.tsv").lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [of, at, tool, input, result, outcome] = fields[..] else {
            continue;
        };
        if of != turn {
            continue;
        }
        let result = format!("result {result}");
        let output = match outcome {
            "R" => refused(&result),
            _ => text(&result),
        };
        let at: usize = at.parse().unwrap();
        if at == steps.len() {
            steps.push(Vec::new());
        }
        steps[at].push((tool.to_owned(), json!({ "input": input }), output));
    }
    steps
        .into_iter()
        .map(|calls| {
            let mut asked = Vec::new();
            let mut answered = Vec::new();
            for (tool, input, output) in calls {
                let id = uuid::Uuid::new_v4().to_string();
                asked.push(
                    json!({"type":"tool-call","toolCallId":id,"toolName":tool,"input":input}),
                );
                answered.push(
                    json!({"type":"tool-result","toolCallId":id,"toolName":tool,"output":output}),
                );
            }
            ["assistant", "tool"]
                .into_iter()
                .zip([asked, answered])
                .map(|(role, content)| {
                    serde_json::from_value(json!({"role":role,"content":content})).unwrap()
                })
                .collect()
        })
        .collect()
}

/// What the model would have read after each step of a real turn, until the guard ends it:
/// the steps with a hint, and the step after which it ends. `skipping` leaves out steps.
fn replay(turn: &str, skipping: impl Fn(usize) -> bool) -> (Vec<usize>, Option<usize>) {
    let mut request = super::tests::turn([]);
    let mut hints = Vec::new();
    for (at, step) in recorded(turn).into_iter().enumerate() {
        if skipping(at) {
            continue;
        }
        request.messages.extend(step);
        let mut next = request.clone();
        if check(&mut next).is_some() {
            return (hints, Some(at));
        }
        if hinted(&next) {
            hints.push(at);
        }
    }
    (hints, None)
}

/// Foundry, 18 December: 38 refused thread starts in a row, one for each step 2 to 39.
#[test]
fn the_turn_with_38_refused_thread_starts_ends_at_the_tenth_repeat() {
    let (hints, end) = replay("A", |_| false);
    assert_eq!(hints, (5..=11).collect::<Vec<_>>(), "after 3 repeats");
    assert_eq!(end, Some(12), "the first start is step 2");
}

/// Foundry, 18 December: 42 refused searches with 21 inputs, 13 of them in steps 10 to 20.
#[test]
fn the_turn_with_42_refused_searches_ends_inside_its_longest_run() {
    let (hints, end) = replay("B", |_| false);
    assert_eq!(hints[0], 12, "steps 10 to 12 repeat the refusal of step 5");
    assert_eq!(end, Some(19));
    // Had the model corrected itself in that run, the turn would have gone on to its end:
    // the later refusals bring hints, and useful steps stand between them.
    let (hints, end) = replay("B", |at| (13..20).contains(&at));
    assert_eq!(end, None);
    assert!(hints.contains(&23));
}

/// No useful step of the two turns counts as a repeat.
#[test]
fn no_useful_step_of_the_two_turns_is_a_repeat() {
    for turn in ["A", "B"] {
        let recorded = recorded(turn);
        let messages: Vec<_> = recorded.iter().flatten().cloned().collect();
        let steps = steps(&messages);
        assert_eq!(steps.len(), recorded.len());
        for (at, step) in steps.iter().enumerate() {
            let useful = step.iter().any(|call| !failed(call.output.unwrap()));
            assert!(!(useful && repeated(&steps, at)), "turn {turn}, step {at}");
        }
    }
}

/// A result that differs only in an ID, a time or a duration brought nothing new.
#[test]
fn a_new_id_or_time_is_no_progress() {
    let made = |n: u32| {
        json!({"type":"json","value":{"threadId":uuid::Uuid::new_v4(),"state":"queued",
            "at":format!("2026-12-18T10:{n:02}:07.{n}Z"),"note":format!("took\n{n}.5 s, 1m{n}s")}})
    };
    let input = || json!({"title":"x"});
    assert!(stops(turn((0..11).map(|n| step(
        "create_thread",
        input(),
        made(n)
    )))));
    // A number that is none of these is progress.
    let counts = (0..50).map(|n| step("read_file", input(), text(&format!("{n} of 90 done"))));
    assert!(!stops(turn(counts)));
}

/// What a repeated check answers the given time.
type Answer<'a> = &'a dyn Fn(usize) -> Value;

/// A check on work elsewhere repeats on purpose, so it may go on for much longer. It still
/// ends: also behind a `sleep 1`, and also when each answer names a new time.
#[test]
fn waiting_has_its_own_much_higher_limit() {
    let running = || json!({"type":"json","value":{"state":"running","attemptId":"a"}});
    let open = |n: usize| json!({"type":"json","value":{"checks":"pending","readAt":format!("2026-12-23T10:00:{:02}Z", n % 60)}});
    let checks: [(&str, Value, Answer<'_>); 5] = [
        ("delivery_run", json!({}), &|_| running()),
        ("team_status", json!({"threadId":"t"}), &open),
        ("source_change_get", json!({"id":"c"}), &open),
        ("bash", json!({"command":"./status"}), &|_| text("pending")),
        ("bash", json!({"command":"sleep 1; date"}), &|n| {
            text(&format!("10:00:{:02}", n % 60))
        }),
    ];
    for (tool, input, answer) in checks {
        let calls = |times: usize| (0..times).map(|n| step(tool, input.clone(), answer(n)));
        assert_eq!(hint(calls(10)), None, "{tool}");
        assert_eq!(hint(calls(11)), Some(WAITING_HINT), "{tool}");
        assert_eq!(hint(calls(100)), Some(WAITING_HINT), "{tool}");
        assert!(stops(turn(calls(101))), "{tool}");
    }
}

/// A check that is refused finds nothing out, and checks between stuck steps do not hide them.
#[test]
fn a_check_does_not_excuse_a_stuck_step() {
    let refusals = (0..11).map(|_| step("team_status", json!({}), refused("No such thread.")));
    assert!(stops(turn(refusals)));
    let mixed = |times: usize| {
        (0..times).flat_map(|_| {
            [
                step("bash", json!({"command":"./status"}), text("pending")),
                step("create_thread", json!({}), refused("The title is missing.")),
            ]
        })
    };
    assert_eq!(hint(mixed(10)), Some(HINT));
    assert!(stops(turn(mixed(11))));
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
