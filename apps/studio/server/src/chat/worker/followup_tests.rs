//! Real Studio authorization, conversation operations and PostgreSQL, with local Slack/Adam fixtures.
use super::*;
use anyhow::Context;
use axum::{Json, Router};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_slack_followup_preserves_member_and_reports_actual_refusal() -> anyhow::Result<()> {
    run_fixture(false)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_slack_long_answer_falls_back_then_accepts_followup() -> anyhow::Result<()> {
    run_fixture(true)
}

fn run_fixture(reject_blocks: bool) -> anyhow::Result<()> {
    super::slack_fixture::on_large_stack(move || exercise(reject_blocks))
}

async fn exercise(reject_blocks: bool) -> anyhow::Result<()> {
    let posted = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured = posted.clone();
    let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let captured = captured.clone();
        async move {
            let fields: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
            match uri.path() {
                "/chat.postMessage" => {
                    if fields.get("channel").is_some_and(|channel| channel == "C_TEST") {
                        assert_eq!(fields.get("thread_ts").map(String::as_str), Some("1700.1"));
                    }
                    if reject_blocks && (fields.contains_key("blocks") || fields.contains_key("markdown_text")) {
                        return Json(json!({"ok":false,"error":"msg_blocks_too_long"}));
                    }
                    captured.lock().unwrap().push(fields.get("text").or_else(|| fields.get("markdown_text")).cloned().unwrap_or_default());
                    Json(json!({"ok":true,"ts":"1700.2","channel":"C_TEST","thread_ts":"1700.1"}))
                }
                "/conversations.info" => Json(json!({"ok":true,"channel":{"id":"C_TEST","is_private":true,"is_ext_shared":false}})),
                "/conversations.members" => Json(json!({"ok":true,"members":["U_MEMBER"],"response_metadata":{"next_cursor":""}})),
                "/conversations.open" => Json(json!({"ok":true,"channel":{"id":"D_MEMBER"}})),
                "/users.info" => Json(json!({"ok":true,"user":{"id":"U_MEMBER","profile":{"display_name":"Member"}}})),
                _ => Json(json!({"ok":true,"messages":[]})),
            }
        }
    });
    super::slack_fixture::with_linked_member("slack_followup", router, move |member| async move {
        let super::slack_fixture::Member { state, pool, harness, org, project, actor, grant, install: install_id, link } = member;
        let install = super::install(&state, install_id).await?.unwrap();
        let message = Message { user:"U_MEMBER".into(),conversation:"C_TEST".into(),thread:"1700.1".into(),in_thread:true,text:"Follow up on the first answer".into(),direct:false,mention:true,mentions_other:false,files:vec![] };
        super::narrow(&state, &install, &grant, &message.conversation, "first", project).await.context("Slack audience")?;
        let first_text = if reject_blocks {
            format!("First ask\n{}", (1..=15).map(|n| format!("## Thread {n}\n{}\n", "A long response with details and useful context. ".repeat(12))).collect::<String>())
        } else { "First ask".into() };
        let first = super::run(&state, &grant, "chief.start", json!({"idempotencyKey":"first","message":first_text})).await.context("first ask")?;
        let invocation = Uuid::parse_str(first["invocationId"].as_str().expect("invocation"))?;
        let session: String = sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1").bind(invocation).fetch_one(&pool).await?;
        harness.emit(&session, json!({"type":"session.waiting","data":{"wait":"next-user-message"}}));
        sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id) VALUES($1,'C_TEST','1700.1',$2,$3,'first')").bind(install_id).bind(link).bind(invocation).execute(&pool).await?;
        assert!(super::next_answer(&state).await.context("post answer")?);
        let initial = posted.lock().unwrap().last().cloned().unwrap();
        assert!(initial.contains("First ask"), "{initial}");
        // Slack accepted the working status. The separate working-reply tests cover its
        // fallback when the status is refused, including the additional public post.
        super::continue_ask(&state,&install,&message,&grant,link,invocation,"followup","second",true,&super::HomePick::default()).await.context("follow-up ask")?;
        harness.emit(&session, json!({"type":"session.waiting","data":{"wait":"next-user-message"}}));
        assert!(super::next_answer(&state).await.context("post answer")?);
        let answer = posted.lock().unwrap().last().cloned().unwrap();
        assert!(answer.contains("Follow up on the first answer"), "{answer}");
        let row: (Uuid, Uuid, String) = sqlx::query_as("SELECT a.invocation_id,l.connection_id,a.state FROM chat_asks a JOIN chat_links l ON l.id=a.link_id WHERE a.install_id=$1").bind(install_id).fetch_one(&pool).await?;
        assert_eq!(row, (invocation, grant.id, "answered".into()));
        assert_eq!(posted.lock().unwrap().len(), 2, "each answer is accepted exactly once");
        println!("ask → finish → same-thread follow-up: answered; original member, connection and conversation retained");

        if reject_blocks {
            assert!(initial.contains("Read the full answer in Hamster"), "{initial}");
            println!("Slack msg_blocks_too_long: bounded text fallback accepted with full-answer link; follow-up answered");
            return Ok(());
        }

        // A question on the follow-up binds its exact delivery receipt to this Slack member.
        // Eve's browser-prefixed transport IDs are also used by Slack-originated messages.
        harness.scripted.store(true, std::sync::atomic::Ordering::SeqCst);
        super::continue_ask(&state,&install,&message,&grant,link,invocation,"question","third",true,&super::HomePick::default()).await.context("question follow-up")?;
        let delivery = harness.events(&session).last().unwrap()["meta"]["deliveryIds"].clone();
        harness.emit(&session, json!({"type":"input.requested","meta":{"id":"slack-followup-question","deliveryIds":delivery},"data":{"requests":[{"requestId":"confirm-note","kind":"question","prompt":"Should I add the note?","allowFreeform":true,"action":{"kind":"tool-call","toolName":"ask_question","callId":"confirm-note","input":{}}}]}}));
        sqlx::query("UPDATE chat_asks SET next_check_at=now() WHERE install_id=$1").bind(install_id).execute(&pool).await?;
        assert!(super::next_answer(&state).await.context("post follow-up question")?);
        let question = posted.lock().unwrap().last().cloned().unwrap();
        assert!(question.contains("Should I add the note?"), "{question}");
        let respondent: Uuid = sqlx::query_scalar("SELECT respondent_id FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id='confirm-note'").bind(invocation).fetch_one(&pool).await?;
        assert_eq!(respondent, actor);
        println!("same-thread ask_question: recorded and delivered for the original Slack member");

        // A different member's valid connection must not gain the first member's ask.
        let (_, other_grant) = super::slack_fixture::other_member(&state, org, project).await?;
        assert!(matches!(super::run(&state,&other_grant,"chief.get",json!({"invocationId":invocation})).await, Err(AppError::NotFound | AppError::Forbidden)));

        // A missing conversation is not an ended link. The old branch falsely says it is.
        sqlx::query("UPDATE chat_asks SET state='working',next_check_at=now(),invocation_id=$2 WHERE install_id=$1").bind(install_id).bind(Uuid::new_v4()).execute(&pool).await?;
        assert!(super::next_answer(&state).await.context("post answer")?);
        let refusal = posted.lock().unwrap().last().cloned().unwrap();
        println!("missing conversation, valid member link: {refusal}");
        assert!(!refusal.contains("link to Hamster ended"), "a valid link must not be reported as ended: {refusal}");
        assert!(agent_access::active_grant(&state,grant.id,project).await.is_ok());

        for ended in ["expires_at=now()-interval '1 second'", "expires_at=now()+interval '1 day',revoked_at=now()"] {
            sqlx::query(&format!("UPDATE agent_connections SET {ended} WHERE id=$1")).bind(grant.id).execute(&pool).await?;
            sqlx::query("UPDATE chat_asks SET state='working',next_check_at=now(),invocation_id=$2 WHERE install_id=$1").bind(install_id).bind(invocation).execute(&pool).await?;
            assert!(super::next_answer(&state).await.context("post answer")?);
            let refusal = posted.lock().unwrap().last().cloned().unwrap();
            println!("genuinely ended link: {refusal}");
            assert!(refusal.contains("link to Hamster ended"), "{refusal}");
            assert!(refusal.contains("link again"), "{refusal}");
        }
        assert!(super::active_link(&state, &install, &message, None, false).await?.is_none());
        let offered: String = sqlx::query_scalar("SELECT external_user_id FROM chat_link_offers WHERE install_id=$1").bind(install_id).fetch_one(&pool).await?;
        assert_eq!(offered, "U_MEMBER");
        println!("direct-message relink: one offer for the original Slack member");
        Ok(())
    })
    .await
}

