use super::super::*;
use axum::{
    Router,
    body::Body,
    extract::Query,
    http::{Request, StatusCode},
    routing::get,
};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; synthetic identities/history only, no OAuth/model/provider actions"]
async fn postgres_native_connection_owner_replay_source_and_revocation() -> anyhow::Result<()> {
    use std::str::FromStr;
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = sqlx::PgPool::connect(&url).await?;
    let schema = format!("outbound_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(8)
        .connect_with(
            sqlx::postgres::PgConnectOptions::from_str(&url)?
                .options([("search_path", schema.as_str())]),
        )
        .await?;
    let result = exercise(pool.clone()).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}
async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    sqlx::migrate!().run(&pool).await?;
    let state = AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool.clone()).await?),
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
            installation: "synthetic-outbound-regression".into(),
            smoke_token: Some("synthetic-isolated-test-token".into()),
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: None,
        }),
    };
    let alice = Uuid::new_v4();
    let bob = Uuid::new_v4();
    let source = Uuid::new_v4();
    let conversation = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    for actor in [alice, bob] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Synthetic outbound fixture')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, alice).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(bob)
        .execute(&mut *tx)
        .await?;
    for (id, kind) in [(source, "document"), (conversation, "conversation")] {
        sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$2,$3,$4)")
            .bind(id)
            .bind(org)
            .bind(kind)
            .bind(alice)
            .execute(&mut *tx)
            .await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, id, alice)
            .await?;
    }
    sqlx::query("INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation,adam_session_id,application_id,execution_tenant,execution_project,runtime_url,application_revision) VALUES($1,$2,$3,$4,'original-outbound-session','system-agent','synthetic','system','http://127.0.0.1:1','fixture')").bind(conversation).bind(org).bind(alice).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut ctx = super::super::super::browser_context(&state, alice, org, None).await?;
    ctx.conversation_id = Some(conversation);
    let provider = json!({"id":"synthetic-research","label":"Synthetic research fixture","organizationId":org,"resourceId":source,"resourceUrl":"http://127.0.0.1:17514/resource","authorizationOrigin":"http://127.0.0.1:17514","readUrl":"http://127.0.0.1:17514/read","synthetic":true});
    unsafe {
        std::env::set_var(
            "FOUNDRY_OUTBOUND_PROVIDERS_JSON",
            json!([provider]).to_string(),
        );
    }
    let history = Arc::new(Mutex::new(String::new()));
    let declined = Arc::new(Mutex::new(Vec::<Value>::new()));
    let declined_capture = declined.clone();
    let read = history.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let runtime = format!("http://{}", listener.local_addr()?);
    let native = Router::new()
        .route(
            "/eve/v1/connections/{scope}/callback/native-attempt/synthetic-hook",
            get(
                move |Query(params): Query<std::collections::HashMap<String, String>>| {
                    let calls = declined_capture.clone();
                    async move {
                        calls
                            .lock()
                            .unwrap()
                            .push(serde_json::to_value(params).unwrap());
                        StatusCode::OK
                    }
                },
            ),
        )
        .route(
            "/eve/v1/session/original-outbound-session/stream",
            get(move || {
                let h = read.clone();
                async move { h.lock().unwrap().clone() }
            }),
        );
    let task = tokio::spawn(async move {
        axum::serve(listener, native).await.unwrap();
    });
    sqlx::query("UPDATE agent_conversations SET runtime_url=$2 WHERE id=$1")
        .bind(conversation)
        .bind(&runtime)
        .execute(&pool)
        .await?;
    unsafe {
        std::env::set_var(
            "FOUNDRY_ADAM_SERVICE_SECRET",
            Uuid::new_v4().to_string().repeat(2),
        );
        std::env::set_var("FOUNDRY_ADAM_URL", &runtime);
    }
    let args = json!({"operationId":Uuid::new_v4().to_string(),"providerId":"synthetic-research"});
    let (status, request) = native_call(&state, &ctx, "outbound.prepare", args.clone()).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "actual signed native transport must admit the new capability"
    );
    assert_eq!(
        execute(&state, &ctx, "outbound.prepare", args).await?,
        request
    );
    let id = c::id(&request, "id")?;
    assert!(
        execute(
            &state,
            &ctx,
            "outbound.guard",
            json!({"bindingId":id,"phase":"use"})
        )
        .await
        .is_err(),
        "pending approval must never unlock a cached token"
    );
    let scope = format!("outbound-{id}");
    let address = "http://127.0.0.1:17514/authorize?state=synthetic_state_value_with_32_characters";
    execute(&state,&ctx,"outbound.challenge",json!({"bindingId":id,"authorizationUrl":address,"callbackUrl":format!("{runtime}/eve/v1/connections/{scope}/callback/native-attempt/synthetic-hook")})).await?;
    let tokens = [("a".repeat(43), alice), ("b".repeat(43), bob)];
    for (token, actor) in &tokens {
        sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')").bind(Uuid::new_v4()).bind(actor).bind(format!("{:x}",Sha256::digest(token.as_bytes()))).execute(&pool).await?;
    }
    let app = crate::router(state.clone());
    let response = json!({"operationId":Uuid::new_v4().to_string(),"decision":"authorize"});
    assert_eq!(
        post(&app, id, &tokens[0].0, None, &response).await?.0,
        StatusCode::FORBIDDEN,
        "CSRF is required"
    );
    assert_eq!(
        post(&app, id, &tokens[1].0, Some("synthetic-csrf"), &response)
            .await?
            .0,
        StatusCode::NOT_FOUND,
        "another human cannot approve the owner's challenge"
    );
    assert_eq!(
        post(&app, id, &tokens[0].0, Some("synthetic-csrf"), &response)
            .await?
            .0,
        StatusCode::CONFLICT,
        "a captured URL is not a committed native challenge"
    );
    *history.lock().unwrap()=json!({"type":"authorization.required","meta":{"id":"native-committed-event"},"data":{"name":scope,"attemptId":"native-attempt","authorization":{"url":format!("http://localhost/api/v1/outbound-connections/{id}/challenge")},"webhookUrl":"synthetic-hook-secret"}}).to_string()+"\n";
    assert_eq!(
        post(&app, id, &tokens[0].0, Some("synthetic-csrf"), &response)
            .await?
            .0,
        StatusCode::OK
    );
    assert_eq!(
        post(&app, id, &tokens[0].0, Some("synthetic-csrf"), &response)
            .await?
            .0,
        StatusCode::OK,
        "exact human response replay is idempotent"
    );
    // A separate exact native attempt exercises explicit decline and uncertain human retries.
    let denied = execute(
        &state,
        &ctx,
        "outbound.prepare",
        json!({"operationId":Uuid::new_v4().to_string(),"providerId":"synthetic-research"}),
    )
    .await?;
    let denied_id = c::id(&denied, "id")?;
    let denied_scope = format!("outbound-{denied_id}");
    execute(&state,&ctx,"outbound.challenge",json!({"bindingId":denied_id,"authorizationUrl":address,"callbackUrl":format!("{runtime}/eve/v1/connections/{denied_scope}/callback/native-attempt/synthetic-hook")})).await?;
    let deny_event=json!({"type":"authorization.required","meta":{"id":"native-decline-event"},"data":{"name":denied_scope,"attemptId":"native-attempt"}}).to_string()+"\n";
    history.lock().unwrap().push_str(&deny_event);
    let deny = json!({"operationId":Uuid::new_v4().to_string(),"decision":"deny"});
    assert_eq!(
        post(&app, denied_id, &tokens[0].0, Some("synthetic-csrf"), &deny)
            .await?
            .0,
        StatusCode::OK
    );
    assert_eq!(
        post(&app, denied_id, &tokens[0].0, Some("synthetic-csrf"), &deny)
            .await?
            .0,
        StatusCode::OK,
        "exact denial replay must preserve the original native hook"
    );
    assert_eq!(
        declined.lock().unwrap().len(),
        1,
        "a confirmed native decline is not delivered twice"
    );
    assert_eq!(declined.lock().unwrap()[0]["error"], "access_denied");
    assert_eq!(
        declined.lock().unwrap()[0]["state"],
        "synthetic_state_value_with_32_characters"
    );
    assert!(
        execute(
            &state,
            &ctx,
            "outbound.guard",
            json!({"bindingId":denied_id,"phase":"use"})
        )
        .await
        .is_err()
    );
    let callback =
        format!("{runtime}/eve/v1/connections/{scope}/callback/native-attempt/synthetic-hook");
    let (status, resumed) = native_call(
        &state,
        &ctx,
        "outbound.resume",
        json!({"bindingId":id,"attemptId":"native-attempt","callbackUrl":callback}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resumed["operationId"], request["operationId"]);
    assert_eq!(
        resumed["scope"], scope,
        "regenerated model operation must retain exact original native scope"
    );
    assert!(
        execute(
            &state,
            &ctx,
            "outbound.resume",
            json!({"bindingId":id,"attemptId":"another-attempt","callbackUrl":"wrong-hook"})
        )
        .await
        .is_err()
    );
    let before = execute(
        &state,
        &ctx,
        "outbound.guard",
        json!({"bindingId":id,"phase":"use"}),
    )
    .await?;
    assert_eq!(
        before["verified"], false,
        "human OAuth consent is not protected access evidence"
    );
    execute(
        &state,
        &ctx,
        "outbound.verified",
        json!({"bindingId":id,"contentDigest":"0".repeat(64)}),
    )
    .await?;
    assert_eq!(
        execute(
            &state,
            &ctx,
            "outbound.guard",
            json!({"bindingId":id,"phase":"use"})
        )
        .await?["verified"],
        true
    );
    let ordinary = crate::integrations::conversations::history_as(&state, alice, conversation)
        .await?
        .to_string();
    assert!(!ordinary.contains("synthetic-hook-secret") && !ordinary.contains("/challenge"));
    let mut broadened = ctx.clone();
    broadened.audience.push(bob);
    assert!(
        execute(
            &state,
            &broadened,
            "outbound.guard",
            json!({"bindingId":id,"phase":"use"})
        )
        .await
        .is_err()
    );
    sqlx::query("UPDATE resources SET parent_id=$2 WHERE id=$1")
        .bind(source)
        .bind(conversation)
        .execute(&pool)
        .await?;
    let grant_args = json!({"operationId":Uuid::new_v4().to_string(),"targetId":conversation,"action":"agent.invoke","expiresAt":Utc::now()+chrono::Duration::hours(1)});
    let mut browser = ctx.clone();
    browser.conversation_id = None;
    let grant = c::execute(&state, &browser, "automation.grant.create", grant_args).await?;
    let grant_id = c::id(&grant, "id")?;
    let invocation = Uuid::new_v4();
    sqlx::query("UPDATE agent_conversations SET automation_grant_id=$2 WHERE id=$1")
        .bind(conversation)
        .bind(grant_id)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO intelligence_invocations(id,org_id,actor_id,grant_id,target_id,target_version,action,audience,policy_revision,operation_id,request_hash,arguments,work_ref,max_tokens,token_reservation,max_attempts,deadline,state) VALUES($1,$2,$3,$4,$5,1,'agent.invoke',$6,$7,$8,$9,'{}',$10,1000,1000,1,now()+interval '1 hour','running')")
        .bind(invocation).bind(org).bind(alice).bind(grant_id).bind(conversation).bind(vec![alice]).bind(ctx.policy_revision).bind(Uuid::new_v4().to_string()).bind("0".repeat(64)).bind(json!({"conversationId":conversation,"sessionId":"original-outbound-session"})).execute(&pool).await?;
    let mut automated = ctx.clone();
    automated.automation_grant_id = Some(grant_id);
    let (status, auto_request) = native_call(
        &state,
        &automated,
        "outbound.prepare",
        json!({"operationId":Uuid::new_v4().to_string(),"providerId":"synthetic-research"}),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "automation uses the same capability through the signed native ceiling"
    );
    let auto_id = c::id(&auto_request, "id")?;
    execute(
        &state,
        &automated,
        "outbound.guard",
        json!({"bindingId":auto_id,"phase":"prepare"}),
    )
    .await?;
    sqlx::query("UPDATE intelligence_invocations SET work_ref=work_ref||'{\"cancelConfirmed\":true}' WHERE id=$1").bind(invocation).execute(&pool).await?;
    assert!(
        execute(
            &state,
            &automated,
            "outbound.guard",
            json!({"bindingId":auto_id,"phase":"prepare"})
        )
        .await
        .is_err(),
        "cancellation refuses original-work continuation"
    );
    sqlx::query(
        "UPDATE intelligence_invocations SET work_ref=work_ref-'cancelConfirmed' WHERE id=$1",
    )
    .bind(invocation)
    .execute(&pool)
    .await?;
    sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=now() WHERE id=$1")
        .bind(grant_id)
        .execute(&pool)
        .await?;
    assert!(
        execute(
            &state,
            &automated,
            "outbound.guard",
            json!({"bindingId":auto_id,"phase":"prepare"})
        )
        .await
        .is_err(),
        "revocation refuses cached credential admission"
    );
    sqlx::query("UPDATE agent_conversations SET automation_grant_id=NULL WHERE id=$1")
        .bind(conversation)
        .execute(&pool)
        .await?;
    let reader = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Synthetic source read denial',ARRAY['read'])").bind(reader).bind(org).execute(&pool).await?;
    let denied_grant = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,delegable,source) VALUES($1,$2,$3,'user',$4,$5,'deny',false,'manual')").bind(denied_grant).bind(org).bind(source).bind(alice).bind(reader).execute(&pool).await?;
    state.authz.check(alice, org, conversation, "read").await?;
    assert!(state.authz.check(alice, org, source, "read").await.is_err());
    assert!(
        execute(
            &state,
            &ctx,
            "outbound.guard",
            json!({"bindingId":id,"phase":"use"})
        )
        .await
        .is_err(),
        "source ACL loss blocks cached access while original conversation remains readable"
    );
    sqlx::query("DELETE FROM authz_grants WHERE id=$1")
        .bind(denied_grant)
        .execute(&pool)
        .await?;
    // Deleting a source leaves conversation read intact but invalidates the binding.
    sqlx::query("DELETE FROM resources WHERE id=$1")
        .bind(source)
        .execute(&pool)
        .await?;
    state.authz.check(alice, org, conversation, "read").await?;
    assert!(
        execute(
            &state,
            &ctx,
            "outbound.guard",
            json!({"bindingId":id,"phase":"use"})
        )
        .await
        .is_err()
    );
    // The actual owner can still revoke after losing source access.
    let revoke = json!({"operationId":Uuid::new_v4().to_string(),"decision":"revoke"});
    assert_eq!(
        post(&app, id, &tokens[0].0, Some("synthetic-csrf"), &revoke)
            .await?
            .0,
        StatusCode::OK
    );
    let row: (String, Option<DateTime<Utc>>) = sqlx::query_as(
        "SELECT state,revoked_at FROM intelligence_outbound_connections WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(row.0, "revoked");
    assert!(row.1.is_some());
    task.abort();
    Ok(())
}
async fn post(
    app: &Router,
    id: Uuid,
    token: &str,
    csrf: Option<&str>,
    body: &Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let cookie = format!(
        "foundry-session-{:x}",
        Sha256::digest("http://localhost".as_bytes())
    );
    let mut request = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/outbound-connections/{id}/challenge"))
        .header("Content-Type", "application/json")
        .header("Origin", "http://localhost")
        .header(
            "Cookie",
            format!("{}={token}", &cookie[..cookie.len() - 52]),
        );
    if let Some(csrf) = csrf {
        request = request.header("X-Foundry-CSRF", csrf);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string()))?)
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65536).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

async fn native_call(
    state: &AppState,
    ctx: &ExecutionContext,
    capability: &str,
    args: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let conversation = ctx.conversation_id.unwrap();
    let now = Utc::now().timestamp();
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &json!({"iss":"adam","aud":"foundry-tools","iat":now,"exp":now+60,"sub":format!("foundry:{}:{}",ctx.organization_id,conversation),"organization_id":ctx.organization_id,"actor_id":ctx.actor_id,"conversation_id":conversation,"session_id":"original-outbound-session"}),
        &jsonwebtoken::EncodingKey::from_secret(
            std::env::var("FOUNDRY_ADAM_SERVICE_SECRET")?.as_bytes(),
        ),
    )?;
    let response = crate::intelligence::router()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/internal/agent/conversations/{conversation}/operations"
                ))
                .header("Content-Type", "application/json")
                .header("x-adam-tool-assertion", token)
                .body(Body::from(
                    json!({"capability":capability,"arguments":args}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    Ok((
        status,
        serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 65536).await?)?,
    ))
}
