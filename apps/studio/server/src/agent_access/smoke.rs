//! Real HTTP/SQL smoke in a disposable PostgreSQL schema, never the host workspace.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    response::Response,
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::sync::Arc;
use tower::ServiceExt;

async fn body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}
fn request(method: &str, path: &str, data: Value, cookie: &str, csrf: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("origin", "http://localhost:18760")
        .header("cookie", cookie)
        .header("x-foundry-csrf", csrf)
        .body(Body::from(data.to_string()))
        .unwrap()
}
async fn auth(app: &Router, secret: &str, token: &str) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/agent-access/authenticate")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {secret}"))
                .body(Body::from(json!({"token":token}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap()
}
async fn token(app: &Router, code: &str, verifier: &str) -> Response {
    let form = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("grant_type", "authorization_code"),
            ("client_id", "smoke-client"),
            ("redirect_uri", "http://localhost:18769/callback"),
            ("code", code),
            ("code_verifier", verifier),
            ("resource", "http://localhost:18761/mcp"),
        ])
        .finish();
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/oauth/token")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(form))
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_agent_access_smoke() -> anyhow::Result<()> {
    let database = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&database).await?;
    let schema = format!("agent_smoke_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let search_path = format!("SET search_path TO {schema}");
    let pool = PgPoolOptions::new()
        .max_connections(5)
        .after_connect(move |conn, _| {
            let command = search_path.clone();
            Box::pin(async move {
                sqlx::query(&command).execute(conn).await?;
                Ok(())
            })
        })
        .connect(&database)
        .await?;
    let result = exercise(pool.clone()).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}
async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    sqlx::migrate!().run(&pool).await?;
    let secret = random()?;
    let smoke_secret = random()?;
    let config = crate::config::Config {
        local_auth: Default::default(),
        federation: Default::default(),
        bind: "127.0.0.1:18760".parse()?,
        database_url: "test-only".into(),
        public_origin: "http://localhost:18760".into(),
        web_dir: "/nonexistent".into(),
        google_client_id: None,
        google_client_secret: None,
        bootstrap_subject: None,
        installation: "agent-smoke".into(),
        smoke_token: Some(smoke_secret.clone()),
        local_container: false,
        agent_mcp_url: Some("http://localhost:18761/mcp".into()),
        adam_service_secret: Some(secret.clone()),
        agent_oauth_clients: vec![OAuthClient {
            client_id: "smoke-client".into(),
            name: "Smoke client".into(),
            provider: "other".into(),
            redirect_uris: vec!["http://localhost:18769/callback".into()],
        }],
    };
    validate_config(&config)?;
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(config),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool.clone()).await?),
    };
    let app = crate::router(state.clone());
    let login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/smoke")
                .header("content-type", "application/json")
                .header("x-foundry-smoke-token", &smoke_secret)
                .body(Body::from(
                    json!({"identity":"agent-smoke-owner"}).to_string(),
                ))?,
        )
        .await?;
    assert_eq!(login.status(), StatusCode::OK);
    let cookie = login
        .headers()
        .get_all("set-cookie")
        .iter()
        .find_map(|v| {
            let text = v.to_str().ok()?;
            text.contains("foundry-session-")
                .then(|| text.split(';').next().unwrap().to_owned())
        })
        .unwrap();
    let session = body(
        app.clone()
            .oneshot(request("GET", "/auth/session", json!(null), &cookie, ""))
            .await?,
    )
    .await;
    let csrf = session["csrfToken"].as_str().unwrap();
    let actor: Uuid = session["user"]["id"].as_str().unwrap().parse()?;
    let org: Uuid = session["organizations"][0]["id"]
        .as_str()
        .unwrap()
        .parse()?;
    let project = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Smoke project','agent-smoke')",
    )
    .bind(project)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&pool).await?;
    let create = json!({"projectId":project,"clientId":"other","label":"Local MCP"});
    assert_eq!(
        app.clone()
            .oneshot(request(
                "POST",
                "/api/v1/agent-connections",
                create.clone(),
                &cookie,
                ""
            ))
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let created = app
        .clone()
        .oneshot(request(
            "POST",
            "/api/v1/agent-connections",
            create,
            &cookie,
            csrf,
        ))
        .await?;
    assert_eq!(created.status(), StatusCode::CREATED);
    let created = body(created).await;
    let id: Uuid = created["connection"]["id"].as_str().unwrap().parse()?;
    let second = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/smoke")
                .header("content-type", "application/json")
                .header("x-foundry-smoke-token", &smoke_secret)
                .body(Body::from(
                    json!({"identity":"agent-smoke-teammate"}).to_string(),
                ))?,
        )
        .await?;
    let second_cookie = second
        .headers()
        .get_all("set-cookie")
        .iter()
        .find_map(|v| {
            let value = v.to_str().ok()?;
            value
                .contains("foundry-session-")
                .then(|| value.split(';').next().unwrap().to_owned())
        })
        .unwrap();
    let second_session = body(
        app.clone()
            .oneshot(request(
                "GET",
                "/auth/session",
                json!(null),
                &second_cookie,
                "",
            ))
            .await?,
    )
    .await;
    let second_csrf = second_session["csrfToken"].as_str().unwrap();
    let second_list = body(
        app.clone()
            .oneshot(request(
                "GET",
                "/api/v1/agent-connections",
                json!(null),
                &second_cookie,
                second_csrf,
            ))
            .await?,
    )
    .await;
    assert_eq!(second_list["connections"], json!([]));
    assert_eq!(
        app.clone()
            .oneshot(request(
                "DELETE",
                &format!("/api/v1/agent-connections/{id}"),
                json!(null),
                &second_cookie,
                second_csrf
            ))
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    let raw = created["token"].as_str().unwrap();
    assert_eq!(created["connection"]["status"], "pending");
    let stored: String = sqlx::query_scalar("SELECT token_hash FROM agent_connections WHERE id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await?;
    assert_ne!(stored, raw);
    assert_eq!(stored, hash(raw));
    assert_eq!(
        auth(&app, "wrong", raw).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(auth(&app, &secret, raw).await.status(), StatusCode::OK);
    let listed = body(
        app.clone()
            .oneshot(request(
                "GET",
                "/api/v1/agent-connections",
                json!(null),
                &cookie,
                csrf,
            ))
            .await?,
    )
    .await;
    assert_eq!(listed["connections"][0]["status"], "connected");
    assert!(!listed.to_string().contains(raw));
    let rotated = body(
        app.clone()
            .oneshot(request(
                "POST",
                &format!("/api/v1/agent-connections/{id}/reconnect"),
                json!({}),
                &cookie,
                csrf,
            ))
            .await?,
    )
    .await;
    let new_raw = rotated["token"].as_str().unwrap();
    let new_id: Uuid = rotated["connection"]["id"].as_str().unwrap().parse()?;
    assert_ne!(id, new_id);
    assert!(active_grant(&state, id).await.is_err());
    assert_eq!(
        auth(&app, &secret, raw).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(auth(&app, &secret, new_raw).await.status(), StatusCode::OK);
    let production_state = AppState {
        config: Arc::new(crate::config::Config {
            smoke_token: None,
            local_container: false,
            ..(*state.config).clone()
        }),
        ..state.clone()
    };
    assert!(
        active_grant(&production_state, new_id).await.is_err(),
        "smoke grants cannot survive disabling smoke mode"
    );
    sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(actor)
        .execute(&pool)
        .await?;
    assert_eq!(
        auth(&app, &secret, new_raw).await.status(),
        StatusCode::FORBIDDEN
    );
    sqlx::query("UPDATE memberships SET active=true WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(actor)
        .execute(&pool)
        .await?;
    let guard = operation_guard(&state, new_id).await?;
    active_grant(&state, new_id).await?;
    let revoke_request = request(
        "DELETE",
        &format!("/api/v1/agent-connections/{new_id}"),
        json!(null),
        &cookie,
        csrf,
    );
    let revoke_app = app.clone();
    let mut pending = tokio::spawn(async move { revoke_app.oneshot(revoke_request).await });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut pending)
            .await
            .is_err(),
        "revocation must wait for an admitted operation"
    );
    sqlx::query("UPDATE projects SET name='Completed admitted work' WHERE id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    guard.commit().await?;
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(5), pending)
            .await???
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        auth(&app, &secret, new_raw).await.status(),
        StatusCode::UNAUTHORIZED
    );
    exercise_oauth(&app, &pool, &cookie, csrf, project, &secret).await
}
async fn exercise_oauth(
    app: &Router,
    pool: &PgPool,
    cookie: &str,
    csrf: &str,
    project: Uuid,
    secret: &str,
) -> anyhow::Result<()> {
    for method in ["HEAD", "OPTIONS"] {
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri("/.well-known/oauth-authorization-server")
                    .body(Body::empty())?,
            )
            .await?;
        assert!(response.status().is_success());
        assert_eq!(response.headers()["access-control-allow-origin"], "*");
    }
    let preflight = app
        .clone()
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/oauth/token")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
    assert_eq!(preflight.headers()["access-control-allow-origin"], "*");
    let verifier = random()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let query = json!({"response_type":"code","client_id":"smoke-client","redirect_uri":"http://localhost:18769/callback","code_challenge":challenge,"code_challenge_method":"S256","state":"smoke-state","scope":"system:access","resource":"http://localhost:18761/mcp"});
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(
            query
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str().unwrap())),
        )
        .finish();
    let anon = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/oauth/authorize?{encoded}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);
    let page = app
        .clone()
        .oneshot(request(
            "GET",
            &format!("/oauth/authorize?{encoded}"),
            json!(null),
            cookie,
            csrf,
        ))
        .await?;
    assert_eq!(page.status(), StatusCode::OK);
    let html = String::from_utf8(to_bytes(page.into_body(), 1024 * 1024).await?.to_vec())?;
    assert!(html.contains("Completed admitted work"));
    assert!(html.contains("Signed in as"));
    let bad = {
        let mut value = query.clone();
        value["redirect_uri"] = json!("https://attacker.example/callback");
        value
    };
    assert_eq!(
        app.clone()
            .oneshot(request(
                "POST",
                "/oauth/authorize",
                json!({"request":bad,"projectId":project,"approve":true}),
                cookie,
                csrf
            ))
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    let consent = json!({"request":query,"projectId":project,"approve":true});
    let approved = body(
        app.clone()
            .oneshot(request(
                "POST",
                "/oauth/authorize",
                consent.clone(),
                cookie,
                csrf,
            ))
            .await?,
    )
    .await;
    let redirect = url::Url::parse(approved["redirectUrl"].as_str().unwrap())?;
    assert!(
        redirect
            .query_pairs()
            .any(|(k, v)| k == "state" && v == "smoke-state")
    );
    let code = redirect
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();
    assert_eq!(
        token(app, &code, &random()?).await.status(),
        StatusCode::BAD_REQUEST
    );
    let exchanged = token(app, &code, &verifier).await;
    assert_eq!(exchanged.status(), StatusCode::OK);
    let exchanged = body(exchanged).await;
    assert_eq!(
        token(app, &code, &verifier).await.status(),
        StatusCode::BAD_REQUEST
    );
    let raw = exchanged["access_token"].as_str().unwrap();
    let authenticated = body(auth(app, secret, raw).await).await;
    assert_eq!(authenticated["project_id"], project.to_string());
    assert_eq!(authenticated["client_id"], "smoke-client");
    sqlx::query(
        "UPDATE agent_connections SET expires_at=now()-interval '1 second' WHERE token_hash=$1",
    )
    .bind(hash(raw))
    .execute(pool)
    .await?;
    assert_eq!(
        auth(app, secret, raw).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let expired = body(
        app.clone()
            .oneshot(request("POST", "/oauth/authorize", consent, cookie, csrf))
            .await?,
    )
    .await;
    let code = url::Url::parse(expired["redirectUrl"].as_str().unwrap())?
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();
    sqlx::query("UPDATE agent_authorization_codes SET expires_at=now()-interval '1 second' WHERE code_hash=$1").bind(hash(&code)).execute(pool).await?;
    assert_eq!(
        token(app, &code, &verifier).await.status(),
        StatusCode::BAD_REQUEST
    );
    Ok(())
}
