//! Real Studio authorization, conversation operations and PostgreSQL, with local Slack/Adam fixtures.
use super::*;
use anyhow::Context;
use axum::{Json, Router};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

mod again;
mod ended;
mod repeat;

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
        // Sent without its place: kept as a chat app's message, never as an MCP agent's ask.
        let kept: Option<Value> = sqlx::query_scalar("SELECT request->'chat' FROM backend_operations WHERE resource_id=$1 AND action='agent_message'").bind(invocation).fetch_one(&pool).await?;
        assert_eq!(kept, Some(json!({})));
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

        // The person answers, and the turn ends without an answer: the thread gets what it wrote
        // on the way, with the reason.
        harness.emit(&session, json!({"type":"input.resolved","data":{"resolutions":[{"requestId":"confirm-note","outcome":"answered"}]}}));
        harness.emit(&session, json!({"type":"message.completed","data":{"message":"I am adding the note.","finishReason":"tool-calls"}}));
        harness.emit(&session, json!({"type":"turn.completed"}));
        harness.emit(&session, json!({"type":"session.waiting","data":{"wait":"next-user-message"}}));
        sqlx::query("UPDATE chat_asks SET state='working',next_check_at=now() WHERE install_id=$1").bind(install_id).execute(&pool).await?;
        assert!(super::next_answer(&state).await.context("post the ending without an answer")?);
        let ended = posted.lock().unwrap().last().cloned().unwrap();
        assert!(ended.contains("I am adding the note."), "{ended}");
        assert!(ended.contains("The model gave an empty reply."), "{ended}");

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

            // Nothing failed yet: the button sends nothing.
            super::model_fallback_click(&state, &install, &click).await?;
            assert_eq!(ask().await?, ("failed".to_owned(), "first".to_owned()));
            harness.fail_turn(&session, "team_model_busy");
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
                harness.fail_turn(&session, "team_model_busy");
                super::model_fallback_click(&state, &install, &click).await?;
                assert_eq!(ask().await?, (state_now.to_owned(), "newer".to_owned()));
                settle();
            }
            Ok(())
        })
        .await
    })
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question() -> anyhow::Result<()> {
    shared_question(Scenario::Answer)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question_stop() -> anyhow::Result<()> {
    shared_question(Scenario::AdminStop)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question_starter_stop() -> anyhow::Result<()> {
    shared_question(Scenario::StarterStop)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question_queue() -> anyhow::Result<()> {
    shared_question(Scenario::Queue)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question_participant_stop() -> anyhow::Result<()> {
    shared_question(Scenario::ParticipantStop)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question_mismatched_event() -> anyhow::Result<()> {
    shared_question(Scenario::Mismatch)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question_expiry() -> anyhow::Result<()> {
    shared_question(Scenario::Expire)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question_ambiguous_delivery() -> anyhow::Result<()> {
    shared_question(Scenario::Ambiguous)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question_repeated_in_a_new_conversation() -> anyhow::Result<()> {
    shared_question(Scenario::Repeat)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL"]
fn postgres_shared_slack_question_answered_by_another_member() -> anyhow::Result<()> {
    shared_question(Scenario::Button)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL"]
fn postgres_shared_slack_question_answered_on_the_web() -> anyhow::Result<()> {
    shared_question(Scenario::Web)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_a_message_after_an_answer_from_a_client_reaches_chief() -> anyhow::Result<()> {
    shared_question(Scenario::Client)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL"]
fn postgres_shared_slack_question_answered_twice_at_once() -> anyhow::Result<()> {
    shared_question(Scenario::Together)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL"]
fn postgres_shared_slack_question_set() -> anyhow::Result<()> {
    shared_question(Scenario::Set)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL"]
fn postgres_shared_slack_question_answer_on_its_way() -> anyhow::Result<()> {
    shared_question(Scenario::OnItsWay)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question_answered_by_a_reader() -> anyhow::Result<()> {
    shared_question(Scenario::Reader)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question_partly_answered_set() -> anyhow::Result<()> {
    shared_question(Scenario::PartSet)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question_set_partly_answered_by_the_same_person() -> anyhow::Result<()> {
    shared_question(Scenario::OwnSet)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question_set_answered_on_the_web() -> anyhow::Result<()> {
    shared_question(Scenario::WebSet)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_shared_slack_question_channel_too_large() -> anyhow::Result<()> {
    shared_question(Scenario::Crowd)
}

/// A card with these words is refused by the Slack fixture; the same words as text are not.
const REFUSED_CARD: &str = "Slack refuses this card.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scenario {
    Reader,
    PartSet,
    OwnSet,
    WebSet,
    Crowd,
    Repeat,
    Answer,
    Button,
    Web,
    Client,
    Together,
    Set,
    OnItsWay,
    AdminStop,
    StarterStop,
    ParticipantStop,
    Queue,
    Mismatch,
    Expire,
    Ambiguous,
    Ended(ended::Case),
    Again,
    Once,
}

fn shared_question(case: Scenario) -> anyhow::Result<()> {
    slack_fixture::on_large_stack(move || async move {
        let crowded = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let crowd = crowded.clone();
        let posted = Arc::new(Mutex::new(Vec::new()));
        let captured = posted.clone();
        let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let captured = captured.clone();
            let crowded = crowd.load(std::sync::atomic::Ordering::SeqCst);
            async move {
                let mut fields: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
                if uri.path() == "/chat.update" {
                    fields.insert("edited".into(), "true".into());
                }
                let said = format!("{fields:?}");
                let refused = said.contains(REFUSED_CARD) && said.contains("actions");
                Json(match uri.path() {
                    "/chat.postEphemeral" | "/chat.update" => {
                        captured.lock().unwrap().push(fields);
                        json!({"ok":true,"ts":"1700.5","channel":"C_TEST"})
                    }
                    "/chat.postMessage" => {
                        captured.lock().unwrap().push(fields);
                        if refused {
                            json!({"ok":false,"error":"invalid_blocks"})
                        } else {
                            json!({"ok":true,"ts":"1700.5","channel":"C_TEST"})
                        }
                    }
                    "/conversations.info" => json!({"ok":true,"channel":{"id":"C_TEST","is_private":true,"is_ext_shared":false}}),
                    "/conversations.members" if crowded => json!({"ok":true,"members":(0..=1000).map(|n| format!("U{n}")).collect::<Vec<_>>()}),
                    "/conversations.members" => json!({"ok":true,"members":["U_MEMBER","U_OTHER","U_THIRD","U_STRANGER"],"response_metadata":{"next_cursor":""}}),
                    "/users.info" => json!({"ok":true,"user":{"id":fields.get("user"),"team_id":"T_TEST","profile":{"display_name":"Member"}}}),
                    _ => json!({"ok":true,"messages":[]}),
                })
            }
        });
        slack_fixture::with_linked_member("shared_question", router, move |member| {
            exercise_question(case, member, posted, crowded)
        })
        .await
    })
}

async fn exercise_question(
    case: Scenario,
    member: slack_fixture::Member,
    posted: Arc<Mutex<Vec<HashMap<String, String>>>>,
    crowded: Arc<std::sync::atomic::AtomicBool>,
) -> anyhow::Result<()> {
    let slack_fixture::Member {
        state,
        pool,
        harness,
        org,
        project,
        actor,
        grant,
        install: app,
        link,
    } = member;
    let install = install(&state, app).await?.unwrap();
    let (other, second) = slack_fixture::other_member(&state, org, project).await?;
    let second_link = Uuid::new_v4();
    sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_OTHER',$3,$4)")
                .bind(second_link).bind(app).bind(other).bind(second.id).execute(&pool).await?;
    // In the channel and linked, but not part of the ask yet.
    let (third_member, third) = slack_fixture::other_member(&state, org, project).await?;
    // Linked and able to read the project, but not in the channel.
    let (reader_member, reader) = slack_fixture::other_member(&state, org, project).await?;
    for (user, member, grant) in [
        ("U_THIRD", third_member, &third),
        ("U_READER", reader_member, &reader),
    ] {
        sqlx::query("UPDATE users SET name=$2 WHERE id=$1")
            .bind(member)
            .bind(user)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)")
            .bind(Uuid::new_v4()).bind(app).bind(user).bind(member).bind(grant.id).execute(&pool).await?;
    }
    sqlx::query("UPDATE chat_installs SET project_id=$2,app_version=17 WHERE id=$1")
        .bind(app)
        .bind(project)
        .execute(&pool)
        .await?;
    narrow(&state, &install, &grant, "C_TEST", "first", project).await?;
    let first = run(
        &state,
        &grant,
        "chief.start",
        json!({"idempotencyKey":"first","message":"Start here"}),
    )
    .await?;
    let id = Uuid::parse_str(first["invocationId"].as_str().unwrap())?;
    let session: String =
        sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?;
    harness.emit(
        &session,
        json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
    );
    sqlx::query("INSERT INTO chat_asks(install_id,conversation_id,thread_id,link_id,invocation_id,last_event_id,state) VALUES($1,'C_TEST','1700.1',$2,$3,'first','answered')")
                .bind(app).bind(link).bind(id).execute(&pool).await?;
    let event = |user: &str, ts: &str, text: &str| json!({"type":"event_callback","team_id":"T_TEST","event":{"type":"app_mention","channel":"C_TEST","thread_ts":"1700.1","user":user,"ts":ts,"text":format!("<@U_BOT> {text}")}});
    // Exercise the queue independently of participant capture by reversing the roles.
    let (speaker, sender, sender_link, asker, later) = if case == Scenario::Queue {
        ("U_MEMBER", &grant, link, actor, "U_OTHER")
    } else {
        ("U_OTHER", &second, second_link, other, "U_MEMBER")
    };
    let turn = event(speaker, "1700.2", "Ask me a question");
    let message = read_message(&install, &turn).unwrap();
    record_ask_origin(&state, &install, &message, id).await?;
    join(&pool, app, &message, asker, "mention").await?;
    sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,'second',$2,'done'),($1,'queued',$3,'queued')")
                .bind(app).bind(turn).bind(event(later,"1700.3","Run a later task")).execute(&pool).await?;
    harness
        .scripted
        .store(true, std::sync::atomic::Ordering::SeqCst);
    harness.run_until_cancelled.store(
        matches!(
            case,
            Scenario::AdminStop | Scenario::StarterStop | Scenario::ParticipantStop
        ),
        std::sync::atomic::Ordering::SeqCst,
    );
    assert!(
        continue_ask(
            &state,
            &install,
            &message,
            sender,
            sender_link,
            id,
            "chat:second",
            "second",
            true,
            &HomePick::default()
        )
        .await
        .context("send participant turn")?
    );
    let open_ended = std::sync::atomic::AtomicBool::new(false);
    let question = |session: &str, name: &str| {
        let mut delivery = harness
            .events(session)
            .into_iter()
            .rev()
            .find(|e| e["type"] == "message.received")
            .unwrap()["meta"]["deliveryIds"]
            .clone();
        if case == Scenario::Ambiguous {
            delivery
                .as_array_mut()
                .unwrap()
                .push(json!("eve:browser:eve:op:unmatched"));
        }
        let names = if matches!(
            case,
            Scenario::Set | Scenario::PartSet | Scenario::OwnSet | Scenario::WebSet
        ) {
            vec![name, "shade"]
        } else {
            vec![name]
        };
        let requests: Vec<Value> = names.into_iter().map(|name| json!({"requestId":name,"kind":"question","prompt":"Which color?","allowFreeform":true,"options":if open_ended.load(std::sync::atomic::Ordering::SeqCst) {json!([])} else {json!([{"id":"green","label":"Green"},{"id":"blue","label":"Blue"}])},"action":{"kind":"tool-call","toolName":"ask_question","callId":name,"input":{}}})).collect();
        harness.emit(session,json!({"type":"input.requested","meta":{"id":name,"deliveryIds":delivery},"data":{"requests":requests}}));
    };
    assert!(next_event(&state).await?);
    let queued = || {
        sqlx::query_scalar::<_, String>("SELECT state FROM chat_events WHERE event_id='queued'")
            .fetch_one(&pool)
    };
    assert_eq!(queued().await?, "queued");
    question(&session, "color");
    let history = crate::integrations::conversations::history_as(&state, actor, id).await?;
    assert!(
        history["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["type"] == "input.requested")
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM intelligence_native_inputs")
            .fetch_one(&pool)
            .await?,
        0
    );
    if matches!(case, Scenario::Mismatch | Scenario::Ambiguous) {
        if case == Scenario::Mismatch {
            sqlx::query("UPDATE chat_events SET envelope=jsonb_set(envelope,'{event,user}',to_jsonb('U_MEMBER'::text)) WHERE event_id='second'").execute(&pool).await?;
        }
        assert!(next_answer(&state).await?);
        let status: String = sqlx::query_scalar("SELECT state FROM chat_asks")
            .fetch_one(&pool)
            .await?;
        assert_eq!(status, "failed");
        let posts = format!("{:?}", posted.lock().unwrap());
        assert!(posts.contains("verify who should answer"));
        assert!(!posts.contains("Which color?"));
        return Ok(());
    }
    if matches!(
        case,
        Scenario::AdminStop | Scenario::StarterStop | Scenario::ParticipantStop
    ) {
        let who = if case == Scenario::ParticipantStop {
            &second
        } else {
            &grant
        };
        if case == Scenario::StarterStop {
            // Starting the conversation does not let a member stop a turn someone else sent.
            sqlx::query(
                "DELETE FROM authz_grants WHERE org_id=$1 AND resource_id=$1 AND subject_id=$2",
            )
            .bind(org)
            .bind(actor)
            .execute(&pool)
            .await?;
            assert!(matches!(
                state
                    .authz
                    .across_projects()
                    .check(actor, org, org, "manage_org")
                    .await,
                Err(AppError::Forbidden)
            ));
            assert!(matches!(
                run(&state, who, "chief.cancel", json!({"invocationId":id})).await,
                Err(AppError::NotFound)
            ));
            assert!(!harness.running_turns.lock().unwrap().is_empty());
            return Ok(());
        }
        let cancelled = run(&state, who, "chief.cancel", json!({"invocationId":id}))
            .await
            .context("stop the live turn")?;
        assert_eq!(cancelled["status"], "cancelled");
        assert!(harness.running_turns.lock().unwrap().is_empty());
        assert!(next_answer(&state).await?);
        assert!(
            sqlx::query_scalar::<_, bool>(
                "SELECT next_attempt_at<=now() FROM chat_events WHERE event_id='queued'"
            )
            .fetch_one(&pool)
            .await?
        );
        return Ok(());
    }
    if case == Scenario::Expire {
        assert!(next_answer(&state).await?);
        sqlx::query(
            "UPDATE chat_asks SET started_at=now()-interval '25 hours',next_check_at=now()",
        )
        .execute(&pool)
        .await?;
        assert!(next_answer(&state).await?);
        assert!(
            sqlx::query_scalar::<_, bool>(
                "SELECT next_attempt_at<=now() FROM chat_events WHERE event_id='queued'"
            )
            .fetch_one(&pool)
            .await?
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT state FROM chat_asks")
                .fetch_one(&pool)
                .await?,
            "failed"
        );
        return Ok(());
    }
    if case == Scenario::Queue {
        assert!(
            next_answer(&state)
                .await
                .context("post the starter’s question")?
        );
        sqlx::query("UPDATE chat_events SET next_attempt_at=now() WHERE event_id='queued'")
            .execute(&pool)
            .await?;
        assert!(next_event(&state).await?);
        assert_eq!(
            queued().await?,
            "queued",
            "a waiting question must not consume an earlier mention"
        );
        // Taking part does not let a member stop a turn someone else sent.
        let theirs = read_message(&install, &event(later, "1700.4", "Hello")).unwrap();
        join(&pool, app, &theirs, other, "mention").await?;
        assert!(matches!(
            run(&state, &second, "chief.cancel", json!({"invocationId":id})).await,
            Err(AppError::NotFound)
        ));
        assert_eq!(queued().await?, "queued");
        return Ok(());
    }
    assert!(
        next_answer(&state)
            .await
            .context("recover uncaptured question")?
    );
    let respondent:Uuid=sqlx::query_scalar("SELECT respondent_id FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id='color'").bind(id).fetch_one(&pool).await?;
    assert_eq!(respondent, other);
    assert!(
        posted
            .lock()
            .unwrap()
            .iter()
            .any(|fields| format!("{fields:?}").contains("Which color?"))
    );
    if let Scenario::Ended(ended) = case {
        let asked = ended::Asked {
            state: &state,
            pool: &pool,
            harness: &harness,
            posted: &posted,
            app,
            conversation: id,
            member: actor,
            other,
        };
        return ended::exercise(ended, asked).await;
    }
    if matches!(case, Scenario::Again | Scenario::Once) {
        let asked = ended::Asked {
            state: &state,
            pool: &pool,
            harness: &harness,
            posted: &posted,
            app,
            conversation: id,
            member: actor,
            other,
        };
        if case == Scenario::Once {
            return again::once(asked, &session).await;
        }
        return again::exercise(asked, &session, question).await;
    }
    if case == Scenario::Repeat {
        let fresh = run(
            &state,
            &second,
            "chief.start",
            json!({"idempotencyKey":"repeat","message":"Ask me a question"}),
        )
        .await?;
        let fresh_id = Uuid::parse_str(fresh["invocationId"].as_str().unwrap())?;
        assert_ne!(fresh_id, id);
        let fresh_session: String =
            sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1")
                .bind(fresh_id)
                .fetch_one(&pool)
                .await?;
        question(&fresh_session, "color");
        run(&state,&second,"chief.update",json!({"invocationId":fresh_id,"responses":[{"requestId":"color","text":"green"}],"skipSummary":true})).await?;
        let original_open:bool=sqlx::query_scalar("SELECT state='pending' AND reply_operation_id IS NULL FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id='color'").bind(id).fetch_one(&pool).await?;
        assert!(original_open);
        return Ok(());
    }
    let respond = |request: &str, text: &str| json!({"invocationId":id,"responses":[{"requestId":request,"text":text}],"skipSummary":true});
    let answered = |request: &'static str| {
        sqlx::query_as::<_, (Option<Uuid>, Option<Value>)>("SELECT replied_by,reply_value FROM intelligence_native_inputs WHERE conversation_id=$1 AND input_request_id=$2")
            .bind(id).bind(request).fetch_one(&pool)
    };
    let continues_as_sender = |by: Uuid| {
        let signed = harness.signed.lock().unwrap().last().unwrap().clone();
        assert_eq!(signed["actor_id"], json!(actor));
        assert_eq!(signed["speaker_id"], json!(other), "answered by {by}");
        assert_eq!(signed["external_grant_id"], json!(second.id));
    };
    // What Chief is told about who answered, beside the answers themselves.
    let told = || harness.messages.lock().unwrap().last().unwrap()["context"].clone();
    if case == Scenario::Client {
        // The starter answers over MCP, and Chief finishes the turn.
        sqlx::query("UPDATE chat_events SET state='done' WHERE event_id='queued'")
            .execute(&pool)
            .await?;
        run(
            &state,
            &grant,
            "chief.update",
            json!({"invocationId":id,"responses":[{"requestId":"color","text":"green"}]}),
        )
        .await?;
        continues_as_sender(actor);
        for event in [
            json!({"type":"input.resolved","data":{"resolutions":[{"requestId":"color"}]}}),
            json!({"type":"message.completed","data":{"message":"Green it is"}}),
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        ] {
            harness.emit(&session, event);
        }
        sqlx::query("UPDATE chat_asks SET next_check_at=now()")
            .execute(&pool)
            .await?;
        assert!(next_answer(&state).await?);

        // Somebody else's next message is a message, not a late answer to that question.
        posted.lock().unwrap().clear();
        let sent = harness.messages.lock().unwrap().len();
        let words = "Compare it with last year";
        let later = chrono::Utc::now().timestamp() + 60;
        sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,'next',$2,'queued')")
            .bind(app).bind(event("U_OTHER",&format!("{later}.1"),words)).execute(&pool).await?;
        assert!(next_event(&state).await?);
        let said = format!("{:?}", posted.lock().unwrap());
        assert!(!said.contains("already answered"), "{said}");
        {
            let messages = harness.messages.lock().unwrap();
            assert_eq!(messages.len(), sent + 1, "{said}");
            let next = messages.last().unwrap()["message"].to_string();
            assert!(next.contains(words), "{next}");
        }
        let (status, outcome): (String, Value) = sqlx::query_as("SELECT state,detail->'outcome' FROM chat_prompts WHERE target_id=$1 AND request_id='color'")
            .bind(id).fetch_one(&pool).await?;
        assert_eq!(
            (status.as_str(), &outcome["answer"], &outcome["by"]),
            ("answered", &json!("Green"), &json!("U_MEMBER"))
        );
        return Ok(());
    }
    if case == Scenario::Crowd {
        // The channel outgrows what Slack lists while Chief asks again: that question alone is
        // held back, and once nothing else is open the thread says so.
        crowded.store(true, std::sync::atomic::Ordering::SeqCst);
        crate::chat::slack::invalidate_channel_caches("C_TEST");
        question(&session, "shade");
        let view = run(&state, &grant, "chief.get", json!({"invocationId":id})).await?;
        assert_eq!(view["status"], "input_required");
        let asked: Vec<&String> = view["inputRequests"].as_object().unwrap().keys().collect();
        assert_eq!(asked, ["color"]);
        let refused = run(&state, &grant, "chief.update", respond("color", "green"))
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("too many members"),
            "{refused}"
        );
        harness.emit(
            &session,
            json!({"type":"input.resolved","data":{"resolutions":[{"requestId":"color"}]}}),
        );
        posted.lock().unwrap().clear();
        sqlx::query("UPDATE chat_asks SET link_id=$1,state='working',next_check_at=now()")
            .bind(link)
            .execute(&pool)
            .await?;
        assert!(next_answer(&state).await?);
        let said = format!("{:?}", posted.lock().unwrap());
        assert!(said.contains("verify who should answer"), "{said}");
        return Ok(());
    }
    if case == Scenario::Together {
        // A question posted as plain text counts as shown from when it was posted, not from when
        // Studio first saw it.
        let now = chrono::Utc::now().timestamp();
        sqlx::query("UPDATE chat_prompts SET detail=(detail-'cardTs')||jsonb_build_object('textTs',$1::text)")
            .bind(format!("{}.0", now + 60))
            .execute(&pool)
            .await?;
        for (name, seconds, before) in [("early", 30, true), ("later", 90, false)] {
            sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,$2,$3,'done')")
                .bind(app).bind(name).bind(event("U_THIRD",&format!("{}.1",now+seconds),"blue")).execute(&pool).await?;
            let row = thread_ask(&pool, app, "C_TEST", "1700.1", "U_THIRD", name)
                .await?
                .unwrap();
            assert_eq!(
                row.get::<Option<bool>, _>("before_question"),
                Some(before),
                "{name}"
            );
        }
        // The same answer from two members: one counts, and the other hears whose.
        let (one, two) = tokio::join!(
            run(&state, &second, "chief.update", respond("color", "Green")),
            run(&state, &third, "chief.update", respond("color", "Green")),
        );
        assert!(one.is_ok() != two.is_ok(), "{one:?} {two:?}");
        assert_eq!(harness.messages.lock().unwrap().len(), 3);
        let winner = if one.is_ok() { other } else { third_member };
        assert_eq!(answered("color").await?.0, Some(winner));
        continues_as_sender(winner);
        let (loser, name) = if one.is_ok() {
            (&third, "Other member")
        } else {
            (&second, "U_THIRD")
        };
        let late = run(&state, loser, "chief.update", respond("color", "Green"))
            .await
            .unwrap_err();
        assert_eq!(
            late.to_string(),
            format!("This was already answered by {name}.")
        );
        assert_eq!(harness.messages.lock().unwrap().len(), 3);
        return Ok(());
    }
    if matches!(case, Scenario::PartSet | Scenario::OwnSet) {
        // The starter answered the second of the two outside Slack; it waits for the first.
        run(&state, &grant, "chief.update", respond("shade", "green")).await?;
        assert_eq!(harness.messages.lock().unwrap().len(), 2);
    }
    if matches!(case, Scenario::Set | Scenario::PartSet | Scenario::OwnSet) {
        let prompts: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM chat_prompts WHERE target_id=$1 AND detail->>'setCard'='true'",
        )
        .bind(id)
        .fetch_all(&pool)
        .await?;
        assert_eq!(prompts.len(), 2);
        let submit = async |event: &str,
                            user: &str|
               -> anyhow::Result<Vec<(String, Option<String>)>> {
            let answers: Vec<Value> = prompts
                .iter()
                .map(|p| json!({"prompt":p,"option":"blue"}))
                .collect();
            sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,$2,$3,'queued')")
                .bind(app).bind(event)
                .bind(json!({"kind":crate::chat::prompts::SetClick::KIND,"action":"submit","user":user,"conversation":"C_TEST","messageTs":"1700.5","answers":answers}))
                .execute(&pool).await?;
            assert!(next_action(&state).await?);
            Ok(sqlx::query_as("SELECT state,coalesce(detail->'outcome'->>'by',detail->'pending'->>'by') FROM chat_prompts WHERE id=ANY($1)")
                .bind(&prompts).fetch_all(&pool).await?)
        };
        if case != Scenario::Set {
            // The answered question shows its answer and the other stays, so nobody is credited
            // with another person's answer and the card can be finished.
            let states = |rows: Vec<(String, Option<String>)>| {
                let mut states: Vec<String> = rows.into_iter().map(|(state, _)| state).collect();
                states.sort();
                states
            };
            // The starter's own submit asks for another option than their recorded answer.
            let first = if case == Scenario::OwnSet {
                "U_MEMBER"
            } else {
                "U_THIRD"
            };
            assert_eq!(
                states(submit("part-first", first).await?),
                ["answered", "open"]
            );
            assert_eq!(harness.messages.lock().unwrap().len(), 2);
            posted.lock().unwrap().clear();
            assert_eq!(
                states(submit("part-rest", "U_THIRD").await?),
                ["answered", "answered"]
            );
            let card = format!("{:?}", posted.lock().unwrap());
            assert!(
                card.contains("Green* · <@U_MEMBER>") && card.contains("Blue* · <@U_THIRD>"),
                "{card}"
            );
            assert_eq!(answered("shade").await?.0, Some(actor));
            assert_eq!(answered("color").await?.0, Some(third_member));
            let by: Vec<(String, String, String)> = sqlx::query_as("SELECT request_id,detail->'outcome'->>'by',detail->'outcome'->>'answer' FROM chat_prompts WHERE id=ANY($1) ORDER BY request_id")
                .bind(&prompts).fetch_all(&pool).await?;
            assert_eq!(
                by,
                [
                    ("color".into(), "U_THIRD".into(), "Blue".into()),
                    ("shade".into(), "U_MEMBER".into(), "Green".into())
                ]
            );
            assert_eq!(harness.messages.lock().unwrap().len(), 3);
            continues_as_sender(third_member);
            let told = told().to_string();
            assert!(told.contains("- Member answered"), "{told}");
            assert!(told.contains("- U_THIRD answered"), "{told}");
            return Ok(());
        }
        // One person's refused submit leaves the card for the others.
        assert_eq!(
            submit("set-reader", "U_READER").await?,
            vec![("open".into(), None); 2]
        );
        assert_eq!(harness.messages.lock().unwrap().len(), 2);
        // Their own first answer, already recorded when the rest failed, is sent with the rest.
        run(&state, &third, "chief.update", respond("color", "blue")).await?;
        assert_eq!(harness.messages.lock().unwrap().len(), 2);
        assert_eq!(
            submit("set-third", "U_THIRD").await?,
            vec![("answered".into(), Some("U_THIRD".into())); 2]
        );
        assert_eq!(answered("color").await?.0, Some(third_member));
        assert_eq!(answered("shade").await?.0, Some(third_member));
        continues_as_sender(third_member);
        return Ok(());
    }
    if case == Scenario::OnItsWay {
        // The winning answer was recorded, but sending it to the agent has not succeeded yet.
        // A late reply hears who answered and leaves the card, so the winner's retry can go on.
        sqlx::query("UPDATE intelligence_native_inputs SET reply_operation_id='winner',reply_value='{\"optionId\":\"green\"}',replied_by=$1,replied_at=now() WHERE input_request_id='color'")
            .bind(actor).execute(&pool).await?;
        posted.lock().unwrap().clear();
        sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,'late-reply',$2,'queued')")
            .bind(app).bind(event("U_THIRD","1700.6","blue")).execute(&pool).await?;
        assert!(next_event(&state).await?);
        let said = format!("{:?}", posted.lock().unwrap());
        assert!(said.contains("already answered by Member"), "{said}");
        let open: String = sqlx::query_scalar(
            "SELECT state FROM chat_prompts WHERE target_id=$1 AND request_id='color'",
        )
        .bind(id)
        .fetch_one(&pool)
        .await?;
        assert_eq!(open, "open");
        assert_eq!(harness.messages.lock().unwrap().len(), 2);
        return Ok(());
    }
    if case == Scenario::Button {
        let prompt: Uuid = sqlx::query_scalar(
            "SELECT id FROM chat_prompts WHERE target_id=$1 AND request_id='color'",
        )
        .bind(id)
        .fetch_one(&pool)
        .await?;
        let press = async |event: &str, user: &str, option: &str| -> anyhow::Result<()> {
            sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,$2,$3,'queued')")
                .bind(app).bind(event)
                .bind(json!({"kind":"prompt_action","user":user,"conversation":"C_TEST","messageTs":"1700.5","value":format!("{prompt}:{option}")}))
                .execute(&pool).await?;
            assert!(next_action(&state).await?);
            Ok(())
        };
        // Neither a person without a linked account nor one who may only read can answer, and
        // the question stays open for the others.
        press("press-stranger", "U_STRANGER", "blue").await?;
        press("press-reader", "U_READER", "blue").await?;
        assert_eq!(answered("color").await?, (None, None));
        let state_of = || {
            sqlx::query_as::<_, (String, Value)>(
                "SELECT state,detail FROM chat_prompts WHERE id=$1",
            )
            .bind(prompt)
            .fetch_one(&pool)
        };
        assert_eq!(state_of().await?.0, "open");
        assert_eq!(harness.messages.lock().unwrap().len(), 2);
        press("press-third", "U_THIRD", "green").await?;
        assert_eq!(
            answered("color").await?,
            (Some(third_member), Some(json!({"optionId":"green"})))
        );
        assert_eq!(harness.messages.lock().unwrap().len(), 3);
        continues_as_sender(third_member);
        let (status, detail) = state_of().await?;
        assert_eq!(status, "answered");
        assert_eq!(detail["outcome"]["by"], "U_THIRD");
        assert_eq!(detail["outcome"]["answer"], "Green");
        // A later press, and a reply written while the question was still open, hear who
        // answered. Neither becomes an answer or a turn.
        for late in ["press", "reply"] {
            posted.lock().unwrap().clear();
            if late == "press" {
                press("press-late", "U_OTHER", "blue").await?;
            } else {
                sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,'late-reply',$2,'queued')")
                    .bind(app).bind(event("U_OTHER","1700.6","blue")).execute(&pool).await?;
                assert!(next_event(&state).await?);
            }
            let said = format!("{:?}", posted.lock().unwrap());
            assert!(
                said.contains("already answered by <@U_THIRD>"),
                "{late}: {said}"
            );
        }
        assert_eq!(harness.messages.lock().unwrap().len(), 3);
        assert_eq!(queued().await?, "queued");
        return Ok(());
    }
    use sha2::{Digest, Sha256};
    let mut browser = state.clone();
    Arc::make_mut(&mut browser.config).smoke_token = Some("fixture".into());
    let web = crate::intelligence::presentation::router().with_state(browser);
    let session_cookie = "q".repeat(43);
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')")
                .bind(Uuid::new_v4()).bind(match case { Scenario::Web | Scenario::WebSet => actor, Scenario::Reader => third_member, _ => other }).bind(hex::encode(Sha256::digest(session_cookie.as_bytes()))).execute(&pool).await?;
    let origin = hex::encode(Sha256::digest("http://localhost"));
    use tower::ServiceExt;
    if case == Scenario::Web {
        // The thread's last Slack speaker is no longer the person whose turn asks, as after a
        // turn typed on the web.
        sqlx::query("UPDATE chat_asks SET link_id=$1")
            .bind(link)
            .execute(&pool)
            .await?;
    }
    let web_answer =
        async |request: &str, operation: &str, value: Value| -> anyhow::Result<(u16, String)> {
            let response = web
                .clone()
                .oneshot(
                    axum::http::Request::post(format!("/api/v1/conversations/{id}/inputs"))
                        .header(
                            "Cookie",
                            format!("studio-session-{}={session_cookie}", &origin[..12]),
                        )
                        .header("Origin", "http://localhost")
                        .header("X-Studio-CSRF", "synthetic-csrf")
                        .header("Content-Type", "application/json")
                        .body(axum::body::Body::from(
                            json!({"inputRequestId":request,"operationId":operation,"value":value})
                                .to_string(),
                        ))?,
                )
                .await?;
            let status = response.status().as_u16();
            let body = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
            Ok((status, String::from_utf8_lossy(&body).into_owned()))
        };
    if case == Scenario::Reader {
        let role = async |name: &str| -> anyhow::Result<()> {
            let changed = sqlx::query("UPDATE authz_grants SET role_id=(SELECT id FROM authz_roles WHERE org_id=$1 AND name=$4) WHERE org_id=$1 AND resource_id=$2 AND subject_id=$3")
                .bind(org).bind(project).bind(third_member).bind(name).execute(&pool).await?;
            assert_eq!(changed.rows_affected(), 1);
            Ok(())
        };
        // Access to this project alone, so its role decides.
        sqlx::query(
            "DELETE FROM authz_grants WHERE org_id=$1 AND subject_id=$2 AND resource_id<>$3",
        )
        .bind(org)
        .bind(third_member)
        .bind(project)
        .execute(&pool)
        .await?;
        role("Read only").await?;
    }
    let response = web
        .clone()
        .oneshot(
            axum::http::Request::get(format!(
                "/api/v1/intelligence/presentation?orgId={org}&conversationId={id}"
            ))
            .header(
                "Cookie",
                format!("studio-session-{}={session_cookie}", &origin[..12]),
            )
            .body(axum::body::Body::empty())?,
        )
        .await?;
    assert_eq!(response.status(), 200);
    let view: Value =
        serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 1 << 20).await?)?;
    assert_eq!(view["inputs"][0]["canReply"], true, "{view}");
    assert_eq!(
        view["inputs"][0]["allowFreeform"],
        case != Scenario::Reader,
        "{view}"
    );
    if case == Scenario::WebSet {
        // Both answers leave together, and both show on the Slack card.
        for (request, option, sent) in [("color", "blue", 2), ("shade", "green", 3)] {
            let (status, body) = web_answer(request, request, json!({"optionId":option})).await?;
            assert_eq!(status, 200, "{body}");
            assert_eq!(harness.messages.lock().unwrap().len(), sent);
        }
        let cards: Vec<(String, String, String)> = sqlx::query_as("SELECT request_id,state,detail->'outcome'->>'answer' FROM chat_prompts WHERE target_id=$1 ORDER BY request_id")
            .bind(id).fetch_all(&pool).await?;
        assert_eq!(
            cards,
            [
                ("color".into(), "answered".into(), "Blue".into()),
                ("shade".into(), "answered".into(), "Green".into())
            ]
        );
        return Ok(());
    }
    if case == Scenario::Reader {
        // In their own words, a person who may only read the project is refused on every way in.
        let words = "Delete it and start again";
        let (status, body) = web_answer("color", "reader-words", json!({"text":words})).await?;
        assert_eq!(status, 400, "{body}");
        assert!(body.contains("choose one of the options"), "{body}");
        posted.lock().unwrap().clear();
        sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,'reader-words',$2,'queued')")
            .bind(app).bind(event("U_THIRD","1700.6",words)).execute(&pool).await?;
        assert!(next_event(&state).await?);
        let said = format!("{:?}", posted.lock().unwrap());
        assert!(said.contains("choose one of the options"), "{said}");
        assert_eq!(answered("color").await?, (None, None));
        assert_eq!(harness.messages.lock().unwrap().len(), 2);
        // Without project access, not even an option.
        let kept: (Uuid, Uuid) = sqlx::query_as("DELETE FROM authz_grants WHERE org_id=$1 AND resource_id=$2 AND subject_id=$3 RETURNING id,role_id")
            .bind(org).bind(project).bind(third_member).fetch_one(&pool).await?;
        assert!(
            run(&state, &third, "chief.update", respond("color", "blue"))
                .await
                .is_err()
        );
        let (status, body) = web_answer("color", "reader-gone", json!({"optionId":"blue"})).await?;
        assert_ne!(status, 200, "{body}");
        assert_eq!(answered("color").await?, (None, None));
        assert_eq!(harness.messages.lock().unwrap().len(), 2);
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'user',$4,$5,'allow','explicit')")
            .bind(kept.0).bind(org).bind(project).bind(third_member).bind(kept.1).execute(&pool).await?;
        // An option Chief offered is theirs to pick.
        let card: Uuid = sqlx::query_scalar(
            "SELECT id FROM chat_prompts WHERE target_id=$1 AND request_id='color'",
        )
        .bind(id)
        .fetch_one(&pool)
        .await?;
        sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,'reader-press',$2,'queued')")
            .bind(app)
            .bind(json!({"kind":"prompt_action","user":"U_THIRD","conversation":"C_TEST","messageTs":"1700.5","value":format!("{card}:blue")}))
            .execute(&pool).await?;
        assert!(next_action(&state).await?);
        assert_eq!(
            answered("color").await?,
            (Some(third_member), Some(json!({"optionId":"blue"})))
        );
        continues_as_sender(third_member);
        let told = told().to_string();
        for part in [
            "[HOST CONTEXT]",
            "U_THIRD answered",
            "Which color?",
            "not a new instruction",
            "Other member",
        ] {
            assert!(told.contains(part), "{part}: {told}");
        }
        // With no options to pick, the question is for someone with edit access. A refusal
        // neither answers it nor posts it again, and an editor's next reply still answers it.
        harness.emit(
            &session,
            json!({"type":"input.resolved","data":{"resolutions":[{"requestId":"color"}]}}),
        );
        open_ended.store(true, std::sync::atomic::Ordering::SeqCst);
        question(&session, "wording");
        sqlx::query("UPDATE chat_asks SET next_check_at=now()")
            .execute(&pool)
            .await?;
        assert!(next_answer(&state).await?);
        let waits = || {
            sqlx::query_as::<_, (String, bool)>("SELECT a.state,p.detail ? 'textTs' FROM chat_asks a JOIN chat_prompts p ON p.target_id=a.invocation_id AND p.request_id='wording'")
                .fetch_one(&pool)
        };
        assert_eq!(waits().await?, ("waiting".into(), true));
        let late = chrono::Utc::now().timestamp() + 60;
        for (user, name, refused) in [("U_THIRD", "third", true), ("U_MEMBER", "member", false)] {
            posted.lock().unwrap().clear();
            sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,$2,$3,'queued')")
                .bind(app).bind(name).bind(event(user,&format!("{late}.1"),"Sea green")).execute(&pool).await?;
            assert!(next_event(&state).await?);
            let said = format!("{:?}", posted.lock().unwrap());
            assert_eq!(
                said.contains("Ask someone with edit access"),
                refused,
                "{said}"
            );
            assert_eq!(
                waits().await?.0,
                if refused { "waiting" } else { "working" }
            );
        }
        assert_eq!(
            answered("wording").await?,
            (Some(actor), Some(json!({"text":"Sea green"})))
        );
        return Ok(());
    }
    if case == Scenario::Web {
        let (status, body) = web_answer("color", "web-answer", json!({"optionId":"blue"})).await?;
        assert_eq!(status, 200, "{body}");
        assert_eq!(
            answered("color").await?,
            (Some(actor), Some(json!({"optionId":"blue"})))
        );
        continues_as_sender(actor);
        let (status, outcome): (String, Value) = sqlx::query_as("SELECT state,detail->'outcome' FROM chat_prompts WHERE target_id=$1 AND request_id='color'")
            .bind(id).fetch_one(&pool).await?;
        assert_eq!(
            (status.as_str(), &outcome["answer"], &outcome["by"]),
            ("answered", &json!("Blue"), &json!("U_MEMBER"))
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT state FROM chat_asks")
                .fetch_one(&pool)
                .await?,
            "working"
        );
        return Ok(());
    }
    assert_eq!(harness.messages.lock().unwrap().len(), 2);
    sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,'answer-color',$2,'queued')")
                .bind(app).bind(event("U_MEMBER","1700.6","green")).execute(&pool).await?;
    assert!(
        next_event(&state)
            .await
            .context("another member's new reply answers immediately")?
    );
    assert_eq!(queued().await?, "queued");
    assert_eq!(harness.messages.lock().unwrap().len(), 3);
    assert_eq!(answered("color").await?.0, Some(actor));
    continues_as_sender(actor);
    harness.emit(
        &session,
        json!({"type":"input.resolved","data":{"resolutions":[{"requestId":"color"}]}}),
    );
    question(&session, "shade");
    let again = run(&state, &second, "chief.get", json!({"invocationId":id})).await?;
    assert_eq!(again["status"], "input_required");
    sqlx::query("UPDATE chat_links SET revoked_at=now() WHERE id=$1")
        .bind(second_link)
        .execute(&pool)
        .await?;
    // The turn cannot go on as a person who lost access, whoever answers.
    for grant in [&second, &grant, &third] {
        assert!(
            run(&state, grant, "chief.update", respond("shade", "green"))
                .await
                .is_err()
        );
    }
    assert_eq!(answered("shade").await?, (None, None));
    sqlx::query("UPDATE chat_links SET revoked_at=NULL WHERE id=$1")
        .bind(second_link)
        .execute(&pool)
        .await?;
    let kept: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT id,resource_id,role_id FROM authz_grants WHERE org_id=$1 AND subject_id=$2",
    )
    .bind(org)
    .bind(other)
    .fetch_all(&pool)
    .await?;
    sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_id=$2")
        .bind(org)
        .bind(other)
        .execute(&pool)
        .await?;
    let gone = run(&state, &third, "chief.update", respond("shade", "green"))
        .await
        .unwrap_err();
    assert_eq!(
        gone.to_string(),
        crate::intelligence::presentation::SENDER_GONE
    );
    for (grant, resource, role) in kept {
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'user',$4,$5,'allow','explicit')")
            .bind(grant).bind(org).bind(resource).bind(other).bind(role).execute(&pool).await?;
    }
    assert_eq!(harness.messages.lock().unwrap().len(), 3);
    sqlx::query("UPDATE chat_links SET revoked_at=NULL WHERE id=$1")
        .bind(second_link)
        .execute(&pool)
        .await?;
    run(&state, &second, "chief.update", respond("shade", "green")).await?;
    assert_eq!(told(), Value::Null, "the sender's own answer needs no name");
    harness.emit(
        &session,
        json!({"type":"input.resolved","data":{"resolutions":[{"requestId":"shade"}]}}),
    );
    harness.emit(
        &session,
        json!({"type":"message.completed","data":{"message":"Picked green"}}),
    );
    harness.emit(
        &session,
        json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
    );
    sqlx::query("UPDATE chat_asks SET next_check_at=now()")
        .execute(&pool)
        .await?;
    assert!(next_answer(&state).await?);
    assert!(next_event(&state).await?);
    assert_eq!(queued().await?, "done");
    assert!(!next_event(&state).await?);
    let sent = harness.messages.lock().unwrap();
    assert_eq!(sent.len(), 5, "two turns, two answers and one queued turn");
    assert!(sent[4].to_string().contains("Run a later task"));
    Ok(())
}
