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
    server.abort();
    Ok(())
}
