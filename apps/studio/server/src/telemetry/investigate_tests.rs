//! Investigate on a trace, through the HTTP router and PostgreSQL, with Signals served by a
//! local fixture.
use super::instance_scope_tests as instance;
use crate::AppState;
use axum::{Json, Router, http::StatusCode, http::Uri};
use serde_json::{Value, json};
use std::{
    future::IntoFuture as _,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

pub(crate) const TRACE: &str = "8064630b537c44d3bd71503187fa9e7d";

/// Signals' answer to the incident list; `None` makes that read fail.
type Incidents = Arc<Mutex<Option<Vec<Value>>>>;

/// A signed-in member of two projects; `project` has its hand-off on.
#[allow(dead_code, reason = "each test uses the parts it needs")]
pub(crate) struct World {
    pub state: AppState,
    pub org: Uuid,
    pub project: Uuid,
    pub other: Uuid,
    pub actor: Uuid,
    browser: instance::Browser,
    incidents: Incidents,
}

#[allow(dead_code, reason = "each test uses the parts it needs")]
impl World {
    pub fn serve(&self, incidents: Option<Vec<Value>>) {
        *self.incidents.lock().unwrap() = incidents;
    }

    /// One click on Investigate: a new operation each time, as the page sends it.
    pub async fn investigate(&self, trace: &str) -> anyhow::Result<Uuid> {
        let evidence = json!({"traceId":trace,"scope":"product","environment":"production",
            "start":"2026-12-30T07:00:00Z","end":"2026-12-30T07:10:00Z"});
        let request = json!({"operationId":Uuid::new_v4(),"kind":"trace","evidence":evidence});
        let (status, item) = self
            .send(self.project, "POST", "investigate", Some(request))
            .await?;
        anyhow::ensure!(status == StatusCode::OK, "{status} {item}");
        Ok(serde_json::from_value(item["id"].clone())?)
    }

    /// A request to a project's telemetry API, as the page sends it.
    pub async fn send(
        &self,
        project: Uuid,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> anyhow::Result<(StatusCode, Value)> {
        let org = self.org;
        let path = format!("/api/v1/organizations/{org}/projects/{project}/telemetry/{path}");
        self.browser.send(method, &path, body).await
    }

    pub async fn evidence(&self, job: Uuid) -> anyhow::Result<Value> {
        Ok(
            sqlx::query_scalar("SELECT analysis_input FROM signals_discovery_jobs WHERE id=$1")
                .bind(job)
                .fetch_one(&self.state.pool)
                .await?,
        )
    }

    /// Ends an investigation as the worker does.
    pub async fn end(&self, job: Uuid) -> anyhow::Result<()> {
        sqlx::query("UPDATE signals_discovery_jobs SET state='insufficient_evidence',analysis_input=NULL WHERE id=$1")
            .bind(job)
            .execute(&self.state.pool)
            .await?;
        Ok(())
    }
}

/// Runs `test` in a schema of its own. Needs `TEST_DATABASE_URL`.
pub(crate) async fn investigations(
    name: &str,
    test: impl AsyncFnOnce(&World) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let incidents: Incidents = Arc::new(Mutex::new(Some(vec![])));
    let served = incidents.clone();
    let routes = Router::new().fallback(move |uri: Uri| {
        let served = served.lock().unwrap().clone();
        async move {
            if uri.path() == "/v1/incidents" {
                return match served {
                    Some(items) => (StatusCode::OK, Json(json!({"items":items}))),
                    None => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({}))),
                };
            }
            let trace = uri.path().rsplit('/').next().unwrap_or_default();
            let span = json!({"trace_id":trace,"operation":"studio.http.request",
                "status":"error","scope":"product"});
            let page = json!({"trace_id":trace,"spans":[span],"next_cursor":""});
            (StatusCode::OK, Json(page))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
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
    let scratch = studio_db::test_util::TestSchema::create(name, 8).await?;
    let pool = scratch.pool();
    let result = async {
        studio_db::migrate(&pool).await?;
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let state = instance::state(pool.clone(), url, authz);
        let browser = instance::Browser::sign_in(crate::router(state.clone())).await?;
        let (_, session) = browser.get("/auth/session").await?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        instance::configure(Some(org), org);
        let mut projects = vec![];
        for name in ["First", "Second"] {
            let path = format!("/api/v1/admin/organizations/{org}/projects");
            let (_, project) = browser.send("POST", &path, Some(json!({"name":name}))).await?;
            projects.push(serde_json::from_value::<Uuid>(project["id"].clone())?);
        }
        let (project, grant) = (projects[0], Uuid::new_v4());
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Incidents',md5($1::text),now()+interval '30 days')")
            .bind(grant).bind(actor).bind(org).bind(project).execute(&pool).await?;
        sqlx::query("INSERT INTO signals_discovery_settings(project_id,org_id,grant_id,updated_by) VALUES($1,$2,$3,$4)")
            .bind(project).bind(org).bind(grant).bind(actor).execute(&pool).await?;
        sqlx::query("INSERT INTO signals_discovery_cursors(project_id,grant_id) VALUES($1,$2)")
            .bind(project).bind(grant).execute(&pool).await?;
        let other = projects[1];
        test(&World { state, org, project, other, actor, browser, incidents }).await
    }
    .await;
    scratch.drop().await?;
    result
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_investigate_keeps_the_traces_spans_for_the_analysis() -> anyhow::Result<()> {
    investigations("investigate_trace", async |world| {
        let job = world.investigate(TRACE).await?;
        let input = world.evidence(job).await?;
        assert_eq!(input["spans"][0]["operation"], "studio.http.request");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn postgres_a_trace_has_one_investigation_at_a_time() -> anyhow::Result<()> {
    investigations("one_trace_investigation", async |world| {
        // Clicks at the same moment start one.
        let click = || world.investigate(TRACE);
        let (first, b, c, d) = tokio::try_join!(click(), click(), click(), click())?;
        assert_eq!([b, c, d], [first; 3]);
        // A later click opens it while it waits and while it runs, in either letter case.
        assert_eq!(click().await?, first);
        sqlx::query("UPDATE signals_discovery_jobs SET dispatched_at=now() WHERE id=$1")
            .bind(first)
            .execute(&world.state.pool)
            .await?;
        assert_eq!(world.investigate(&TRACE.to_uppercase()).await?, first);
        assert_ne!(world.investigate(&"b".repeat(32)).await?, first);
        // Once it ended, a new one starts.
        world.end(first).await?;
        let old = click().await?;
        assert_ne!(old, first);
        sqlx::query(
            "UPDATE signals_discovery_jobs SET created_at=now()-interval '3 hours' WHERE id=$1",
        )
        .bind(old)
        .execute(&world.state.pool)
        .await?;
        assert_ne!(
            click().await?,
            old,
            "a job past its age limit does not hold the trace"
        );
        Ok(())
    })
    .await
}
