//! Real PostgreSQL + HTTP adapter regression. Uses and drops a private schema.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request as HttpRequest, StatusCode},
};
use sqlx::PgPool;
use std::sync::Arc;
use tower::ServiceExt;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL on an isolated PostgreSQL database"]
async fn postgres_external_agent_workspace_smoke() -> anyhow::Result<()> {
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    let url = std::env::var("TEST_DATABASE_URL")?;
    let scratch = studio_db::test_util::TestSchema::create("agent_adapter", 8).await?;
    let pool = scratch.pool();
    let result = exercise(pool.clone(), url).await;
    scratch.drop().await?;
    result
}

async fn call(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = router()
        .with_state(state.clone())
        .oneshot(
            HttpRequest::builder()
                .method("POST")
                .uri("/internal/agent-access/operations")
                .header(
                    "authorization",
                    format!("Bearer {}", crate::identity_fixture::runtime_bearer()),
                )
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"grant_id":grant.id,"operation":operation,"arguments":args}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}
async fn ok(
    state: &AppState,
    grant: &Grant,
    operation: &str,
    args: Value,
) -> anyhow::Result<Value> {
    let (status, result) = call(state, grant, operation, args).await?;
    anyhow::ensure!(status == StatusCode::OK, "{operation}: {status} {result}");
    Ok(result)
}
async fn callback(
    state: &AppState,
    grant: &Grant,
    conversation: Uuid,
    external: bool,
) -> anyhow::Result<StatusCode> {
    let now = chrono::Utc::now().timestamp();
    let mut claims = json!({"iss":"adam","aud":"studio-tools","sub":format!("studio:{}:{conversation}",grant.org_id),"iat":now,"exp":now+60,"organization_id":grant.org_id,"conversation_id":conversation,"actor_id":grant.actor_id,"session_id":"callback-smoke"});
    if external {
        claims["external_grant_id"] = json!(grant.id);
    }
    let assertion = crate::identity_fixture::proof(
        &claims,
        state
            .config
            .harness_service_secret
            .as_ref()
            .unwrap()
            .as_bytes(),
    )?;
    let response = super::super::tools::router()
        .with_state(state.clone())
        .oneshot(
            HttpRequest::builder()
                .method("POST")
                .uri(format!(
                    "/internal/agent/conversations/{conversation}/document"
                ))
                .header("x-adam-tool-assertion", assertion)
                .header(
                    "authorization",
                    format!("Bearer {}", crate::identity_fixture::runtime_bearer()),
                )
                .body(Body::empty())?,
        )
        .await?;
    Ok(response.status())
}
async fn exercise(pool: PgPool, url: String) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let config = crate::config::Config {
        local_auth: Default::default(),
        federation: Default::default(),
        bind: "127.0.0.1:0".parse()?,
        database_url: url,
        public_origin: "http://localhost".into(),
        web_dir: "web/dist".into(),
        google_client_id: None,
        google_client_secret: None,
        bootstrap_subject: None,
        installation: "adapter-smoke".into(),
        smoke_token: None,
        local_container: false,
        agent_oauth_clients: vec![],
        harness_service_secret: Some(Uuid::new_v4().to_string()),
    };
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(config),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let actor = Uuid::new_v4();
    let stranger = Uuid::new_v4();
    let guest = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    for user in [actor, stranger, guest] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Adapter regression')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query(
        "INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member'),($1,$3,'guest')",
    )
    .bind(org)
    .bind(stranger)
    .bind(guest)
    .execute(&mut *tx)
    .await?;
    let project = Uuid::new_v4();
    let other_project = Uuid::new_v4();
    for (id, slug) in [(project, "primary"), (other_project, "other")] {
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
            .bind(id)
            .bind(org)
            .bind(slug)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(id).bind(org).bind(actor).execute(&mut *tx).await?;
    }
    let private = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,private) VALUES($1,$2,$3,$3,'thread',$4,true)").bind(private).bind(org).bind(project).bind(stranger).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Private thread','Private brief')",
    )
    .bind(private)
    .execute(&mut *tx)
    .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, private, stranger)
        .await?;
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "other".into(),
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Adapter smoke',$5,now()+interval '1 hour')").bind(grant.id).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    tx.commit().await?;

    let response = router()
        .with_state(state.clone())
        .oneshot(
            HttpRequest::builder()
                .method("POST")
                .uri("/internal/agent-access/operations")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"grant_id":grant.id,"operation":"projects.list","arguments":{}})
                        .to_string(),
                ))?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let projects = ok(&state, &grant, "projects.list", json!({})).await?;
    assert_eq!(projects.as_array().unwrap().len(), 1);
    assert_eq!(projects[0]["id"], json!(project));
    let create = json!({"operationId":"create-work","idea":"Build the shared prototype"});
    let thread = ok(&state, &grant, "threads.create", create.clone()).await?;
    let thread_id = thread["id"].clone();
    assert_eq!(
        ok(&state, &grant, "threads.create", create).await?["id"],
        thread_id
    );
    assert_eq!(
        call(
            &state,
            &grant,
            "threads.create",
            json!({"operationId":"create-work","idea":"Changed request"})
        )
        .await?
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(&state, &grant, "threads.get", json!({"threadId":private}))
            .await?
            .0,
        StatusCode::FORBIDDEN
    );
    // Knowledge is project-scoped: a file published in another project is invisible
    // to this grant even though the human can read both projects.
    let storage = crate::knowledge_files::Storage::configured()?;
    let foreign_file = Uuid::new_v4();
    crate::knowledge_files::apply_system(
        &state,
        other_project,
        actor,
        "foreign-file",
        vec![(
            foreign_file,
            "other.md".into(),
            "---\ntype: Note\n---\nOther project text".into(),
        )],
        &storage,
    )
    .await?;
    assert_eq!(
        call(&state, &grant, "knowledge.get", json!({"id":foreign_file}))
            .await?
            .0,
        StatusCode::NOT_FOUND
    );
    let listing = ok(&state, &grant, "threads.list", json!({})).await?;
    assert_eq!(listing.as_array().unwrap().len(), 1);
    // The human can read both projects; the project-A grant must still strip
    // forwarded content and refuse conversation provenance from project B.
    sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id,provenance) VALUES($1,$2,$3,'Cross-project secret','forwarded-source',$4)")
        .bind(Uuid::new_v4()).bind(thread_id.as_str().unwrap().parse::<Uuid>()?).bind(actor)
        .bind(json!({"sourceId":other_project,"destinationId":thread_id})).execute(&pool).await?;
    let scoped_thread = ok(&state, &grant, "threads.get", json!({"threadId":thread_id})).await?;
    assert_eq!(scoped_thread["viewerId"], json!(grant.actor_id));
    let spoofed_viewer = ok(
        &state,
        &grant,
        "threads.get",
        json!({"threadId":thread_id,"viewerId":stranger,"actorId":stranger}),
    )
    .await?;
    assert_eq!(
        spoofed_viewer["viewerId"],
        json!(grant.actor_id),
        "viewer identity must come from the authenticated grant"
    );
    assert!(!scoped_thread.to_string().contains("Cross-project secret"));
    let conversation = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
        .bind(conversation).bind(org).bind(project).bind(thread_id.as_str().unwrap().parse::<Uuid>()?).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,'cross-project-conversation')")
        .bind(conversation).bind(org).bind(thread_id.as_str().unwrap().parse::<Uuid>()?).bind(project).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,'cross-project-provenance','agent_message','test',$4,'complete')")
        .bind(org).bind(conversation).bind(actor).bind(json!({"provenance":{"sourceId":other_project}})).execute(&pool).await?;
    assert_eq!(
        call(
            &state,
            &grant,
            "conversations.get",
            json!({"conversationId":conversation})
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    // Remove the intentionally tainted conversation before normal command tests.
    sqlx::query("DELETE FROM backend_operations WHERE resource_id=$1")
        .bind(conversation)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM agent_conversations WHERE id=$1")
        .bind(conversation)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM resources WHERE id=$1")
        .bind(conversation)
        .execute(&pool)
        .await?;
    // The agent authors the brief as an OKF file and Studio links that exact file.
    let file = Uuid::new_v4();
    let brief = |text: &str| json!([{"id":file,"path":"work/brief.md","content":format!("---\ntype: Brief\ntitle: Brief\n---\nBuild the {text} prototype")}]);
    let publish =
        json!({"operationId":"publish-one","expectedRevision":null,"files":brief("reviewed")});
    let first = ok(&state, &grant, "knowledge.publish", publish.clone()).await?;
    assert_eq!(
        ok(&state, &grant, "knowledge.publish", publish).await?,
        first
    );
    // Brief, criteria and plan are retired artifact types; a file links as a document.
    assert_eq!(call(&state,&grant,"threads.command",json!({"threadId":thread_id,"operationId":"link-retired","action":"create_artifact","payload":{"fileId":file,"kind":"brief"}})).await?.0,StatusCode::BAD_REQUEST);
    ok(&state,&grant,"threads.command",json!({"threadId":thread_id,"operationId":"link-brief","action":"create_artifact","payload":{"fileId":file,"kind":"document"}})).await?;
    assert_eq!(call(&state,&grant,"threads.command",json!({"threadId":thread_id,"operationId":"author-in-studio","action":"create_artifact","payload":{"kind":"document","title":"T","body":"typed"}})).await?.0,StatusCode::BAD_REQUEST);
    let linked = ok(&state, &grant, "threads.get", json!({"threadId":thread_id})).await?;
    let changed = linked["records"]["artifacts"][0].clone();
    let doc = changed["documentId"].clone();
    assert_eq!(doc, json!(file));
    assert_eq!(changed["body"], "Build the reviewed prototype");
    assert_eq!(changed["knowledgeRevision"], first["revision"]);
    assert_eq!(changed["permissions"]["edit"], json!(false));
    ok(&state,&grant,"threads.command",json!({"threadId":thread_id,"operationId":"review-request","action":"request_review","payload":{"artifactId":doc,"reviewerId":actor,"version":changed["version"]}})).await?;
    let second = ok(&state,&grant,"knowledge.publish",json!({"operationId":"publish-two","expectedRevision":first["revision"],"files":brief("updated")})).await?;
    // Every publication names where a person reviews what it changed.
    assert_eq!(second["changed"].as_array().map(Vec::len), Some(1));
    assert_eq!(second["changed"][0]["id"], json!(file));
    assert!(
        second["changed"][0]["studioUrl"]
            .as_str()
            .unwrap()
            .contains(&format!(
                "&doc={file}&revision={}",
                second["revision"].as_str().unwrap()
            ))
    );
    // A whole new document from a person's agent: published from its exact bytes, keeping
    // every other file, replayed by its key, and never overwriting or deciding anything.
    let scope = "---\ntype: scope\ntitle: Saved carts\n---\nKeep carts.\n";
    let create =
        json!({"operationId":"create-scope","path":"scopes/saved-carts.md","content":scope});
    let created = ok(&state, &grant, "knowledge.create", create.clone()).await?;
    assert_eq!(
        ok(&state, &grant, "knowledge.create", create).await?,
        created
    );
    let corpus = ok(
        &state,
        &grant,
        "knowledge.read",
        json!({"revision":created["revision"]}),
    )
    .await?;
    let content = |path: &str| {
        corpus["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == path)
            .map(|f| f["content"].clone())
    };
    assert_eq!(content("scopes/saved-carts.md"), Some(json!(scope)));
    assert!(
        content("work/brief.md")
            .unwrap()
            .as_str()
            .unwrap()
            .ends_with("updated prototype")
    );
    assert_eq!(
        call(&state,&grant,"knowledge.create",json!({"operationId":"overwrite-scope","path":"scopes/saved-carts.md","content":"---\ntype: scope\ntitle: Other\n---\nOther.\n"})).await?.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(&state,&grant,"knowledge.create",json!({"operationId":"self-accept","path":"decisions/x.md","content":"---\ntype: decision\ntitle: X\nsupabuild:\n  status: accepted\n---\nX.\n"})).await?.0,
        StatusCode::BAD_REQUEST
    );
    let newer = ok(&state, &grant, "threads.get", json!({"threadId":thread_id})).await?["records"]
        ["artifacts"][0]
        .clone();
    assert!(newer["version"].as_i64() > changed["version"].as_i64());
    assert_eq!(newer["knowledgeRevision"], second["revision"]);
    assert_eq!(call(&state,&grant,"threads.command",json!({"threadId":thread_id,"operationId":"stale-review","action":"review","payload":{"artifactId":doc,"version":changed["version"],"decision":"approved"}})).await?.0,StatusCode::BAD_REQUEST);
    assert_eq!(call(&state,&grant,"threads.command",json!({"threadId":thread_id,"operationId":"blocked-release","action":"release","payload":{}})).await?.0,StatusCode::BAD_REQUEST);
    let reviewed = ok(
        &state,
        &grant,
        "knowledge.read",
        json!({"revision":first["revision"]}),
    )
    .await?;
    assert!(
        reviewed["files"][0]["content"]
            .as_str()
            .unwrap()
            .ends_with("Build the reviewed prototype")
    );
    assert_eq!(call(&state,&grant,"threads.command",json!({"threadId":thread_id,"operationId":"escape-scope","action":"metadata","payload":{"projectId":other_project}})).await?.0,StatusCode::FORBIDDEN);
    assert_eq!(
        call(
            &state,
            &grant,
            "threads.command",
            json!({"threadId":thread_id,"operationId":"no-pipeline","action":"build","payload":{}})
        )
        .await?
        .0,
        StatusCode::BAD_REQUEST
    );
    // Signed downstream tools must retain external authority after the original
    // gateway request has returned. No model-selected actor or grant is trusted.
    sqlx::query(
        "UPDATE projects SET backend_tenant_id='smoke',backend_project_id='smoke' WHERE id=$1",
    )
    .bind(project)
    .execute(&pool)
    .await?;
    // This ignored fixture runs serialized against its own disposable schema.
    unsafe {
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            state.config.harness_service_secret.as_ref().unwrap(),
        );
        std::env::set_var(
            "STUDIO_BACKEND_CREDENTIALS_JSON",
            json!({"smoke":{"organizationId":org,"tenantId":"smoke"}}).to_string(),
        );
    }
    let callback_id = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
        .bind(callback_id).bind(org).bind(project).bind(doc.as_str().unwrap().parse::<Uuid>()?).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id,application_revision,execution_tenant,execution_project,runtime_url) VALUES($1,$2,$3,$4,$5,'callback-smoke','callback-smoke','system-agent','smoke-revision','smoke','smoke','http://127.0.0.1:1/')")
        .bind(callback_id).bind(org).bind(doc.as_str().unwrap().parse::<Uuid>()?).bind(project).bind(actor).execute(&pool).await?;
    assert_eq!(
        callback(&state, &grant, callback_id, true).await?,
        StatusCode::OK
    );
    assert_eq!(
        callback(
            &state,
            &Grant {
                actor_id: stranger,
                ..grant.clone()
            },
            callback_id,
            true
        )
        .await?,
        StatusCode::FORBIDDEN
    );
    suspended_diagnostic_continuation_records_demand(&state, &grant, stranger).await?;
    let _guest_grant = Grant {
        actor_id: guest,
        ..grant.clone()
    };
    sqlx::query("UPDATE agent_connections SET actor_id=$2 WHERE id=$1")
        .bind(grant.id)
        .bind(guest)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE agent_connections SET actor_id=$2,revoked_at=now() WHERE id=$1")
        .bind(grant.id)
        .bind(actor)
        .execute(&pool)
        .await?;
    assert_eq!(
        call(&state, &grant, "threads.get", json!({"threadId":thread_id}))
            .await?
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        callback(&state, &grant, callback_id, true).await?,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        callback(&state, &grant, callback_id, false).await?,
        StatusCode::OK,
        "human-origin callback remains independent from revoked external grants"
    );
    let audited:i64=sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='agent.operation' AND actor_id=$1 AND data->>'grantId'=$2").bind(actor).bind(grant.id.to_string()).fetch_one(&pool).await?;
    assert!(audited >= 15);
    Ok(())
}

