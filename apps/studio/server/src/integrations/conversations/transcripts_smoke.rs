//! ADR 0008 regression: a conversation's history and continuation survive the replacement of
//! the sandbox whose harness served it. Owning browser commands and Postgres are real; the
//! harness is a mock session server that loses every session when "replaced".

use super::super::history_as;
use super::*;
use crate::config::Config;
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, State},
    http::{Request, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

/// A harness whose sessions live in memory, like a sandbox's SQLite journal.
#[derive(Clone, Default)]
struct Harness {
    sessions: Arc<Mutex<HashMap<String, Vec<Value>>>>,
    created: Arc<Mutex<Vec<Value>>>,
    messages: Arc<Mutex<Vec<Value>>>,
    ended: Arc<Mutex<HashSet<String>>>,
}

impl Harness {
    fn replace_sandbox(&self) {
        self.sessions.lock().unwrap().clear();
    }
    fn end_sessions(&self) {
        self.ended
            .lock()
            .unwrap()
            .extend(self.sessions.lock().unwrap().keys().cloned());
    }
}

async fn prewarm(State(harness): State<Harness>, Json(body): Json<Value>) -> Json<Value> {
    let mut created = harness.created.lock().unwrap();
    let session = format!("session-{}", created.len() + 1);
    created.push(body);
    harness
        .sessions
        .lock()
        .unwrap()
        .insert(session.clone(), vec![]);
    Json(json!({"sessionId":session}))
}

async fn message(
    State(harness): State<Harness>,
    Path(session): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    if harness.ended.lock().unwrap().contains(&session) {
        return (
            StatusCode::CONFLICT,
            Json(json!({"code":"session_not_active"})),
        )
            .into_response();
    }
    let mut sessions = harness.sessions.lock().unwrap();
    let Some(events) = sessions.get_mut(&session) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"Session not found."})),
        )
            .into_response();
    };
    let text = body["message"].as_str().unwrap_or_default().to_owned();
    let turn = events.len();
    events.push(json!({"type":"message.received","data":{"message":text,"turnId":turn}}));
    events.push(json!({"type":"message.completed","data":{"message":format!("Echo: {text}"),"turnId":turn}}));
    harness.messages.lock().unwrap().push(body);
    Json(json!({"sessionId":session,"accepted":true})).into_response()
}

