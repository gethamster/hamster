//! The public working reply, posted when Slack refuses the assistant status, reaches the thread
//! before the answer. Real worker steps, Studio authorization, conversation operations and
//! PostgreSQL, with local Slack/Adam fixtures; Slack records each post in the order it commits.
use super::*;
use crate::integrations::conversations::fake_harness::{Environment, Harness};
use anyhow::Context;
use axum::{Json, Router, response::IntoResponse};
use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
};

const WORKING: &str = "I will answer in this thread";

#[derive(Clone, Default)]
struct Slack {
    /// `working`, `answer` or `other` for each chat.postMessage Slack kept, in commit order.
    committed: Arc<Mutex<Vec<String>>>,
    accept_status: Arc<Mutex<bool>>,
    /// While set, the answer lane takes its turn while the working reply is still in flight.
    answer_during_working: Arc<Mutex<bool>>,
    /// Slack keeps the next working reply but answers `ok:false`, so Studio sees a failure.
    keep_working_but_fail_once: Arc<Mutex<bool>>,
    state: Arc<Mutex<Option<AppState>>>,
}

fn kind(fields: &HashMap<String, String>) -> &'static str {
    let words: String = ["text", "markdown_text", "blocks"]
        .iter()
        .filter_map(|key| fields.get(*key).map(String::as_str))
        .collect();
    if words.contains(WORKING) {
        "working"
    } else if words.contains("Echo:") {
        "answer"
    } else {
        "other"
    }
}

