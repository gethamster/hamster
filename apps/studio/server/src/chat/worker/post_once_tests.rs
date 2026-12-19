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
