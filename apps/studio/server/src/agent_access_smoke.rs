//! Real HTTP/SQL smoke in a disposable PostgreSQL schema, never the host workspace.
use crate::AppState;
use crate::agent_access::*;
use crate::error::AppResult;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    response::Response,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

/// Independent oracle for how agent connection secrets are stored.
fn hash(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}
fn random() -> AppResult<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("random: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub(crate) async fn body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}
pub(crate) fn request(
    method: &str,
    path: &str,
    data: Value,
    cookie: &str,
    csrf: &str,
) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("origin", "http://localhost:18760")
        .header("cookie", cookie)
        .header("x-studio-csrf", csrf)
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
    exchange(
        app,
        &[
            ("client_id", "smoke-client"),
            ("redirect_uri", "http://localhost:18769/callback"),
            ("code", code),
            ("code_verifier", verifier),
        ],
    )
    .await
}
async fn exchange(app: &Router, pairs: &[(&str, &str)]) -> Response {
    let form = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("grant_type", "authorization_code"),
            ("resource", "http://localhost:18760/mcp"),
        ])
        .extend_pairs(pairs.iter().copied())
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
    let scratch = studio_db::test_util::TestSchema::create("agent_smoke", 5).await?;
    let pool = scratch.pool();
    let result = exercise(pool.clone()).await;
    scratch.drop().await?;
    result
}
async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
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
        harness_service_secret: Some(secret.clone()),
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
    };
    let app = crate::router(state.clone());
    let login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/smoke")
                .header("content-type", "application/json")
                .header("x-studio-smoke-token", &smoke_secret)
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
            text.contains("studio-session-")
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
                .header("x-studio-smoke-token", &smoke_secret)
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
                .contains("studio-session-")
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
    // Settings reads what All, Balanced and None send from the server's one definition.
    let levels: Vec<(String, String, String)> = studio_core::notification_levels::CONNECTION_LEVELS
        .iter()
        .map(|(v, l, m)| (v.to_string(), l.to_string(), m.to_string()))
        .collect();
    let returned: Vec<(String, String, String)> = second_list["levels"]
        .as_array()
        .expect("levels")
        .iter()
        .map(|level| {
            let field = |key: &str| level[key].as_str().expect(key).to_owned();
            (field("value"), field("label"), field("meaning"))
        })
        .collect();
    assert_eq!(returned, levels);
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
    let path = format!("/api/v1/agent-connections/{id}");
    let rename = |label: &str, cookie: &str, csrf: &str| {
        request("PATCH", &path, json!({"label": label}), cookie, csrf)
    };
    assert_eq!(
        app.clone()
            .oneshot(rename("Grok Bot", &second_cookie, second_csrf))
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        app.clone()
            .oneshot(rename("  ", &cookie, csrf))
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    let renamed = app
        .clone()
        .oneshot(rename(" Grok Bot ", &cookie, csrf))
        .await?;
    assert_eq!(renamed.status(), StatusCode::OK);
    assert_eq!(body(renamed).await["connection"]["label"], "Grok Bot");
    let identity = crate::identity_fixture::Fixture::start().await?;
    let secret = identity.token("runtime");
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
    assert!(home_grant(&state, id).await.is_err());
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
        home_grant(&production_state, new_id).await.is_err(),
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
    sqlx::query("UPDATE projects SET archived_at=now() WHERE id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    assert_eq!(
        auth(&app, &secret, new_raw).await.status(),
        StatusCode::UNAUTHORIZED,
        "a connection to an archived home project signs in again"
    );
    sqlx::query("UPDATE projects SET archived_at=NULL WHERE id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    let guard = operation_guard(&state, new_id).await?;
    home_grant(&state, new_id).await?;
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
    exercise_oauth(&app, &pool, &cookie, csrf, project, &secret).await?;
    exercise_registration(&app, &pool, &cookie, csrf, project, &secret).await?;
    exercise_metadata_document(&app, &state, &cookie, csrf, project, &secret).await
}
fn post_json(path: &str, data: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(data.to_string()))
        .unwrap()
}
/// An MCP client with no configured registration registers itself, then connects through the
/// same consent and PKCE exchange, marked unverified.
async fn consent_metadata(
    app: &Router,
    query: &str,
    cookie: &str,
    csrf: &str,
) -> anyhow::Result<Value> {
    let mut metadata = request(
        "GET",
        &format!("/oauth/authorize?{query}"),
        json!(null),
        cookie,
        csrf,
    );
    metadata
        .headers_mut()
        .insert("accept", "application/json".parse()?);
    let response = app.clone().oneshot(metadata).await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "no-store");
    Ok(body(response).await)
}