/// Try again in a direct message, which records no origin, posts the resend's answer there. A
/// click on an ask that is already followed, or that a newer conversation replaced, changes
/// nothing.
#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_try_again_in_a_direct_message_posts_the_answer_there() -> anyhow::Result<()> {
    super::slack_fixture::on_large_stack(|| async {
        let posted = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let captured = posted.clone();
        let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let captured = captured.clone();
            async move {
                let mut fields: HashMap<String, String> =
                    url::form_urlencoded::parse(body.as_bytes())
                        .into_owned()
                        .collect();
                if uri.path() == "/chat.postMessage" {
                    assert_eq!(fields.get("thread_ts").map(String::as_str), Some("1700.1"));
                    let text = fields
                        .remove("text")
                        .or_else(|| fields.remove("markdown_text"));
                    captured.lock().unwrap().push((
                        fields.remove("channel").unwrap_or_default(),
                        text.unwrap_or_default(),
                    ));
                    return Json(json!({"ok":true,"ts":"1700.2","channel":"D_MEMBER"}));
                }
                Json(json!({"ok":true,"ts":"1700.2","channel":{"id":"D_MEMBER"},"messages":[]}))
            }
        });
        super::slack_fixture::with_linked_member("slack_dm_retry", router, move |member| async move {
            let super::slack_fixture::Member { state, pool, harness, grant, install: install_id, link, .. } = member;
            let install = super::install(&state, install_id).await?.unwrap();
            let first = super::run(&state, &grant, "chief.start", json!({"idempotencyKey":"first","message":"First ask"})).await?;
            let invocation = Uuid::parse_str(first["invocationId"].as_str().expect("invocation"))?;
            let session: String = sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1").bind(invocation).fetch_one(&pool).await?;
            let settle = || harness.emit(&session, json!({"type":"session.waiting","data":{"wait":"next-user-message"}}));
            settle();
            sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id,state) VALUES($1,'D_MEMBER','1700.1',$2,$3,'first','failed')").bind(install_id).bind(link).bind(invocation).execute(&pool).await?;
            let click = json!({"kind":"model_fallback_click","user":"U_MEMBER","conversation":"D_MEMBER","messageTs":"1700.3","threadTs":"1700.1","actionId":crate::chat::slack::MODEL_FALLBACK_RETRY_ACTION_ID,"value":invocation.to_string()});
            let ask = || async { sqlx::query_as::<_, (String, String)>("SELECT state,last_event_id FROM chat_asks").fetch_one(&pool).await };

            super::model_fallback_click(&state, &install, &click).await.context("try again")?;
            let (now, event) = ask().await?;
            assert_eq!(now, "working");
            assert!(event.starts_with("hamster:fallback-retry:"), "{event}");
            settle();
            assert!(super::next_answer(&state).await.context("post answer")?);
            let (channel, answer) = posted.lock().unwrap().last().cloned().unwrap();
            assert_eq!(channel, "D_MEMBER");
            assert!(!answer.contains("Trying this request again"), "the answer was not posted: {answer}");
            assert_eq!(ask().await?.0, "answered");

            for (state_now, other) in [("working", invocation), ("failed", Uuid::new_v4())] {
                sqlx::query("UPDATE chat_asks SET state=$1,invocation_id=$2,last_event_id='newer'").bind(state_now).bind(other).execute(&pool).await?;
                super::model_fallback_click(&state, &install, &click).await?;
                assert_eq!(ask().await?, (state_now.to_owned(), "newer".to_owned()));
                settle();
            }
            Ok(())
        })
        .await
    })
}
