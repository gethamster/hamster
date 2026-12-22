//! The public line beside a private link offer, driven through stored Slack events.
use super::slack_fixture::{Member, on_large_stack, with_linked_member};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

/// What the stub answers to `chat.postMessage`, the call that posts the public line.
#[derive(Clone, Copy)]
enum Post {
    Accepted,
    Refused,
    Hangs,
}

type Calls = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

fn slack(calls: &Calls, post: Post) -> axum::Router {
    let calls = calls.clone();
    axum::Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let calls = calls.clone();
        async move {
            let method = uri.path().trim_start_matches('/').to_owned();
            let fields = url::form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect();
            calls.lock().unwrap().push((method.clone(), fields));
            axum::Json(match (method.as_str(), post) {
                ("users.info", _) => {
                    json!({"ok":true,"user":{"profile":{"display_name":"Jo"}}})
                }
                ("chat.postMessage", Post::Refused) => {
                    json!({"ok":false,"error":"restricted_action"})
                }
                ("chat.postMessage", Post::Hangs) => std::future::pending().await,
                _ => json!({"ok":true,"ts":"9.9","message_ts":"9.9","channel":"D1"}),
            })
        }
    })
}

/// The `(channel, thread)` of each public line posted so far. The line is posted beside the
/// event, so this first gives a post that is under way time to arrive.
async fn public_lines(calls: &Calls) -> Vec<(String, String)> {
    tokio::time::sleep(Duration::from_millis(300)).await;
    let line = crate::chat::link::public_offer_line(Some("Jo"));
    let calls = calls.lock().unwrap();
    calls
        .iter()
        .filter(|(method, fields)| {
            method == "chat.postMessage" && fields.values().any(|value| *value == line)
        })
        .map(|(_, fields)| (fields["channel"].clone(), fields["thread_ts"].clone()))
        .collect()
}

fn private_offers(calls: &Calls) -> usize {
    let calls = calls.lock().unwrap();
    calls
        .iter()
        .filter(|(_, fields)| fields.values().any(|value| value.contains("#chatLink=")))
        .count()
}

fn event(id: &str, channel: &str, ts: &str, thread: Option<&str>) -> Value {
    let direct = channel.starts_with('D');
    let mut event = json!({
        "type": if direct { "message" } else { "app_mention" },
        "channel_type": if direct { "im" } else { "channel" },
        "user": "U_NEW", "channel": channel, "ts": ts, "text": "<@U_BOT> what is open?",
    });
    if let Some(thread) = thread {
        event["thread_ts"] = json!(thread);
    }
    json!({"type":"event_callback","team_id":"T_TEST","event_id":id,"event":event})
}

/// Stores one event and handles it with every retry it asks for. Returns its final state.
async fn handle(member: &Member, id: &str, envelope: Value) -> anyhow::Result<String> {
    // Past the two minutes in which a person gets no second private link.
    sqlx::query("UPDATE chat_link_offers SET created_at=created_at-interval '3 minutes'")
        .execute(&member.pool)
        .await?;
    sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,$2,$3)")
        .bind(member.install)
        .bind(id)
        .bind(envelope)
        .execute(&member.pool)
        .await?;
    while tokio::time::timeout(Duration::from_secs(5), super::next_event(&member.state)).await?? {
        sqlx::query("UPDATE chat_events SET next_attempt_at=now() WHERE state='queued'")
            .execute(&member.pool)
            .await?;
    }
    Ok(
        sqlx::query_scalar("SELECT state FROM chat_events WHERE event_id=$1")
            .bind(id)
            .fetch_one(&member.pool)
            .await?,
    )
}

/// The event must end `done`: confirming the link answers only a message in that state.
fn a_public_line_that_fails(name: &'static str, post: Post) -> anyhow::Result<()> {
    on_large_stack(move || async move {
        let calls = Calls::default();
        with_linked_member(name, slack(&calls, post), move |member| async move {
            let state = handle(&member, "Ev1", event("Ev1", "C1", "1.0", None)).await?;
            assert_eq!(state, "done");
            assert_eq!(private_offers(&calls), 1);
            assert_eq!(
                public_lines(&calls).await.len(),
                1,
                "the line was tried once"
            );
            Ok(())
        })
        .await
    })
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack fixture and isolated PostgreSQL"]
fn postgres_a_refused_public_line_leaves_the_message_done_with_one_private_link()
-> anyhow::Result<()> {
    a_public_line_that_fails("public_line_refused", Post::Refused)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack fixture and isolated PostgreSQL"]
fn postgres_a_public_line_slack_never_answers_does_not_hold_the_message() -> anyhow::Result<()> {
    a_public_line_that_fails("public_line_hangs", Post::Hangs)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack fixture and isolated PostgreSQL"]
fn postgres_each_thread_gets_one_public_line_per_person_and_a_dm_none() -> anyhow::Result<()> {
    on_large_stack(|| async {
        let calls = Calls::default();
        with_linked_member(
            "public_line_once",
            slack(&calls, Post::Accepted),
            move |member| async move {
                // A click on a shared card is not a message to the app: no line, and it does not
                // use up the thread's line.
                let click = crate::chat::Message {
                    user: "U_NEW".into(),
                    conversation: "C1".into(),
                    thread: "1.0".into(),
                    in_thread: true,
                    text: String::new(),
                    direct: false,
                    mention: false,
                    mentions_other: false,
                    files: Vec::new(),
                };
                let install = super::install(&member.state, member.install)
                    .await?
                    .expect("the install is active");
                super::active_link(&member.state, &install, &click, None, false).await?;
                assert_eq!(private_offers(&calls), 1);
                assert_eq!(public_lines(&calls).await, []);

                let first = ("C1".to_owned(), "1.0".to_owned());
                handle(&member, "Ev1", event("Ev1", "C1", "1.0", None)).await?;
                assert_eq!(public_lines(&calls).await, std::slice::from_ref(&first));
                handle(&member, "Ev2", event("Ev2", "C1", "1.5", Some("1.0"))).await?;
                assert_eq!(
                    private_offers(&calls),
                    3,
                    "a later mention still gets a link"
                );
                assert_eq!(public_lines(&calls).await, std::slice::from_ref(&first));

                handle(&member, "Ev3", event("Ev3", "D1", "2.0", None)).await?;
                assert_eq!(private_offers(&calls), 4);
                assert_eq!(
                    public_lines(&calls).await,
                    std::slice::from_ref(&first),
                    "none in a DM"
                );

                handle(&member, "Ev4", event("Ev4", "C1", "3.0", None)).await?;
                let second = ("C1".to_owned(), "3.0".to_owned());
                assert_eq!(public_lines(&calls).await, [first, second]);
                Ok(())
            },
        )
        .await
    })
}
