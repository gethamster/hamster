//! What a person does in Slack counts as use of a hosted workspace, like a message in Studio, so
//! a team that works only in Slack is not put to sleep. Real worker steps, Studio authorization
//! and PostgreSQL, with local Slack/Adam fixtures.
use super::slack_fixture::{Member, on_large_stack, with_linked_member};
use super::*;
use axum::{Json, Router};
use std::collections::HashMap;

fn slack_api() -> Router {
    Router::new().fallback(|uri: axum::http::Uri, body: String| async move {
        let fields: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
            .into_owned()
            .collect();
        Json(match uri.path() {
            "/chat.postMessage" | "/chat.postEphemeral" | "/chat.update" => {
                json!({"ok":true,"ts":"1700.5","channel":"C_TEST"})
            }
            "/conversations.info" => json!({"ok":true,"channel":{"id":"C_TEST","is_private":true,"is_ext_shared":false}}),
            "/conversations.members" => json!({"ok":true,"members":["U_MEMBER","U_NEW"],"response_metadata":{"next_cursor":""}}),
            "/users.info" => json!({"ok":true,"user":{"id":fields.get("user"),"team_id":"T_TEST","profile":{"display_name":"Member"}}}),
            _ => json!({"ok":true,"messages":[]}),
        })
    })
}

fn run_fixture<F, Fut>(name: &'static str, body: F) -> anyhow::Result<()>
where
    F: FnOnce(Member) -> Fut + Send + 'static,
    Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    on_large_stack(move || async move {
        crate::tenant_activity::enable_for_test();
        with_linked_member(name, slack_api(), move |member| async move {
            sqlx::query("UPDATE chat_installs SET project_id=$2,app_version=17 WHERE id=$1")
                .bind(member.install)
                .bind(member.project)
                .execute(&member.pool)
                .await?;
            body(member).await
        })
        .await
    })
}

/// How often use was counted.
async fn uses(member: &Member) -> anyhow::Result<i64> {
    Ok(sqlx::query_scalar(
        "SELECT coalesce(sum(ui_actions),0)::bigint FROM managed_tenant_activity",
    )
    .fetch_one(&member.pool)
    .await?)
}

/// Stores one Slack event or click and handles it once. Returns its state.
async fn handle(member: &Member, id: &str, envelope: Value) -> anyhow::Result<String> {
    sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,$2,$3)")
        .bind(member.install)
        .bind(id)
        .bind(envelope)
        .execute(&member.pool)
        .await?;
    again(member, id).await
}

async fn again(member: &Member, id: &str) -> anyhow::Result<String> {
    assert!(
        next_action(&member.state).await? || next_event(&member.state).await?,
        "{id} is taken"
    );
    Ok(
        sqlx::query_scalar("SELECT state FROM chat_events WHERE event_id=$1")
            .bind(id)
            .fetch_one(&member.pool)
            .await?,
    )
}

fn event(kind: &str, user: &str, ts: &str, text: &str) -> Value {
    json!({"type":"event_callback","team_id":"T_TEST","event":{"type":kind,"channel_type":"group","channel":"C_TEST","user":user,"ts":ts,"text":text}})
}

