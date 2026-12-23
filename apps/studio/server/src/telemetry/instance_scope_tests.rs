//! PostgreSQL + the HTTP router, with Signals and Managed Releases served by a local
//! fixture: a project with no repository connection has telemetry through this instance's
//! own Signals connection, as its own Signals project, and keeps its execution scope.
use crate::{AppState, error::AppError};
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::StatusCode,
};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tower::ServiceExt;
use uuid::Uuid;

const SMOKE_TOKEN: &str = "instance-telemetry-smoke-token-of-32-chars";
pub(super) const WORKSPACE: &str = "workspace-tenant";
const INSTANCE_TOKEN: &str = "instance-operator-token";
const REPOSITORY: &str = "repository-key";
const REPOSITORY_TENANT: &str = "repository-tenant";
const NOT_CONNECTED: &str = "Connect a repository to this project before starting an agent or Run.";

/// One request the fixture received: method, path, `X-Tenant-ID`, bearer token, query, body.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    tenant: String,
    token: String,
    query: String,
    body: Value,
}

#[derive(Clone, Default)]
struct Fixture {
    seen: Arc<Mutex<Vec<Seen>>>,
    projects: Arc<Mutex<Vec<String>>>,
    refuse_credentials: Arc<AtomicBool>,
}

/// Answers every Signals list with one product record per known project, so a read that
/// keeps another project's record is visible; writes and Managed Releases answer empty, and
/// a credential is refused while `refuse_credentials` is set.
async fn answer(State(fixture): State<Fixture>, request: Request) -> (StatusCode, Json<Value>) {
    let (parts, body) = request.into_parts();
    let header = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    let body = to_bytes(body, 1 << 20).await.unwrap_or_default();
    let authorization = header("authorization");

    let seen = Seen {
        method: parts.method.to_string(),
        path: parts.uri.path().to_owned(),
        tenant: header("x-tenant-id"),
        token: authorization.trim_start_matches("Bearer ").to_owned(),
        query: parts.uri.query().unwrap_or("").to_owned(),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    };
    fixture.seen.lock().unwrap().push(seen.clone());
    if seen.method == "POST"
        && seen.path == "/v1/telemetry/credentials"
        && fixture.refuse_credentials.load(Ordering::SeqCst)
    {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({"error":"credential refused"})),
        );
    }
    if seen.method == "POST" {
        return (
            StatusCode::OK,
            Json(json!({"id":Uuid::new_v4(),"token":"application-token"})),
        );
    }
    let records: Vec<Value> = fixture
        .projects
        .lock()
        .unwrap()
        .iter()
        .map(|project| {
            json!({"id":format!("record-of-{project}"),"tenant_id":seen.tenant,
                "project_id":project,"scope":"product","environment":"production"})
        })
        .collect();
    (StatusCode::OK, Json(json!({"items":records})))
}

