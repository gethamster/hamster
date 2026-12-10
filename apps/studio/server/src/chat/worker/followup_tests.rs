//! Real Studio authorization, conversation operations and PostgreSQL, with local Slack/Adam fixtures.
use super::*;
use crate::integrations::conversations::fake_harness::{Environment, Harness};
use anyhow::Context;
use axum::{Json, Router};
use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt,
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
    // The real command futures need more than the test runner's 2 MB debug stack.
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(exercise(reject_blocks))
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Slack follow-up fixture panicked"))?
}

async fn exercise(reject_blocks: bool) -> anyhow::Result<()> {
    let _lock = crate::chat::slack::api::SLACK_API_URL_LOCK.lock().await;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _runtime_env = Environment::capture();
    let _slack_env = Environment::keys(&[
        "STUDIO_SLACK_API_URL",
        "STUDIO_PROJECT_SECRETS_GCLOUD",
        "STUDIO_PROJECT_SECRETS_PROJECT",
    ]);
    let temporary = tempfile::tempdir()?;
    let secret_cli = temporary.path().join("secret-fixture");
    std::fs::write(&secret_cli, "#!/bin/sh\nprintf xoxb-local-fixture\n")?;
    std::fs::set_permissions(&secret_cli, std::fs::Permissions::from_mode(0o700))?;
    let posted = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured = posted.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let slack = format!("http://{}", listener.local_addr()?);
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
    let slack_server = tokio::spawn(async move { axum::serve(listener, router).await });
    // SAFETY: this isolated smoke owns these process-wide fixture settings and restores them.
    unsafe {
        std::env::set_var("STUDIO_SLACK_API_URL", &slack);
        std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &secret_cli);
        std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "local-fixture");
    }
    let harness = Harness::default();
    let (runtime, agent_server) = harness.serve().await?;
    let result = studio_db::test_util::isolated("slack_followup", move |pool| async move {
        let state = crate::chat::thread_list::tests::test_state(pool.clone()).await;
        let actor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Member')").bind(actor).execute(&pool).await?;
        let org = state.authz.bootstrap_org(actor).await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&pool).await?;
        sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation) VALUES($1,$2,'active',1)").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'test','test',$3)").bind(Uuid::new_v4()).bind(project).bind(format!("{runtime}/sandboxes/test/")).execute(&pool).await?;
        // SAFETY: same isolated process and restoration guard as above.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", &runtime);
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        }
        let mut tx = pool.begin().await?;
        state.authz.grant_owner_in_tx(&mut tx, org, project, actor).await.context("project owner grant")?;
        tx.commit().await?;
        let grant = agent_access::create_internal(&state, actor, project, "slack", "Slack").await.context("member Slack connection")?;
        let install_id = Uuid::new_v4();
        let link = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version) VALUES($1,$2,'slack','T_TEST','U_BOT',$3,1)").bind(install_id).bind(org).bind(format!("system-project-{install_id}-{}", Uuid::new_v4())).execute(&pool).await?;
        sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'U_MEMBER',$3,$4)").bind(link).bind(install_id).bind(actor).bind(grant.id).execute(&pool).await?;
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
        super::continue_ask(&state,&install,&message,&grant,link,invocation,"followup","second",false).await.context("follow-up ask")?;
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
        super::continue_ask(&state,&install,&message,&grant,link,invocation,"question","third",false).await.context("question follow-up")?;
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
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other member')").bind(other).execute(&pool).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)").bind(org).bind(other).execute(&pool).await?;
        let mut tx = pool.begin().await?;
        state.authz.grant_invited_member_in_tx(&mut tx,org,other).await?;
        tx.commit().await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
            .bind(Uuid::new_v4()).bind(org).bind(project).bind(other).execute(&pool).await?;
        let other_grant = agent_access::create_internal(&state,other,project,"slack","Other Slack").await?;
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
    }).await;
    agent_server.abort();
    slack_server.abort();
    result
}
