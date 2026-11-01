use super::*;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; run alone"]
async fn postgres_completion_publishes_once_and_preserves_thread_visibility() -> anyhow::Result<()>
{
    let identity = crate::identity_fixture::Fixture::start().await?;
    let scratch = studio_db::test_util::TestSchema::create("delivery_result", 8).await?;
    let pool = scratch.pool();
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: std::env::var("TEST_DATABASE_URL")?,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "delivery-result-test".into(),
            smoke_token: None,
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            harness_service_secret: Some("isolated-result-test-service-secret-long-enough".into()),
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let outcome = exercise(&state, identity.issuer()).await;
    scratch.drop().await?;
    outcome
}

async fn exercise(state: &AppState, issuer: &str) -> anyhow::Result<()> {
    // The fixture supplies a live generation; the separate minion contract
    // exercises bearer and assertion verification before this owning operation.
    // SAFETY: this ignored integration test runs alone with process-wide fixture settings.
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            "isolated-result-test-service-secret-long-enough",
        );
    }
    let actor = Uuid::new_v4();
    let reader = Uuid::new_v4();
    let (project, thread, conversation, grant, binding, principal) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let mut tx = state.pool.begin().await?;
    for user in [actor, reader] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Result test')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(reader)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Result','result')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3),($4,$2,$1,$1,'thread',$3),($5,$2,$1,$2,'conversation',$3)")
        .bind(project).bind(org).bind(actor).bind(thread).bind(conversation).execute(&mut *tx).await?;
    state
        .authz
        .grant_participant_role_in_tx(&mut tx, org, project, actor, reader, "Editor")
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, thread, actor)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Result','Result')").bind(thread).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Result',$5,now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,'result-test')")
        .bind(conversation).bind(org).bind(project).bind(actor).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO agent_principals(id,org_id,project_id,resource_id,kind,issuer,subject,state) VALUES($1,$2,$3,$4,'delivery',$5,'delivery','active')")
        .bind(principal).bind(org).bind(project).bind(thread).bind(issuer).execute(&mut *tx).await?;
    let scope = json!({"revision":Uuid::new_v4(),"scope":{"fileId":Uuid::new_v4()}});
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,agent_principal_id,scope_binding) VALUES($1,$2,$3,$4,$5,$6,'result','fixture',$7,$8)")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).bind(principal).bind(scope).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_minion_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,'sandbox','result-test')")
        .bind(thread).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_minion_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'sandbox','result-test','http://127.0.0.1:1/')")
        .bind(binding).bind(thread).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut context = crate::intelligence::browser_context(state, actor, org, Some(thread)).await?;
    context.conversation_id = Some(conversation);
    context.project_id = Some(project);
    context.external_grant_id = Some(grant);
    let args = json!({"operationId":"complete-result","summary":"137 * 29 = 3973","validation":"Independent arithmetic check.","_minionBinding":binding});
    let first = super::super::native(state, &context, "team.complete", args.clone()).await?;
    assert_eq!(first["state"], "completed");
    assert_eq!(first["results"].as_array().unwrap().len(), 1);
    let receipt = &first["results"][0];
    assert_eq!(receipt["deliveryPrincipal"]["issuer"], issuer);
    let replay = super::super::native(state, &context, "team.complete", args.clone()).await?;
    assert_eq!(first["results"], replay["results"]);
    let mut changed = args.clone();
    changed["summary"] = json!("different");
    assert!(matches!(
        super::super::native(state, &context, "team.complete", changed).await,
        Err(AppError::Conflict(_))
    ));
    let file: Uuid = serde_json::from_value(receipt["fileId"].clone())?;
    assert!(state.authz.check(reader, org, file, "read").await.is_ok());
    sqlx::query("UPDATE resources SET private=true WHERE id=$1")
        .bind(thread)
        .execute(&state.pool)
        .await?;
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(org)
        .execute(&state.pool)
        .await?;
    assert!(state.authz.check(reader, org, file, "read").await.is_err());
    let publications: i64 =
        sqlx::query_scalar("SELECT count(*) FROM knowledge_file_publications WHERE project_id=$1")
            .bind(project)
            .fetch_one(&state.pool)
            .await?;
    assert_eq!(publications, 1);
    sqlx::query("UPDATE team_minion_bindings SET state='revoked' WHERE id=$1")
        .bind(binding)
        .execute(&state.pool)
        .await?;
    assert!(
        super::super::native(state, &context, "team.complete", args)
            .await
            .is_err()
    );
    Ok(())
}