pub(super) fn state(
    pool: sqlx::PgPool,
    url: String,
    authz: crate::authz::Authorization,
) -> AppState {
    AppState {
        pool,
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse().expect("loopback address"),
            database_url: url,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "instance-telemetry".into(),
            smoke_token: Some(SMOKE_TOKEN.into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(authz),
    }
}

/// `STUDIO_BACKEND_CREDENTIALS_JSON` with the instance entry for `organization` (none when
/// `None`) and one repository connection of `repository_org`.
pub(super) fn configure(organization: Option<Uuid>, repository_org: Uuid) {
    let repository = json!({"organizationId":repository_org,"tenantId":REPOSITORY_TENANT,
        "repo":"/repositories/app.git","signalsToken":"repository-operator"});
    let mut entries = json!({ REPOSITORY: repository });
    if let Some(organization) = organization {
        entries[studio_core::project_bindings::INSTANCE_SIGNALS] = json!({
            "organizationId":organization,"tenantId":WORKSPACE,"signalsToken":INSTANCE_TOKEN});
    }
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe { std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", entries.to_string()) };
}

/// A signed-in browser session against the whole router.
pub(super) struct Browser {
    app: Router,
    cookie: String,
    csrf: String,
}

impl Browser {
    pub(super) async fn sign_in(app: Router) -> anyhow::Result<Self> {
        let request = Request::builder()
            .method("POST")
            .uri("/auth/smoke")
            .header("content-type", "application/json")
            .header("x-studio-smoke-token", SMOKE_TOKEN)
            .body(Body::from(
                json!({"identity":"instance-telemetry"}).to_string(),
            ))?;
        let login = app.clone().oneshot(request).await?;
        assert_eq!(login.status(), StatusCode::OK);

        let cookie = login
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .find(|value| value.contains("studio-session-"))
            .and_then(|value| value.split(';').next())
            .expect("a session cookie")
            .to_owned();

        let mut browser = Self {
            app,
            cookie,
            csrf: String::new(),
        };
        browser.csrf = browser.get("/auth/session").await?.1["csrfToken"]
            .as_str()
            .expect("a CSRF token")
            .to_owned();
        Ok(browser)
    }

    pub(super) async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> anyhow::Result<(StatusCode, Value)> {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("cookie", &self.cookie)
            .header("origin", "http://localhost")
            .header("x-studio-csrf", &self.csrf);
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        let body = body.map_or_else(Body::empty, |body| Body::from(body.to_string()));
        let response = self.app.clone().oneshot(request.body(body)?).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        Ok((
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        ))
    }

    pub(super) async fn get(&self, path: &str) -> anyhow::Result<(StatusCode, Value)> {
        self.send("GET", path, None).await
    }

    /// This member's session entry for `project`.
    async fn session_project(&self, project: &str) -> anyhow::Result<Value> {
        let (_, session) = self.get("/auth/session").await?;
        let projects = session["projects"].as_array().expect("session projects");
        Ok(projects
            .iter()
            .find(|item| item["id"] == project)
            .cloned()
            .expect("the project"))
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_project_without_a_connection_has_telemetry_through_the_instance()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let fixture = Fixture::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let routes = Router::new().fallback(answer).with_state(fixture.clone());
    tokio::spawn(axum::serve(listener, routes).into_future());
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe {
        std::env::set_var("STUDIO_SIGNALS_URL", &origin);
        std::env::set_var("STUDIO_HARNESS_URL", &origin);
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            "instance-telemetry-secret-of-32-bytes",
        );
        std::env::set_var("STUDIO_MANAGED_RELEASES_URL", &origin);
        std::env::set_var("STUDIO_MANAGED_RELEASES_TOKEN", "m".repeat(40));
    }
    studio_db::test_util::isolated("instance_telemetry", move |pool| async move {
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = state(pool.clone(), url, authz);
        let browser = Browser::sign_in(crate::router(state.clone())).await?;
        let (_, session) = browser.get("/auth/session").await?;
        let org: Uuid = session["organizations"][0]["id"]
            .as_str()
            .expect("an organization")
            .parse()?;
        configure(Some(org), org);
        // SAFETY: as above.
        unsafe {
            std::env::set_var(
                "STUDIO_MANAGED_RELEASES_ORGANIZATIONS",
                json!([org]).to_string(),
            )
        };

        let admin = format!("/api/v1/admin/organizations/{org}/projects");
        let create = |name: &str, repository: Option<&str>| {
            let body = json!({"name":name,"repositoryId":repository});
            browser.send("POST", &admin, Some(body))
        };
        let first = create("First", None).await?.1["id"]
            .as_str()
            .expect("a project")
            .to_owned();
        let second = create("Second", None).await?.1["id"]
            .as_str()
            .expect("a project")
            .to_owned();
        let bound = create("Bound", Some(REPOSITORY)).await?.1["id"]
            .as_str()
            .expect("a project")
            .to_owned();
        *fixture.projects.lock().unwrap() = vec![first.clone(), second.clone(), REPOSITORY.into()];
        let telemetry =
            |project: &str| format!("/api/v1/organizations/{org}/projects/{project}/telemetry");

        // A: the scope is (the instance's tenant, the project's own UUID) for every reader.
        let (status, created) = browser
            .send(
                "POST",
                &telemetry(&first),
                Some(json!({"operationId":Uuid::new_v4(),"environment":"production","name":"web"})),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{created}");
        assert_eq!(created["token"], "application-token");
        let writes: Vec<Seen> = fixture
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|seen| seen.method == "POST")
            .cloned()
            .collect();
        assert_eq!(
            writes
                .iter()
                .map(|seen| seen.path.as_str())
                .collect::<Vec<_>>(),
            ["/v1/telemetry/sources", "/v1/telemetry/credentials"]
        );
        for write in &writes {
            assert_eq!(
                (write.tenant.as_str(), write.token.as_str()),
                (WORKSPACE, INSTANCE_TOKEN)
            );
            assert_eq!(write.body["project_id"], first.as_str(), "{write:?}");
        }

        // G: when Signals refuses the credential, the project keeps no scope, so a
        // repository connected later still decides where its telemetry goes.
        fixture.refuse_credentials.store(true, Ordering::SeqCst);
        let (status, refused) = browser
            .send(
                "POST",
                &telemetry(&second),
                Some(json!({"operationId":Uuid::new_v4(),"environment":"production","name":"web"})),
            )
            .await?;
        fixture.refuse_credentials.store(false, Ordering::SeqCst);
        assert_ne!(status, StatusCode::OK, "{refused}");
        let kept: Option<String> = sqlx::query_scalar(
            "SELECT backend_project_id FROM project_telemetry_scopes WHERE project_id=$1",
        )
        .bind(second.parse::<Uuid>()?)
        .fetch_optional(&state.pool)
        .await?;
        assert_eq!(kept, None, "a refused credential kept the project's scope");
        for view in ["credentials", "incidents"] {
            let (status, records) = browser
                .get(&format!("{}?view={view}", telemetry(&first)))
                .await?;
            assert_eq!(status, StatusCode::OK, "{view}: {records}");
            let items = records["items"].as_array().expect("records");
            // B: the first project reads only its own records, never the second project's.
            assert_eq!(items.len(), 1, "{view}: {records}");
            assert_eq!(items[0]["project_id"], first.as_str(), "{view}");
            let read = fixture
                .seen
                .lock()
                .unwrap()
                .last()
                .cloned()
                .expect("a Signals read");
            assert!(
                read.query.contains(&format!("project_id={first}")),
                "{read:?}"
            );
            assert_eq!(
                (read.tenant.as_str(), read.token.as_str()),
                (WORKSPACE, INSTANCE_TOKEN)
            );
        }
        let (_, alerts) = browser.get("/api/v1/alerts").await?;
        let listed: Vec<&str> = alerts["projects"]
            .as_array()
            .expect("alert projects")
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        for project in [&first, &second, &bound] {
            assert!(listed.contains(&project.as_str()), "{project} in {alerts}");
        }

        // D: an explicit binding keeps its own scope while the instance entry exists.
        browser
            .get(&format!("{}?view=credentials", telemetry(&bound)))
            .await?;
        let read = fixture
            .seen
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("a Signals read");
        assert!(
            read.query.contains(&format!("project_id={REPOSITORY}")),
            "{read:?}"
        );
        assert_eq!(
            (read.tenant.as_str(), read.token.as_str()),
            (REPOSITORY_TENANT, "repository-operator")
        );

        // E: the readers of the execution scope see an unbound project, as before.
        let entry = browser.session_project(&first).await?;
        assert_eq!(entry["executionConfigured"], false);
        assert_eq!(entry["backendProjectId"], Value::Null);
        assert_eq!(entry["telemetryConfigured"], true);
        let actor: Uuid = session["user"]["id"]
            .as_str()
            .expect("the member")
            .parse()?;
        let thread = crate::workspace::create_thread_as(
            &state,
            actor,
            crate::workspace::CreateThread {
                org_id: org,
                project_id: Some(first.parse()?),
                idea: "Legacy run".into(),
                operation_id: "legacy-run".into(),
                attachment_ids: vec![],
            },
        )
        .await?;
        let run = crate::integrations::delivery::dispatch(
            &state,
            actor,
            &thread,
            "accept",
            &json!({}),
            "legacy-accept",
        )
        .await;
        assert!(
            matches!(&run, Err(AppError::Invalid(message)) if message == NOT_CONNECTED),
            "{run:?}"
        );
        browser
            .get(&format!(
                "/api/v1/admin/organizations/{org}/projects/{first}/releases"
            ))
            .await?;
        let releases = fixture
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|seen| seen.path == format!("/v1/managed/{org}/{first}/configuration"));
        assert!(
            releases,
            "Managed Releases reads the scope (organization, project)"
        );
        let (status, connected) = browser
            .send(
                "POST",
                &format!("{admin}/{first}/connection"),
                Some(json!({"repositoryId":REPOSITORY})),
            )
            .await?;
        assert_eq!(
            (status, connected["executionConfigured"].clone()),
            (StatusCode::OK, json!(true)),
            "{connected}"
        );

        // F: connecting a repository after a credential was issued keeps the project's
        // telemetry where that credential writes: the instance's tenant and its own UUID.
        let stored: (String, String) = sqlx::query_as(
            "SELECT backend_tenant_id,backend_project_id FROM project_telemetry_scopes WHERE project_id=$1",
        )
        .bind(first.parse::<Uuid>()?)
        .fetch_one(&state.pool)
        .await?;
        assert_eq!(stored, (WORKSPACE.to_owned(), first.clone()));
        let (status, records) = browser
            .get(&format!("{}?view=credentials", telemetry(&first)))
            .await?;
        assert_eq!(status, StatusCode::OK, "{records}");
        assert_eq!(records["items"][0]["project_id"], first.as_str(), "{records}");
        let read = fixture
            .seen
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("a Signals read");
        assert!(read.query.contains(&format!("project_id={first}")), "{read:?}");
        assert_eq!(
            (read.tenant.as_str(), read.token.as_str()),
            (WORKSPACE, INSTANCE_TOKEN)
        );
        let entry = browser.session_project(&first).await?;
        assert_eq!(
            (entry["executionConfigured"].clone(), entry["telemetryConfigured"].clone()),
            (json!(true), json!(true))
        );

        // C: a project of another organization than the entry's, or no entry, has no scope.
        for instance in [Some(Uuid::new_v4()), None] {
            configure(instance, org);
            let (status, refused) = browser
                .get(&format!("{}?view=credentials", telemetry(&second)))
                .await?;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
            assert_eq!(refused["error"], NOT_CONNECTED);
            assert_eq!(
                browser.session_project(&second).await?["telemetryConfigured"],
                false
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_unreadable_backend_credentials_never_stop_sign_in() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe { std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{not json") };
    studio_db::test_util::isolated("instance_telemetry_unreadable", move |pool| async move {
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let browser = Browser::sign_in(crate::router(state(pool, url, authz))).await?;
        let (_, session) = browser.get("/auth/session").await?;
        let org = session["organizations"][0]["id"]
            .as_str()
            .expect("an organization");
        let admin = format!("/api/v1/admin/organizations/{org}/projects");
        let (status, created) = browser
            .send("POST", &admin, Some(json!({"name":"First"})))
            .await?;
        assert_eq!(status, StatusCode::OK, "{created}");
        let project = created["id"].as_str().expect("a project");

        let (status, _) = browser.get("/auth/session").await?;
        assert_eq!(status, StatusCode::OK);
        let entry = browser.session_project(project).await?;
        assert_eq!(entry["telemetryConfigured"], false);
        assert_eq!(entry["executionConfigured"], false);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_member_whose_telemetry_thread_predates_untyped_threads_adds_another_application()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let fixture = Fixture::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let routes = Router::new().fallback(answer).with_state(fixture.clone());
    tokio::spawn(axum::serve(listener, routes).into_future());
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe {
        std::env::set_var("STUDIO_SIGNALS_URL", &origin);
        std::env::set_var("STUDIO_HARNESS_URL", &origin);
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            "instance-telemetry-secret-of-32-bytes",
        );
    }
    studio_db::test_util::isolated(
        "instance_telemetry_recorded_thread",
        move |pool| async move {
            let authz = crate::authz::Authorization::new(pool.clone()).await?;
            let browser = Browser::sign_in(crate::router(state(pool.clone(), url, authz))).await?;
            let (_, session) = browser.get("/auth/session").await?;
            let org: Uuid = session["organizations"][0]["id"]
                .as_str()
                .expect("an organization")
                .parse()?;
            configure(Some(org), org);
            let admin = format!("/api/v1/admin/organizations/{org}/projects");
            let (_, project) = browser
                .send("POST", &admin, Some(json!({"name":"First"})))
                .await?;
            let project: Uuid = project["id"].as_str().expect("a project").parse()?;
            *fixture.projects.lock().unwrap() = vec![project.to_string()];
            let telemetry = format!("/api/v1/organizations/{org}/projects/{project}/telemetry");
            let add = || {
                browser.send(
                "POST",
                &telemetry,
                Some(json!({"operationId":Uuid::new_v4(),"environment":"production","name":"web"})),
            )
            };
            let (status, created) = add().await?;
            assert_eq!(status, StatusCode::OK, "{created}");

            // The two thread requests Studio recorded while threads still had a kind and parents.
            let with_thread_kind = json!({"orgId":org,"projectId":project,"idea":"Telemetry investigations",
            "threadKind":"work","parentThreadIds":[]});
            let mut with_scope_parent = with_thread_kind.clone();
            with_scope_parent["scopeParentId"] = json!(project);
            let actor: Uuid = session["user"]["id"]
                .as_str()
                .expect("the member")
                .parse()?;
            let key = format!("telemetry-diagnostics:{project}");
            let mut answers = vec![];
            for recorded in [&with_thread_kind, &with_scope_parent] {
                sqlx::query("UPDATE commands SET request=$4,payload_hash=$5 WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3")
                    .bind(org)
                    .bind(actor)
                    .bind(&key)
                    .bind(recorded)
                    .bind(crate::workspace::request_hash(recorded)?)
                    .execute(&pool)
                    .await?;
                answers.push(add().await?);
            }
            let statuses: Vec<StatusCode> = answers.iter().map(|(status, _)| *status).collect();
            assert_eq!(statuses, [StatusCode::OK, StatusCode::OK], "{answers:?}");
            let threads: Vec<Value> = fixture
                .seen
                .lock()
                .unwrap()
                .iter()
                .filter(|seen| seen.path == "/v1/telemetry/sources")
                .map(|seen| seen.body["thread_id"].clone())
                .collect();
            let thread: Value = sqlx::query_scalar(
                "SELECT result->'id' FROM commands WHERE org_id=$1 AND actor_id=$2 AND operation_id=$3",
            )
            .bind(org)
            .bind(actor)
            .bind(&key)
            .fetch_one(&pool)
            .await?;
            assert_eq!(threads, [thread.clone(), thread.clone(), thread], "every application reports to the recorded thread");
            Ok(())
        },
    )
    .await
}

/// Settings takes the longest environment Signals does: the key, given once, reaches the admin.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_128_character_environment_keeps_its_new_key() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let routes = Router::new()
        .fallback(answer)
        .with_state(Fixture::default());
    tokio::spawn(axum::serve(listener, routes).into_future());
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe {
        std::env::set_var("STUDIO_SIGNALS_URL", &origin);
        std::env::set_var("STUDIO_HARNESS_URL", &origin);
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            "instance-telemetry-secret-of-32-bytes",
        );
    }
    studio_db::test_util::isolated("telemetry_long_environment", move |pool| async move {
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let browser = Browser::sign_in(crate::router(state(pool.clone(), url, authz))).await?;
        let (_, session) = browser.get("/auth/session").await?;
        let org: Uuid = session["organizations"][0]["id"]
            .as_str()
            .expect("an organization")
            .parse()?;
        configure(Some(org), org);
        let (_, project) = browser
            .send(
                "POST",
                &format!("/api/v1/admin/organizations/{org}/projects"),
                Some(json!({"name":"First"})),
            )
            .await?;
        let project = project["id"].as_str().expect("a project");
        let environment = "e".repeat(128);
        let (status, created) = browser
            .send(
                "POST",
                &format!("/api/v1/organizations/{org}/projects/{project}/telemetry"),
                Some(json!({"operationId":Uuid::new_v4(),"environment":environment,"name":"web"})),
            )
            .await?;
        assert_eq!(status, StatusCode::OK, "{created}");
        assert_eq!(created["token"], "application-token");
        let kept: String = sqlx::query_scalar(
            "SELECT environment FROM telemetry_applications WHERE credential_id=$1::uuid",
        )
        .bind(created["id"].as_str())
        .fetch_one(&pool)
        .await?;
        assert_eq!(kept, environment);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_otlp_http_checks_exact_body_limit_and_retry_after() -> anyhow::Result<()> {
    use axum::{
        extract::DefaultBodyLimit,
        http::{HeaderMap, header},
        routing::post,
    };
    const MAX_BODY: usize = 4 * 1024 * 1024;
    use opentelemetry_proto::tonic::{
        collector::logs::v1::ExportLogsServiceRequest,
        common::v1::{AnyValue, any_value::Value as OtlpValue},
        logs::v1::{LogRecord, ResourceLogs, ScopeLogs},
    };
    use prost::Message;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let upstream = tokio::spawn(async move {
        let fixture = Router::new()
            .route(
                "/otlp/v1/logs",
                post(|headers: HeaderMap, body: axum::body::Bytes| async move {
                    assert_eq!(body.len(), MAX_BODY);
                    let batch = ExportLogsServiceRequest::decode(body).unwrap();
                    assert_eq!(batch.resource_logs.len(), 1);
                    match headers[header::AUTHORIZATION].to_str().unwrap() {
                        "Bearer fixture-429" => {
                            (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "3")])
                        }
                        "Bearer fixture-503" => (
                            StatusCode::SERVICE_UNAVAILABLE,
                            [(header::RETRY_AFTER, "5")],
                        ),
                        other => panic!("unexpected fixture authorization {other}"),
                    }
                }),
            )
            .layer(DefaultBodyLimit::max(MAX_BODY + 1));
        axum::serve(listener, fixture).await.unwrap();
    });
    let previous = std::env::var_os("STUDIO_SIGNALS_URL");
    unsafe { std::env::set_var("STUDIO_SIGNALS_URL", &url) };
    let result = studio_db::test_util::isolated("otlp_http_export", |pool| async move {
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let app = crate::router(state(pool, url, authz));
        for (size, status, token, retry_after) in [
            (
                MAX_BODY,
                StatusCode::SERVICE_UNAVAILABLE,
                "Bearer fixture-503",
                Some("5"),
            ),
            (
                MAX_BODY,
                StatusCode::TOO_MANY_REQUESTS,
                "Bearer fixture-429",
                Some("3"),
            ),
            (
                MAX_BODY + 1,
                StatusCode::PAYLOAD_TOO_LARGE,
                "Bearer fixture-503",
                None,
            ),
        ] {
            let make_batch = |text| ExportLogsServiceRequest {
                resource_logs: vec![ResourceLogs {
                    scope_logs: vec![ScopeLogs {
                        log_records: vec![LogRecord {
                            body: Some(AnyValue {
                                value: Some(OtlpValue::StringValue(text)),
                            }),
                            ..Default::default()
                        }],
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
            };
            let overhead = make_batch("x".repeat(size)).encoded_len() - size;
            let batch = make_batch("x".repeat(size - overhead)).encode_to_vec();
            assert_eq!(batch.len(), size);
            let response = app
                .clone()
                .oneshot(
                    Request::post("/otlp/v1/logs")
                        .header(header::AUTHORIZATION, token)
                        .header(header::CONTENT_TYPE, "application/x-protobuf")
                        .body(Body::from(batch))?,
                )
                .await?;
            assert_eq!(response.status(), status);
            assert_eq!(
                response
                    .headers()
                    .get(header::RETRY_AFTER)
                    .map(|value| value.to_str().unwrap()),
                retry_after
            );
        }
        Ok(())
    })
    .await;
    unsafe {
        match previous {
            Some(previous) => std::env::set_var("STUDIO_SIGNALS_URL", previous),
            None => std::env::remove_var("STUDIO_SIGNALS_URL"),
        }
    }
    upstream.abort();
    result
}
