//! A teammate's answer to a question routed from a private Chief ask whose session has ended
//! keeps its refusal: the teammate cannot send into the asker's private session, so nothing is
//! sent and no new session is started for them.
use super::*;
use crate::integrations::conversations::{
    fake_harness::{Environment, Harness},
    transcripts,
};
use std::sync::Arc;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grants and Pg, mocked harness; no model calls"]
async fn postgres_a_teammate_answer_to_an_ended_private_ask_keeps_its_refusal() -> anyhow::Result<()>
{
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::test_util::isolated("ended_private_ask", exercise).await
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _environment = Environment::capture();
    let state = AppState {
        pool: pool.clone(),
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
            installation: "ended-private-ask".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let (alice, charlie) = (Uuid::new_v4(), Uuid::new_v4());
    let (project, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    let harness = Harness::default();
    let (runtime, server) = harness.serve().await?;
    let mut tx = pool.begin().await?;
    for (actor, name) in [(alice, "Alice"), (charlie, "Charlie")] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(actor)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, alice).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(charlie)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Fixture','fixture')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(alice).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$2,'conversation',true,$4)")
        .bind(conversation).bind(org).bind(project).bind(alice).execute(&mut *tx).await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, conversation, alice)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, project, charlie)
        .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,harness_session_id,application_id,execution_tenant,execution_project,runtime_url,application_revision) VALUES($1,$2,$3,$4,'mcp-invocation-fixture','chief-1','system-agent','tenant','profile',$5,'rev')")
        .bind(conversation).bind(org).bind(project).bind(alice).bind(&runtime).execute(&mut *tx).await?;
    let charlie_connection = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'fixture','Grok','fixture-hash',now()+interval '1 hour')")
        .bind(charlie_connection).bind(charlie).bind(org).bind(project).execute(&mut *tx).await?;
    tx.commit().await?;
    // SAFETY: database smokes run one at a time; Environment restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    harness.sessions.lock().unwrap().insert(
        "chief-1".into(),
        vec![
            json!({"type":"message.received","meta":{"id":"plan-received"},"data":{"message":"Plan saved carts.","turnId":0}}),
            json!({"type":"message.completed","meta":{"id":"plan-completed"},"data":{"message":"I will ask the team.","turnId":0}}),
        ],
    );
    transcripts::bind(&pool, conversation, "chief-1", None).await?;

    // Alice's session routes one question to Charlie's connection.
    let context = super::super::native_context(
        &state,
        &super::super::Claims {
            organization_id: org,
            conversation_id: conversation,
            actor_id: alice,
            turn_id: None,
            session_id: "chief-1".into(),
            external_grant_id: None,
            root_session_id: None,
            parent_session_id: None,
            parent_call_id: None,
            specialist: None,
        },
        false,
        None,
    )
    .await?;
    let prepared = execute(
        &state,
        &context,
        "outreach.prepare",
        json!({"operationId":Uuid::new_v4().to_string(),"respondentId":charlie}),
    )
    .await?;
    let route = c::id(&prepared, "routeId")?;
    harness.emit(
        "chief-1",
        json!({"type":"input.requested","meta":{"id":"ask-charlie"},"data":{"requests":[
            {"requestId":"q-layer","kind":"question","prompt":"Which messaging layer should carts use?","allowFreeform":true,"action":{"kind":"tool-call","callId":"q-layer","toolName":"ask_question","input":{"teammateRouteId":route}}},
        ]}}),
    );
    presentation::routed_requests(&state, charlie, project, conversation).await?;

    // The session ends; Charlie answers over his own connection and gets today's refusal.
    harness.end_sessions();
    let grant = crate::agent_access::home_grant(&state, charlie_connection).await?;
    let answered = crate::integrations::external_agents::execute(
        &state,
        &grant,
        "chief.update",
        &json!({"invocationId":conversation,"responses":[{"requestId":"q-layer","text":"Use the event bus."}]}),
    )
    .await;
    assert!(
        matches!(answered, Err(AppError::AgentSessionEnded)),
        "{answered:?}"
    );
    assert!(
        harness.created.lock().unwrap().is_empty(),
        "no session is started for a teammate"
    );
    let session: Option<String> =
        sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(session.as_deref(), Some("chief-1"));
    server.abort();
    Ok(())
}