async fn stream(
    State(harness): State<Harness>,
    Path(session): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let sessions = harness.sessions.lock().unwrap();
    let Some(events) = sessions.get(&session) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"Session not found."})),
        )
            .into_response();
    };
    let start: usize = query
        .get("startIndex")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = String::from("\n");
    for event in events.iter().skip(start) {
        body.push_str(&event.to_string());
        body.push('\n');
    }
    let tail = events.len() as i64 - 1;
    ([("x-eve-stream-tail-index", tail.to_string())], body).into_response()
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
            // SAFETY: database smokes run one at a time.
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
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_history_and_continuation_survive_workspace_replacement() -> anyhow::Result<()> {
    studio_db::test_util::isolated("transcripts", |pool| exercise(pool, false)).await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real owning commands/Pg, mocked harness; no model calls"]
async fn postgres_history_and_continuation_survive_ended_session() -> anyhow::Result<()> {
    studio_db::test_util::isolated("transcripts_ended", |pool| exercise(pool, true)).await
}

async fn exercise(pool: sqlx::PgPool, ended: bool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let actor = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let state = AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        config: Arc::new(Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: String::new(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "transcripts-smoke".into(),
            smoke_token: Some("synthetic-isolated-token".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person A')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,NULL,'thread',$3)")
        .bind(thread)
        .bind(org)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, thread, actor)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','On-disk question','Where does knowledge live?')")
        .bind(thread)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    let harness = Harness::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let runtime = format!("http://{}", listener.local_addr()?);
    let router = Router::new()
        .route("/eve/v1/session", post(prewarm))
        .route("/eve/v1/session/{id}", post(message))
        .route("/eve/v1/session/{id}/stream", get(stream))
        .with_state(harness.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    // SAFETY: database smokes run one at a time; Environment restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    // Chief is private even when another member can read the organization.
    let teammate = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person B')")
        .bind(teammate)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(teammate)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_invited_member_in_tx(&mut tx, org, teammate)
        .await?;
    tx.commit().await?;
    let private = super::super::create_chief(
        &state,
        actor,
        &super::super::Create {
            org_id: org,
            thread_id: None,
            project_id: None,
            operation_id: Uuid::new_v4().to_string(),
            scope: Some(super::super::ChiefScope::Personal),
        },
        super::super::ChiefScope::Personal,
    )
    .await?;
    assert!(matches!(
        super::super::load(&state, teammate, private, "read").await,
        Err(AppError::Forbidden)
    ));
    assert!(
        super::super::load(&state, actor, private, "read")
            .await?
            .thread
            .is_none()
    );

    // A former organization Chief chat becomes private without replacing its session/history.
    let legacy = super::super::ensure_isolated(
        &state,
        actor,
        org,
        Some(org),
        None,
        &Uuid::new_v4().to_string(),
    )
    .await?;
    sqlx::query(
        "UPDATE agent_conversations SET harness_session_id='retained-chief-session' WHERE id=$1",
    )
    .bind(legacy)
    .execute(&pool)
    .await?;
    assert!(matches!(
        super::super::load(&state, teammate, legacy, "read").await,
        Err(AppError::Forbidden)
    ));
    let converted = super::super::load(&state, actor, legacy, "read").await?;
    assert!(converted.thread.is_none());
    assert_eq!(converted.session.as_deref(), Some("retained-chief-session"));
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT private FROM resources WHERE id=$1")
            .bind(legacy)
            .fetch_one(&pool)
            .await?
    );
    assert!(
        !sqlx::query_scalar::<_, bool>(
            "SELECT authz_permission_valid($1,$2,$3,'read',false,ARRAY[]::uuid[])"
        )
        .bind(org)
        .bind(teammate)
        .bind(legacy)
        .fetch_one(&pool)
        .await?
    );
    assert!(
        super::super::load(&state, actor, legacy, "comment")
            .await
            .is_ok()
    );
    assert!(serde_json::from_value::<super::super::ChiefScope>(json!("organization")).is_err());

    sqlx::query("UPDATE agent_conversations SET harness_session_id=NULL WHERE id=$1")
        .bind(legacy)
        .execute(&pool)
        .await?;
    let token = "t".repeat(43);
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')")
        .bind(Uuid::new_v4())
        .bind(actor)
        .bind(hex::encode(Sha256::digest(token.as_bytes())))
        .execute(&pool)
        .await?;
    let app = crate::router(state.clone());

    // Person A talks to Chief.
    let first = "Where does decided knowledge live on disk?";
    let (status, view) = command(&app, &pool, thread, &token, first).await?;
    assert_eq!(status, StatusCode::OK, "{view}");
    let conversation: Uuid = view["conversationId"].as_str().unwrap().parse()?;
    assert!(
        super::super::load(&state, teammate, conversation, "read")
            .await
            .is_ok()
    );
    assert!(
        sync_due(&state).await?,
        "an active session is due for its first copy"
    );
    let history = history_as(&state, actor, conversation).await?;
    assert_eq!(history["events"].as_array().unwrap().len(), 2);

    // The workspace is replaced: the new sandbox's harness knows no session.
    if ended {
        harness.end_sessions();
    } else {
        harness.replace_sandbox();
    }
    let history = history_as(&state, actor, conversation).await?;
    let events = history["events"].as_array().unwrap();
    assert_eq!(
        events.len(),
        2,
        "history is served from Studio, not the lost sandbox"
    );
    assert_eq!(events[0]["data"]["message"], first);
    let (state_1, reason): (String, Option<String>) = sqlx::query_as(
        "SELECT state,ended_reason FROM conversation_sessions WHERE conversation_id=$1 AND generation=1",
    )
    .bind(conversation)
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        (state_1.as_str(), reason.as_deref()),
        if ended {
            ("active", None)
        } else {
            ("ended", Some(SESSION_MISSING))
        }
    );

    // Person A continues the same conversation.
    let second = "And who may accept a decision?";
    let (status, view) = command(&app, &pool, thread, &token, second).await?;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        view["conversationId"].as_str(),
        Some(conversation.to_string().as_str())
    );
    let created = harness.created.lock().unwrap().clone();
    assert_eq!(created.len(), 2, "a new session generation was created");
    assert_eq!(
        created[1]["operationId"],
        format!("studio-prewarm:{conversation}:2")
    );
    let messages = harness.messages.lock().unwrap().clone();
    let context = messages.last().unwrap()["clientContext"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .find(|c| c.starts_with("This conversation continues"))
        .expect("the new generation is seeded with earlier turns")
        .to_owned();
    assert!(context.contains(&format!("User: {first}")), "{context}");
    assert!(
        context.contains(&format!("Assistant: Echo: {first}")),
        "{context}"
    );
    assert!(context.len() < 13_000, "the seed is bounded, not a replay");

    assert!(sync_due(&state).await?);
    let history = history_as(&state, actor, conversation).await?;
    let messages: Vec<&str> = history["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["data"]["message"].as_str())
        .collect();
    assert_eq!(
        messages,
        [
            first,
            &format!("Echo: {first}"),
            second,
            &format!("Echo: {second}")
        ]
    );
    // Copies are idempotent.
    history_as(&state, actor, conversation).await?;
    let stored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM conversation_events WHERE conversation_id=$1")
            .bind(conversation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(stored, 4);
    let sessions: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT generation,harness_session_id,state FROM conversation_sessions WHERE conversation_id=$1 ORDER BY generation",
    )
    .bind(conversation)
    .fetch_all(&pool)
    .await?;
    assert_eq!(
        sessions,
        [
            (1, "session-1".into(), "ended".into()),
            (2, "session-2".into(), "active".into())
        ]
    );
    let pointer: Option<String> =
        sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1")
            .bind(conversation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(pointer.as_deref(), Some("session-2"));

    // A second conversation on the same harness gets its own session and its own history.
    let other_thread = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,NULL,'thread',$3)")
        .bind(other_thread)
        .bind(org)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, other_thread, actor)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Parallel question','Separate context')")
        .bind(other_thread)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let parallel = "A separate question in parallel";
    let (status, view) = command(&app, &pool, other_thread, &token, parallel).await?;
    assert_eq!(status, StatusCode::OK, "{view}");
    let other: Uuid = view["conversationId"].as_str().unwrap().parse()?;
    assert_ne!(other, conversation);
    let other_pointer: Option<String> =
        sqlx::query_scalar("SELECT harness_session_id FROM agent_conversations WHERE id=$1")
            .bind(other)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        other_pointer.as_deref(),
        Some("session-3"),
        "distinct session per conversation"
    );
    let other_history = history_as(&state, actor, other).await?;
    let other_messages: Vec<&str> = other_history["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["data"]["message"].as_str())
        .collect();
    assert_eq!(other_messages, [parallel, &format!("Echo: {parallel}")]);
    let first_history = history_as(&state, actor, conversation).await?;
    assert_eq!(
        first_history["events"].as_array().unwrap().len(),
        4,
        "no cross-talk into the first conversation"
    );

    // A one-off backfill copies every live session and names those whose sandbox is gone.
    assert!(backfill(&state).await?.lost.is_empty());
    harness.replace_sandbox();
    let mut lost = backfill(&state).await?.lost;
    lost.sort();
    let mut expected = vec![conversation, other];
    expected.sort();
    assert_eq!(lost, expected, "both lost sessions are reported");
    assert_eq!(
        history_as(&state, actor, other).await?["events"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "what was copied before the loss stays readable"
    );
    server.abort();
    Ok(())
}

async fn command(
    app: &Router,
    pool: &sqlx::PgPool,
    thread: Uuid,
    token: &str,
    text: &str,
) -> anyhow::Result<(StatusCode, Value)> {
    let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
        .bind(thread)
        .fetch_one(pool)
        .await?;
    let cookie = format!(
        "studio-session-{:x}",
        Sha256::digest("http://localhost".as_bytes())
    );
    let input = json!({"operationId":Uuid::new_v4().to_string(),"expectedVersion":version,"action":"message","payload":{"text":text}});
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/v1/threads/{thread}/commands"))
                .header("Content-Type", "application/json")
                .header("Origin", "http://localhost")
                .header("X-Studio-CSRF", "synthetic-csrf")
                .header(
                    "Cookie",
                    format!("{}={token}", &cookie[..cookie.len() - 52]),
                )
                .body(Body::from(input.to_string()))?,
        )
        .await?;
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 65536).await?;
    Ok((status, serde_json::from_slice(&body).unwrap_or(Value::Null)))
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Pg, no harness reachable; no model calls"]
async fn postgres_large_history_pages_from_the_store_alone() -> anyhow::Result<()> {
    studio_db::test_util::isolated("transcripts_paged", |pool| async move {
        let (actor, conversation) = (Uuid::new_v4(), Uuid::new_v4());
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person A')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,kind,creator_id) VALUES($1,$2,$2,'conversation',$3)")
            .bind(conversation)
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,'paged','system-agent')")
            .bind(conversation)
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        for generation in 1..=2_i64 {
            sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state,ended_reason,ended_at) SELECT $1,$2,'lost-session',CASE WHEN $2=1 THEN 'ended' ELSE 'active' END,CASE WHEN $2=1 THEN 'sandbox_replaced' END,CASE WHEN $2=1 THEN now() END")
                .bind(conversation)
                .bind(generation)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        // 300 events of about 16 KiB each exceed the 2 MiB page budget across two generations.
        // Random text, so TOAST compression cannot shrink it under the budget.
        let filler: String = (0..512).map(|_| Uuid::new_v4().simple().to_string()).collect();
        for n in 0..300_i64 {
            let (generation, index) = (1 + n / 150, n % 150);
            sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,$2,$3,$4)")
                .bind(conversation)
                .bind(generation)
                .bind(index)
                .bind(json!({"type":"message.completed","meta":{"id":format!("e{n}")},"data":{"n":n,"message":filler}}))
                .execute(&pool)
                .await?;
        }
        let mut page = events(&pool, conversation, None).await?;
        assert_eq!(page.events.last().map(|e| e["data"]["n"].clone()), Some(json!(299)));
        assert!(page.events.len() < 300 && page.before.is_some());
        let mut seen = page.events.len();
        let mut oldest = page.events[0]["data"]["n"].as_i64();
        while let Some(cursor) = page.before.clone() {
            page = events(&pool, conversation, Some(&cursor)).await?;
            assert_eq!(page.events.last().and_then(|e| e["data"]["n"].as_i64()), oldest.map(|n| n - 1));
            seen += page.events.len();
            oldest = page.events[0]["data"]["n"].as_i64();
        }
        assert_eq!((seen, oldest), (300, Some(0)));
        assert!(events(&pool, conversation, Some("bad")).await.is_err());
        Ok(())
    })
    .await
}
