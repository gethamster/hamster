//! Owning browser command and native HTTP transport; no model, repository or Run effects.
use super::*;
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, Request, StatusCode},
    routing::post,
};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

#[derive(Clone)]
struct Native {
    requests: Arc<Mutex<Vec<Value>>>,
    secret: String,
}
fn claims(native: &Native, headers: &HeaderMap) -> Value {
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::HS256);
    validation.set_issuer(&["foundry"]);
    validation.set_audience(&["adam-foundry"]);
    jsonwebtoken::decode::<Value>(
        headers["x-foundry-assertion"].to_str().unwrap(),
        &jsonwebtoken::DecodingKey::from_secret(native.secret.as_bytes()),
        &validation,
    )
    .unwrap()
    .claims
}
async fn prewarm(
    State(native): State<Native>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    let claims = claims(&native, &headers);
    let conversation = claims["conversation_id"].as_str().unwrap();
    assert_eq!(
        body["operationId"],
        format!("foundry-prewarm:{conversation}")
    );
    native
        .requests
        .lock()
        .unwrap()
        .push(json!({"kind":"prewarm","claims":claims,"body":body}));
    Json(json!({"sessionId":format!("mock-{conversation}")}))
}
async fn message(
    State(native): State<Native>,
    Path(session): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Json<Value> {
    let claims = claims(&native, &headers);
    assert_eq!(
        session,
        format!("mock-{}", claims["conversation_id"].as_str().unwrap())
    );
    native
        .requests
        .lock()
        .unwrap()
        .push(json!({"kind":"message","claims":claims,"body":body}));
    Json(json!({"sessionId":session,"accepted":true}))
}
struct Environment(Vec<(&'static str, Option<String>)>);
impl Environment {
    fn capture() -> Self {
        Self(
            [
                "FOUNDRY_ORGANIZATION_EXECUTION_JSON",
                "FOUNDRY_ADAM_SERVICE_SECRET",
                "FOUNDRY_ADAM_URL",
                "FOUNDRY_BACKEND_CREDENTIALS_JSON",
            ]
            .into_iter()
            .map(|key| (key, std::env::var(key).ok()))
            .collect(),
        )
    }
}
impl Drop for Environment {
    fn drop(&mut self) {
        for (key, value) in &self.0 {
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning browser/Pg, mocked native HTTP; zero model/Run/provider calls"]
async fn postgres_projectless_thread_message_uses_organization_native_owner() -> anyhow::Result<()>
{
    use std::str::FromStr;
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = sqlx::PgPool::connect(&url).await?;
    let schema = format!("projectless_message_{}", Uuid::new_v4().simple());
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
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(20), exercise(pool.clone())).await?;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}
async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _environment = Environment::capture();
    sqlx::migrate!().run(&pool).await?;
    let actor = Uuid::new_v4();
    let teammate = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let project = Uuid::new_v4();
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
            installation: "projectless-message-smoke".into(),
            smoke_token: Some("synthetic-isolated-token".into()),
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: None,
        }),
    };
    let mut tx = pool.begin().await?;
    for id in [actor, teammate] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Projectless synthetic teammate')")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(teammate)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Unrelated configured project','unrelated','other-tenant','other-project')").bind(project).bind(org).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3),($4,$2,$2,NULL,'thread',$3)").bind(project).bind(org).bind(actor).bind(thread).execute(&mut *tx).await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, thread, actor)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, thread, teammate)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Projectless shared work','No repository is required for conversation')").bind(thread).execute(&mut *tx).await?;
    tx.commit().await?;
    state.authz.check(teammate, org, thread, "comment").await?;
    let native = Native {
        requests: Arc::new(Mutex::new(vec![])),
        secret: Uuid::new_v4().to_string().repeat(2),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let runtime = format!("http://{}", listener.local_addr()?);
    let native_router = Router::new()
        .route("/eve/v1/session", post(prewarm))
        .route("/eve/v1/session/{id}", post(message))
        .with_state(native.clone());
    let native_task = tokio::spawn(async move {
        axum::serve(listener, native_router).await.unwrap();
    });
    unsafe {
        std::env::set_var("FOUNDRY_ORGANIZATION_EXECUTION_JSON",json!({org.to_string():{"tenantId":"organization-namespace","projectId":"organization-profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"synthetic-native-revision"}}).to_string());
        std::env::set_var("FOUNDRY_ADAM_SERVICE_SECRET", &native.secret);
        std::env::set_var("FOUNDRY_ADAM_URL", &runtime);
        std::env::set_var("FOUNDRY_BACKEND_CREDENTIALS_JSON", "{}");
    }
    let token = "p".repeat(43);
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')").bind(Uuid::new_v4()).bind(actor).bind(hex::encode(Sha256::digest(token.as_bytes()))).execute(&pool).await?;
    let app = crate::router(state.clone());
    let operation = Uuid::new_v4().to_string();
    let input = json!({"operationId":operation,"expectedVersion":1,"action":"message","payload":{"text":"Please organize this outcome before connecting a repository.","organizationId":Uuid::new_v4(),"projectId":project}});
    let (status, view) = command(&app, thread, &token, &input).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "projectless shared-thread browser message must reach the configured organization Chief"
    );
    let conversation = view["conversationId"].as_str().unwrap().parse::<Uuid>()?;
    let affinity:(Uuid,Option<Uuid>,Uuid,Option<Uuid>,String,String,String)=sqlx::query_as("SELECT org_id,project_id,thread_id,automation_grant_id,execution_tenant,execution_project,application_revision FROM agent_conversations WHERE id=$1").bind(conversation).fetch_one(&pool).await?;
    assert_eq!(
        affinity,
        (
            org,
            None,
            thread,
            None,
            "organization-namespace".into(),
            "organization-profile".into(),
            "synthetic-native-revision".into()
        )
    );
    let captured = native.requests.lock().unwrap().clone();
    assert_eq!(captured.len(), 2);
    for request in &captured {
        assert_eq!(request["claims"]["organization_id"], org.to_string());
        assert_eq!(request["claims"]["actor_id"], actor.to_string());
        assert_eq!(request["claims"]["project_id"], "organization-profile");
    }
    assert_eq!(
        captured[1]["body"]["deliveryId"],
        format!("{actor}:{operation}")
    );
    assert_eq!(
        command(&app, thread, &token, &input).await?.0,
        StatusCode::OK
    );
    assert_eq!(
        native.requests.lock().unwrap().len(),
        2,
        "same owning operation must not create/replay a native input"
    );
    let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM workspace_messages WHERE thread_id=$1),(SELECT count(*) FROM agent_conversations WHERE thread_id=$1),(SELECT count(*) FROM backend_runs WHERE thread_id=$1)").bind(thread).fetch_one(&pool).await?;
    assert_eq!(counts, (1, 1, 0));
    let thread_view = json!({"id":thread,"orgId":Uuid::new_v4(),"projectId":project});
    assert!(
        matches!(
            dispatch(
                &state,
                actor,
                &thread_view,
                "build",
                &json!({}),
                "projectless-build-denied"
            )
            .await,
            Err(AppError::Invalid(_))
        ),
        "Delivery still requires a provisioned project"
    );
    assert!(
        dispatch(
            &state,
            actor,
            &thread_view,
            "message",
            &json!({"text":"Wrong context","resourceId":project}),
            "wrong-context-denied"
        )
        .await
        .is_err(),
        "an unrelated accessible resource is not a thread discussion context"
    );
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM backend_operations WHERE action<>'agent_message'")
            .fetch_one(&pool)
            .await?;
    assert_eq!(count, 0);
    assert_eq!(native.requests.lock().unwrap().len(), 2);
    native_task.abort();
    Ok(())
}
async fn command(
    app: &Router,
    thread: Uuid,
    token: &str,
    input: &Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let cookie = format!(
        "foundry-session-{:x}",
        Sha256::digest("http://localhost".as_bytes())
    );
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/threads/{thread}/commands"))
                .header("Content-Type", "application/json")
                .header("Origin", "http://localhost")
                .header("X-Foundry-CSRF", "synthetic-csrf")
                .header(
                    "Cookie",
                    format!("{}={token}", &cookie[..cookie.len() - 52]),
                )
                .body(Body::from(input.to_string()))?,
        )
        .await?;
    let status = response.status();
    Ok((
        status,
        serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 65536).await?)?,
    ))
}
