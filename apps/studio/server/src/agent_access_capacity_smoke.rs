//! Agent call capacity and lock waits against a real PostgreSQL, in a disposable schema.
use crate::AppState;
use crate::agent_access::*;
use crate::agent_access_smoke::{body, request};
use crate::error::AppError;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower::ServiceExt;
use uuid::Uuid;

/// Calls one connection runs at the same time; more than a process's dedicated lock sessions.
const CONCURRENT_CALLS: usize = 16;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_agent_lock_capacity() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("agent_capacity", 5).await?;
    let result = exercise(scratch.pool().clone()).await;
    scratch.drop().await?;
    result
}

pub(crate) struct Member {
    pub(crate) app: Router,
    pub(crate) cookie: String,
    pub(crate) csrf: String,
    pub(crate) project: Uuid,
}
impl Member {
    pub(crate) async fn send(
        &self,
        method: &str,
        path: &str,
    ) -> anyhow::Result<axum::response::Response> {
        let data = json!({"projectId":self.project,"clientId":"other","label":"Capacity"});
        Ok(self
            .app
            .clone()
            .oneshot(request(method, path, data, &self.cookie, &self.csrf))
            .await?)
    }
    /// A new connection's id and token.
    pub(crate) async fn connect(&self) -> anyhow::Result<(Uuid, String)> {
        let created = self.send("POST", "/api/v1/agent-connections").await?;
        assert_eq!(created.status(), StatusCode::CREATED);
        let created = body(created).await;
        Ok((
            created["connection"]["id"].as_str().unwrap().parse()?,
            created["token"].as_str().unwrap().to_owned(),
        ))
    }
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let state = state(pool.clone()).await?;
    let member = sign_in(&state).await?;
    let (busy, busy_token) = member.connect().await?;
    let (_, other_token) = member.connect().await?;

    // One agent runs many long calls at the same time.
    let mut calls = Vec::new();
    let mut refused = 0;
    for _ in 0..CONCURRENT_CALLS {
        match authenticate_token(&state, &busy_token).await {
            Ok((_, guard)) => calls.push(guard),
            Err(AppError::Unavailable(_)) => refused += 1,
            Err(error) => return Err(error.into()),
        }
    }
    let other = authenticate_token(&state, &other_token).await;
    eprintln!(
        "capacity: {} of {CONCURRENT_CALLS} calls on one connection admitted; another connection: {}",
        calls.len(),
        if other.is_ok() { "admitted" } else { "refused" },
    );
    assert_eq!(refused, 0, "one connection's calls share one lock session");
    other?.1.commit().await?;

    // Reconnect while those calls still run: it must answer well before the 30s limits.
    let started = Instant::now();
    let rotated = member
        .send(
            "POST",
            &format!("/api/v1/agent-connections/{busy}/reconnect"),
        )
        .await?;
    let elapsed = started.elapsed();
    let status = rotated.status();
    eprintln!("reconnect with calls in flight: {status} after {elapsed:?}");
    assert_eq!(status, StatusCode::OK);
    assert!(elapsed < Duration::from_secs(15));
    let rotated = body(rotated).await;
    let new_token = rotated["token"].as_str().unwrap();
    let new_id: Uuid = rotated["connection"]["id"].as_str().unwrap().parse()?;
    assert!(matches!(
        authenticate_token(&state, &busy_token).await,
        Err(AppError::Unauthorized)
    ));
    for call in calls {
        call.commit().await?;
    }

    // A call that reaches the grant by id after a revoke commits is refused at once.
    let (_, call) = authenticate_token(&state, new_token).await?;
    let revoke = request(
        "DELETE",
        &format!("/api/v1/agent-connections/{new_id}"),
        json!(null),
        &member.cookie,
        &member.csrf,
    );
    let mut pending = tokio::spawn(member.app.clone().oneshot(revoke));
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut pending)
            .await
            .is_err(),
        "revocation waits for an admitted call"
    );
    let started = Instant::now();
    let late = match operation_guard(&state, new_id).await {
        Ok(guard) => home_grant(&state, new_id).await.map(|_| guard),
        Err(error) => Err(error),
    };
    eprintln!(
        "call by id after revoke: {} after {:?}",
        if late.is_ok() { "admitted" } else { "refused" },
        started.elapsed()
    );
    assert!(matches!(late, Err(AppError::Unauthorized)));
    assert!(started.elapsed() < Duration::from_secs(1));
    call.commit().await?;
    let revoked = tokio::time::timeout(Duration::from_secs(5), pending).await???;
    assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
    Ok(())
}

pub(crate) async fn state(pool: sqlx::PgPool) -> anyhow::Result<AppState> {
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
        installation: "agent-capacity".into(),
        smoke_token: Some("capacity-smoke-token-0000000000000000".into()),
        local_container: false,
        harness_service_secret: None,
        agent_oauth_clients: Vec::new(),
    };
    Ok(AppState {
        pool: pool.clone(),
        config: Arc::new(config),
        authz: Arc::new(crate::authz::Authorization::new(pool).await?),
    })
}

pub(crate) async fn sign_in(state: &AppState) -> anyhow::Result<Member> {
    let app = crate::router(state.clone());
    let login = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/smoke")
                .header("content-type", "application/json")
                .header(
                    "x-studio-smoke-token",
                    state.config.smoke_token.as_deref().unwrap(),
                )
                .body(Body::from(json!({"identity":"capacity-owner"}).to_string()))?,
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
    let actor: Uuid = session["user"]["id"].as_str().unwrap().parse()?;
    let org: Uuid = session["organizations"][0]["id"]
        .as_str()
        .unwrap()
        .parse()?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Capacity','capacity')")
        .bind(project)
        .bind(org)
        .execute(&state.pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&state.pool).await?;
    Ok(Member {
        app,
        csrf: session["csrfToken"].as_str().unwrap().to_owned(),
        cookie,
        project,
    })
}
