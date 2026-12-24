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
/// answer closes them in its last edit; a reply that failed keeps them as Slack has them.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_an_answer_after_a_restart_no_longer_looks_busy() -> anyhow::Result<()> {
    let plan = |title: &str, statuses: [&str; 2]| {
        json!({"type":"plan","title":title,"tasks":[
            {"task_id":"c1","title":"Searched your team's records","status":statuses[0]},
            {"task_id":"c2","title":"Searching your team's records","status":statuses[1]}]})
    };
    let left = plan("Writing the answer · 2 steps", ["complete", "in_progress"]);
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
        for (thread, to, expected, closing) in [
            ("1840.1", "answered", plan("Answer ready", ["complete"; 2]), json!([])),
            ("1841.1", "failed", left, json!([{"type":"task_update","id":"chief",
                "title":"Hamster stopped","status":"error"}])),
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
            assert_eq!(sent("/chat.stopStream", "chunks"), closing, "{to}");
            let blocks = sent("/chat.update", "blocks");
            assert_eq!(blocks[0], expected, "{to}");
            assert!(blocks[1].to_string().contains("The reply."), "{to}");
        }
        Ok(())
    })
    .await
}
