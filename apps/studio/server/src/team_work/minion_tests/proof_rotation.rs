//! Real PostgreSQL lifecycle CAS and replay checks, in an isolated migrated schema.
use super::*;

#[test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
fn postgres_proof_rotation_cas_replay_and_principals() -> anyhow::Result<()> {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| tokio::runtime::Runtime::new()?.block_on(exercise_rotation()))?
        .join()
        .expect("rotation contract thread")
}

async fn exercise_rotation() -> anyhow::Result<()> {
    let _environment = crate::integrations::conversations::fake_harness::Environment::capture();
    let root = SECRET.to_owned();
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", &root);
    }
    let scratch = studio_db::test_util::TestSchema::create("proof_rotation", 8).await?;
    let pool = scratch.pool();
    let url = std::env::var("TEST_DATABASE_URL")?;
    let runtime = "http://127.0.0.1:18810";
    let result = async {
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();


    let state = workspace_test_state(&pool, url).await?;
    let actor = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Minion contract')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    // Activation stamps the conversation with the organization's execution grant.
    // SAFETY: this ignored contract test runs alone in its own process invocation.
    unsafe {
        std::env::set_var(
            "STUDIO_ORGANIZATION_EXECUTION_JSON",
            json!({org.to_string(): {"tenantId":"contract","projectId":"contract",
                "runtimeUrl":runtime,"applicationId":"system-agent",
                "revision":"contract-revision"}})
            .to_string(),
        );
    }
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Minion','minion')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    let (thread, conversation, unplaced, unplaced_conversation) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    for (thread, conversation) in [(thread, conversation), (unplaced, unplaced_conversation)] {
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
            .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Minion','Contract')")
            .bind(thread)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,$5,$6,'minion-session','system-agent')")
            .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
            .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(&mut *tx).await?;
    }
    let principal_id = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_principals(id,org_id,project_id,resource_id,kind,issuer,subject,state) VALUES($1,$2,$3,$4,'delivery',$5,'delivery','active')")
        .bind(principal_id).bind(org).bind(project).bind(thread).bind(identity.issuer()).execute(&mut *tx).await?;
    sqlx::query("UPDATE team_work SET agent_principal_id=$2 WHERE thread_id=$1")
        .bind(thread)
        .bind(principal_id)
        .execute(&mut *tx)
        .await?;
    place_in_tx(&mut tx, thread).await?;
    place_in_tx(&mut tx, thread).await?; // Placement is idempotent.
    tx.commit().await?;


    let old = lifecycle_action(&state, &json!({"action":"activate","threadId":thread,"generation":1,
        "sandboxId":"same-disk","sandboxName":"tm-proof","routeUrl":"http://127.0.0.1:18810/sandboxes/tm-proof/"})).await?;
    lifecycle_action(&state, &json!({"action":"ready","threadId":thread,"generation":1})).await?;
    sqlx::query("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,turn,state,generation,member_id) VALUES($1,'proof-rotation','claude',1,'running',1,$2)")
        .bind(thread).bind(actor).execute(&pool).await?;
    let mut request = json!({"action":"rotate_proof","threadId":thread,"generation":2,"expectedGeneration":1,
        "expectedBindingId":old["bindingId"],"requestId":Uuid::new_v4(),"sandboxId":"same-disk","sandboxName":"tm-proof",
        "routeUrl":"http://127.0.0.1:18810/sandboxes/tm-proof/"});
    let mut wrong = request.clone(); wrong["sandboxId"] = json!("different-disk");
    assert!(lifecycle_action(&state, &wrong).await.is_err());
    let (first, competing) = tokio::join!(lifecycle_action(&state, &request), async {
        let mut other = request.clone(); other["requestId"] = json!(Uuid::new_v4());
        lifecycle_action(&state, &other).await
    });
    // Whichever transaction won, one exact old binding authorizes only one successor.
    let first = match (first, competing) {
        (Ok(first), Err(_)) => first,
        (Err(_), Ok(first)) => { request["requestId"] = first["bindingId"].clone(); first },
        other => panic!("exactly one rotation must win: {other:?}"),
    };
    let mut status = request.clone(); status["action"] = json!("proof_rotation_status");
    assert_eq!(lifecycle_action(&state,&status).await?["state"], "current");
    status["requestId"] = json!(Uuid::new_v4());
    assert_eq!(lifecycle_action(&state,&status).await?["state"], "superseded");
    assert_eq!(first["bindingId"], request["requestId"]);
    assert_eq!(first["agentPrincipal"], old["agentPrincipal"]);
    assert_eq!(first["systemPrincipal"], old["systemPrincipal"]);
    let replay = lifecycle_action(&state, &request).await?;
    assert_eq!(replay["bindingId"], first["bindingId"]);
    assert_eq!(replay["key"], first["key"]);
    lifecycle_action(&state, &json!({"action":"ready","threadId":thread,"generation":2})).await?;
    assert_eq!(lifecycle_action(&state, &request).await?["bindingId"], first["bindingId"]);
    assert!(lifecycle_action(&state, &json!({"action":"ready","threadId":thread,"generation":1})).await.is_err());
    let bindings: i64 = sqlx::query_scalar("SELECT count(*) FROM team_delivery_bindings WHERE thread_id=$1 AND state='active'").bind(thread).fetch_one(&pool).await?;
    assert_eq!(bindings, 1);
    let old_state: String = sqlx::query_scalar("SELECT state FROM team_delivery_bindings WHERE id=$1").bind(serde_json::from_value::<Uuid>(old["bindingId"].clone())?).fetch_one(&pool).await?;
    assert_eq!(old_state, "revoked");
    let coding: String = sqlx::query_scalar("SELECT state FROM team_coding_attempts WHERE thread_id=$1 AND attempt_id='proof-rotation'").bind(thread).fetch_one(&pool).await?;
    assert_eq!(coding, "interrupted");
    let losses: i64 = sqlx::query_scalar("SELECT count(*) FROM team_delivery_recoveries WHERE thread_id=$1").bind(thread).fetch_one(&pool).await?;
    assert_eq!(losses, 0, "planned proof rotation is not a fabricated provider loss");
    assert!(binding_principal(&state, serde_json::from_value(old["bindingId"].clone())?).await.is_err());
    let saved: (String,i64) = sqlx::query_as("SELECT sandbox_id,generation FROM team_delivery_environments WHERE thread_id=$1").bind(thread).fetch_one(&pool).await?;
    assert_eq!(saved, ("same-disk".into(),2));

    lifecycle_action(&state, &json!({"action":"workspace_ensure","projectId":project})).await?;
    let old = lifecycle_action(&state, &json!({"action":"workspace_activate","projectId":project,"generation":1,
        "sandboxId":"workspace-disk","sandboxName":"tw-proof","routeUrl":"http://127.0.0.1:18810/sandboxes/tw-proof/"})).await?;
    lifecycle_action(&state, &json!({"action":"workspace_ready","projectId":project,"generation":1})).await?;
    let request = json!({"action":"workspace_rotate_proof","projectId":project,"generation":2,"expectedGeneration":1,
        "expectedBindingId":old["bindingId"],"requestId":Uuid::new_v4(),"sandboxId":"workspace-disk","sandboxName":"tw-proof",
        "routeUrl":"http://127.0.0.1:18810/sandboxes/tw-proof/"});
    let mut reused = request.clone();
    reused["requestId"] = first["bindingId"].clone();
    assert!(lifecycle_action(&state,&reused).await.is_err(), "request IDs cannot collide across binding kinds");
    let first = lifecycle_action(&state,&request).await?;
    let replay = lifecycle_action(&state,&request).await?;
    assert_eq!(first, replay);
    assert_eq!(first["agentPrincipal"],old["agentPrincipal"]);
    lifecycle_action(&state,&json!({"action":"workspace_ready","projectId":project,"generation":2})).await?;
    // Lost readiness replies are idempotent too.
    lifecycle_action(&state,&json!({"action":"workspace_ready","projectId":project,"generation":2})).await?;
    assert!(lifecycle_action(&state,&json!({"action":"workspace_ready","projectId":project,"generation":1})).await.is_err());
    assert_eq!(std::env::var("STUDIO_HARNESS_SERVICE_SECRET")?,root);
    use tower::ServiceExt;
    let response = router().with_state(state.clone()).oneshot(axum::http::Request::builder()
        .method("POST").uri("/internal/team/minions/lifecycle").header("content-type","application/json")
        .body(axum::body::Body::from(request.to_string()))?).await?;
    assert_eq!(response.status(),axum::http::StatusCode::UNAUTHORIZED);
    Ok::<(),anyhow::Error>(())
    }.await;
    scratch.drop().await?;
    result
}
