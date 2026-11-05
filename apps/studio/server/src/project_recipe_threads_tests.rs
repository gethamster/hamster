//! Over real HTTP, Casbin, PostgreSQL and S3: an approving member starts a recipe
//! thread through the delegation path; the thread belongs to the project, so
//! another member sees it and who started it; approve and a connected agent are
//! required; replays return the same thread.
use super::*;
use crate::model_access::smoke::{body, get, http, seed};
use axum::{
    Json,
    extract::{Path, State},
};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use tower::ServiceExt;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; uses an isolated PostgreSQL schema"]
async fn postgres_recipe_thread_is_project_work() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("recipe_threads", 5).await?;
    let result = exercise(scratch.pool()).await;
    scratch.drop().await?;
    result
}

/// A second signed-in member of the organization, as the smoke identity creates one.
async fn teammate(app: &Router) -> anyhow::Result<(String, String, Uuid)> {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/auth/smoke")
                .header("content-type", "application/json")
                .header(
                    "x-studio-smoke-token",
                    "isolated-smoke-identity-token-0000000000",
                )
                .body(Body::from(
                    json!({"identity":"recipe-teammate"}).to_string(),
                ))?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .find_map(|v| {
            let s = v.to_str().ok()?;
            s.contains("studio-session-")
                .then(|| s.split(';').next().unwrap().to_owned())
        })
        .expect("teammate session");
    let session = body(get(app, "/auth/session", &cookie).await).await;
    let csrf = session["csrfToken"].as_str().expect("csrf").to_owned();
    let user: Uuid = session["user"]["id"].as_str().expect("user").parse()?;
    Ok((cookie, csrf, user))
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let identity = crate::identity_fixture::Fixture::start().await?;
    let (state, _, cookie, session) = seed(pool.clone()).await?;
    let app = Router::new()
        .merge(crate::auth::router())
        .merge(crate::project_recipes::router())
        .with_state(state.clone());
    let actor: Uuid = session["user"]["id"].as_str().expect("user").parse()?;
    let org: Uuid = session["organizations"][0]["id"]
        .as_str()
        .expect("org")
        .parse()?;
    let csrf = session["csrfToken"].as_str().expect("csrf").to_owned();
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'recipes','recipes')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')")
        .bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,1,42,'acme/api','main')")
        .bind(project).bind(org).execute(&pool).await?;
    // Conversations record the organization's Chief route; nothing is called.
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe {
        std::env::set_var(
            "STUDIO_ORGANIZATION_EXECUTION_JSON",
            json!({org.to_string():{"tenantId":"recipes","projectId":"chief","runtimeUrl":"http://127.0.0.1:1/","applicationId":"system-agent","revision":"recipes"}}).to_string(),
        );
    }
    let start = format!("/api/v1/organizations/{org}/projects/{project}/snapshots/recipe-threads");
    let listing = format!("/api/v1/organizations/{org}/projects/{project}/snapshots/repositories");
    let create = json!({"operationId":"create-1","kind":"create","repositoryId":"42"});

    // Delegated work runs under the member's connected agent, as with Chief.
    let refused = http(&app, &start, create.clone(), None, &cookie, &csrf).await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert!(
        body(refused).await["error"]
            .as_str()
            .unwrap_or_default()
            .contains("connected agent")
    );
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'chief','Recipe',$5,now()+interval '1 hour')")
        .bind(Uuid::new_v4()).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&pool).await?;

    // Bad requests are refused before anything is delegated.
    for bad in [
        json!({"operationId":"x","kind":"create","repositoryId":"99"}),
        json!({"operationId":"x","kind":"convert","repositoryId":"42"}),
        json!({"operationId":"x","kind":"add","repositoryId":"42","recipe":"ARG BASE\n"}),
        // "Add to repository" names a trial that passed with this recipe; an unknown one is refused.
        json!({"operationId":"x","kind":"add","repositoryId":"42","recipe":"ARG BASE\n","trialId":Uuid::new_v4()}),
        json!({"operationId":"x y","kind":"create","repositoryId":"42"}),
        json!({"operationId":"x","kind":"convert","repositoryId":"42","recipe":"#".repeat(crate::project_recipes::MAX_UPLOAD_BYTES + 1)}),
    ] {
        let status = http(&app, &start, bad.clone(), None, &cookie, &csrf)
            .await
            .status();
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }

    // The approving member starts the thread: under the project, bound to an accepted
    // scope. Thread start registers the Delivery agent principal with the identity
    // service, whose management mode replaces smoke sessions, so the handler is called
    // directly with the member the cookie authenticated (the HTTP checks above and
    // below cover authentication and approve).
    identity.enable_management();
    let member = crate::auth::CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let call = |input: Value| {
        start_route(
            State(state.clone()),
            member,
            Path((org, project)),
            Json(serde_json::from_value(input).unwrap()),
        )
    };
    let started = call(create.clone()).await?.0;
    let thread: Uuid = serde_json::from_value(started["threadId"].clone())?;
    assert_eq!(started["replayed"], false);
    let (private, parent): (bool, Uuid) =
        sqlx::query_as("SELECT private,parent_id FROM resources WHERE id=$1")
            .bind(thread)
            .fetch_one(&pool)
            .await?;
    assert!(!private, "a recipe thread is project work, not personal");
    assert_eq!(parent, project);
    let binding: Value =
        sqlx::query_scalar("SELECT scope_binding FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        binding["scope"]["title"],
        "Add a sandbox recipe for acme/api"
    );
    let replay = call(create).await?.0;
    assert_eq!(replay["threadId"], json!(thread));
    assert_eq!(replay["replayed"], true);
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe {
        std::env::remove_var("STUDIO_OIDC_ISSUER");
    }

    // Another project member sees the thread and who started it, from Studio's record.
    let (other, other_csrf, other_id) = teammate(&app).await?;
    let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id=$1")
        .bind(actor)
        .fetch_one(&pool)
        .await?;
    let seen = body(get(&app, &listing, &other).await).await;
    assert_eq!(seen["repositories"][0]["thread"]["id"], json!(thread));
    assert_eq!(
        seen["repositories"][0]["thread"]["startedBy"]["name"],
        json!(name)
    );
    let thread_read = state_check(&pool, other_id, org, thread).await?;
    assert!(thread_read, "project members can read the thread");

    // Without project approve, no recipe thread starts.
    sqlx::query("UPDATE memberships SET kind='guest' WHERE user_id=$1")
        .bind(other_id)
        .execute(&pool)
        .await?;
    let status = http(
        &app,
        &start,
        json!({"operationId":"guest","kind":"create","repositoryId":"42"}),
        None,
        &other,
        &other_csrf,
    )
    .await
    .status();
    assert_eq!(status, StatusCode::FORBIDDEN);
    Ok(())
}

async fn state_check(
    pool: &sqlx::PgPool,
    actor: Uuid,
    org: Uuid,
    thread: Uuid,
) -> anyhow::Result<bool> {
    let authz = crate::authz::Authorization::new(pool.clone()).await?;
    Ok(authz.check(actor, org, thread, "read").await.is_ok())
}
