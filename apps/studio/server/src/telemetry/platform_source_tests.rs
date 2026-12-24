//! PostgreSQL + the HTTP router against a stand-in Signals that keeps credentials as the
//! real one does. A project with its own Signals connection takes, lists and revokes
//! applications as any project does; the installer's own are never revoked from Studio.
use super::instance_scope_tests::{Browser, state};
use crate::error::AppError;
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::StatusCode,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const TENANT: &str = "platform-tenant";
const BACKEND: &str = "platform-key";
const OTHER_BACKEND: &str = "ordinary-key";
const RECEIVED: &str = "2026-12-22T10:00:00Z";

#[derive(Default)]
struct Store {
    records: Vec<Value>,
    /// The Signals project each accepted OTLP export landed in.
    landed: Vec<String>,
    /// Paths of the management writes received.
    writes: Vec<String>,
}

#[derive(Clone, Default)]
struct Signals(Arc<Mutex<Store>>);

impl Signals {
    async fn start(&self) -> anyhow::Result<String> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let routes = Router::new().fallback(answer).with_state(self.clone());
        tokio::spawn(axum::serve(listener, routes).into_future());
        Ok(origin)
    }

    /// An application made outside Studio, as the telemetry installer makes them.
    fn has(&self, project: &str, name: &str, scope: &str, received: Option<&str>) -> Uuid {
        let id = Uuid::new_v4();
        let mut record = json!({"id":id,"tenant_id":TENANT,"project_id":project,"scope":scope,
            "environment":"production","name":name});
        if let Some(received) = received {
            record["last_received_at"] = json!(received);
        }
        self.0.lock().unwrap().records.push(record);
        id
    }

    fn writes(&self) -> Vec<String> {
        self.0.lock().unwrap().writes.clone()
    }
}

/// The key of an application: a fixture value only this file's Signals accepts.
fn key_of(id: &str) -> String {
    format!("fixture-{id}")
}

async fn answer(State(signals): State<Signals>, request: Request) -> (StatusCode, Json<Value>) {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 1 << 20).await.unwrap_or_default();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let bearer = parts.headers["authorization"]
        .to_str()
        .unwrap_or("")
        .trim_start_matches("Bearer ")
        .to_owned();
    let query = parts.uri.query().unwrap_or("").to_owned();
    let path = parts.uri.path().trim_start_matches('/').to_owned();
    let segments: Vec<&str> = path.split('/').collect();
    let mut store = signals.0.lock().unwrap();
    if parts.method == "POST" && segments[0] == "v1" {
        store.writes.push(path.clone());
    }
    let missing = (StatusCode::NOT_FOUND, Json(json!({"error":"not found"})));
    match (parts.method.as_str(), segments.as_slice()) {
        ("GET", ["v1", "telemetry", "credentials"]) => {
            let items: Vec<&Value> = store
                .records
                .iter()
                .filter(|item| {
                    let project = item["project_id"].as_str().unwrap_or_default();
                    query.contains(&format!("project_id={project}"))
                })
                .collect();
            (StatusCode::OK, Json(json!({"items":items})))
        }
        ("GET", ["v1", "telemetry", "credentials", id]) => store
            .records
            .iter()
            .find(|item| item["id"] == *id)
            .map_or(missing, |item| (StatusCode::OK, Json(item.clone()))),
        ("POST", ["v1", "telemetry", "credentials", id, "revoke"]) => {
            let Some(item) = store.records.iter_mut().find(|item| item["id"] == *id) else {
                return missing;
            };
            item["revoked_at"] = json!(RECEIVED);
            (StatusCode::OK, Json(item.clone()))
        }
        ("POST", ["v1", "telemetry", "credentials"]) => {
            let id = Uuid::new_v4().to_string();
            let mut record = body;
            record["id"] = json!(id);
            record["tenant_id"] = json!(TENANT);
            store.records.push(record.clone());
            record["token"] = json!(key_of(&id));
            (StatusCode::OK, Json(record))
        }
        ("GET", ["v1", "telemetry", "error-mutes"]) => (StatusCode::OK, Json(json!({"items":[]}))),
        ("POST", ["v1", "telemetry", "sources"]) => (StatusCode::OK, Json(json!({}))),
        ("POST", ["otlp", "v1", _]) => {
            let project = store.records.iter().find_map(|item| {
                let id = item["id"].as_str()?;
                (key_of(id) == bearer && item["revoked_at"].is_null())
                    .then(|| item["project_id"].as_str().map(str::to_owned))?
            });
            match project {
                Some(project) => {
                    store.landed.push(project);
                    (StatusCode::OK, Json(json!({})))
                }
                None => (StatusCode::UNAUTHORIZED, Json(json!({"error":"unknown"}))),
            }
        }
        _ => missing,
    }
}

