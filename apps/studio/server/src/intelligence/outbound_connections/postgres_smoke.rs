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
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let scratch = studio_db::test_util::TestSchema::create("outbound", 8).await?;
    let pool = scratch.pool();
    let result = exercise(pool.clone()).await;
    scratch.drop().await?;
    result
}
async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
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
            installation: "synthetic-outbound-regression".into(),
            smoke_token: Some("synthetic-isolated-test-token".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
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
    sqlx::query("INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation,harness_session_id,application_id,execution_tenant,execution_project,runtime_url,application_revision) VALUES($1,$2,$3,$4,'original-outbound-session','system-agent','synthetic','system','http://127.0.0.1:1','fixture')").bind(conversation).bind(org).bind(alice).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut ctx = super::super::super::browser_context(&state, alice, org, None).await?;
    ctx.conversation_id = Some(conversation);
    let provider = json!({"id":"synthetic-research","label":"Synthetic research fixture","organizationId":org,"resourceId":source,"resourceUrl":"http://127.0.0.1:17514/resource","authorizationOrigin":"http://127.0.0.1:17514","readUrl":"http://127.0.0.1:17514/read","synthetic":true});
    unsafe {
        std::env::set_var(
            "STUDIO_OUTBOUND_PROVIDERS_JSON",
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
            "STUDIO_HARNESS_SERVICE_SECRET",
            Uuid::new_v4().to_string().repeat(2),
        );
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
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
        "studio-session-{:x}",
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
        request = request.header("X-Studio-CSRF", csrf);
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
    let token = crate::identity_fixture::proof(
        &json!({"iss":"adam","aud":"studio-tools","iat":now,"exp":now+60,"sub":format!("studio:{}:{}",ctx.organization_id,conversation),"organization_id":ctx.organization_id,"actor_id":ctx.actor_id,"conversation_id":conversation,"session_id":"original-outbound-session"}),
        studio_core::env::var("STUDIO_HARNESS_SERVICE_SECRET")?.as_bytes(),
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
                .header(
                    "authorization",
                    format!("Bearer {}", crate::identity_fixture::runtime_bearer()),
                )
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

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; live Studio HTTP stream, Postgres transcript, and local mock Slack capture"]
async fn postgres_live_stream_transcript_and_slack_secret_dlp() -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let scratch = studio_db::test_util::TestSchema::create("dlp_live", 8).await?;
    let pool = scratch.pool();
    let result = exercise_live_dlp(pool.clone()).await;
    scratch.drop().await?;
    result
}

async fn exercise_live_dlp(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use axum::routing::post as axum_post;

    studio_db::migrate(&pool).await?;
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
            installation: "live-dlp-verification".into(),
            smoke_token: Some("synthetic-isolated-test-token".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };

    // Fake-but-realistic credentials + ordinary developer text in the same session.
    let sk_key = concat!("sk-", "proj-liveDemoKey9876543210abcdef");
    let aws_id = concat!("AKIA", "IOSFODNN7EXAMPLE");
    let aws_secret = concat!("wJalrXUtnFEMI/", "K7MDENG/bPxRfiCYEXAMPLEKEY");
    let git_sha = "2bd39dd71f738416b9bc8f1ae140841a14aca8ff";
    let thread_uuid = "de486aa3-64a9-4015-a79f-2d18839b1993";
    let query_url = "https://foundry.tryhamster.dev/api/v1/threads?q=secret&limit=20&cursor=2026-12-04T00:00:00Z";
    let b64_code =
        r#"const PAYLOAD_B64 = "SGVsbG8gd29ybGQsIHRoaXMgaXMgYSBiYXNlNjQgc3RyaW5nIGluIGNvZGU=";"#;
    let jwt_fixture = concat!(
        r#"const TEST_JWT = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9."#,
        r#"eyJzdWIiOiJ0ZXN0In0.sig";"#
    );
    let stripe_test = concat!("sk_test_", "51NxDocFixture1234");

    let assistant_reply = format!(
        "Tool output summary:\n\
         OPENAI_API_KEY={sk_key}\n\
         AWS_ACCESS_KEY_ID={aws_id}\n\
         AWS_SECRET_ACCESS_KEY={aws_secret}\n\
         Commit: {git_sha}\n\
         Thread: {thread_uuid}\n\
         URL: {query_url}\n\
         {b64_code}\n\
         {jwt_fixture}\n\
         Docs: {stripe_test}"
    );
    let ndjson_stream = format!(
        "{}\n{}\n",
        json!({"type": "text.delta", "data": {"delta": format!("Inspecting {git_sha} and key {sk_key}\n")}}),
        json!({"type": "message.completed", "meta": {"id": "live-dlp-msg-1"}, "data": {"turnId": 1, "message": assistant_reply}})
    );

    // 1. Start local mock harness streaming NDJSON events.
    let stream_payload = Arc::new(ndjson_stream);
    let stream_for_route = stream_payload.clone();
    let harness_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let harness_url = format!("http://{}", harness_listener.local_addr()?);
    let harness_app = Router::new().route(
        "/eve/v1/session/live-dlp-session/stream",
        get(move || {
            let body = stream_for_route.clone();
            async move { (*body).clone() }
        }),
    );
    let harness_task = tokio::spawn(async move {
        axum::serve(harness_listener, harness_app).await.unwrap();
    });

    // 2. Start local mock Slack Web API HTTP capture server.
    let slack_captured: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let slack_sink = slack_captured.clone();
    let slack_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let slack_url = format!("http://{}", slack_listener.local_addr()?);
    let slack_app = Router::new().route(
        "/chat.postMessage",
        axum_post(move |body: axum::body::Bytes| {
            let sink = slack_sink.clone();
            async move {
                sink.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&body).into_owned());
                (
                    StatusCode::OK,
                    axum::Json(json!({"ok": true, "channel": "C_LIVE", "ts": "1700.42"})),
                )
            }
        }),
    );
    let slack_task = tokio::spawn(async move {
        axum::serve(slack_listener, slack_app).await.unwrap();
    });

    struct EnvGuard(Vec<(&'static str, Option<String>)>);
    impl EnvGuard {
        fn set(entries: &[(&'static str, String)]) -> Self {
            let previous = entries
                .iter()
                .map(|(k, v)| {
                    let old = std::env::var(k).ok();
                    unsafe { std::env::set_var(k, v) };
                    (*k, old)
                })
                .collect();
            Self(previous)
        }
    }
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (k, old) in self.0.drain(..) {
                unsafe {
                    match old {
                        Some(v) => std::env::set_var(k, v),
                        None => std::env::remove_var(k),
                    }
                }
            }
        }
    }
    let _env_guard = EnvGuard::set(&[
        (
            "STUDIO_HARNESS_SERVICE_SECRET",
            Uuid::new_v4().to_string().repeat(2),
        ),
        ("STUDIO_HARNESS_URL", harness_url.clone()),
        ("STUDIO_SLACK_API_URL", slack_url.clone()),
    ]);

    // 3. Seed user, org, conversation, and browser session in real PostgreSQL.
    let alice = Uuid::new_v4();
    let conversation = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Live DLP verifier')")
        .bind(alice)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, alice).await?;
    sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$2,'conversation',$3)")
        .bind(conversation)
        .bind(org)
        .bind(alice)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, conversation, alice)
        .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation,harness_session_id,application_id,execution_tenant,execution_project,runtime_url,application_revision) VALUES($1,$2,$3,$4,'live-dlp-session','system-agent','local','system',$5,'live-dlp')")
        .bind(conversation)
        .bind(org)
        .bind(alice)
        .bind(Uuid::new_v4().to_string())
        .bind(&harness_url)
        .execute(&mut *tx)
        .await?;
    let session_token = "s".repeat(43);
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'live-csrf','smoke',now()+interval '1 hour')")
        .bind(Uuid::new_v4())
        .bind(alice)
        .bind(format!("{:x}", Sha256::digest(session_token.as_bytes())))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    // 4. Boot live Studio HTTP server on a real TCP port.
    let studio_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let studio_addr = studio_listener.local_addr()?;
    let studio_app = crate::router(state.clone());
    let studio_task = tokio::spawn(async move {
        axum::serve(studio_listener, studio_app).await.unwrap();
    });

    let cookie_name = format!(
        "studio-session-{:x}",
        Sha256::digest("http://localhost".as_bytes())
    );
    let cookie_header = format!("{}={session_token}", &cookie_name[..cookie_name.len() - 52]);
    let client = reqwest::Client::new();

    // 5. Verify LIVE HTTP stream: GET /api/v1/conversations/{id}/stream
    let stream_resp = client
        .get(format!(
            "http://{studio_addr}/api/v1/conversations/{conversation}/stream"
        ))
        .header("Cookie", &cookie_header)
        .send()
        .await?;
    assert_eq!(stream_resp.status(), StatusCode::OK);
    let live_stream_text = stream_resp.text().await?;

    // 6. Sync harness events into real PostgreSQL `conversation_events`, then verify both SQL rows
    //    and live HTTP `GET /api/v1/conversations/{id}`.
    let _synced =
        crate::integrations::conversations::history_as(&state, alice, conversation).await?;
    let history_resp = client
        .get(format!(
            "http://{studio_addr}/api/v1/conversations/{conversation}"
        ))
        .header("Cookie", &cookie_header)
        .send()
        .await?;
    assert_eq!(history_resp.status(), StatusCode::OK);
    let live_history_text = history_resp.text().await?;
    let stored_rows: Vec<String> = sqlx::query_scalar(
        "SELECT event::text FROM conversation_events WHERE conversation_id = $1 ORDER BY harness_index",
    )
    .bind(conversation)
    .fetch_all(&pool)
    .await?;
    assert!(
        !stored_rows.is_empty(),
        "transcript rows must be persisted in Postgres"
    );
    let persisted_transcript = stored_rows.join("\n");

    // 7. Verify LIVE outbound Slack HTTP POST to local mock Slack API.
    crate::chat::slack::api::post(
        "xoxb-mock-bot-token",
        "C_LIVE",
        Some("1700.1"),
        &assistant_reply,
    )
    .await?;
    let captured_slack = slack_captured.lock().unwrap().join("\n");
    let decoded_slack: String = url::form_urlencoded::parse(captured_slack.as_bytes())
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");

    // 8. Assert ALL secrets redacted and ALL ordinary outputs preserved across all four surfaces!
    for (surface, text) in [
        ("live Studio HTTP stream", live_stream_text.as_str()),
        ("live Studio HTTP history", live_history_text.as_str()),
        ("live Postgres transcript", persisted_transcript.as_str()),
        ("live outbound Slack reply", decoded_slack.as_str()),
    ] {
        for secret in [sk_key, aws_id, aws_secret] {
            assert!(
                !text.contains(secret),
                "{surface} leaked secret {secret}: {text}"
            );
        }
        assert!(
            text.contains("[redacted]"),
            "{surface} missing [redacted] marker: {text}"
        );
        for safe in [
            git_sha,
            thread_uuid,
            query_url,
            "SGVsbG8gd29ybGQsIHRoaXMgaXMgYSBiYXNlNjQgc3RyaW5nIGluIGNvZGU=",
            concat!(
                "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.",
                "eyJzdWIiOiJ0ZXN0In0.sig"
            ),
            stripe_test,
        ] {
            assert!(
                text.contains(safe),
                "{surface} corrupted ordinary text {safe}: {text}"
            );
        }
    }

    studio_task.abort();
    harness_task.abort();
    slack_task.abort();
    Ok(())
}
