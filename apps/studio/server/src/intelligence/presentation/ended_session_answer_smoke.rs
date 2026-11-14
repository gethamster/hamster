//! An answer to an agent's question whose session has ended continues the conversation in a
//! new session, as a message does, carrying each question it answers. Real PostgreSQL and
//! owning commands; the harness is a mock session server that refuses the ended session.
use super::*;
use crate::integrations::conversations::{
    fake_harness::{Environment, Harness},
    transcripts,
};
use std::sync::Arc;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_an_answer_to_an_ended_session_continues_in_a_new_one() -> anyhow::Result<()> {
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
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Launch','When do we launch?')")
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

    // The agent asks two questions in one batch.
    let delivery = harness.events("session-1")[0]["meta"]["deliveryIds"].clone();
    let question = |id: &str, prompt: &str, options: Value| json!({"requestId":id,"kind":"question","prompt":prompt,"allowFreeform":options.is_null(),"options":options,"action":{"kind":"tool-call","toolName":"ask_question","callId":id,"input":{}}});
    harness.emit(
        "session-1",
        json!({"type":"input.requested","meta":{"id":"launch-questions","deliveryIds":delivery},"data":{"requests":[
            question("color", "Which color?", json!([{"id":"blue","label":"Blue"}])),
            question("date", "When should we launch?", Value::Null),
        ]}}),
    );
    let mut context = browser_context(&state, actor, org, Some(thread)).await?;
    context.conversation_id = Some(id);
    let readable = conversations::load(&state, actor, id, "read").await?;
    capture_native_inputs(&state, &context, &readable).await?;
    // One answer is already held for the batch's send.
    sqlx::query("UPDATE intelligence_native_inputs SET reply_operation_id='held-date',reply_value='{\"text\":\"Friday\"}',replied_by=$2,replied_at=now() WHERE conversation_id=$1 AND input_request_id='date'")
        .bind(id)
        .bind(actor)
        .execute(&pool)
        .await?;

    // The agent restarts as another build: the session refuses every message.
    harness.end_sessions();
    let answered = reply_as(
        &state,
        actor,
        id,
        Reply {
            input_request_id: "color".into(),
            operation_id: "answer-color".into(),
            value: json!({"optionId":"blue"}),
        },
    )
    .await?;
    assert_eq!(answered["state"], "submitted", "{answered}");
    assert_eq!(
        answered["receipt"]["agentSessionId"], "session-2",
        "{answered}"
    );

    // A new session, seeded with the transcript, receives both answers with their questions.
    assert_eq!(harness.created.lock().unwrap().len(), 2);
    let received = harness.events("session-2")[0]["data"]["message"].clone();
    assert_eq!(
        received,
        "Answer to \"Which color?\": Blue\nAnswer to \"When should we launch?\": Friday"
    );
    let sent = harness.messages.lock().unwrap().last().cloned().unwrap();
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
    let inputs: Vec<String> = sqlx::query_scalar(
        "SELECT state FROM intelligence_native_inputs WHERE conversation_id=$1 ORDER BY input_request_id",
    )
    .bind(id)
    .fetch_all(&pool)
    .await?;
    assert_eq!(inputs, ["submitted", "submitted"]);
    server.abort();
    Ok(())
}
