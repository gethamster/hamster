//! Real transport, browser authentication, SQL and workspace review owner in an isolated schema.
use crate::{AppState, config::Config};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    response::Response,
};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

const ORIGIN: &str = "http://localhost:18760";
fn configured_origin() -> String {
    std::env::var("EXTERNAL_DECISION_BROWSER_ORIGIN").unwrap_or_else(|_| ORIGIN.into())
}
async fn body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), 1024 * 1024).await.unwrap()).unwrap()
}
fn browser(
    method: &str,
    path: &str,
    data: Value,
    cookie: &str,
    csrf: &str,
    origin: bool,
) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("cookie", cookie)
        .header("x-foundry-csrf", csrf);
    if origin {
        request = request.header("origin", configured_origin());
    }
    request.body(Body::from(data.to_string())).unwrap()
}
async fn agent(
    app: &Router,
    secret: &str,
    grant: Uuid,
    operation: &str,
    arguments: Value,
) -> Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/agent-access/operations")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {secret}"))
                .body(Body::from(
                    json!({"grant_id":grant,"operation":operation,"arguments":arguments})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap()
}
async fn login(
    app: &Router,
    secret: &str,
    identity: &str,
) -> anyhow::Result<(String, String, Uuid, Uuid)> {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/smoke")
                .header("content-type", "application/json")
                .header("x-foundry-smoke-token", secret)
                .body(Body::from(json!({"identity":identity}).to_string()))?,
        )
        .await?;
    anyhow::ensure!(response.status() == StatusCode::OK, "smoke login failed");
    let cookie = response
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
            .oneshot(browser(
                "GET",
                "/auth/session",
                Value::Null,
                &cookie,
                "",
                true,
            ))
            .await?,
    )
    .await;
    Ok((
        cookie,
        session["csrfToken"].as_str().unwrap().into(),
        session["user"]["id"].as_str().unwrap().parse()?,
        session["organizations"][0]["id"]
            .as_str()
            .unwrap()
            .parse()?,
    ))
}
pub(super) struct Fixture {
    pub(super) pool: PgPool,
    pub(super) app: Router,
    state: AppState,
    pub(super) secret: String,
    pub(super) smoke_secret: String,
    cookie: String,
    csrf: String,
    actor: Uuid,
    pub(super) org: Uuid,
    pub(super) project: Uuid,
    pub(super) thread: Uuid,
    pub(super) document: Uuid,
    pub(super) grant: Uuid,
    pub(super) agent_token: String,
}
impl Fixture {
    fn proposal(&self, operation: &str) -> Value {
        json!({"operationId":operation,"threadId":self.thread,"expectedVersion":1,"respondentId":self.actor,"action":"review","payload":{"artifactId":self.document,"version":1,"decision":"approved","comment":"Reviewed exact version."},"expiresInSeconds":900})
    }
    pub(super) async fn create(&self, operation: &str) -> anyhow::Result<Value> {
        let mut proposal = self.proposal(operation);
        let version: i64 = sqlx::query_scalar("SELECT version FROM resources WHERE id=$1")
            .bind(self.thread)
            .fetch_one(&self.pool)
            .await?;
        proposal["expectedVersion"] = json!(version);
        let response = agent(
            &self.app,
            &self.secret,
            self.grant,
            "decisions.request",
            proposal,
        )
        .await;
        anyhow::ensure!(
            response.status() == StatusCode::OK,
            "proposal failed: {} {}",
            response.status(),
            body(response).await
        );
        Ok(body(response).await)
    }
    async fn respond(&self, id: &str, operation: &str, decision: &str) -> Response {
        self.app
            .clone()
            .oneshot(browser(
                "POST",
                &format!("/api/v1/decision-requests/{id}/respond"),
                json!({"operationId":operation,"decision":decision}),
                &self.cookie,
                &self.csrf,
                true,
            ))
            .await
            .unwrap()
    }
}
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_external_decision_service_smoke() -> anyhow::Result<()> {
    isolated(exercise).await
}
async fn isolated<F, Fut>(exercise: F) -> anyhow::Result<()>
where
    F: FnOnce(PgPool) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
{
    let database = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&database).await?;
    let schema = format!("external_decision_smoke_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let search_path = format!("SET search_path TO {schema}");
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .after_connect(move |conn, _| {
            let command = search_path.clone();
            Box::pin(async move {
                sqlx::query(&command).execute(conn).await?;
                Ok(())
            })
        })
        .connect(&database)
        .await?;
    let mut task = tokio::spawn(exercise(pool.clone()));
    let result = match tokio::time::timeout(std::time::Duration::from_secs(45), &mut task).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Err(anyhow::anyhow!("isolated service smoke failed: {error}")),
        Err(_) => {
            task.abort();
            let _ = task.await;
            Err(anyhow::anyhow!(
                "isolated service smoke exceeded its deadlock timeout"
            ))
        }
    };
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}
pub(super) async fn fixture(pool: PgPool) -> anyhow::Result<Fixture> {
    sqlx::migrate!().run(&pool).await?;
    // Random fixture credentials are never printed or persisted outside scratch SQL.
    let secret = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let smoke_secret = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    let config = Config {
        local_auth: Default::default(),
        federation: Default::default(),
        bind: format!(
            "127.0.0.1:{}",
            reqwest::Url::parse(&configured_origin())?
                .port_or_known_default()
                .unwrap()
        )
        .parse()?,
        database_url: "test-only".into(),
        public_origin: configured_origin(),
        web_dir: std::env::var_os("EXTERNAL_DECISION_BROWSER_WEB_DIR")
            .map(Into::into)
            .unwrap_or_else(|| "/nonexistent".into()),
        google_client_id: None,
        google_client_secret: None,
        bootstrap_subject: None,
        installation: "external-decision-smoke".into(),
        smoke_token: Some(smoke_secret.clone()),
        local_container: false,
        agent_mcp_url: Some("http://localhost:18761/mcp".into()),
        agent_oauth_clients: vec![],
        adam_service_secret: Some(secret.clone()),
    };
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(config),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool.clone()).await?),
    };
    let app = crate::router(state.clone());
    let (cookie, csrf, actor, org) = login(&app, &smoke_secret, "decision-smoke-owner").await?;
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let document = Uuid::new_v4();
    let checkpoint = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Decision project','decision-smoke','decision-smoke','decision-smoke')").bind(project).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(project).bind(org).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)").bind(thread).bind(org).bind(project).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief,release_policy) VALUES($1,'work','Exact document review','Review the current artifact','manual')").bind(thread).execute(&pool).await?;
    sqlx::query(
        "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')",
    )
    .bind(thread)
    .bind(actor)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id,data) VALUES($1,$2,$3,$4,'document',$5,'{\"title\":\"Exact artifact\"}')").bind(document).bind(org).bind(thread).bind(project).bind(actor).execute(&pool).await?;
    sqlx::query(
        "INSERT INTO documents(document_id,snapshot,initial_document) VALUES($1,''::bytea,'{}')",
    )
    .bind(document)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO document_checkpoints(id,document_id,sequence,snapshot,document,body,actor_id) VALUES($1,$2,0,''::bytea,'{}','Exact version one contents',$3)").bind(checkpoint).bind(document).bind(actor).execute(&pool).await?;
    sqlx::query(
        "INSERT INTO workspace_artifacts(document_id,thread_id,kind) VALUES($1,$2,'document')",
    )
    .bind(document)
    .bind(thread)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO workspace_reviews(id,thread_id,document_id,checkpoint_id,document_version,reviewer_id,requested_by) VALUES($1,$2,$3,$4,1,$5,$5)").bind(Uuid::new_v4()).bind(thread).bind(document).bind(checkpoint).bind(actor).execute(&pool).await?;
    let connection = app
        .clone()
        .oneshot(browser(
            "POST",
            "/api/v1/agent-connections",
            json!({"projectId":project,"clientId":"other","label":"Decision smoke"}),
            &cookie,
            &csrf,
            true,
        ))
        .await?;
    anyhow::ensure!(
        connection.status() == StatusCode::CREATED,
        "connection creation failed"
    );
    let connection = body(connection).await;
    let grant = connection["connection"]["id"].as_str().unwrap().parse()?;
    let agent_token = connection["token"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("owning connection token missing"))?
        .to_owned();
    Ok(Fixture {
        pool,
        app,
        state,
        secret,
        smoke_secret,
        cookie,
        csrf,
        actor,
        org,
        project,
        thread,
        document,
        grant,
        agent_token,
    })
}
async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    let f = fixture(pool).await?;
    let (wrong_cookie, wrong_csrf, _, _) =
        login(&f.app, &f.smoke_secret, "decision-smoke-other").await?;

    let (first, duplicate) = tokio::join!(f.create("first-request"), f.create("first-request"));
    let first = first?;
    assert_eq!(first, duplicate?);
    let id = first["id"].as_str().unwrap();
    assert_eq!(first["state"], "pending");
    assert_eq!(first["projectId"], json!(f.project));
    assert_eq!(first["canRespond"], false);
    assert!(first.get("originGrant").is_none());
    let replacement = f
        .app
        .clone()
        .oneshot(browser(
            "POST",
            "/api/v1/agent-connections",
            json!({"projectId":f.project,"clientId":"other","label":"Replacement decision grant"}),
            &f.cookie,
            &f.csrf,
            true,
        ))
        .await?;
    assert_eq!(replacement.status(), StatusCode::CREATED);
    let replacement = body(replacement).await;
    let replacement_grant: Uuid = replacement["connection"]["id"].as_str().unwrap().parse()?;
    let replacement_replay = agent(
        &f.app,
        &f.secret,
        replacement_grant,
        "decisions.request",
        f.proposal("first-request"),
    )
    .await;
    assert_eq!(replacement_replay.status(), StatusCode::OK);
    assert_eq!(body(replacement_replay).await, first);
    let stored_origin: Uuid =
        sqlx::query_scalar("SELECT origin_grant_id FROM external_decision_challenges WHERE id=$1")
            .bind(id.parse::<Uuid>()?)
            .fetch_one(&f.pool)
            .await?;
    assert_eq!(stored_origin, f.grant);
    let replay = f.create("first-request").await?;
    assert_eq!(first, replay);
    let mut changed = f.proposal("first-request");
    changed["payload"]["comment"] = json!("Different input");
    assert_eq!(
        agent(&f.app, &f.secret, f.grant, "decisions.request", changed)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let mut mismatched = f.proposal("mismatched-thread");
    mismatched["threadId"] = json!(Uuid::new_v4());
    assert!(
        !agent(&f.app, &f.secret, f.grant, "decisions.request", mismatched)
            .await
            .status()
            .is_success()
    );
    let path = format!("/api/v1/decision-requests/{id}/respond");
    let answer = json!({"operationId":"first-response","decision":"approve"});
    assert_eq!(
        f.app
            .clone()
            .oneshot(browser("POST", &path, answer.clone(), &f.cookie, "", true))
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.app
            .clone()
            .oneshot(browser(
                "POST",
                &path,
                answer.clone(),
                &f.cookie,
                &f.csrf,
                false
            ))
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let forged = json!({"operationId":"forged-human","decision":"approve","human":true,"payload":{"decision":"approved"}});
    assert_eq!(
        f.app
            .clone()
            .oneshot(browser("POST", &path, forged, &f.cookie, &f.csrf, true))
            .await?
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let external = f
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(&path)
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {}", f.secret))
                .body(Body::from(answer.to_string()))?,
        )
        .await?;
    assert_eq!(external.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        f.app
            .clone()
            .oneshot(browser(
                "POST",
                &path,
                answer.clone(),
                &wrong_cookie,
                &wrong_csrf,
                true
            ))
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    // Pause the actual review owner transaction after durable admission and
    // race a second authenticated resume against it, without replacing the owner.
    let pause_key = i64::from_be_bytes(*Uuid::new_v4().as_bytes().first_chunk::<8>().unwrap());
    sqlx::query(&format!("CREATE FUNCTION decision_pause_review() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN PERFORM pg_advisory_xact_lock({pause_key}); RETURN NEW; END $$")).execute(&f.pool).await?;
    sqlx::query("CREATE TRIGGER decision_pause_review BEFORE UPDATE ON workspace_reviews FOR EACH ROW EXECUTE FUNCTION decision_pause_review()").execute(&f.pool).await?;
    let mut paused = f.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(pause_key)
        .execute(&mut *paused)
        .await?;
    let first_app = f.app.clone();
    let first_request = browser("POST", &path, answer.clone(), &f.cookie, &f.csrf, true);
    let first_task = tokio::spawn(async move { first_app.oneshot(first_request).await });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let state: String =
                sqlx::query_scalar("SELECT state FROM external_decision_challenges WHERE id=$1")
                    .bind(id.parse::<Uuid>().unwrap())
                    .fetch_one(&f.pool)
                    .await?;
            if state == "admitted" {
                return Ok::<(), sqlx::Error>(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await??;
    let second_app = f.app.clone();
    let second_request = browser("POST", &path, answer.clone(), &f.cookie, &f.csrf, true);
    let second_task = tokio::spawn(async move { second_app.oneshot(second_request).await });
    paused.commit().await?;
    let response = first_task.await??;
    let concurrent = second_task.await??;
    sqlx::query("DROP TRIGGER decision_pause_review ON workspace_reviews")
        .execute(&f.pool)
        .await?;
    sqlx::query("DROP FUNCTION decision_pause_review()")
        .execute(&f.pool)
        .await?;
    let concurrent_status = concurrent.status();
    let concurrent = body(concurrent).await;
    anyhow::ensure!(
        concurrent_status == StatusCode::OK,
        "concurrentresponse {concurrent_status}: {concurrent}"
    );
    anyhow::ensure!(
        response.status() == StatusCode::OK,
        "human approval failed {} {}",
        response.status(),
        body(response).await
    );
    let completed = body(response).await;
    assert_eq!(completed, concurrent);
    assert_eq!(completed["state"], "completed");
    assert!(completed["receipt"].is_object());
    let audit_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='document_review'")
            .fetch_one(&f.pool)
            .await?;
    let exact = body(f.respond(id, "first-response", "approve").await).await;
    assert_eq!(completed, exact);
    let audit_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE action='document_review'")
            .fetch_one(&f.pool)
            .await?;
    assert_eq!(audit_before, audit_after);
    assert_eq!(
        f.respond(id, "different-response", "decline")
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let status: String =
        sqlx::query_scalar("SELECT status FROM workspace_reviews WHERE document_id=$1")
            .bind(f.document)
            .fetch_one(&f.pool)
            .await?;
    assert_eq!(status, "approved");
    let declined = f.create("decline-request").await?;
    let declined_id = declined["id"].as_str().unwrap();
    let declined = body(f.respond(declined_id, "decline-response", "decline").await).await;
    assert_eq!(declined["state"], "declined");
    assert!(declined["receipt"].is_null());
    let expired = f.create("expired-request").await?;
    // Move this isolated clock fixture coherently; preserve the exact duration constraint.
    sqlx::query("ALTER TABLE external_decision_challenges DISABLE TRIGGER external_decision_challenge_immutable").execute(&f.pool).await?;
    sqlx::query("UPDATE external_decision_challenges SET created_at=now()-(expires_in_seconds+1)*interval '1 second',expires_at=now()-interval '1 second' WHERE id=$1").bind(expired["id"].as_str().unwrap().parse::<Uuid>()?).execute(&f.pool).await?;
    sqlx::query("ALTER TABLE external_decision_challenges ENABLE TRIGGER external_decision_challenge_immutable").execute(&f.pool).await?;
    let expired = body(
        f.respond(
            expired["id"].as_str().unwrap(),
            "expired-response",
            "approve",
        )
        .await,
    )
    .await;
    assert_eq!(expired["state"], "expired");

    let resume = f.create("resume-request").await?;
    let resume_id = resume["id"].as_str().unwrap().parse::<Uuid>()?;
    // Model a process interruption after the durable human response/admission,
    // before the owner was invoked. Reopening uses the actual HTTP human principal.
    sqlx::query("UPDATE external_decision_challenges SET state='approved',response_operation_id='resume-response',human_decision='approve',responded_by=$2,responded_at=now() WHERE id=$1").bind(resume_id).bind(f.actor).execute(&f.pool).await?;
    sqlx::query("UPDATE external_decision_challenges SET state='admitted',owning_operation_id=$2 WHERE id=$1").bind(resume_id).bind(format!("external-decision:{resume_id}")).execute(&f.pool).await?;
    let reopen = body(
        f.app
            .clone()
            .oneshot(browser(
                "GET",
                &format!("/api/v1/decision-requests/{resume_id}"),
                Value::Null,
                &f.cookie,
                "",
                true,
            ))
            .await?,
    )
    .await;
    assert_eq!(reopen["canResume"], true);
    assert_eq!(reopen["responseOperationId"], "resume-response");
    let resumed = body(
        f.respond(&resume_id.to_string(), "resume-response", "approve")
            .await,
    )
    .await;
    assert_eq!(resumed["state"], "completed");
    assert_eq!(
        resumed["receipt"]["operationId"],
        format!("external-decision:{resume_id}")
    );

    let policy = f.create("policy-request").await?;
    sqlx::query("UPDATE organizations SET auth_revision=auth_revision+1 WHERE id=$1")
        .bind(f.org)
        .execute(&f.pool)
        .await?;
    assert!(
        !f.respond(policy["id"].as_str().unwrap(), "policy-response", "approve")
            .await
            .status()
            .is_success()
    );
    let stale = f.create("stale-request").await?;
    sqlx::query("UPDATE resources SET version=version+1 WHERE id=$1")
        .bind(f.document)
        .execute(&f.pool)
        .await?;
    assert!(
        !f.respond(stale["id"].as_str().unwrap(), "stale-response", "approve")
            .await
            .status()
            .is_success()
    );
    sqlx::query("UPDATE agent_connections SET revoked_at=now() WHERE id=$1")
        .bind(f.grant)
        .execute(&f.pool)
        .await?;
    assert_eq!(
        body(f.respond(id, "first-response", "approve").await).await,
        completed
    );
    assert!(
        !agent(
            &f.app,
            &f.secret,
            f.grant,
            "decisions.get",
            json!({"decisionId":id})
        )
        .await
        .status()
        .is_success()
    );
    let renewed = agent(
        &f.app,
        &f.secret,
        replacement_grant,
        "decisions.get",
        json!({"decisionId":id}),
    )
    .await;
    assert_eq!(renewed.status(), StatusCode::OK);
    assert_eq!(body(renewed).await, completed);
    Ok(())
}

mod recovery;
