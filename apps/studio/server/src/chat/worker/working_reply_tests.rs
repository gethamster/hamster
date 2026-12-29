//! The public working reply, posted when Slack refuses the assistant status, reaches the thread
//! before the answer. Real worker steps, Studio authorization, conversation operations and
//! PostgreSQL, with local Slack/Adam fixtures; Slack records each post in the order it commits.
use super::slack_fixture::{Member, on_large_stack, other_member, with_linked_member};
use super::*;
use axum::{Json, Router, response::IntoResponse};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

const WORKING: &str = "I will answer in this thread";

#[derive(Clone, Default)]
struct Slack {
    /// `working`, `answer` or `other` for each chat.postMessage Slack kept, in commit order.
    committed: Arc<Mutex<Vec<String>>>,
    accept_status: Arc<Mutex<bool>>,
    /// While set, the answer lane takes its turn while the working reply is still in flight.
    answer_during_working: Arc<Mutex<bool>>,
    /// Slack keeps the next working reply but answers `ok:false`, so Studio sees a failure.
    keep_working_but_fail_once: Arc<Mutex<bool>>,
    state: Arc<Mutex<Option<AppState>>>,
}

fn kind(fields: &HashMap<String, String>) -> &'static str {
    let words: String = ["text", "markdown_text", "blocks"]
        .iter()
        .filter_map(|key| fields.get(*key).map(String::as_str))
        .collect();
    if words.contains(WORKING) {
        "working"
    } else if words.contains("Echo:") {
        "answer"
    } else {
        "other"
    }
}

fn slack_api(slack: Slack) -> Router {
    Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let slack = slack.clone();
        async move {
            let fields: HashMap<String, String> =
                url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
            match uri.path() {
                "/assistant.threads.setStatus" => {
                    if *slack.accept_status.lock().unwrap() {
                        Json(json!({"ok":true}))
                    } else {
                        Json(json!({"ok":false,"error":"invalid_thread_ts"}))
                    }
                }
                "/chat.postMessage" => {
                    let kind = kind(&fields);
                    if kind == "working" && *slack.answer_during_working.lock().unwrap() {
                        let state = slack.state.lock().unwrap().clone().expect("state");
                        answer(&state).await.expect("answer lane");
                    }
                    slack.committed.lock().unwrap().push(kind.to_owned());
                    if kind == "working"
                        && std::mem::take(&mut *slack.keep_working_but_fail_once.lock().unwrap())
                    {
                        return Json(json!({"ok":false,"error":"internal_error"})).into_response();
                    }
                    let thread = fields.get("thread_ts").cloned().unwrap_or_default();
                    Json(json!({"ok":true,"channel":"C_TEST","ts":"1800.1","message":{"ts":"1800.1","thread_ts":thread}}))
                }
                "/conversations.info" => Json(json!({"ok":true,"channel":{"id":"C_TEST","is_private":true,"is_ext_shared":false,"is_member":true,"name":"team"}})),
                "/conversations.members" => Json(json!({"ok":true,"members":["U_MEMBER","U_OTHER"],"response_metadata":{"next_cursor":""}})),
                "/conversations.open" => Json(json!({"ok":true,"channel":{"id":"D_MEMBER"}})),
                "/users.info" => Json(json!({"ok":true,"user":{"id":fields.get("user"),"profile":{"display_name":"Member"}}})),
                _ => Json(json!({"ok":true,"messages":[],"has_more":false})),
            }
            .into_response()
        }
    })
}

fn mention(event: &str, user: &str, ts: &str, thread: Option<&str>) -> Value {
    let mut message = json!({"type":"app_mention","channel":"C_TEST","user":user,"text":"<@U_BOT> What changed today?","ts":ts});
    if let Some(thread) = thread {
        message["thread_ts"] = json!(thread);
    }
    json!({"type":"event_callback","team_id":"T_TEST","api_app_id":"A_TEST","event_id":event,"event_time":1_800_000_000,"event":message})
}

/// Runs the message lane on one queued Slack event, then the answer lane until it is answered.
async fn ask(state: &AppState, install: Uuid, envelope: Value) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,$2,$3)")
        .bind(install)
        .bind(envelope["event_id"].as_str())
        .bind(&envelope)
        .execute(&state.pool)
        .await?;
    assert!(super::next_event(state).await?);
    answer(state).await
}

