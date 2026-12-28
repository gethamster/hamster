//! The configured owner is unreachable. Only the project's serving workspace
//! can answer the probe, and an incompatible one must see no session request.
use super::*;
use crate::integrations::conversations::fake_harness::Environment;
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering::SeqCst},
};

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL, workspace HTTP fixture"]
async fn postgres_knowledge_review_waits_for_workspace_upgrade() -> anyhow::Result<()> {
    studio_db::test_util::isolated("review_upgrade", exercise).await
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _env = Environment::capture();
    let state = crate::agent_access_capacity_smoke::state(pool.clone()).await?;
    let project = crate::agent_access_capacity_smoke::sign_in(&state)
        .await?
        .project;
    let (org, actor): (Uuid, Uuid) =
        sqlx::query_as("SELECT org_id,creator_id FROM resources WHERE id=$1")
            .bind(project)
            .fetch_one(&pool)
            .await?;
    // SAFETY: database smokes run serially and Environment restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":"http://127.0.0.1:9","applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:9");
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    let level = Arc::new(AtomicUsize::new(5));
    let served = level.clone();
    let posts = Arc::new(AtomicUsize::new(0));
    let seen = posts.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/sandboxes/test/", listener.local_addr()?);
    let binding = Uuid::new_v4();
    let app = Router::new()
        .route(
            "/sandboxes/test/version",
            get(move || {
                let max = served.load(SeqCst);
                async move {
                    let interfaces = if max == 0 {
                        json!({})
                    } else {
                        json!({"agent-harness":{"serves":{"min":4,"max":max}}})
                    };
                    Json(json!({"component":"agent","interfaces":interfaces}))
                }
            }),
        )
        .route(
            "/sandboxes/test/eve/v1/info",
            get(move |headers: HeaderMap| async move {
                let proof = headers["x-studio-assertion"].to_str().unwrap();
                let key =
                    crate::team_work::workspace::binding_key(&"s".repeat(48), binding).unwrap();
                let claims = crate::identity_fixture::session_context(proof, &key);
                if claims["dream_run"] == "knowledge" {
                    StatusCode::FORBIDDEN.into_response()
                } else {
                    Json(json!({"kind":"eve-agent-info","version":4})).into_response()
                }
            }),
        )
        .route(
            "/sandboxes/test/eve/v1/session",
            post(move || {
                seen.fetch_add(1, SeqCst);
                async { StatusCode::FORBIDDEN }
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    sqlx::query(
        "INSERT INTO team_workspaces(project_id,org_id,phase,generation) VALUES($1,$2,'active',1)",
    )
    .bind(project)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'test','test',$3)").bind(binding).bind(project).bind(url).execute(&pool).await?;
    sqlx::query("INSERT INTO knowledge_maintenance_projects(project_id,granted_by,enabled,comparisons,next_review) VALUES($1,$2,true,3,now())").bind(project).bind(actor).execute(&pool).await?;
    for max in [5, 0] {
        level.store(max, SeqCst);
        let outcome = tick_with_contention(&state, None).await?;
        assert!(matches!(
            outcome,
            TickOutcome::BackedOff {
                reason: "workspace_agent_outdated",
                ..
            }
        ));
        assert_eq!(posts.load(SeqCst), 0);
        sqlx::query("UPDATE knowledge_maintenance_runs SET started_at=now()-interval '1 hour'")
            .execute(&pool)
            .await?;
        let run = request_run_now(&state, project, actor).await?;
        assert!(run.already_active);
        assert_eq!(run.run.state, "queued");
        assert_eq!(run.run.trigger, "scheduled");
        assert_eq!(
            run.run.deferred_reason.as_deref(),
            Some(
                "Chief's workspace agent is older than this Studio; reviews resume after the agent updates"
            )
        );
        assert!(matches!(
            tick_with_contention(&state, None).await?,
            TickOutcome::NoDueProject
        ));
        let counts: (i64,i64,i64) = sqlx::query_as("SELECT count(*),count(finished_at),sum(model_calls)::bigint FROM knowledge_maintenance_runs").fetch_one(&pool).await?;
        assert_eq!(counts, (1, 0, 0));
        println!("level={max} {outcome:?} {counts:?} {:?}", run.run);
        sqlx::query("UPDATE knowledge_maintenance_projects SET next_review=now()")
            .execute(&pool)
            .await?;
    }
    // Once the level is sufficient a real session refusal must stay a failure.
    level.store(6, SeqCst);
    assert!(matches!(
        tick_with_contention(&state, None).await,
        Err(AppError::ForbiddenBecause(_))
    ));
    assert_eq!(posts.load(SeqCst), 1);
    let states: Vec<String> = sqlx::query_scalar("SELECT state FROM knowledge_maintenance_runs")
        .fetch_all(&pool)
        .await?;
    assert_eq!(states, ["failed"]);
    // A review nobody could send leaves the guidance as it was, and the next try waits.
    let left: (i64, i64, bool) = sqlx::query_as("SELECT (SELECT count(*) FROM knowledge_file_publications),(SELECT count(*) FROM knowledge_maintenance_reviews),next_review>now()+interval '11 hours' FROM knowledge_maintenance_projects")
        .fetch_one(&pool)
        .await?;
    assert_eq!(left, (0, 0, true));
    assert!(matches!(
        tick_with_contention(&state, None).await?,
        TickOutcome::NoDueProject
    ));
    assert_eq!(
        posts.load(SeqCst),
        1,
        "a failing send does not repeat at once"
    );
    server.abort();
    Ok(())
}

/// One whole review step on a background pool of one connection, as a small workspace has: the
/// review reaches the agent, though a send holds a connection while it uses others.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "isolated TEST_DATABASE_URL, workspace HTTP fixture"]
async fn postgres_knowledge_review_is_sent_on_one_background_connection() -> anyhow::Result<()> {
    use crate::integrations::conversations::fake_harness::Harness;
    let scratch = studio_db::test_util::TestSchema::create("review_one_connection", 2).await?;
    let result = async {
        let live = crate::db_watch::pool_options(5)
            .connect_with(scratch.options())
            .await?;
        let state = crate::agent_access_capacity_smoke::state(live.clone()).await?;
        let small = crate::db_watch::pool_options(1)
            .connect_with(scratch.options())
            .await?;
        let background = AppState {
            authz: Arc::new(state.authz.on_pool(small.clone())),
            pool: small,
            config: state.config.clone(),
        };
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _env = Environment::capture();
        let project = crate::agent_access_capacity_smoke::sign_in(&state)
            .await?
            .project;
        let (org, actor): (Uuid, Uuid) =
            sqlx::query_as("SELECT org_id,creator_id FROM resources WHERE id=$1")
                .bind(project)
                .fetch_one(&live)
                .await?;
        let harness = Harness::default();
        let (runtime, server) = harness.serve().await?;
        // SAFETY: database smokes run serially and Environment restores these on drop.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", &runtime);
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        }
        sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation) VALUES($1,$2,'active',1)")
            .bind(project).bind(org).execute(&live).await?;
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'test','test',$3)")
            .bind(Uuid::new_v4()).bind(project).bind(format!("{runtime}/sandboxes/test/"))
            .execute(&live).await?;
        sqlx::query("INSERT INTO knowledge_maintenance_projects(project_id,granted_by,enabled,comparisons,next_review) VALUES($1,$2,true,3,now())")
            .bind(project).bind(actor).execute(&live).await?;
        let started = std::time::Instant::now();
        // The review waits until its turn ends, and the stand-in only answers: end the turn once it
        // was asked. It ends without a review; what counts is that it was asked.
        let agent = harness.clone();
        let turn = tokio::spawn(async move {
            loop {
                let asked = (agent.sessions.lock().unwrap().iter())
                    .find(|(_, events)| !events.is_empty())
                    .map(|(session, _)| session.clone());
                if let Some(session) = asked {
                    return agent.emit(&session, json!({"type":"turn.completed","data":{"turnId":0}}));
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        });
        let step = tokio::time::timeout(
            std::time::Duration::from_secs(60),
            tick_with_contention(&background, Some(&state)),
        )
        .await;
        turn.abort();
        let step = step?;
        let sent = harness.messages.lock().unwrap().len();
        println!(
            "MEASURE one review step on one connection: {step:?}, sent {sent}, after {:?}",
            started.elapsed()
        );
        server.abort();
        anyhow::ensure!(sent == 1, "one message starts the review, {sent} were sent");
        anyhow::ensure!(
            !matches!(step, Err(AppError::Database(_))),
            "the review waited for its own connection"
        );
        Ok(())
    }
    .await;
    scratch.drop().await?;
    result
}
