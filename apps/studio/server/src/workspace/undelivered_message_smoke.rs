//! A thread message sent while the project's Chief workspace is being replaced: real
//! browser command, projection and Pg; the workspace's agent route is a local mock. The
//! member retries it, and retries again while a resend is still being delivered.
use crate::AppState;
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::{Request, StatusCode},
    routing::post,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
use uuid::Uuid;

const SANDBOX: &str = "chief-workspace";

/// The mock agent: what it received, and whether message deliveries may finish.
#[derive(Clone)]
struct Agent {
    received: Arc<Mutex<Vec<Value>>>,
    open: tokio::sync::watch::Receiver<bool>,
}

async fn prewarm(State(agent): State<Agent>, Json(body): Json<Value>) -> Json<Value> {
    agent
        .received
        .lock()
        .unwrap()
        .push(json!({"kind":"prewarm","body":body}));
    Json(json!({"sessionId":"workspace-session"}))
}

async fn message(
    State(agent): State<Agent>,
    Path(session): Path<String>,
    Json(body): Json<Value>,
) -> Json<Value> {
    agent
        .received
        .lock()
        .unwrap()
        .push(json!({"kind":"message","body":body}));
    let mut open = agent.open.clone();
    let _ = open.wait_for(|open| *open).await;
    Json(json!({"sessionId":session,"accepted":true}))
}