async fn serve(slack: Slack) -> anyhow::Result<(String, tokio::task::JoinHandle<()>)> {
    let router = Router::new().fallback(move |uri: axum::http::Uri, body: String| {
        let slack = slack.clone();
        async move {
            let fields: HashMap<String, String> =
                url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
            match uri.path() {
                "/assistant.threads.setStatus" => {
                    if *slack.accept_status.lock().unwrap() {
                        Json(json!({"ok":true}))
                    } else {
                        Json(json!({"ok":false,"error":"invalid_thread_ts"}))
                    }
                }
                "/chat.postMessage" => {
                    let kind = kind(&fields);
                    if kind == "working" && *slack.answer_during_working.lock().unwrap() {
                        let state = slack.state.lock().unwrap().clone().expect("state");
                        answer(&state).await.expect("answer lane");
                    }
                    slack.committed.lock().unwrap().push(kind.to_owned());
                    if kind == "working"
                        && std::mem::take(&mut *slack.keep_working_but_fail_once.lock().unwrap())
                    {
                        return Json(json!({"ok":false,"error":"internal_error"})).into_response();
                    }
                    let thread = fields.get("thread_ts").cloned().unwrap_or_default();
                    Json(json!({"ok":true,"channel":"C_TEST","ts":"1800.1","message":{"ts":"1800.1","thread_ts":thread}}))
                }
                "/conversations.info" => Json(json!({"ok":true,"channel":{"id":"C_TEST","is_private":true,"is_ext_shared":false,"is_member":true,"name":"team"}})),
                "/conversations.members" => Json(json!({"ok":true,"members":["U_MEMBER","U_OTHER"],"response_metadata":{"next_cursor":""}})),
                "/conversations.open" => Json(json!({"ok":true,"channel":{"id":"D_MEMBER"}})),
                "/users.info" => Json(json!({"ok":true,"user":{"id":fields.get("user"),"profile":{"display_name":"Member"}}})),
                _ => Json(json!({"ok":true,"messages":[],"has_more":false})),
            }
            .into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok((url, server))
}

fn mention(event: &str, user: &str, ts: &str, thread: Option<&str>) -> Value {
    let mut message = json!({"type":"app_mention","channel":"C_TEST","user":user,"text":"<@U_BOT> What changed today?","ts":ts});
    if let Some(thread) = thread {
        message["thread_ts"] = json!(thread);
    }
    json!({"type":"event_callback","team_id":"T_TEST","api_app_id":"A_TEST","event_id":event,"event_time":1_800_000_000,"event":message})
}

/// Runs the message lane on one queued Slack event, then the answer lane until it is answered.
async fn ask(state: &AppState, install: Uuid, envelope: Value) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,$2,$3)")
        .bind(install)
        .bind(envelope["event_id"].as_str())
        .bind(&envelope)
        .execute(&state.pool)
        .await?;
    assert!(super::next_event(state).await?);
    answer(state).await
}

/// Runs the answer lane until no ask is working.
async fn answer(state: &AppState) -> anyhow::Result<()> {
    for _ in 0..200 {
        let open: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM chat_asks WHERE state='working')")
                .fetch_one(&state.pool)
                .await?;
        if !open {
            return Ok(());
        }
        sqlx::query("UPDATE chat_asks SET next_check_at=now() WHERE state='working'")
            .execute(&state.pool)
            .await?;
        super::next_answer(state).await?;
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    anyhow::bail!("the ask was not answered")
}

fn take(slack: &Slack) -> Vec<String> {
    std::mem::take(&mut *slack.committed.lock().unwrap())
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_slack_working_reply_reaches_the_thread_before_the_answer() -> anyhow::Result<()> {
    run_fixture(Case::AnswerLaneRacesTheWorkingReply)
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; local Slack/Adam HTTP fixtures and isolated PostgreSQL"]
fn postgres_slack_failed_working_reply_and_shown_status_post_once() -> anyhow::Result<()> {
    run_fixture(Case::FailedWorkingReplyAndShownStatus)
}

#[derive(Clone, Copy)]
enum Case {
    AnswerLaneRacesTheWorkingReply,
    FailedWorkingReplyAndShownStatus,
}

fn run_fixture(case: Case) -> anyhow::Result<()> {
    // The real command futures need more than the test runner's 2 MB debug stack.
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?
                .block_on(exercise(case))
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("Slack working reply fixture panicked"))?
}

async fn exercise(case: Case) -> anyhow::Result<()> {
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
    std::fs::write(&secret_cli, "#!/bin/sh\nprintf xoxb-fixture\n")?;
    std::fs::set_permissions(&secret_cli, std::fs::Permissions::from_mode(0o700))?;
    let slack = Slack::default();
    let (slack_url, slack_server) = serve(slack.clone()).await?;
    // SAFETY: this isolated fixture owns these process-wide settings; the guards restore them.
    unsafe {
        std::env::set_var("STUDIO_SLACK_API_URL", &slack_url);
        std::env::set_var("STUDIO_PROJECT_SECRETS_GCLOUD", &secret_cli);
        std::env::set_var("STUDIO_PROJECT_SECRETS_PROJECT", "local-fixture");
    }
    let harness = Harness::default();
    let (runtime, agent_server) = harness.serve().await?;
    // The agent ends each turn right after its reply.
    let agent = harness.clone();
    let finisher = tokio::spawn(async move {
        loop {
            for events in agent.sessions.lock().unwrap().values_mut() {
                if events
                    .last()
                    .is_some_and(|e| e["type"] == "message.completed")
                {
                    events.push(
                        json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
                    );
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    });
    let result = studio_db::test_util::isolated("slack_working_reply", move |pool| async move {
        let state = crate::chat::thread_list::tests::test_state(pool.clone()).await;
        *slack.state.lock().unwrap() = Some(state.clone());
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
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other member')").bind(other).execute(&pool).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)").bind(org).bind(other).execute(&pool).await?;
        let mut tx = pool.begin().await?;
        state.authz.grant_invited_member_in_tx(&mut tx, org, other).await?;
        tx.commit().await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
            .bind(Uuid::new_v4()).bind(org).bind(project).bind(other).execute(&pool).await?;
        let install = Uuid::new_v4();
        sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id) VALUES($1,$2,'slack','T_TEST','U_BOT',$3,1,$4)").bind(install).bind(org).bind(format!("system-project-{install}-{}", Uuid::new_v4())).bind(project).execute(&pool).await?;
        for (user, actor) in [("U_MEMBER", actor), ("U_OTHER", other)] {
            let grant = agent_access::create_internal(&state, actor, project, "slack", "Slack").await.context("Slack connection")?;
            sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,$3,$4,$5)").bind(Uuid::new_v4()).bind(install).bind(user).bind(actor).bind(grant.id).execute(&pool).await?;
        }

        match case {
            Case::AnswerLaneRacesTheWorkingReply => {
                // Slack refuses the assistant status, and the answer lane runs while the working
                // reply is in flight: a new ask, the same member's follow-up, then another
                // member's turn.
                *slack.answer_during_working.lock().unwrap() = true;
                ask(&state, install, mention("EvNew", "U_MEMBER", "1700.1", None)).await?;
                assert_eq!(take(&slack), ["working", "answer"], "a new ask");
                ask(&state, install, mention("EvFollowUp", "U_MEMBER", "1700.2", Some("1700.1"))).await?;
                assert_eq!(take(&slack), ["working", "answer"], "the same member's follow-up");
                ask(&state, install, mention("EvOther", "U_OTHER", "1700.3", Some("1700.1"))).await?;
                assert_eq!(take(&slack), ["working", "answer"], "another member's turn");
            }
            Case::FailedWorkingReplyAndShownStatus => {
                // Slack keeps the working reply but reports a failure: the retried event posts
                // nothing again and starts no second turn, and the answer still arrives once.
                *slack.keep_working_but_fail_once.lock().unwrap() = true;
                let failing = mention("EvFailing", "U_MEMBER", "1710.1", None);
                sqlx::query("INSERT INTO chat_events(install_id,event_id,envelope) VALUES($1,'EvFailing',$2)").bind(install).bind(&failing).execute(&pool).await?;
                assert!(super::next_event(&state).await?);
                let (event, attempts): (String, i64) = sqlx::query_as("SELECT state,attempts FROM chat_events WHERE install_id=$1 AND event_id='EvFailing'").bind(install).fetch_one(&pool).await?;
                assert_eq!((event.as_str(), attempts), ("queued", 1), "a failed working reply retries the event");
                answer(&state).await?;
                let turns = harness.messages.lock().unwrap().len();
                sqlx::query("UPDATE chat_events SET next_attempt_at=now() WHERE install_id=$1 AND event_id='EvFailing'").bind(install).execute(&pool).await?;
                assert!(super::next_event(&state).await?);
                let event: String = sqlx::query_scalar("SELECT state FROM chat_events WHERE install_id=$1 AND event_id='EvFailing'").bind(install).fetch_one(&pool).await?;
                assert_eq!(event, "done");
                assert_eq!(harness.messages.lock().unwrap().len(), turns, "the retry starts no second turn");
                assert_eq!(take(&slack), ["working", "answer"], "one working reply and one answer");

                // Slack shows the assistant status: no working reply, one answer.
                *slack.accept_status.lock().unwrap() = true;
                ask(&state, install, mention("EvStatus", "U_MEMBER", "1720.1", None)).await?;
                assert_eq!(take(&slack), ["answer"], "the status replaces the working reply");
            }
        }
        Ok(())
    })
    .await;
    finisher.abort();
    agent_server.abort();
    slack_server.abort();
    result
}