fn mention(user: &str, text: &str) -> Value {
    event("app_mention", user, "1700.1", &format!("<@U_BOT> {text}"))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_persons_slack_message_counts_as_use_once() -> anyhow::Result<()> {
    run_fixture("slack_use_message", |member| async move {
        assert_eq!(uses(&member).await?, 0);
        let state = handle(&member, "ask", mention("U_MEMBER", "What changed today?")).await?;
        assert_eq!(state, "done");
        assert_eq!(member.harness.messages.lock().unwrap().len(), 1);
        assert_eq!(uses(&member).await?, 1);
        let counted: bool = sqlx::query_scalar(
            "SELECT last_meaningful_activity_at>now()-interval '1 minute' FROM managed_tenant_activity",
        )
        .fetch_one(&member.pool)
        .await?;
        assert!(counted, "the count of unused days starts again");
        // The same event taken up again, as after a restart, is no second use.
        sqlx::query("UPDATE chat_events SET state='queued',next_attempt_at=now()")
            .execute(&member.pool)
            .await?;
        assert_eq!(again(&member, "ask").await?, "done");
        assert_eq!(uses(&member).await?, 1);
        Ok(())
    })
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_slack_message_chief_could_not_take_counts_as_use() -> anyhow::Result<()> {
    run_fixture("slack_use_failed", |member| async move {
        sqlx::query("UPDATE team_workspace_bindings SET route_url='http://127.0.0.1:9/'")
            .execute(&member.pool)
            .await?;
        handle(&member, "ask", mention("U_MEMBER", "What changed today?")).await?;
        assert!(member.harness.messages.lock().unwrap().is_empty());
        assert_eq!(
            uses(&member).await?,
            1,
            "as in Studio, a failure on our side is use"
        );
        Ok(())
    })
}

/// Chief asks `U_MEMBER` "Which color?" in Slack, and they answer it.
fn answer(name: &'static str, press: bool) -> anyhow::Result<()> {
    run_fixture(name, move |member| async move {
        let pool = &member.pool;
        member
            .harness
            .scripted
            .store(true, std::sync::atomic::Ordering::SeqCst);
        handle(&member, "ask", mention("U_MEMBER", "Ask me a question")).await?;
        let asked = uses(&member).await?;
        let (conversation, session): (Uuid, String) = sqlx::query_as("SELECT c.id,c.harness_session_id FROM agent_conversations c JOIN chat_asks a ON a.invocation_id=c.id")
            .fetch_one(pool)
            .await?;
        let delivery =
            member.harness.events(&session).last().unwrap()["meta"]["deliveryIds"].clone();
        member.harness.emit(&session, json!({"type":"input.requested","meta":{"id":"color","deliveryIds":delivery},"data":{"requests":[{"requestId":"color","kind":"question","prompt":"Which color?","allowFreeform":true,"options":[{"id":"green","label":"Green"},{"id":"blue","label":"Blue"}],"action":{"kind":"tool-call","toolName":"ask_question","callId":"color","input":{}}}]}}));
        sqlx::query("UPDATE chat_asks SET next_check_at=now()")
            .execute(pool)
            .await?;
        assert!(next_answer(&member.state).await?);
        assert_eq!(
            uses(&member).await?,
            asked,
            "Chief's own question is no use"
        );
        let answer = if press {
            let prompt: Uuid = sqlx::query_scalar(
                "SELECT id FROM chat_prompts WHERE target_id=$1 AND request_id='color'",
            )
            .bind(conversation)
            .fetch_one(pool)
            .await?;
            json!({"kind":super::super::prompts::Click::KIND,"user":"U_MEMBER","conversation":"C_TEST","messageTs":"1700.5","value":format!("{prompt}:green")})
        } else {
            let mut words = event(
                "app_mention",
                "U_MEMBER",
                &format!("{}.1", chrono::Utc::now().timestamp() + 60),
                "<@U_BOT> green",
            );
            words["event"]["thread_ts"] = json!("1700.1");
            words
        };
        assert_eq!(handle(&member, "answer", answer).await?, "done");
        let answered: bool = sqlx::query_scalar("SELECT reply_operation_id IS NOT NULL FROM intelligence_native_inputs WHERE conversation_id=$1")
            .bind(conversation)
            .fetch_one(pool)
            .await?;
        assert!(answered);
        assert_eq!(uses(&member).await?, asked + 1, "the answer is one use");
        Ok(())
    })
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_written_slack_answer_counts_as_use() -> anyhow::Result<()> {
    answer("slack_use_words", false)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_slack_button_press_counts_as_use() -> anyhow::Result<()> {
    answer("slack_use_press", true)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_slack_events_chief_does_not_act_on_are_no_use() -> anyhow::Result<()> {
    run_fixture("slack_use_none", |member| async move {
        let mut bot = mention("U_MEMBER", "Nightly report");
        bot["event"]["bot_id"] = json!("B_OTHER");
        let link = json!({"type":"event_callback","team_id":"T_TEST","event":{"type":"link_shared","channel":"C_TEST","user":"U_MEMBER","message_ts":"1700.7","links":[{"domain":"localhost","url":"http://localhost/threads/1"}]}});
        let press = json!({"kind":super::super::prompts::Click::KIND,"user":"U_NEW","conversation":"C_TEST","messageTs":"1700.5","value":format!("{}:green", Uuid::new_v4())});
        for (id, envelope) in [
            ("a bot's message", bot),
            (
                "people talking",
                event("message", "U_MEMBER", "1700.3", "Lunch at noon?"),
            ),
            (
                "a name that may be Hamster's",
                event("message", "U_MEMBER", "1700.4", "hamster pictures are nice"),
            ),
            (
                "a person without a Hamster account",
                mention("U_NEW", "What is open?"),
            ),
            ("a button press without a Hamster account", press),
            ("a pasted link", link),
        ] {
            let state = handle(&member, id, envelope).await?;
            assert_eq!(uses(&member).await?, 0, "{id} ({state})");
            // One that waits for another try must not be taken in place of the next.
            sqlx::query("UPDATE chat_events SET state='done'")
                .execute(&member.pool)
                .await?;
        }
        assert!(member.harness.messages.lock().unwrap().is_empty());
        Ok(())
    })
}