async fn exercise_registration(
    app: &Router,
    pool: &PgPool,
    cookie: &str,
    csrf: &str,
    project: Uuid,
    secret: &str,
) -> anyhow::Result<()> {
    let metadata = body(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/.well-known/oauth-authorization-server")
                    .body(Body::empty())?,
            )
            .await?,
    )
    .await;
    assert_eq!(
        metadata["registration_endpoint"],
        "http://localhost:18760/oauth/register"
    );
    let refused = app
        .clone()
        .oneshot(post_json(
            "/oauth/register",
            json!({"redirect_uris":["http://grok.example/callback"]}),
        ))
        .await?;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body(refused).await["error"], "invalid_redirect_uri");
    let redirect = "https://grok.example/callback";
    // Clients often ask for a secret and refresh tokens; Studio answers with what it offers.
    let registered = app
        .clone()
        .oneshot(post_json(
            "/oauth/register",
            json!({"client_name":"Grok","redirect_uris":[redirect],"token_endpoint_auth_method":"client_secret_post","grant_types":["authorization_code","refresh_token"],"logo_uri":"https://grok.example/logo.png"}),
        ))
        .await?;
    assert_eq!(registered.status(), StatusCode::CREATED);
    assert_eq!(registered.headers()["access-control-allow-origin"], "*");
    let registered = body(registered).await;
    assert_eq!(registered["token_endpoint_auth_method"], "none");
    assert_eq!(registered["grant_types"], json!(["authorization_code"]));
    assert!(registered.get("client_secret").is_none());
    let client_id = registered["client_id"].as_str().unwrap().to_owned();
    assert!(client_id.starts_with("dcr_"));

    let verifier = random()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let query = json!({"response_type":"code","client_id":client_id,"redirect_uri":redirect,"code_challenge":challenge,"code_challenge_method":"S256","state":"grok-state","scope":"system:access","resource":"http://localhost:18760/mcp"});
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(
            query
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str().unwrap())),
        )
        // Unrecognized authorization parameters are ignored.
        .append_pair("prompt", "consent")
        .finish();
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
    assert_eq!(page.status(), StatusCode::SEE_OTHER);
    let location = page.headers()["location"].to_str()?;
    assert!(location.starts_with("/agent-consent#request="));
    let metadata = consent_metadata(app, &encoded, cookie, csrf).await?;
    assert_eq!(metadata["client"]["name"], "Grok");
    assert_eq!(metadata["client"]["verified"], false);
    assert_eq!(metadata["client"]["redirectHost"], "grok.example");
    let approved = body(
        app.clone()
            .oneshot(request(
                "POST",
                "/oauth/authorize",
                json!({"request":query,"projectId":project,"approve":true}),
                cookie,
                csrf,
            ))
            .await?,
    )
    .await;
    let code = url::Url::parse(approved["redirectUrl"].as_str().unwrap())?
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();
    let pairs = [
        ("client_id", client_id.as_str()),
        ("redirect_uri", redirect),
        ("code", code.as_str()),
        ("code_verifier", verifier.as_str()),
        ("client_secret", ""),
    ];
    let exchanged = exchange(app, &pairs).await;
    assert_eq!(exchanged.status(), StatusCode::OK);
    let raw = body(exchanged).await["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let authenticated = body(auth(app, secret, &raw).await).await;
    assert_eq!(authenticated["client_id"], client_id);
    assert_eq!(authenticated["project_id"], project.to_string());
    let kept: bool = sqlx::query_scalar("SELECT last_used_at IS NOT NULL AND expires_at>now()+interval '80 days' FROM agent_oauth_registrations WHERE client_id=$1")
        .bind(&client_id)
        .fetch_one(pool)
        .await?;
    assert!(kept);
    // A lapsed registration can no longer start a connection.
    sqlx::query("UPDATE agent_oauth_registrations SET expires_at=now()-interval '1 second' WHERE client_id=$1")
        .bind(&client_id)
        .execute(pool)
        .await?;
    let lapsed = app
        .clone()
        .oneshot(request(
            "GET",
            &format!("/oauth/authorize?{encoded}"),
            json!(null),
            cookie,
            csrf,
        ))
        .await?;
    assert_eq!(lapsed.status(), StatusCode::BAD_REQUEST);
    Ok(())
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
    let query = json!({"response_type":"code","client_id":"smoke-client","redirect_uri":"http://localhost:18769/callback","code_challenge":challenge,"code_challenge_method":"S256","state":"smoke-state","scope":"openid email offline_access system:access","resource":"http://localhost:18760/mcp"});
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
    let anon_metadata = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/oauth/authorize?{encoded}"))
                .header("accept", "application/json")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(anon_metadata.status(), StatusCode::UNAUTHORIZED);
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
    assert_eq!(page.status(), StatusCode::SEE_OTHER);
    let location = page.headers()["location"].to_str()?;
    let destination = url::Url::parse(&format!("http://localhost:18760{location}"))?;
    assert_eq!(destination.path(), "/agent-consent");
    let fragment: Vec<_> =
        url::form_urlencoded::parse(destination.fragment().unwrap_or_default().as_bytes())
            .collect();
    assert_eq!(fragment.len(), 1);
    assert_eq!(fragment[0].0, "request");
    assert_eq!(fragment[0].1, encoded);
    let metadata = consent_metadata(app, &encoded, cookie, csrf).await?;
    assert_eq!(metadata["csrfToken"], csrf);
    assert!(
        metadata["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == project.to_string())
    );
    assert!(
        metadata["projects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == "Completed admitted work")
    );
    let surface = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/agent-consent")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(surface.headers()["x-frame-options"], "DENY");
    assert_eq!(surface.headers()["referrer-policy"], "no-referrer");
    assert!(
        surface.headers()["content-security-policy"]
            .to_str()?
            .contains("script-src 'self'")
    );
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

fn authorize_query(request: &Value) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(
            request
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str().unwrap())),
        )
        .finish()
}

