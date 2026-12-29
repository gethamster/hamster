//! A Slack ask read by two claims at once posts its answer, and so its reply card, once.
use super::slack_fixture::{Member, with_linked_member};
use super::*;
use axum::{Json, Router, routing::post};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_two_claims_of_one_ask_post_the_answer_and_card_once() -> anyhow::Result<()> {
    let posts = Arc::new(AtomicUsize::new(0));
    let counted = posts.clone();
    let router = Router::new().route(
        "/chat.postMessage",
        post(move || {
            let counted = counted.clone();
            async move {
                counted.fetch_add(1, Ordering::SeqCst);
                Json(json!({"ok": true, "channel": "C_TEST", "ts": "1800.2",
                    "message": {"thread_ts": "1800.1"}}))
            }
        }),
    );
    with_linked_member("post_once_two_claims", router, move |m: Member| async move {
        sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id,state) VALUES($1,'C_TEST','1800.1',$2,$3,'Ev1','working')")
            .bind(m.install).bind(m.link).bind(Uuid::new_v4()).execute(&m.pool).await?;
        let install = super::super::install(&m.state, m.install)
            .await?
            .expect("install");
        let claim = || Ask {
            event_id: "Ev1".into(),
            install: m.install,
            conversation: "C_TEST".into(),
            thread: "1800.1".into(),
            state: "working",
        };
        let (first, second) = (claim(), claim());
        let posted = first
            .post_once_with(&m.state, &install, "working", "answered", "Answer.", None, None, None, None)
            .await?;
        // The second claim read the same completed answer: it posts nothing, so the caller
        // posts no reply card either.
        let again = second
            .post_once_with(&m.state, &install, "working", "answered", "Answer.", None, None, None, None)
            .await?;
        assert_eq!(posted.as_deref(), Some("1800.1"));
        assert_eq!(again, None);
        assert_eq!(posts.load(Ordering::SeqCst), 1);
        Ok(())
    })
    .await
}

/// Studio restarted while the reply streamed, so nothing in memory can close its steps. A finished
/// answer closes them in its last edit; a reply that failed changes the title and keeps the steps as Slack has them.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_an_answer_after_a_restart_no_longer_looks_busy() -> anyhow::Result<()> {
    let plan = |title: &str, statuses: [&str; 3]| {
        json!({"type":"plan","title":title,"tasks":[
            {"task_id":"c1","title":"Searched your team's records","status":statuses[0]},
            {"task_id":"c2","title":"Searching your team's records","status":statuses[1]},
            {"task_id":"c3","title":"Building an interactive prototype","status":statuses[2]}]})
    };
    // Slack itself fails a step the restart left open.
    let left = plan(
        "Writing the answer · 3 steps",
        ["complete", "in_progress", "error"],
    );
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (log, returned) = (calls.clone(), left.clone());
    let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let fields: std::collections::HashMap<String, String> =
            url::form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect();
        log.lock().unwrap().push((uri.path().to_owned(), fields));
        let messages = json!([{"ts":"1840.2","blocks":[returned.clone()]}]);
        async move { Json(json!({"ok":true,"messages":messages})) }
    });
    with_linked_member("post_once_after_restart", router, move |m: Member| async move {
        let install = super::super::install(&m.state, m.install).await?.expect("install");
        for (thread, to, expected) in [
            ("1840.1", "answered", plan("✓ Answer ready", ["complete"; 3])),
            ("1841.1", "failed", plan("⚠️ Answer incomplete", ["complete", "in_progress", "error"])),
        ] {
            sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id,state,slack_stream_ts) VALUES($1,'C_TEST',$2,$3,$4,$2,'working','1840.2')")
                .bind(m.install).bind(thread).bind(m.link).bind(Uuid::new_v4()).execute(&m.pool).await?;
            let ask = Ask {
                event_id: thread.into(),
                install: m.install,
                conversation: "C_TEST".into(),
                thread: thread.into(),
                state: "working",
            };
            calls.lock().unwrap().clear();
            ask.post_once(&m.state, &install, "working", to, "The reply.").await?;
            let calls = calls.lock().unwrap();
            let sent = |path: &str, field: &str| -> serde_json::Value {
                let (_, fields) = calls.iter().find(|(called, _)| called == path).unwrap();
                serde_json::from_str(&fields[field]).unwrap()
            };
            let blocks = sent("/chat.update", "blocks");
            assert_eq!(blocks[0], expected, "{to}");
            assert!(blocks[1].to_string().contains("The reply."), "{to}");
        }
        Ok(())
    })
    .await
}

/// After a restart a turn ends as failed, Slack refuses its last edit, and a later read finds the
/// turn completed. The answer still posts. The "Hamster stopped" step from the first try stays as
/// Slack returned it, and only the mark Slack itself left on a tool step goes.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_an_answer_after_a_refused_failure_keeps_the_stopped_step() -> anyhow::Result<()> {
    let plan = |title: &str, status: &str| {
        json!({"type":"plan","title":title,"tasks":[
            {"task_id":"c1","title":"Searching your team's records","status":status},
            {"task_id":"chief","title":"Hamster stopped","status":"error"}]})
    };
    let left = plan("Writing the answer · 1 step", "error");
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = calls.clone();
    let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let fields: std::collections::HashMap<String, String> =
            url::form_urlencoded::parse(body.as_bytes())
                .into_owned()
                .collect();
        let mut log = log.lock().unwrap();
        log.push((uri.path().to_owned(), fields));
        let sent = |path: &str| log.iter().filter(|(called, _)| called == path).count();
        let reply = match uri.path() {
            "/chat.update" if sent("/chat.update") == 1 => {
                json!({"ok":false,"error":"internal_error"})
            }
            "/chat.stopStream" if sent("/chat.stopStream") > 1 => {
                json!({"ok":false,"error":"message_not_in_streaming_state"})
            }
            _ => json!({"ok":true,"messages":[{"ts":"1850.2","blocks":[left.clone()]}]}),
        };
        async move { Json(reply) }
    });
    with_linked_member("post_once_after_refused_failure", router, move |m: Member| async move {
        let install = super::super::install(&m.state, m.install).await?.expect("install");
        sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id,state,slack_stream_ts) VALUES($1,'C_TEST','1850.1',$2,$3,'1850.1','working','1850.2')")
            .bind(m.install).bind(m.link).bind(Uuid::new_v4()).execute(&m.pool).await?;
        let ask = Ask {
            event_id: "1850.1".into(),
            install: m.install,
            conversation: "C_TEST".into(),
            thread: "1850.1".into(),
            state: "working",
        };
        assert!(ask.post_once(&m.state, &install, "working", "failed", "No access.").await.is_err());
        ask.post_once(&m.state, &install, "working", "answered", "The reply.").await?;
        let calls = calls.lock().unwrap();
        let sent = |path: &str, field: &str| -> Vec<serde_json::Value> {
            let called = calls.iter().filter(|(called, _)| called == path);
            called.map(|(_, fields)| serde_json::from_str(&fields[field]).unwrap()).collect()
        };
        assert_eq!(
            sent("/chat.stopStream", "chunks")[0],
            json!([{"type":"task_update","id":"chief","title":"⚠️ Answer incomplete","status":"error"}])
        );
        let edits = sent("/chat.update", "blocks");
        assert_eq!(edits.len(), 2);
        assert_eq!(edits[0][0], plan("⚠️ Answer incomplete", "error"));
        assert_eq!(edits[1][0], plan("✓ Answer ready", "complete"));
        assert!(edits[1][1].to_string().contains("The reply."));
        Ok(())
    })
    .await
}