/// Runs the answer lane until no ask is working.
async fn answer(state: &AppState) -> anyhow::Result<()> {
    for _ in 0..200 {
        let open: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chat_asks WHERE state='working')")
                .fetch_one(&state.pool)
                .await?;
        if !open {
            return Ok(());
        }
        sqlx::query("UPDATE chat_asks SET next_check_at=now() WHERE state='working'")
            .execute(&state.pool)
            .await?;
        super::next_answer(state).await?;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    anyhow::bail!("the ask was not answered")
}

fn take(slack: &Slack) -> Vec<String> {
    std::mem::take(&mut *slack.committed.lock().unwrap())
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_slack_working_reply_reaches_the_thread_before_the_answer() -> anyhow::Result<()> {
    run_fixture(Case::AnswerLaneRacesTheWorkingReply)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_slack_failed_working_reply_and_shown_status_post_once() -> anyhow::Result<()> {
    run_fixture(Case::FailedWorkingReplyAndShownStatus)
}

#[derive(Clone, Copy)]
enum Case {
    AnswerLaneRacesTheWorkingReply,
    FailedWorkingReplyAndShownStatus,
}

fn run_fixture(case: Case) -> anyhow::Result<()> {
    on_large_stack(move || exercise(case))
}

async fn exercise(case: Case) -> anyhow::Result<()> {
    let slack = Slack::default();
    let api = slack_api(slack.clone());
    with_linked_member("slack_working_reply", api, move |member| async move {
        let Member { state, pool, harness, org, project, install, .. } = member;
        *slack.state.lock().unwrap() = Some(state.clone());
        sqlx::query("UPDATE chat_installs SET project_id=$2 WHERE id=$1").bind(install).bind(project).execute(&pool).await?;
        // The agent ends each turn right after its reply.
        let agent = harness.clone();
        let finisher = tokio::spawn(async move {
            loop {
                for events in agent.sessions.lock().unwrap().values_mut() {
                    if events.last().is_some_and(|e| e["type"] == "message.completed") {
                        events.push(json!({"type":"session.waiting","data":{"wait":"next-user-message"}}));
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        });
        let (other, grant) = other_member(&state, org, project).await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_OTHER',$3,$4)").bind(Uuid::new_v4()).bind(install).bind(other).bind(grant.id).execute(&pool).await?;

        match case {
            Case::AnswerLaneRacesTheWorkingReply => {
                // Slack refuses the assistant status, and the answer lane runs while the working
                // reply is in flight: a new ask, the same member's follow-up, then another
                // member's turn.
                *slack.answer_during_working.lock().unwrap() = true;
                ask(&state, install, mention("EvNew", "U_MEMBER", "1700.1", None)).await?;
                assert_eq!(take(&slack), ["working", "answer"], "a new ask");
                ask(&state, install, mention("EvFollowUp", "U_MEMBER", "1700.2", Some("1700.1"))).await?;
                assert_eq!(take(&slack), ["working", "answer"], "the same member's follow-up");
                ask(&state, install, mention("EvOther", "U_OTHER", "1700.3", Some("1700.1"))).await?;
                assert_eq!(take(&slack), ["working", "answer"], "another member's turn");
            }
            Case::FailedWorkingReplyAndShownStatus => {
                // Slack keeps the working reply but reports a failure: the retried event posts
                // nothing again and starts no second turn, and the answer still arrives once.
                *slack.keep_working_but_fail_once.lock().unwrap() = true;
                let failing = mention("EvFailing", "U_MEMBER", "1710.1", None);
                sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,'EvFailing',$2)").bind(install).bind(&failing).execute(&pool).await?;
                assert!(super::next_event(&state).await?);
                let (event, attempts): (String, i64) = sqlx::query_as("SELECT state,attempts FROM chat_events WHERE install_id=$1 AND event_id='EvFailing'").bind(install).fetch_one(&pool).await?;
                assert_eq!((event.as_str(), attempts), ("queued", 1), "a failed working reply retries the event");
                answer(&state).await?;
                let turns = harness.messages.lock().unwrap().len();
                sqlx::query("UPDATE chat_events SET next_attempt_at=now() WHERE install_id=$1 AND event_id='EvFailing'").bind(install).execute(&pool).await?;
                assert!(super::next_event(&state).await?);
                let event: String = sqlx::query_scalar("SELECT state FROM chat_events WHERE install_id=$1 AND event_id='EvFailing'").bind(install).fetch_one(&pool).await?;
                assert_eq!(event, "done");
                assert_eq!(harness.messages.lock().unwrap().len(), turns, "the retry starts no second turn");
                assert_eq!(take(&slack), ["working", "answer"], "one working reply and one answer");

                // Slack shows the assistant status: no working reply, one answer.
                *slack.accept_status.lock().unwrap() = true;
                ask(&state, install, mention("EvStatus", "U_MEMBER", "1720.1", None)).await?;
                assert_eq!(take(&slack), ["answer"], "the status replaces the working reply");
            }
        }
        finisher.abort();
        Ok(())
    })
    .await
}

pub(super) fn test_slack_install() -> Install {
    Install {
        id: Uuid::new_v4(),
        provider: crate::chat::Provider::Slack,
        app_user_id: "U_BOT".into(),
        token: "xoxb-test-token".into(),
        app_version: crate::chat::slack::MANIFEST_VERSION_STREAMS,
        managed: true,
    }
}

pub(super) async fn with_mock_slack_api<F, Fut>(router: Router, run: F)
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let _lock = crate::chat::slack::api::SLACK_API_URL_LOCK.lock().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock Slack listener");
    let addr = listener.local_addr().expect("mock Slack local addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base_url = format!("http://{addr}");
    let previous = std::env::var("STUDIO_SLACK_API_URL").ok();
    // SAFETY: serialized across chat tests by SLACK_API_URL_LOCK.
    unsafe { std::env::set_var("STUDIO_SLACK_API_URL", &base_url) };
    run().await;
    // SAFETY: serialized across chat tests by SLACK_API_URL_LOCK.
    unsafe {
        match previous {
            Some(value) => std::env::set_var("STUDIO_SLACK_API_URL", value),
            None => std::env::remove_var("STUDIO_SLACK_API_URL"),
        }
    }
    server.abort();
}

type RecordedCalls = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

/// A finished answer lost words when a card followed it (Foundry, 22 Dec): it was shortened to
/// what the card was thought not to say, before the card was in Slack. An answer is no longer
/// shortened because a card follows it, whatever the card says and whether or not Slack takes it.
/// The preview of a long answer with no live stream is a separate limit, not covered here.
#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_slack_answer_above_a_card_is_not_shortened() -> anyhow::Result<()> {
    on_large_stack(answers_above_a_card)
}

async fn answers_above_a_card() -> anyhow::Result<()> {
    const LONG: &str = "Three places to read from: **Platform Operations** (the vocabulary and the incident threads), **System** (the decisions and changes that built the alerting), and **Platform** (where hundreds of incident threads have been filed from this mechanism).\n\n**When you are told**\n\n- A production incident sends one direct message to each admin.\n- A development incident stays on the Signals page.";
    // (what the answer does, the answer, whether Slack takes the card)
    let cases = [
        ("says more than the card", LONG, true),
        (
            "differs from the card by one mark",
            "Budget guidance:\nIncrease capacity by 10%.",
            true,
        ),
        (
            "gives the standing as the title",
            "Two fields:\n**Title:** Proposed\n**Standing:** Raise the budget",
            true,
        ),
        (
            "repeats a card Slack refuses",
            "The decision:\n**Title:** Raise the budget\n**Why:** Increase capacity by 10.",
            false,
        ),
    ];
    let posts: Arc<Mutex<Vec<(bool, String)>>> = Arc::default();
    let log = posts.clone();
    let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let log = log.clone();
        async move {
            let fields: HashMap<String, String> =
                url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
            match uri.path() {
                "/chat.postMessage" => {
                    let thread = fields.get("thread_ts").cloned().unwrap_or_default();
                    let blocks = fields.get("blocks").cloned().unwrap_or_default();
                    let card = blocks.contains(r#""open_link""#);
                    let words = serde_json::from_str::<Value>(&blocks)
                        .ok()
                        .and_then(|blocks| blocks[0]["text"].as_str().map(str::to_owned))
                        .or_else(|| fields.get("markdown_text").or(fields.get("text")).cloned())
                        .unwrap_or_default();
                    log.lock().unwrap().push((card, words));
                    if card && thread == "1700.4" {
                        return Json(json!({"ok":false,"error":"invalid_blocks"}));
                    }
                    Json(json!({"ok":true,"channel":"C_TEST","ts":"1800.1","message":{"ts":"1800.1","thread_ts":thread}}))
                }
                "/conversations.info" => Json(json!({"ok":true,"channel":{"id":"C_TEST","is_private":true,"is_ext_shared":false}})),
                "/conversations.members" => Json(json!({"ok":true,"members":["U_MEMBER"],"response_metadata":{"next_cursor":""}})),
                "/users.info" => Json(json!({"ok":true,"user":{"id":"U_MEMBER","profile":{"display_name":"Member"}}})),
                _ => Json(json!({"ok":true,"messages":[]})),
            }
        }
    });
    with_linked_member("slack_answer_above_card", router, move |member| async move {
        let Member { state, pool, harness, project, grant, install: install_id, link, .. } = member;
        sqlx::query("UPDATE chat_installs SET app_version=$2 WHERE id=$1").bind(install_id).bind(crate::chat::slack::MANIFEST_VERSION_ACTIONS).execute(&pool).await?;
        let install = super::install(&state, install_id).await?.unwrap();
        super::narrow(&state, &install, &grant, "C_TEST", "cards", project).await?;
        harness.scripted.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut lost = Vec::new();
        for (index, (case, text, card_taken)) in cases.into_iter().enumerate() {
            let started = super::run(&state, &grant, "chief.start", json!({"idempotencyKey":format!("card-{index}"),"message":"How does this work?"})).await?;
            let invocation = Uuid::parse_str(started["invocationId"].as_str().expect("invocation"))?;
            let session: String = sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1").bind(invocation).fetch_one(&pool).await?;
            let turn = harness.events(&session).last().unwrap()["data"]["turnId"].clone();
            harness.emit(&session, json!({"type":"action.result","data":{"turnId":turn,"result":{"callId":"c1","toolName":"read_hit","output":{"card":{
                "kind":"decision","title":"Raise the budget",
                "link":{"url":"https://studio.example/k/1","label":"Open in Hamster"},
                "data":{"standing":"proposed","rationale":"Increase capacity by 10."}}}}}}));
            harness.emit(&session, json!({"type":"message.completed","data":{"message":text,"turnId":turn}}));
            harness.emit(&session, json!({"type":"session.waiting","data":{"wait":"next-user-message"}}));
            sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id) VALUES($1,'C_TEST',$2,$3,$4,$5)")
                .bind(install_id).bind(format!("1700.{}", index + 1)).bind(link).bind(invocation).bind(format!("card-{index}")).execute(&pool).await?;
            posts.lock().unwrap().clear();
            answer(&state).await?;
            let sent = std::mem::take(&mut *posts.lock().unwrap());
            println!("SENT {}", json!({"case":case,"cardTaken":card_taken,"posts":sent}));
            // The whole answer once, then its card.
            let kept = matches!(&sent[..], [(false, words), (true, _)] if words == text);
            if !kept {
                lost.push(case);
            }
        }
        assert!(lost.is_empty(), "{lost:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
async fn streaming_stop_clears_working_status_on_completion_failure_and_cancellation() {
    let calls: RecordedCalls = Arc::default();
    let fail_stop_stream = Arc::new(Mutex::new(false));
    let log = calls.clone();
    let fail_stop = fail_stop_stream.clone();
    let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let log = log.clone();
        let fail_stop = fail_stop.clone();
        async move {
            let fields: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect();
            log.lock().unwrap().push((uri.path().to_owned(), fields));
            if uri.path() == "/chat.stopStream" && *fail_stop.lock().unwrap() {
                return Json(json!({"ok":false,"error":"message_not_found"})).into_response();
            }
            Json(json!({"ok":true})).into_response()
        }
    });

    with_mock_slack_api(router, || async {
        let install = test_slack_install();

        // 1. Streaming completion (`answered`).
        streaming::stop(
            &install,
            "D_TEST",
            "1700.1",
            "1700.2",
            "Answer ready",
            "complete",
        )
        .await;

        // 2. Streaming failure (`failed`).
        streaming::stop(
            &install,
            "C_TEST",
            "1701.1",
            "1701.2",
            "Hamster stopped",
            "error",
        )
        .await;

        // 3. Streaming cancellation (`cancelled`) where Slack already closed the stream on Stop.
        *fail_stop_stream.lock().unwrap() = true;
        streaming::stop(
            &install,
            "D_TEST",
            "1702.1",
            "1702.2",
            "Hamster stopped",
            "error",
        )
        .await;
    })
    .await;

    let recorded = calls.lock().unwrap();
    let status_clears: Vec<(&str, &str, &str)> = recorded
        .iter()
        .filter(|(path, _)| path == "/assistant.threads.setStatus")
        .map(|(_, fields)| {
            (
                fields.get("channel_id").map(String::as_str).unwrap_or(""),
                fields.get("thread_ts").map(String::as_str).unwrap_or(""),
                fields
                    .get("status")
                    .map(String::as_str)
                    .unwrap_or("<missing>"),
            )
        })
        .collect();
    assert_eq!(
        status_clears,
        vec![
            ("D_TEST", "1700.1", ""),
            ("C_TEST", "1701.1", ""),
            ("D_TEST", "1702.1", ""),
        ],
        "assistant.threads.setStatus with empty status must fire on completion, failure, and cancellation"
    );
    let stops = recorded
        .iter()
        .filter(|(path, _)| path == "/chat.stopStream")
        .collect::<Vec<_>>();
    assert_eq!(stops.len(), 3);
    for (_, fields) in stops {
        assert_eq!(fields["session_status"], "active");
        assert!(
            !fields["chunks"].contains("blocks"),
            "channels and DMs close the same way"
        );
    }
    assert!(
        recorded
            .iter()
            .any(|(path, fields)| path == "/agents.sessions.setStatus"
                && fields.get("thread_ts").map(String::as_str) == Some("1702.1")
                && fields.get("status").map(String::as_str) == Some("active")),
        "cancellation fallback releases session status before clearing working status"
    );
}

#[tokio::test]
async fn terminal_transitions_clear_working_status_and_swallow_errors() {
    let calls: RecordedCalls = Arc::default();
    let log = calls.clone();
    let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let log = log.clone();
        async move {
            let fields: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect();
            let thread = fields.get("thread_ts").cloned().unwrap_or_default();
            log.lock().unwrap().push((uri.path().to_owned(), fields));
            // Simulate Slack returning an API error on failure/cancellation and HTTP 400 on waiting;
            // every error must be swallowed without failing the reply.
            match thread.as_str() {
                "1801.1" | "1802.1" => {
                    Json(json!({"ok":false,"error":"invalid_thread_ts"})).into_response()
                }
                "1803.1" => (axum::http::StatusCode::BAD_REQUEST, "bad_request").into_response(),
                _ => Json(json!({"ok":true})).into_response(),
            }
        }
    });

    with_mock_slack_api(router, || async {
        let install = test_slack_install();
        for (state, thread) in [
            ("answered", "1800.1"),
            ("failed", "1801.1"),
            ("cancelled", "1802.1"),
            ("waiting", "1803.1"),
            // Non-terminal state should not clear working status.
            ("working", "1804.1"),
        ] {
            clear_working_status_for_transition(&install, "C_TEST", thread, state).await;
        }
    })
    .await;

    let recorded = calls.lock().unwrap();
    let status_clears: Vec<(&str, &str, &str)> = recorded
        .iter()
        .filter(|(path, _)| path == "/assistant.threads.setStatus")
        .map(|(_, fields)| {
            (
                fields.get("channel_id").map(String::as_str).unwrap_or(""),
                fields.get("thread_ts").map(String::as_str).unwrap_or(""),
                fields
                    .get("status")
                    .map(String::as_str)
                    .unwrap_or("<missing>"),
            )
        })
        .collect();
    assert_eq!(
        status_clears,
        vec![
            ("C_TEST", "1800.1", ""),
            ("C_TEST", "1801.1", ""),
            ("C_TEST", "1802.1", ""),
            ("C_TEST", "1803.1", ""),
        ],
        "all terminal/waiting transitions must call assistant.threads.setStatus with empty status and swallow errors"
    );
}
