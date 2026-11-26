//! A person's answer to a question whose agent session has ended is refused with the truth:
//! it was not sent, and a message continues the conversation, which the same test proves by
//! sending the answer as a message. Real PostgreSQL and owning commands; the harness is a
//! mock session server that refuses the ended session.
use super::*;
use crate::integrations::conversations::{
    fake_harness::{Environment, Harness},
    transcripts,
};
use std::sync::Arc;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_an_answer_to_an_ended_session_says_to_send_it_as_a_message() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("ended_session_answer", exercise).await
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let state = AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: String::new(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "ended-session-answer".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };
    let (actor, thread) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person A')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,NULL,'thread',$3)")
        .bind(thread)
        .bind(org)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, thread, actor)
        .await?;
    sqlx::query(
        "INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Launch','When do we launch?')",
    )
    .bind(thread)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let harness = Harness::default();
    let (runtime, server) = harness.serve().await?;
    // SAFETY: database smokes run one at a time; Environment restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    let id = conversations::ensure(
        &state,
        actor,
        org,
        Some(thread),
        None,
        &Uuid::new_v4().to_string(),
    )
    .await?;
    conversations::send(&state, actor, id, "ask-launch", "Plan the launch.").await?;
    let delivery = harness.events("session-1")[0]["meta"]["deliveryIds"].clone();
    harness.emit(
        "session-1",
        json!({"type":"input.requested","meta":{"id":"launch-question","deliveryIds":delivery},"data":{"requests":[
            {"requestId":"date","kind":"question","prompt":"When should we launch?","allowFreeform":true,"action":{"kind":"tool-call","toolName":"ask_question","callId":"date","input":{}}},
        ]}}),
    );

    // The agent restarts as another build: the session refuses every message.
    harness.end_sessions();
    let refused = reply_as(
        &state,
        actor,
        id,
        Reply {
            input_request_id: "date".into(),
            operation_id: "answer-date".into(),
            value: json!({"text":"Friday"}),
        },
    )
    .await
    .expect_err("an ended session cannot take the answer");
    let (status, body) = refused.answer();
    assert_eq!(
        (status.as_u16(), &body["code"], &body["error"]),
        (
            410,
            &json!("agent_session_ended"),
            &json!(
                "This question ended, so your answer was not sent. Send it as a message to carry on."
            )
        ),
        "{body}"
    );
    assert_eq!(harness.created.lock().unwrap().len(), 1, "nothing was sent");

    // What the sentence says is true: the answer, sent as a message, continues the
    // conversation in a new session seeded with its transcript.
    conversations::send(&state, actor, id, "send-date", "Friday").await?;
    assert_eq!(harness.created.lock().unwrap().len(), 2);
    let sent = harness.messages.lock().unwrap().last().cloned().unwrap();
    assert_eq!(sent["message"], "Friday");
    let sent = sent.to_string();
    assert!(
        sent.contains("This conversation continues after its earlier agent session ended")
            && sent.contains("User: Plan the launch."),
        "{sent}"
    );
    let ended: Option<String> = sqlx::query_scalar(
        "SELECT ended_reason FROM conversation_sessions WHERE conversation_id=$1 AND harness_session_id='session-1'",
    )
    .bind(id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(ended.as_deref(), Some(transcripts::SESSION_ENDED));
    server.abort();
    Ok(())
}
