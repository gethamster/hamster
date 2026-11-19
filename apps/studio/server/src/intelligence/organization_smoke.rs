//! Real owning-operation smoke in a disposable PostgreSQL schema.
use super::*;
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_organization_operations_replay_versions_and_scope() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("organization_smoke", 4).await?;
    let pool = scratch.pool();
    let result = exercise(pool.clone()).await;
    scratch.drop().await?;
    result
}

async fn context(state: &AppState, actor: Uuid, org: Uuid) -> anyhow::Result<ExecutionContext> {
    Ok(super::super::browser_context(state, actor, org, None).await?)
}
async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let state = AppState {
        authz: Arc::new(authz::Authorization::new(pool.clone()).await?),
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
            installation: "organization-smoke".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };
    let owner = Uuid::new_v4();
    let member = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    for user in [owner, member] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Organization smoke')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(member)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let organization_context = context(&state, owner, org).await?;
    assert!(organization_context.project_id.is_none());
    for (operation, expected) in [
        ("knowledge.search", json!({"revision":null,"results":[]})),
        ("knowledge.list", json!({"revision":null,"documents":[]})),
        ("knowledge.read", json!({"revision":null,"files":[]})),
        ("knowledge.accepted", json!({"decisions":[]})),
        (
            "knowledge.context",
            json!({"revision":null,"applicableDecisions":[],"method":[],
            "selection":{"complete":true,"unresolved":[]},
            "openProposals":[],"documents":[],"historical":[],"openQuestions":[],"relatedWork":[]}),
        ),
    ] {
        assert_eq!(
            crate::intelligence::execute(
                &state,
                &organization_context,
                operation,
                json!({"query":"deployment verification","limit":5})
            )
            .await?,
            expected
        );
    }
    for operation in [
        "knowledge.publish",
        "knowledge.draft",
        "knowledge.get",
        "knowledge.neighbors",
    ] {
        assert!(matches!(
            crate::intelligence::execute(&state, &organization_context, operation, json!({})).await,
            Err(AppError::Invalid(_))
        ));
    }
    assert!(matches!(
        crate::intelligence::execute(
            &state,
            &organization_context,
            "knowledge.read",
            json!({"revision":Uuid::new_v4()})
        )
        .await,
        Err(AppError::Invalid(_))
    ));
    for denied_context in [
        ExecutionContext {
            actor_id: Uuid::new_v4(),
            ..organization_context.clone()
        },
        ExecutionContext {
            audience: vec![Uuid::new_v4()],
            ..organization_context.clone()
        },
        ExecutionContext {
            external_grant_id: Some(Uuid::new_v4()),
            ..organization_context.clone()
        },
    ] {
        assert!(matches!(
            crate::intelligence::execute(
                &state,
                &denied_context,
                "knowledge.search",
                json!({"query":"deployment verification"})
            )
            .await,
            Err(AppError::Forbidden)
        ));
    }
    // A changed access policy is a retryable conflict, not a refusal.
    let stale_revision = ExecutionContext {
        policy_revision: organization_context.policy_revision + 1,
        ..organization_context.clone()
    };
    assert!(matches!(
        crate::intelligence::execute(
            &state,
            &stale_revision,
            "knowledge.search",
            json!({"query":"deployment verification"})
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let unit_args = json!({"operationId":Uuid::new_v4(),"name":"Research"});
    let unit = execute(
        &state,
        &context(&state, owner, org).await?,
        "organization.create_unit",
        unit_args.clone(),
    )
    .await?;
    assert_eq!(unit["kind"], "business_unit");
    assert_eq!(unit["version"], 1);
    let unit_id = store::id(&unit, "id")?;
    assert_eq!(
        execute(
            &state,
            &context(&state, owner, org).await?,
            "organization.create_unit",
            unit_args.clone()
        )
        .await?,
        unit
    );
    let mut changed = unit_args;
    changed["name"] = json!("Changed replay payload");
    assert!(
        execute(
            &state,
            &context(&state, owner, org).await?,
            "organization.create_unit",
            changed
        )
        .await
        .is_err()
    );
    let args = json!({"operationId":Uuid::new_v4(),"name":"Explore research","unitId":unit_id});
    let project = execute(
        &state,
        &context(&state, owner, org).await?,
        "organization.create_project",
        args.clone(),
    )
    .await?;
    let project_id = store::id(&project, "id")?;
    assert_eq!(project["parentId"], json!(unit_id));
    assert_eq!(project["executionConfigured"], false);
    let row =
        sqlx::query("SELECT slug,backend_tenant_id,backend_project_id FROM projects WHERE id=$1")
            .bind(project_id)
            .fetch_one(&pool)
            .await?;
    assert!(
        row.get::<String, _>("slug")
            .starts_with("explore-research-")
    );
    assert!(row.get::<Option<String>, _>("backend_tenant_id").is_none());
    assert!(row.get::<Option<String>, _>("backend_project_id").is_none());
    let denied = context(&state, member, org).await?;
    assert!(
        execute(&state, &denied, "organization.create_project", args.clone())
            .await
            .is_err()
    );
    assert!(execute(&state,&denied,"organization.update_unit",json!({"operationId":Uuid::new_v4(),"id":unit_id,"name":"Unauthorized","expectedVersion":1})).await.is_err());
    let mut unsafe_args = args.clone();
    unsafe_args["backendTenantId"] = json!("model-selected");
    assert!(
        execute(
            &state,
            &context(&state, owner, org).await?,
            "organization.create_project",
            unsafe_args
        )
        .await
        .is_err()
    );
    let mut bad_parent = args;
    bad_parent["operationId"] = json!(Uuid::new_v4());
    bad_parent["unitId"] = json!(Uuid::new_v4());
    assert!(
        execute(
            &state,
            &context(&state, owner, org).await?,
            "organization.create_project",
            bad_parent
        )
        .await
        .is_err()
    );
    let renamed = json!({"operationId":Uuid::new_v4(),"id":project_id,"name":"Research delivery","expectedVersion":1});
    let result = execute(
        &state,
        &context(&state, owner, org).await?,
        "organization.update_project",
        renamed.clone(),
    )
    .await?;
    assert_eq!(result["name"], "Research delivery");
    assert_eq!(result["version"], 2);
    assert_eq!(
        execute(
            &state,
            &context(&state, owner, org).await?,
            "organization.update_project",
            renamed.clone()
        )
        .await?,
        result
    );
    let mut concurrent = renamed;
    concurrent["operationId"] = json!(Uuid::new_v4());
    concurrent["name"] = json!("Stale overwrite");
    assert!(matches!(
        execute(
            &state,
            &context(&state, owner, org).await?,
            "organization.update_project",
            concurrent
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let unit_renamed = execute(&state,&context(&state,owner,org).await?,"organization.update_unit",json!({"operationId":Uuid::new_v4(),"id":unit_id,"name":"Research portfolio","expectedVersion":1})).await?;
    assert_eq!(unit_renamed["version"], 2);
    assert_eq!(unit_renamed["name"], "Research portfolio");
    let directory = execute(
        &state,
        &context(&state, owner, org).await?,
        "organization.directory",
        json!({}),
    )
    .await?;
    assert_eq!(directory["people"].as_array().unwrap().len(), 2);
    assert!(
        directory["roles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|role| role["name"] == "Admin" && role["tier"] == 3)
    );
    let ctx = context(&state, owner, org).await?;
    let listed = execute(
        &state,
        &ctx,
        "organization.list",
        json!({"query":"Research"}),
    )
    .await?;
    assert_eq!(listed["items"].as_array().unwrap().len(), 2);
    let scoped = AppState {
        authz: Arc::new(state.authz.within_project(org, project_id, Uuid::new_v4())),
        ..state.clone()
    };
    let scoped_ctx = ExecutionContext {
        project_id: Some(project_id),
        ..ctx.clone()
    };
    assert_eq!(
        execute(&scoped, &scoped_ctx, "organization.list", json!({})).await?["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        execute(
            &scoped,
            &scoped_ctx,
            "organization.create_unit",
            json!({"operationId":Uuid::new_v4(),"name":"Scope escape"})
        )
        .await
        .is_err()
    );
    let automated = AppState {
        authz: Arc::new(state.authz.within_resource(org, project_id)),
        ..state.clone()
    };
    assert!(execute(&automated,&scoped_ctx,"organization.update_project",json!({"operationId":Uuid::new_v4(),"id":project_id,"name":"Outside org grant","expectedVersion":2})).await.is_err());
    let mixed_audience = ExecutionContext {
        audience: vec![owner, member],
        ..ctx.clone()
    };
    assert!(
        execute(&state, &mixed_audience, "organization.list", json!({}))
            .await
            .is_err()
    );
    let foreign = ExecutionContext {
        organization_id: Uuid::new_v4(),
        ..ctx
    };
    assert!(execute(&state,&foreign,"organization.update_project",json!({"operationId":Uuid::new_v4(),"id":project_id,"name":"Cross org","expectedVersion":2})).await.is_err());
    // A member's ordinary org read access cannot make private context publishable.
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
        .bind(Uuid::new_v4()).bind(org).bind(member).execute(&mut *tx).await?;
    let private = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id,private) VALUES($1,$2,$2,'thread',$3,true)")
        .bind(private).bind(org).bind(owner).execute(&mut *tx).await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, private, owner)
        .await?;
    let conversation = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id,private) VALUES($1,$2,$2,'conversation',$3,true)")
        .bind(conversation).bind(org).bind(owner).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,'system-agent')")
        .bind(conversation).bind(org).bind(owner).bind(format!("org-smoke:{conversation}")).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO intelligence_context_sources(org_id,conversation_id,source_id,source_version,actor_id,policy_revision) SELECT $1,$2,$3,1,$4,auth_revision FROM organizations WHERE id=$1")
        .bind(org).bind(conversation).bind(private).bind(owner).execute(&mut *tx).await?;
    tx.commit().await?;
    let private_ctx = ExecutionContext {
        conversation_id: Some(conversation),
        ..context(&state, owner, org).await?
    };
    assert!(matches!(
        execute(
            &state,
            &private_ctx,
            "organization.create_project",
            json!({"operationId":Uuid::new_v4(),"name":"Copied private conclusion"})
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    assert!(
        execute(
            &state,
            &context(&state, member, org).await?,
            "organization.directory",
            json!({})
        )
        .await
        .is_err()
    );
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE resources SET private=true WHERE id=$1")
        .bind(project_id)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, project_id, owner)
        .await?;
    tx.commit().await?;
    let shared = ExecutionContext {
        audience: vec![owner, member],
        ..context(&state, owner, org).await?
    };
    let replay_creation =
        json!({"operationId":project["operationId"],"name":"Explore research","unitId":unit_id});
    assert!(
        execute(
            &state,
            &shared,
            "organization.create_project",
            replay_creation
        )
        .await
        .is_err()
    );
    let shared_list = execute(&state, &shared, "organization.list", json!({})).await?;
    assert_eq!(shared_list["items"].as_array().unwrap().len(), 1);
    assert_eq!(shared_list["items"][0]["id"], json!(unit_id));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM projects WHERE org_id=$1")
        .bind(org)
        .fetch_one(&pool)
        .await?;
    assert_eq!(count, 1);
    Ok(())
}