async fn suspended_diagnostic_continuation_records_demand(
    state: &AppState,
    grant: &Grant,
    stranger: Uuid,
) -> anyhow::Result<()> {
    let pool = &state.pool;
    let project = Uuid::new_v4();
    let grant = &Grant {
        project_id: project,
        ..grant.clone()
    };
    let conversation = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Sleeping diagnostics','sleeping-diagnostics','smoke','system-operations')")
        .bind(project).bind(grant.org_id).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(grant.org_id).bind(grant.actor_id).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,private) VALUES($1,$2,$3,$3,'conversation',$4,true)")
        .bind(conversation).bind(grant.org_id).bind(grant.project_id).bind(grant.actor_id)
        .execute(&mut *tx).await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, grant.org_id, conversation, grant.actor_id)
        .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,harness_session_id,application_id,application_revision,execution_tenant,execution_project,runtime_url) VALUES($1,$2,$3,$4,'mcp-invocation-sleeping','chief-sleeping','system-agent','smoke-revision','smoke','smoke','http://127.0.0.1:1/')")
        .bind(conversation).bind(grant.org_id).bind(grant.project_id).bind(grant.actor_id)
        .execute(&mut *tx).await?;
    sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state) VALUES($1,1,'chief-sleeping','active')")
        .bind(conversation).execute(&mut *tx).await?;
    for (index, event) in [
        json!({"type":"message.received"}),
        json!({"type":"message.completed","data":{"message":"Earlier answer"}}),
        json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,1,$2,$3)")
            .bind(conversation).bind(index as i64).bind(event).execute(&mut *tx).await?;
    }
    sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation,sandbox_id,sandbox_name) VALUES($1,$2,'suspended',1,'chief-sleeping','chief-sleeping')")
        .bind(grant.project_id).bind(grant.org_id).execute(&mut *tx).await?;
    tx.commit().await?;
    let read = json!({"invocationId":conversation});
    let follow_up = json!({"message":"Continue","idempotencyKey":"sleeping-follow-up","continueInvocationId":conversation});
    let wake = || async {
        sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
            "SELECT wake_requested_at FROM team_workspaces WHERE project_id=$1",
        )
        .bind(grant.project_id)
        .fetch_one(pool)
        .await
    };
    let poll = chief::execute(state, grant, "chief.get", &read).await;
    assert!(
        poll.as_ref()
            .is_err_and(|error| crate::team_work::workspace::is_starting(error))
    );
    assert_eq!(
        wake().await?,
        None,
        "status-only polling must leave diagnostics asleep"
    );
    assert!(matches!(
        chief::execute(
            state,
            &Grant {
                actor_id: stranger,
                ..grant.clone()
            },
            "chief.start",
            &follow_up
        )
        .await,
        Err(AppError::NotFound)
    ));
    assert_eq!(
        wake().await?,
        None,
        "another member cannot wake an owned ask"
    );
    for _ in 0..2 {
        let result = chief::execute(state, grant, "chief.start", &follow_up).await;
        assert!(
            result
                .as_ref()
                .is_err_and(|error| crate::team_work::workspace::is_starting(error))
        );
        assert!(
            wake().await?.is_some(),
            "a fresh continuation must record demand before its required-fresh read fails"
        );
    }
    let requested = wake().await?;
    let desired = crate::team_work::workspace::desired(state).await?;
    let workspace = desired
        .iter()
        .find(|entry| entry["projectId"] == json!(grant.project_id))
        .expect("the diagnostic workspace remains owned");
    assert_eq!(
        workspace["want"], "run",
        "the owner must see continuation execution demand"
    );
    let _ = chief::execute(state, grant, "chief.get", &read).await;
    assert_eq!(wake().await?, requested, "polling does not refresh demand");
    let attempted: i64 =
        sqlx::query_scalar("SELECT count(*) FROM backend_operations WHERE resource_id=$1")
            .bind(conversation)
            .fetch_one(pool)
            .await?;
    assert_eq!(
        attempted, 0,
        "waking preflight must not reserve or duplicate a delivery"
    );
    Ok(())
}
