//! Real PostgreSQL + HTTP adapter regression. Uses and drops a private schema.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request as HttpRequest, StatusCode},
};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{str::FromStr, sync::Arc};
use tower::ServiceExt;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL on an isolated PostgreSQL database"]
async fn postgres_external_agent_workspace_smoke() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("agent_adapter_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]))
        .await?;
    let result = exercise(pool.clone(), url).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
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
                    format!(
                        "Bearer {}",
                        state.config.adam_service_secret.as_deref().unwrap()
                    ),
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
    let mut claims = json!({"iss":"adam","aud":"foundry-tools","sub":format!("foundry:{}:{conversation}",grant.org_id),"iat":now,"exp":now+60,"organization_id":grant.org_id,"conversation_id":conversation,"actor_id":grant.actor_id,"session_id":"callback-smoke"});
    if external {
        claims["external_grant_id"] = json!(grant.id);
    }
    let assertion = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(
            state
                .config
                .adam_service_secret
                .as_ref()
                .unwrap()
                .as_bytes(),
        ),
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
                .body(Body::empty())?,
        )
        .await?;
    Ok(response.status())
}
async fn exercise(pool: PgPool, url: String) -> anyhow::Result<()> {
    sqlx::migrate!().run(&pool).await?;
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
        agent_mcp_url: None,
        agent_oauth_clients: vec![],
        adam_service_secret: Some(Uuid::new_v4().to_string()),
    };
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(config),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(documents::DocumentHub::new(pool.clone()).await?),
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
    let private_document = documents::create_in_transaction(
        &mut tx,
        stranger,
        org,
        private,
        "Private document",
        "Never shared",
    )
    .await?;
    let foreign_document = documents::create_in_transaction(
        &mut tx,
        actor,
        org,
        other_project,
        "Other project",
        "Other project text",
    )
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
    for doc in [private_document, foreign_document] {
        assert_eq!(
            call(&state, &grant, "documents.get", json!({"documentId":doc}))
                .await?
                .0,
            StatusCode::FORBIDDEN
        );
    }
    let listing = ok(&state, &grant, "threads.list", json!({})).await?;
    assert_eq!(listing.as_array().unwrap().len(), 1);
    // The human can read both projects; the project-A grant must still strip
    // forwarded content and refuse conversation provenance from project B.
    sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id,provenance) VALUES($1,$2,$3,'Cross-project secret','forwarded-source',$4)")
        .bind(Uuid::new_v4()).bind(thread_id.as_str().unwrap().parse::<Uuid>()?).bind(actor)
        .bind(json!({"sourceId":foreign_document,"destinationId":thread_id})).execute(&pool).await?;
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
        .bind(org).bind(conversation).bind(actor).bind(json!({"provenance":{"sourceId":foreign_document}})).execute(&pool).await?;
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
    let doc = thread["records"]["artifacts"][0]["documentId"].clone();
    let original = ok(&state, &grant, "documents.get", json!({"documentId":doc})).await?;
    let edit = json!({"documentId":doc,"operationId":"edit-one","expectedSequence":original["sequence"],"find":"shared prototype","replacement":"reviewed prototype"});
    let changed = ok(&state, &grant, "documents.edit", edit.clone()).await?;
    assert_eq!(changed["body"], "Build the reviewed prototype");
    assert_eq!(ok(&state, &grant, "documents.edit", edit).await?, changed);
    assert_eq!(call(&state,&grant,"documents.edit",json!({"documentId":doc,"operationId":"edit-stale","expectedSequence":original["sequence"],"find":"reviewed prototype","replacement":"stale edit"})).await?.0,StatusCode::CONFLICT);
    let checkpoint_args = json!({"documentId":doc,"operationId":"checkpoint-one"});
    let checkpoint = ok(
        &state,
        &grant,
        "documents.checkpoint",
        checkpoint_args.clone(),
    )
    .await?;
    assert_eq!(
        ok(&state, &grant, "documents.checkpoint", checkpoint_args).await?,
        checkpoint
    );
    ok(&state,&grant,"threads.command",json!({"threadId":thread_id,"operationId":"review-request","action":"request_review","payload":{"artifactId":doc,"reviewerId":actor,"version":changed["version"]}})).await?;
    let newer=ok(&state,&grant,"documents.edit",json!({"documentId":doc,"operationId":"edit-two","expectedSequence":changed["sequence"],"find":"reviewed prototype","replacement":"updated prototype"})).await?;
    assert!(newer["sequence"].as_i64() > changed["sequence"].as_i64());
    assert_eq!(call(&state,&grant,"threads.command",json!({"threadId":thread_id,"operationId":"stale-review","action":"review","payload":{"artifactId":doc,"version":changed["version"],"decision":"approved"}})).await?.0,StatusCode::BAD_REQUEST);
    assert_eq!(call(&state,&grant,"threads.command",json!({"threadId":thread_id,"operationId":"blocked-release","action":"release","payload":{}})).await?.0,StatusCode::BAD_REQUEST);
    assert_eq!(
        ok(
            &state,
            &grant,
            "documents.checkpoint",
            json!({"documentId":doc,"checkpointId":checkpoint["id"]})
        )
        .await?["body"],
        changed["body"]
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
        std::env::set_var("FOUNDRY_ADAM_URL", "http://127.0.0.1:1");
        std::env::set_var(
            "FOUNDRY_ADAM_SERVICE_SECRET",
            state.config.adam_service_secret.as_ref().unwrap(),
        );
        std::env::set_var(
            "FOUNDRY_BACKEND_CREDENTIALS_JSON",
            json!({"smoke":{"organizationId":org,"tenantId":"smoke"}}).to_string(),
        );
    }
    let callback_id = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
        .bind(callback_id).bind(org).bind(project).bind(doc.as_str().unwrap().parse::<Uuid>()?).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,adam_session_id) VALUES($1,$2,$3,$4,$5,'callback-smoke','callback-smoke')")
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
    let guest_grant = Grant {
        actor_id: guest,
        ..grant.clone()
    };
    sqlx::query("UPDATE agent_connections SET actor_id=$2 WHERE id=$1")
        .bind(grant.id)
        .bind(guest)
        .execute(&pool)
        .await?;
    assert_eq!(
        call(
            &state,
            &guest_grant,
            "documents.get",
            json!({"documentId":doc})
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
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
    let edits: i64 =
        sqlx::query_scalar("SELECT count(*) FROM document_updates WHERE document_id=$1")
            .bind(doc.as_str().unwrap().parse::<Uuid>()?)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        edits, 2,
        "operation retry must not apply a second CRDT delta"
    );
    let audited:i64=sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='agent.operation' AND actor_id=$1 AND data->>'grantId'=$2").bind(actor).bind(grant.id.to_string()).fetch_one(&pool).await?;
    assert!(audited >= 15);
    Ok(())
}