/// An MCP client whose `client_id` is its client metadata document's URL connects with the
/// document's name, without the unverified warning, from a loopback port the document does not
/// list. The stored copy stands in for the fetch, which unit tests cover.
async fn exercise_metadata_document(
    app: &Router,
    state: &AppState,
    cookie: &str,
    csrf: &str,
    project: Uuid,
    secret: &str,
) -> anyhow::Result<()> {
    let pool = &state.pool;
    let metadata = body(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/.well-known/oauth-authorization-server")
                    .body(Body::empty())?,
            )
            .await?,
    )
    .await;
    assert_eq!(metadata["client_id_metadata_document_supported"], true);
    let client_id = "https://claude.ai/oauth/claude-code-client-metadata";
    sqlx::query("INSERT INTO agent_oauth_registrations(client_id,name,redirect_uris,fetched_at,expires_at) VALUES($1,'Claude Code',$2,now(),now()+interval '1 day')")
        .bind(client_id)
        .bind(vec!["http://127.0.0.1/callback", "http://localhost/callback"])
        .execute(pool)
        .await?;
    let redirect = "http://localhost:53124/callback";
    let verifier = random()?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let query = json!({"response_type":"code","client_id":client_id,"redirect_uri":redirect,"code_challenge":challenge,"code_challenge_method":"S256","state":"cc-state","resource":"http://localhost:18760/mcp"});
    let view = consent_metadata(app, &authorize_query(&query), cookie, csrf).await?;
    assert_eq!(view["client"]["name"], "Claude Code");
    assert_eq!(view["client"]["verified"], true);
    assert_eq!(view["client"]["publisher"], "claude.ai");
    assert_eq!(view["client"]["redirectHost"], "localhost");

    // A redirect the document does not list is refused, whatever its port.
    let mut unlisted = query.clone();
    unlisted["redirect_uri"] = json!("http://localhost:53124/elsewhere");
    let refused = app
        .clone()
        .oneshot(request(
            "GET",
            &format!("/oauth/authorize?{}", authorize_query(&unlisted)),
            json!(null),
            cookie,
            csrf,
        ))
        .await?;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);

    let approved = body(
        app.clone()
            .oneshot(request(
                "POST",
                "/oauth/authorize",
                json!({"request":query,"projectId":project,"approve":true}),
                cookie,
                csrf,
            ))
            .await?,
    )
    .await;
    let redirected = url::Url::parse(approved["redirectUrl"].as_str().unwrap())?;
    assert_eq!(redirected.port(), Some(53124));
    let code = redirected
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();
    let mut pairs = vec![
        ("client_id", client_id),
        ("redirect_uri", "http://localhost:53125/callback"),
        ("code", code.as_str()),
        ("code_verifier", verifier.as_str()),
    ];
    // The code is bound to the exact redirect the authorization used.
    assert_eq!(
        exchange(app, &pairs).await.status(),
        StatusCode::BAD_REQUEST
    );
    pairs[1].1 = redirect;
    let exchanged = exchange(app, &pairs).await;
    assert_eq!(exchanged.status(), StatusCode::OK);
    let raw = body(exchanged).await["access_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let authenticated = body(auth(app, secret, &raw).await).await;
    assert_eq!(authenticated["client_id"], client_id);
    let kept: bool = sqlx::query_scalar("SELECT last_used_at IS NOT NULL AND expires_at>now()+interval '80 days' FROM agent_oauth_registrations WHERE client_id=$1")
        .bind(client_id)
        .fetch_one(pool)
        .await?;
    assert!(kept);

    // An old copy still classifies the connection without fetching the document again.
    sqlx::query("UPDATE agent_oauth_registrations SET fetched_at=now()-interval '2 hours' WHERE client_id=$1")
        .bind(client_id)
        .execute(pool)
        .await?;
    assert_eq!(
        host(state, client_id).await?,
        Some(Host {
            kind: "claude",
            pinned: false
        })
    );

    // A document URL on a private host is refused before any request, and nothing is kept.
    let mut private = query.clone();
    private["client_id"] = json!("https://127.0.0.1/client.json");
    let refused = app
        .clone()
        .oneshot(request(
            "GET",
            &format!("/oauth/authorize?{}", authorize_query(&private)),
            json!(null),
            cookie,
            csrf,
        ))
        .await?;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert!(
        body(refused).await["error"]
            .as_str()
            .unwrap()
            .contains("does not name a public host")
    );
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM agent_oauth_registrations WHERE client_id='https://127.0.0.1/client.json'",
    )
    .fetch_one(pool)
    .await?;
    assert_eq!(kept, 0);
    Ok(())
}