struct Environment(Vec<(&'static str, Option<String>)>);
impl Environment {
    fn capture() -> Self {
        Self(
            [
                "STUDIO_ORGANIZATION_EXECUTION_JSON",
                "STUDIO_HARNESS_SERVICE_SECRET",
                "STUDIO_HARNESS_URL",
                "STUDIO_BACKEND_CREDENTIALS_JSON",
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
#[ignore = "isolated TEST_DATABASE_URL; real browser command and Pg, mocked workspace route; no model calls"]
async fn postgres_a_message_sent_while_the_workspace_is_replaced_shows_undelivered_and_retries()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("undelivered_message", 8).await?;
    let pool = scratch.pool();
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(30), exercise(pool.clone())).await?;
    scratch.drop().await?;
    result
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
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
            installation: "undelivered-message-smoke".into(),
            smoke_token: Some("synthetic-isolated-token".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };
    let actor = Uuid::new_v4();
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Synthetic member')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Workspace project','workspace-project')").bind(project).bind(org).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3),($4,$2,$1,$1,'thread',$3)").bind(project).bind(org).bind(actor).bind(thread).execute(&mut *tx).await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, thread, actor)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Feature request','Add an export button')").bind(thread).execute(&mut *tx).await?;
    // The lifecycle owner activated a replacement generation; it is not ready yet.
    sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation,sandbox_id,sandbox_name) VALUES($1,$2,'starting',2,'replacement',$3)").bind(project).bind(org).bind(SANDBOX).execute(&mut *tx).await?;
    tx.commit().await?;

    let received = Arc::new(Mutex::new(vec![]));
    let (gate, open) = tokio::sync::watch::channel(true);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let agent = Router::new()
        .route(
            &format!("/sandboxes/{SANDBOX}/eve/v1/session"),
            post(prewarm),
        )
        .route(
            &format!("/sandboxes/{SANDBOX}/eve/v1/session/{{id}}"),
            post(message),
        )
        .with_state(Agent {
            received: received.clone(),
            open,
        });
    let agent_task = tokio::spawn(async move {
        axum::serve(listener, agent).await.unwrap();
    });
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON",json!({org.to_string():{"tenantId":"organization-namespace","projectId":"organization-profile","runtimeUrl":base,"applicationId":"system-agent","revision":"synthetic-native-revision"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(40));
        std::env::set_var("STUDIO_HARNESS_URL", &base);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    let token = "u".repeat(43);
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')").bind(Uuid::new_v4()).bind(actor).bind(hex::encode(Sha256::digest(token.as_bytes()))).execute(&pool).await?;
    let app = crate::router(state.clone());
    let commands = format!("/api/v1/threads/{thread}/commands");
    let operation = Uuid::new_v4().to_string();
    let text = "Please add an export button to the report page.";
    let send = json!({"operationId":operation,"expectedVersion":1,"action":"message","payload":{"text":text}});

    // Sent while the workspace is being replaced: the agent receives nothing.
    let (status, refused) = call(&app, "POST", &commands, &token, Some(&send)).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{refused}");
    assert_eq!(
        refused["error"],
        "Chief's workspace is starting. This takes about 10 seconds, or a few minutes if it was stopped."
    );
    assert_eq!(
        refused["stored"], true,
        "the answer says the message is in the thread"
    );
    // The sender's page sends the same message again until the workspace is there.
    assert_eq!(refused["code"], "workspace_starting", "{refused}");
    for _ in 0..2 {
        let (status, again) = call(&app, "POST", &commands, &token, Some(&send)).await?;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{again}");
        assert_eq!(again, refused, "a repeat gets the same answer");
    }
    assert!(received.lock().unwrap().is_empty());

    // The message stays in the thread, and the thread says that Chief did not receive it.
    let (_, view) = call(
        &app,
        "GET",
        &format!("/api/v1/threads/{thread}"),
        &token,
        None,
    )
    .await?;
    let messages = view["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["text"], text);
    assert_eq!(
        messages[0]["operationId"], operation,
        "the stored message names the command that created it"
    );
    let retry = messages[0]["undelivered"].clone();
    assert_eq!(
        retry,
        json!({"operationId":operation,"expectedVersion":1,"action":"message","payload":{"text":text}}),
        "a message Chief did not receive must not look delivered"
    );

    // The replacement becomes ready; the member retries the same operation.
    sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,2,'replacement',$3,$4)").bind(Uuid::new_v4()).bind(project).bind(SANDBOX).bind(format!("{base}/sandboxes/{SANDBOX}/")).execute(&pool).await?;
    sqlx::query("UPDATE team_workspaces SET phase='active' WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    let (status, delivered) = call(&app, "POST", &commands, &token, Some(&retry)).await?;
    assert_eq!(status, StatusCode::OK, "{delivered}");
    let agent_log = received.clone();
    let received = received.lock().unwrap().clone();
    assert_eq!(received.len(), 2, "{received:?}");
    assert_eq!(received[0]["kind"], "prewarm");
    assert_eq!(received[1]["body"]["message"], text);
    assert_eq!(
        received[1]["body"]["deliveryId"],
        format!("{actor}:{operation}")
    );
    let messages = delivered["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1, "a retry must not add a second message");
    assert!(messages[0].get("undelivered").is_none());
    assert_eq!(messages[0]["operationId"], operation);

    // A reload loses which resend is in flight, so the member can press Retry while a resend
    // is still being delivered. Both requests carry the same operation: the message is stored
    // once and delivered to the agent once, whichever request answers first.
    let again = Uuid::new_v4().to_string();
    let resend = json!({"operationId":again,"expectedVersion":null,"action":"message","payload":{"text":"Also add a PDF export."}});
    let deliveries = || {
        agent_log
            .lock()
            .unwrap()
            .iter()
            .filter(|item| item["body"]["message"] == "Also add a PDF export.")
            .count()
    };
    gate.send_replace(false);
    let spawn = |body: Value| {
        let (app, commands, token) = (app.clone(), commands.clone(), token.clone());
        tokio::spawn(async move { call(&app, "POST", &commands, &token, Some(&body)).await })
    };
    let first = spawn(resend.clone());
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while deliveries() == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the first resend never reached the agent: {:?}",
            agent_log.lock().unwrap()
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let second = spawn(resend.clone());
    // The second request is under way before the first ends: it has stored its replay (its
    // pending audit entry), or it waits on a lock the first request holds.
    loop {
        let (pending, waiting): (i64, bool) = sqlx::query_as("SELECT (SELECT count(*) FROM audit_events WHERE data->>'operationId'=$1 AND data->>'state'='pending'), EXISTS(SELECT 1 FROM pg_stat_activity WHERE wait_event_type='Lock')")
            .bind(&again).fetch_one(&pool).await?;
        if pending == 2 || waiting {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline + std::time::Duration::from_secs(5),
            "the second resend neither stored its replay nor waited on the first: {pending} pending"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    gate.send_replace(true);
    let (first_status, first_answer) = first.await??;
    let (second_status, second_answer) = second.await??;
    assert_eq!(first_status, StatusCode::OK, "{first_answer}");
    assert!(
        second_status == StatusCode::OK || second_answer["stored"] == true,
        "the second answer either replays the delivery or says the message is stored: {second_status} {second_answer}"
    );
    let (status, replayed) = call(&app, "POST", &commands, &token, Some(&resend)).await?;
    assert_eq!(status, StatusCode::OK, "{replayed}");
    assert_eq!(deliveries(), 1, "the agent received the message once");
    let stored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM workspace_messages WHERE operation_id=$1")
            .bind(&again)
            .fetch_one(&pool)
            .await?;
    assert_eq!(stored, 1, "the thread holds the message once");
    agent_task.abort();
    Ok(())
}

/// A browser request with the smoke session; a body that is not JSON (a layer before the
/// handler answered) is returned as a string.
pub(super) async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<&Value>,
) -> anyhow::Result<(StatusCode, Value)> {
    let cookie = format!(
        "studio-session-{:x}",
        Sha256::digest("http://localhost".as_bytes())
    );
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("Content-Type", "application/json")
                .header("Origin", "http://localhost")
                .header("X-Studio-CSRF", "synthetic-csrf")
                .header(
                    "Cookie",
                    format!("{}={token}", &cookie[..cookie.len() - 52]),
                )
                .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))?,
        )
        .await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into())),
    ))
}
