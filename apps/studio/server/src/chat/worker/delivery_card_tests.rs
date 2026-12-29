//! The delivery card in the Slack thread that started the delivery, when no event draws it.
use super::slack_fixture::{Member, on_large_stack, with_linked_member};
use super::*;
use axum::{Json, Router};
use std::sync::{Arc, Mutex};

type Calls = Arc<Mutex<Vec<(String, String)>>>;

/// A local Slack that takes every call and keeps its path and `blocks`.
fn slack() -> (Router, Calls) {
    let calls = Calls::default();
    let log = calls.clone();
    let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let blocks = url::form_urlencoded::parse(body.as_bytes())
            .find(|(name, _)| name == "blocks")
            .map(|(_, blocks)| blocks.into_owned())
            .unwrap_or_default();
        log.lock().unwrap().push((uri.path().to_owned(), blocks));
        async {
            Json(json!({"ok":true,"channel":"C_TEST","ts":"1850.2","user":{"team_id":"T_TEST"}}))
        }
    });
    (router, calls)
}

/// The `blocks` of every call to `path` that show `text`.
fn shown(calls: &Calls, path: &str, text: &str) -> Vec<String> {
    let calls = calls.lock().unwrap();
    calls
        .iter()
        .filter(|(called, blocks)| called == path && blocks.contains(text))
        .map(|(_, blocks)| blocks.clone())
        .collect()
}

/// A delivery thread titled "Add export" whose work is in `state`.
async fn delivery(m: &Member, state: &str) -> anyhow::Result<Uuid> {
    let (thread, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(m.org).bind(m.project).bind(m.actor).bind(conversation).execute(&m.pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief,phase) VALUES($1,'Add export','Brief','delivery')")
        .bind(thread).execute(&m.pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(conversation).bind(m.org).bind(thread).bind(m.project).bind(m.actor).bind(thread.to_string()).execute(&m.pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture',$7)")
        .bind(thread).bind(m.org).bind(m.project).bind(conversation).bind(m.actor).bind(m.grant.id).bind(state).execute(&m.pool).await?;
    Ok(thread)
}

/// Runs `body` as the linked member, on a stack the real commands fit.
fn run<Fut>(
    name: &'static str,
    slack: Router,
    body: impl FnOnce(Member) -> Fut + Send + 'static,
) -> anyhow::Result<()>
where
    Fut: Future<Output = anyhow::Result<()>> + Send,
{
    on_large_stack(move || with_linked_member(name, slack, body))
}

/// Links `thread` to the Slack thread as Chief's finished reply does.
async fn link(m: &Member, thread: Uuid) -> anyhow::Result<()> {
    let install = super::super::install(&m.state, m.install)
        .await?
        .expect("install");
    let ask = Ask {
        event_id: "Ev1".into(),
        install: m.install,
        conversation: "C_TEST".into(),
        thread: "1850.1".into(),
        state: "working",
    };
    let result = json!({"startedThreads":[{"threadId":thread}]});
    remember_deliveries(&m.state, &install, &ask, m.link, &result).await?;
    Ok(())
}

/// The delivery joined the line for a sandbox before Chief's reply linked it to the Slack thread,
/// so that news reached no one there. The link shows it, once.
#[test]
#[ignore = "requires TEST_DATABASE_URL"]
fn postgres_a_delivery_already_in_line_when_it_is_linked_shows_its_wait() -> anyhow::Result<()> {
    let (router, calls) = slack();
    run("delivery_card_wait", router, move |m| async move {
        let wait = "All 9 sandbox places are taken.";
        let queued = delivery(&m, "queued").await?;
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,sandbox_wait) VALUES($1,'openshell',$2)")
            .bind(queued).bind(wait).execute(&m.pool).await?;
        link(&m, queued).await?;
        // The same reply read again.
        link(&m, queued).await?;
        let cards = shown(&calls, "/chat.postMessage", wait);
        assert_eq!(cards.len(), 1, "{cards:?}");
        assert!(
            cards[0].contains("*Queued*") && cards[0].contains("Add export"),
            "{cards:?}"
        );

        // One that has its sandbox waits for its own news.
        let running = delivery(&m, "running").await?;
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,sandbox_wait) VALUES($1,'openshell','active',$2)")
            .bind(running).bind(wait).execute(&m.pool).await?;
        calls.lock().unwrap().clear();
        link(&m, running).await?;
        assert!(shown(&calls, "/chat.postMessage", "").is_empty());
        Ok(())
    })
}

/// A stop pressed on the card names who pressed it, as one from Hamster does. The stop's own event
/// finds the card already drawn, so it adds no name later.
#[test]
#[ignore = "requires TEST_DATABASE_URL"]
fn postgres_a_stop_pressed_on_the_card_names_who_stopped_it() -> anyhow::Result<()> {
    let (router, calls) = slack();
    run("delivery_card_stop", router, move |m| async move {
        // Slack's answer about a member is remembered, so this one is no other test's.
        sqlx::query("UPDATE chat_links SET external_user_id='U_STOPPER' WHERE id=$1")
            .bind(m.link)
            .execute(&m.pool)
            .await?;
        let thread = delivery(&m, "running").await?;
        link(&m, thread).await?;
        let token = Uuid::new_v4();
        sqlx::query("UPDATE intelligence_channel_threads SET notice_card=$2 WHERE resource_id=$1")
            .bind(thread)
            .bind(json!({"ts":"1850.2","lifecycle":{"token":token,"stage":"started","title":"Add export"}}))
            .execute(&m.pool).await?;
        let install = super::super::install(&m.state, m.install)
            .await?
            .expect("install");
        let press = json!({"team":"T_TEST","lifecycle":{
            "user":"U_STOPPER","channel":"C_TEST","ts":"1850.2","thread_ts":"1850.1",
            "token":token,"action":"stop","operation":Uuid::new_v4()}});
        assert!(super::super::notice::review::handle(&m.state, &install, &press).await?);
        let state: String = sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&m.pool)
            .await?;
        assert_eq!(state, "stopped");
        let named = "Stopped by <@U_STOPPER>.";
        assert_eq!(
            shown(&calls, "/chat.update", named).len(),
            1,
            "{:?}",
            calls.lock().unwrap()
        );
        Ok(())
    })
}
