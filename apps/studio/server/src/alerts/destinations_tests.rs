use super::*;
use axum::{
    body::Bytes,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use std::sync::{Arc, Mutex};

fn input() -> Input {
    Input {
        id: Uuid::new_v4(),
        name: "Operations bot".into(),
        url: "https://example.com/notify".into(),
        headers: BTreeMap::from([("X-Api-Key".into(), "test-key".into())]),
        body_template: Some(json!({"text":"{{summary}}","value":"{{value}}"})),
        signing_secret: None,
    }
}

fn target(template: Option<Value>) -> Target {
    Target {
        url: "https://example.com/notify".into(),
        revision: 1,
        secret: Secret::parse(&format!("whsec_{}", STANDARD.encode([5u8; 32]))).unwrap(),
        headers: vec![],
        body_template: template,
    }
}

#[test]
fn validates_headers_and_templates_without_leaking_values() {
    assert!(validate(&input(), &Sender::default()).is_ok());
    for name in [
        "Host",
        "Cookie",
        "Content-Length",
        "X-Forwarded-For",
        "Webhook-Signature",
        "Proxy-Authorization",
    ] {
        let value = Input {
            headers: BTreeMap::from([(name.into(), "private-key".into())]),
            ..input()
        };
        let error = validate(&value, &Sender::default())
            .unwrap_err()
            .to_string();
        assert!(!error.contains("private-key"));
    }
    let value = Input {
        headers: BTreeMap::from([("X-Key".into(), "bad\r\nheader".into())]),
        ..input()
    };
    assert!(validate(&value, &Sender::default()).is_err());
    let value = Input {
        body_template: Some(json!({"text":"{{secret}}"})),
        ..input()
    };
    assert!(validate(&value, &Sender::default()).is_err());
    let value = Input {
        url: "http://127.0.0.1/".into(),
        ..input()
    };
    assert!(validate(&value, &Sender::default()).is_err());
}

#[test]
fn renders_typed_tokens_and_escapes_json_content() {
    let payload = json!({"summary":"bad \"message\"\nline","value":42,"status":"firing","alert":{"id":"a"},"event":"alert.firing"});
    let rendered: Value = serde_json::from_slice(
        &body(
            &target(Some(
                json!({"text":"Notice {{summary}}","number":"{{value}}","detail":"{{alert}}"}),
            )),
            &payload,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(rendered["text"], "Notice bad \"message\"\nline");
    assert_eq!(rendered["number"], 42);
    assert_eq!(rendered["detail"], json!({"id":"a"}));
    assert_eq!(
        serde_json::from_slice::<Value>(&body(&target(None), &payload).unwrap()).unwrap(),
        payload
    );
}

#[tokio::test]
async fn custom_api_receives_exact_json_headers_and_stable_id() {
    type Seen = Arc<Mutex<Option<(HeaderMap, Vec<u8>)>>>;
    let seen: Seen = Arc::new(Mutex::new(None));
    let received = seen.clone();
    let app = Router::new().route(
        "/api/bot",
        post(move |headers: HeaderMap, body: Bytes| {
            let received = received.clone();
            async move {
                *received.lock().unwrap() = Some((headers, body.to_vec()));
                StatusCode::ACCEPTED
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/bot", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let target = target(Some(json!({"message":"{{summary}}"})));
    let bytes = body(&target, &json!({"summary":"Queue stalled"})).unwrap();
    let result = Sender::loopback()
        .raw_deliver_if(
            &url,
            "stable-alert-id",
            &target.secret,
            &[("X-Api-Key", "private-test-key")],
            &bytes,
            &|| async { Ok(true) },
        )
        .await;
    assert_eq!(result, Some(Delivery::Delivered));
    let (headers, received) = seen.lock().unwrap().clone().unwrap();
    assert_eq!(headers["x-api-key"], "private-test-key");
    assert_eq!(headers["webhook-id"], "stable-alert-id");
    assert_eq!(received, bytes);
    assert!(headers.contains_key("webhook-signature"));
    assert_eq!(
        headers["webhook-signature"],
        target.secret.sign(
            "stable-alert-id",
            headers["webhook-timestamp"]
                .to_str()
                .unwrap()
                .parse()
                .unwrap(),
            &received
        )
    );
    server.abort();
}

#[tokio::test]
async fn changed_destination_cancels_before_network_request() {
    let target = target(None);
    let result = Sender::loopback()
        .raw_deliver_if(
            "http://127.0.0.1:9/api",
            "event",
            &target.secret,
            &[],
            b"{}",
            &|| async { Ok(false) },
        )
        .await;
    assert_eq!(result, None);
}

async fn state(pool: PgPool) -> AppState {
    if std::env::var_os("STUDIO_HARNESS_SERVICE_SECRET").is_none() {
        unsafe {
            std::env::set_var(
                "STUDIO_HARNESS_SERVICE_SECRET",
                "isolated-studio-test-secret-for-column-sealing",
            );
        }
    }
    AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse().unwrap(),
            database_url: "test-only".into(),
            public_origin: "http://localhost".into(),
            web_dir: "/nonexistent".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: Some("bot-http-test".into()),
            installation: "alerts-test".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool).await.unwrap()),
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_destination_crud_keeps_owner_secrets_and_retry_identity() -> anyhow::Result<()> {
    studio_db::test_util::isolated("bot_destination", |pool| async move {
        let owner = Uuid::new_v4();
        let other = Uuid::new_v4();
        for id in [owner, other] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Bot owner')")
                .bind(id)
                .execute(&pool)
                .await?;
        }
        let state = state(pool.clone()).await;
        let value = input();
        let id = value.id;
        save(&state, owner, value, false).await?;
        let mut same = input();
        same.id = id;
        save(&state, owner, same, false).await?;
        assert_eq!(load(&state, owner, id).await?.unwrap().revision, 1);
        assert!(load(&state, other, id).await?.is_none());
        assert!(authorize(&state, other, id).await.is_err());
        let view = list_for(&pool, owner).await?;
        let serialized = serde_json::to_string(&view)?;
        assert!(!serialized.contains("test-key"));
        assert!(!serialized.contains("whsec_"));
        assert!(!serialized.contains("/notify"));
        assert_eq!(view[0]["host"], "example.com");
        assert_eq!(view[0]["headerNames"], json!(["X-Api-Key"]));
        let mut changed = input();
        changed.id = id;
        changed.name = "Changed".into();
        assert!(save(&state, owner, changed, false).await.is_err());
        let mut replacement = input();
        replacement.id = id;
        replacement.name = "Changed".into();
        save(&state, owner, replacement, true).await?;
        assert!(!current(&pool, owner, id, 1).await?);
        assert!(current(&pool, owner, id, 2).await?);
        let mut foreign=input(); foreign.id=id;
        assert!(matches!(save(&state,other,foreign,true).await,Err(AppError::NotFound)));
        let org=Uuid::new_v4();let project=Uuid::new_v4();let alert=Uuid::new_v4();
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Test org',$2)").bind(org).bind(org.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Test project',$3)").bind(project).bind(org).bind(project.to_string()).execute(&pool).await?;
        sqlx::query("INSERT INTO telemetry_alerts(id,actor_id,org_id,project_id,definition,enabled) VALUES($1,$2,$3,$4,$5,true)")
            .bind(alert).bind(owner).bind(org).bind(project).bind(json!({"destinationId":id})).execute(&pool).await?;
        assert!(matches!(remove(State(state.clone()),CurrentUser {user_id:owner,session_id:Uuid::new_v4()},Path(id)).await,Err(AppError::Conflict(_))));
        sqlx::query("DELETE FROM telemetry_alerts WHERE id=$1").bind(alert).execute(&pool).await?;
        let denied = remove(
            State(state.clone()),
            CurrentUser {
                user_id: other,
                session_id: Uuid::new_v4(),
            },
            Path(id),
        )
        .await;
        assert!(matches!(denied, Err(AppError::NotFound)));
        remove(
            State(state.clone()),
            CurrentUser {
                user_id: owner,
                session_id: Uuid::new_v4(),
            },
            Path(id),
        )
        .await?;
        assert!(load(&state, owner, id).await?.is_none());
        Ok(())
    })
    .await
}

#[test]
fn inserted_content_is_not_interpreted_as_template_code() {
    let rendered = render(
        &json!("Notice {{summary}}"),
        &json!({"summary":"{{value}}","value":123}),
        0,
    )
    .unwrap();
    assert_eq!(rendered, "Notice {{value}}");
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_routes_require_session_csrf_and_return_redacted_configuration()
-> anyhow::Result<()> {
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;
    studio_db::test_util::isolated("bot_destination_http", |pool| async move {
        let mut state=state(pool).await;
        Arc::make_mut(&mut state.config).smoke_token=Some("bot-destination-http-smoke-token-32chars".into());
        let app=crate::router(state);
        let login=app.clone().oneshot(Request::builder().method("POST").uri("/auth/smoke")
            .header("content-type","application/json").header("x-studio-smoke-token","bot-destination-http-smoke-token-32chars")
            .body(Body::from(json!({"identity":"bot-destination-http"}).to_string()))?).await?;
        assert_eq!(login.status(),StatusCode::OK);
        let cookie=login.headers().get_all("set-cookie").iter().find_map(|value| {
            let text=value.to_str().ok()?;text.contains("studio-session-").then(||text.split(';').next().unwrap().to_owned())
        }).unwrap();
        let session=app.clone().oneshot(Request::builder().uri("/auth/session").header("cookie",&cookie).body(Body::empty())?).await?;
        assert_eq!(session.status(),StatusCode::OK);
        let session:Value=serde_json::from_slice(&to_bytes(session.into_body(),65536).await?)?;
        let csrf=session["csrfToken"].as_str().unwrap();
        let id=Uuid::new_v4();
        let payload=json!({"id":id,"name":"Ops","url":"https://example.com/private?key=hidden","headers":{"X-Api-Key":"secret"}});
        let make=|authorized:bool,csrf_header:bool| {
            let mut request=Request::builder().method("POST").uri("/api/v1/alert-destinations").header("content-type","application/json").header("origin","http://localhost");
            if authorized {request=request.header("cookie",&cookie);}
            if csrf_header {request=request.header("x-studio-csrf",csrf);}
            request.body(Body::from(payload.to_string())).unwrap()
        };
        assert_eq!(app.clone().oneshot(make(false,true)).await?.status(),StatusCode::UNAUTHORIZED);
        assert_eq!(app.clone().oneshot(make(true,false)).await?.status(),StatusCode::FORBIDDEN);
        let response=app.clone().oneshot(make(true,true)).await?;
        assert_eq!(response.status(),StatusCode::OK);
        let body=to_bytes(response.into_body(),65536).await?;
        let text=std::str::from_utf8(&body)?;
        assert!(!text.contains("hidden")); assert!(!text.contains("secret"));
        assert!(text.contains("example.com"));
        Ok(())
    }).await
}

#[test]
fn embedded_object_serializes_as_data() {
    let rendered = render(
        &json!("Details: {{alert}}"),
        &json!({"alert":{"name":"{{value}}"},"value":123}),
        0,
    )
    .unwrap();
    assert_eq!(rendered, "Details: {\"name\":\"{{value}}\"}");
}

#[test]
fn repeated_template_values_stay_within_payload_bound() {
    let template = json!(["{{summary}}", "{{summary}}", "{{summary}}"]);
    let payload = json!({"summary":"x".repeat(100_000)});
    assert!(render(&template, &payload, 0).is_err());
}