/// `project` reads the platform source at `platform`; the public address feeds `public`.
fn configure(org: Uuid, project: Uuid, platform: &str, public: &str) {
    let entries = json!({
        BACKEND: {"organizationId":org,"tenantId":TENANT,"repo":"/repositories/platform.git",
            "signalsToken":"fixture-operator",
            "signalsConnection":{"studioProjectId":project,"url":platform,"token":"fixture-platform"}},
        OTHER_BACKEND: {"organizationId":org,"tenantId":TENANT,"repo":"/repositories/app.git",
            "signalsToken":"fixture-operator"},
    });
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe {
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", entries.to_string());
        std::env::set_var("STUDIO_SIGNALS_URL", public);
        std::env::set_var("STUDIO_HARNESS_URL", public);
        std::env::set_var(
            "STUDIO_HARNESS_SERVICE_SECRET",
            "platform-source-secret-of-32-bytes-or-more",
        );
    }
}

async fn create_project(
    browser: &Browser,
    org: Uuid,
    name: &str,
    key: &str,
) -> anyhow::Result<Uuid> {
    let (status, created) = browser
        .send(
            "POST",
            &format!("/api/v1/admin/organizations/{org}/projects"),
            Some(json!({"name":name,"repositoryId":key})),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{created}");
    Ok(created["id"].as_str().expect("a project").parse()?)
}

fn item(list: &Value, id: Uuid) -> &Value {
    list["items"]
        .as_array()
        .expect("applications")
        .iter()
        .find(|item| item["id"] == id.to_string())
        .unwrap_or_else(|| panic!("{id} in {list}"))
}

struct Setup {
    state: crate::AppState,
    browser: Browser,
    org: Uuid,
    project: Uuid,
    /// May read the project, not manage its access.
    reader: Uuid,
}

async fn setup(
    pool: sqlx::PgPool,
    url: String,
    platform: &str,
    public: &str,
) -> anyhow::Result<Setup> {
    let authz = crate::authz::Authorization::new(pool.clone()).await?;
    let state = state(pool.clone(), url, authz);
    let browser = Browser::sign_in(crate::router(state.clone())).await?;
    let (_, session) = browser.get("/auth/session").await?;
    let org: Uuid = session["organizations"][0]["id"]
        .as_str()
        .expect("an organization")
        .parse()?;
    configure(org, Uuid::nil(), platform, public);
    let project = create_project(&browser, org, "Platform Operations", BACKEND).await?;
    configure(org, project, platform, public);
    let reader = Uuid::new_v4();
    crate::authz::test_roles::seed_test_roles(&mut *pool.acquire().await?, org).await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Reader')")
        .bind(reader)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(reader)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(reader).execute(&pool).await?;
    Ok(Setup {
        state,
        browser,
        org,
        project,
        reader,
    })
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_project_with_its_own_signals_connection_takes_applications_as_any_project()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let signals = Signals::default();
    let origin = signals.start().await?;
    configure(Uuid::nil(), Uuid::nil(), &origin, &origin);
    studio_db::test_util::isolated("platform_source_add", move |pool| async move {
        let Setup {
            state,
            browser,
            org,
            project,
            reader,
        } = setup(pool.clone(), url, &origin, &origin).await?;
        // Two more projects: an ordinary one, and one on the same repository key.
        let ordinary = create_project(&browser, org, "System", OTHER_BACKEND).await?;
        create_project(&browser, org, "Same repository", BACKEND).await?;
        let telemetry =
            |project: Uuid| format!("/api/v1/organizations/{org}/projects/{project}/telemetry");
        let send = |key: String| {
            let request = axum::http::Request::builder()
                .method("POST")
                .uri("/otlp/v1/logs")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from("{}"))
                .unwrap();
            let app = crate::router(state.clone());
            async move {
                tower::ServiceExt::oneshot(app, request)
                    .await
                    .map(|answer| answer.status())
            }
        };

        for (project, backend) in [(project, BACKEND), (ordinary, OTHER_BACKEND)] {
            let (_, list) = browser.get(&telemetry(project)).await?;
            assert_eq!(list["addRefusal"], Value::Null, "{list}");
            let body =
                json!({"operationId":Uuid::new_v4(),"environment":"production","name":"alerts"});
            let (status, created) = browser
                .send("POST", &telemetry(project), Some(body))
                .await?;
            assert_eq!(status, StatusCode::OK, "{created}");
            assert_eq!(created["scope"], "product");
            let key = created["token"]
                .as_str()
                .expect("the key, shown once")
                .to_owned();
            let id: Uuid = created["id"].as_str().expect("an application").parse()?;
            let (_, list) = browser.get(&telemetry(project)).await?;
            assert_eq!(item(&list, id)["name"], "alerts");
            assert!(!super::contains_token_key(&list));
            let mutes = format!("{}/error-mutes", telemetry(project));
            assert_eq!(browser.get(&mutes).await?.1["supported"], true);

            assert_eq!(send(key.clone()).await?, StatusCode::OK);
            assert_eq!(
                std::mem::take(&mut signals.0.lock().unwrap().landed),
                [backend]
            );

            let path = format!("{}/{id}/revoke", telemetry(project));
            let (status, revoked) = browser
                .send("POST", &path, Some(json!({"operationId":Uuid::new_v4()})))
                .await?;
            assert_eq!(status, StatusCode::OK, "{revoked}");
            assert_eq!(send(key).await?, StatusCode::UNAUTHORIZED);
            assert!(signals.0.lock().unwrap().landed.is_empty());
        }

        // Alert rules count only the platform's records in the one with its own connection.
        let (_, alerts) = browser.get("/api/v1/alerts").await?;
        for (id, platform) in [(project, true), (ordinary, false)] {
            let listed = alerts["projects"].as_array().expect("projects");
            let found = listed.iter().find(|item| item["id"] == id.to_string());
            assert_eq!(found.expect("a project")["platform"], platform, "{alerts}");
        }

        let before = signals.writes();
        let denied = super::application::create(
            &state,
            reader,
            org,
            project,
            "denied",
            "production",
            "alerts",
        )
        .await;
        assert!(matches!(denied, Err(AppError::Forbidden)), "{denied:?}");
        assert_eq!(signals.writes(), before);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_the_installers_applications_are_listed_and_never_revoked_here()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let (platform, public) = (Signals::default(), Signals::default());
    let platform_url = platform.start().await?;
    let public_url = public.start().await?;
    configure(Uuid::nil(), Uuid::nil(), &platform_url, &public_url);
    studio_db::test_util::isolated("platform_source_list", move |pool| async move {
        let Setup {
            state,
            browser,
            org,
            project,
            reader,
        } = setup(pool.clone(), url, &platform_url, &public_url).await?;
        let telemetry = format!("/api/v1/organizations/{org}/projects/{project}/telemetry");
        let elsewhere = platform.has(OTHER_BACKEND, "web", "product", None);

        for (setup, public_url) in [
            ("separate Signals", &public_url),
            ("same Signals", &platform_url),
        ] {
            configure(org, project, &platform_url, public_url);
            let studio = platform.has(BACKEND, "studio", "system", Some(RECEIVED));
            let broker = platform.has(
                BACKEND,
                "model-broker-inference",
                "inference",
                Some(RECEIVED),
            );
            let added = platform.has(BACKEND, "alerts", "product", None);

            let (status, list) = browser.get(&telemetry).await?;
            assert_eq!(status, StatusCode::OK, "{setup}: {list}");
            for installed in [studio, broker] {
                assert_eq!(
                    item(&list, installed)["last_received_at"],
                    RECEIVED,
                    "{setup}"
                );
            }
            assert_eq!(item(&list, added)["scope"], "product", "{setup}");
            assert!(
                !list.to_string().contains(&elsewhere.to_string()),
                "{setup}: {list}"
            );
            super::records(&state, reader, org, project, None).await?;

            let revoke = |credential: Uuid| {
                let path = format!("{telemetry}/{credential}/revoke");
                let browser = &browser;
                async move {
                    browser
                        .send("POST", &path, Some(json!({"operationId":Uuid::new_v4()})))
                        .await
                }
            };
            let before = platform.writes();
            for installed in [studio, broker] {
                let (status, refused) = revoke(installed).await?;
                assert_eq!(status, StatusCode::CONFLICT, "{setup}: {refused}");
                assert!(
                    refused["error"]
                        .as_str()
                        .unwrap_or("")
                        .starts_with("The platform uses this application"),
                    "{refused}"
                );
            }
            assert_eq!(
                revoke(elsewhere).await?.0,
                StatusCode::NOT_FOUND,
                "{setup}: another project's"
            );
            let denied =
                super::revoke_credential(&state, reader, org, project, added, Uuid::new_v4()).await;
            assert!(
                matches!(denied, Err(AppError::Forbidden)),
                "{setup}: {denied:?}"
            );
            assert_eq!(
                platform.writes(),
                before,
                "{setup}: a refusal reaches no Signals write"
            );
            let (status, revoked) = revoke(added).await?;
            assert_eq!(status, StatusCode::OK, "{setup}: {revoked}");
        }

        // A separate Signals would issue a token the public address refuses: nothing is issued.
        configure(org, project, &platform_url, &public_url);
        let before = platform.writes();
        let (_, list) = browser.get(&telemetry).await?;
        assert!(
            list["addRefusal"]
                .as_str()
                .unwrap_or("")
                .contains("separate Signals"),
            "{list}"
        );
        let body = json!({"operationId":Uuid::new_v4(),"environment":"production","name":"alerts"});
        let (status, refused) = browser.send("POST", &telemetry, Some(body)).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["error"], list["addRefusal"]);
        assert_eq!(platform.writes(), before);
        assert!(
            public.writes().is_empty(),
            "the public Signals is never written"
        );
        Ok(())
    })
    .await
}
