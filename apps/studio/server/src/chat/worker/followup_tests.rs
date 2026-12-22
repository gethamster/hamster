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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scenario {
    Repeat,
    Answer,
    AdminStop,
    StarterStop,
    ParticipantStop,
    Queue,
    Mismatch,
    Expire,
    Ambiguous,
}

fn shared_question(case: Scenario) -> anyhow::Result<()> {
    slack_fixture::on_large_stack(move || async move {
        let posted = Arc::new(Mutex::new(Vec::new()));
        let captured = posted.clone();
        let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
            let captured = captured.clone();
            async move {
                let fields: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
                Json(match uri.path() {
                    "/chat.postMessage" => {
                        captured.lock().unwrap().push(fields);
                        json!({"ok":true,"ts":"1700.5","channel":"C_TEST"})
                    }
                    "/conversations.info" => json!({"ok":true,"channel":{"id":"C_TEST","is_private":true,"is_ext_shared":false}}),
                    "/conversations.members" => json!({"ok":true,"members":["U_MEMBER","U_OTHER"],"response_metadata":{"next_cursor":""}}),
                    "/users.info" => json!({"ok":true,"user":{"id":fields.get("user"),"team_id":"T_TEST","profile":{"display_name":"Member"}}}),
                    _ => json!({"ok":true,"messages":[]}),
                })
            }
        });
        slack_fixture::with_linked_member("shared_question", router, move |member| {
            exercise_question(case, member, posted)
        })
        .await
    })
}

async fn exercise_question(
    case: Scenario,
    member: slack_fixture::Member,
    posted: Arc<Mutex<Vec<HashMap<String, String>>>>,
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
    sqlx::query("UPDATE chat_installs SET project_id=$2 WHERE id=$1")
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
        harness.emit(session,json!({"type":"input.requested","meta":{"id":name,"deliveryIds":delivery},"data":{"requests":[{"requestId":name,"kind":"question","prompt":"Which color?","allowFreeform":true,"action":{"kind":"tool-call","toolName":"ask_question","callId":name,"input":{}}}]}}));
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
            sqlx::query("UPDATE authz_grants g SET role_id=r.id FROM authz_roles r WHERE r.org_id=g.org_id AND r.name='Contributor' AND g.org_id=$1 AND g.subject_id=$2")
                .bind(org).bind(actor).execute(&pool).await?;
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
    use sha2::{Digest, Sha256};
    let mut browser = state.clone();
    Arc::make_mut(&mut browser.config).smoke_token = Some("fixture".into());
    let web = crate::intelligence::presentation::router().with_state(browser);
    let session_cookie = "q".repeat(43);
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')")
                .bind(Uuid::new_v4()).bind(other).bind(hex::encode(Sha256::digest(session_cookie.as_bytes()))).execute(&pool).await?;
    let origin = hex::encode(Sha256::digest("http://localhost"));
    use tower::ServiceExt;
    let response = web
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
    let answer = |request: &str| json!({"invocationId":id,"responses":[{"requestId":request,"text":"green"}],"skipSummary":true});
    assert!(
        run(&state, &grant, "chief.update", answer("color"))
            .await
            .is_err()
    );
    assert_eq!(harness.messages.lock().unwrap().len(), 2);
    sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope,state) VALUES($1,'answer-color',$2,'queued')")
                .bind(app).bind(event(speaker,"1700.6","green")).execute(&pool).await?;
    assert!(
        next_event(&state)
            .await
            .context("a new reply from the participant answers immediately")?
    );
    assert_eq!(queued().await?, "queued");
    assert_eq!(harness.messages.lock().unwrap().len(), 3);
    let signed = harness.signed.lock().unwrap().last().unwrap().clone();
    assert_eq!(signed["actor_id"], json!(actor));
    assert_eq!(signed["speaker_id"], json!(other));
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
    assert!(
        run(&state, &second, "chief.update", answer("shade"))
            .await
            .is_err()
    );
    assert_eq!(harness.messages.lock().unwrap().len(), 3);
    sqlx::query("UPDATE chat_links SET revoked_at=NULL WHERE id=$1")
        .bind(second_link)
        .execute(&pool)
        .await?;
    run(&state, &second, "chief.update", answer("shade")).await?;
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
