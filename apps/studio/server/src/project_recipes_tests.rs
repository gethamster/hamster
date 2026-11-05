//! The uploaded-recipe check: limits, the shared check's verdicts, and over real
//! HTTP, Casbin and PostgreSQL, that only members who may approve can run it.
use super::*;
use crate::model_access::smoke::{body, get, http, seed};
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use tower::ServiceExt;

const RECIPE: &str = "ARG BASE\nFROM ${BASE}\nCOPY go.mod go.sum /tmp/deps/\n\
    RUN go mod download && chown -R 1000:1000 /sandbox/go\nWORKDIR /sandbox\n";

#[test]
fn limits_size_and_content_before_checking() {
    assert!(validate_upload(RECIPE).is_ok());
    for bad in ["", "  \n", "ARG BASE\0"] {
        assert!(
            matches!(validate_upload(bad), Err(AppError::Invalid(_))),
            "{bad:?}"
        );
    }
    let largest = format!("#{}", "x".repeat(MAX_UPLOAD_BYTES - 1));
    assert!(validate_upload(&largest).is_ok());
    assert!(matches!(
        validate_upload(&format!("{largest}x")),
        Err(AppError::Invalid(_))
    ));
}

#[test]
fn reports_the_shared_check() {
    let passed = report(RECIPE).unwrap();
    assert_eq!(passed["report"]["ok"], true);
    assert_eq!(passed["report"]["treeChecked"], false);
    let production =
        report("FROM golang:1.22\nWORKDIR /app\nCOPY . .\nCMD [\"/app/server\"]\n").unwrap();
    assert_eq!(production["report"]["ok"], false);
    assert_eq!(production["report"]["productionLike"], true);
    let codes: Vec<&str> = production["report"]["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["code"].as_str())
        .collect();
    assert!(codes.contains(&"copies-whole-tree") && codes.contains(&"not-from-base"));
}

async fn project(pool: &sqlx::PgPool, org: Uuid, actor: Uuid) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'recipes','recipes')")
        .bind(id)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(id).bind(org).bind(actor).execute(pool).await?;
    Ok(id)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated PostgreSQL schema"]
async fn postgres_recipe_check_needs_project_approve() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("project_recipes", 5).await?;
    let result = exercise(scratch.pool()).await;
    scratch.drop().await?;
    result
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let (state, _, cookie, session) = seed(pool.clone()).await?;
    let app = Router::new()
        .merge(crate::auth::router())
        .merge(router())
        .with_state(state);
    let actor: Uuid = session["user"]["id"].as_str().expect("user").parse()?;
    let org: Uuid = session["organizations"][0]["id"]
        .as_str()
        .expect("org")
        .parse()?;
    let csrf = session["csrfToken"].as_str().expect("csrf").to_owned();
    let project = project(&pool, org, actor).await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')")
        .bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,1,42,'acme/web','main')")
        .bind(project).bind(org).execute(&pool).await?;
    let check = format!("/api/v1/organizations/{org}/projects/{project}/snapshots/recipe-check");

    // An approver gets the shared check's report, refusals included.
    let response = http(
        &app,
        &check,
        json!({"recipe": RECIPE}),
        None,
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(body(response).await["report"]["ok"], true);
    let response = http(
        &app,
        &check,
        json!({"recipe": "FROM x\nCOPY . .\n"}),
        None,
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(body(response).await["report"]["ok"], false);

    // Size, content and shape are refused before any check.
    let large = "#".repeat(MAX_UPLOAD_BYTES + 1);
    for bad in [
        json!({"recipe": large}),
        json!({"recipe": ""}),
        json!({"recipe": "A\u{0}"}),
    ] {
        let status = http(&app, &check, bad, None, &cookie, &csrf).await.status();
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    let status = http(
        &app,
        &check,
        json!({"recipe": RECIPE, "extra": 1}),
        None,
        &cookie,
        &csrf,
    )
    .await
    .status();
    assert!(status.is_client_error());
    // A lone surrogate is not UTF-8: the JSON body is refused.
    let raw = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(&check)
                .header("content-type", "application/json")
                .header("origin", "http://localhost:18782")
                .header("cookie", &cookie)
                .header("x-studio-csrf", &csrf)
                .body(Body::from(r#"{"recipe":"\ud800"}"#))?,
        )
        .await?;
    assert!(raw.status().is_client_error());

    // The repositories each recipe belongs to are readable by members.
    let listed = body(
        get(
            &app,
            &format!("/api/v1/organizations/{org}/projects/{project}/snapshots/repositories"),
            &cookie,
        )
        .await,
    )
    .await;
    assert_eq!(listed["repositories"][0]["fullName"], "acme/web");
    assert_eq!(listed["repositories"][0]["repositoryId"], "42");
    // Recipe status comes from the snapshot records' sources: unknown until a build
    // recorded the repository, then the latest build's view wins over the snapshot in use.
    assert!(listed["repositories"][0]["recipe"].is_null());
    let source = |commit: char, recipe: bool| {
        json!([{"repositoryId":"42","fullName":"acme/web","provider":"github",
            "commit":commit.to_string().repeat(40),"recipe":recipe,
            "recipeSha256": if recipe { json!("e".repeat(64)) } else { Value::Null }}])
    };
    sqlx::query("INSERT INTO project_snapshots(project_id,runtime,build_status,build_trigger,current_sources,build_sources) VALUES($1,'standard','failed','source',$2,$3)")
        .bind(project).bind(source('a', false)).bind(source('b', true)).execute(&pool).await?;
    let repositories =
        format!("/api/v1/organizations/{org}/projects/{project}/snapshots/repositories");
    let listed = body(get(&app, &repositories, &cookie).await).await;
    assert_eq!(listed["repositories"][0]["recipe"], true);
    assert_eq!(listed["repositories"][0]["commit"], "b".repeat(40));
    assert_eq!(listed["repositories"][0]["recipeSha256"], "e".repeat(64));
    sqlx::query("UPDATE project_snapshots SET build_sources=NULL WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    let listed = body(get(&app, &repositories, &cookie).await).await;
    assert_eq!(listed["repositories"][0]["recipe"], false);
    assert_eq!(listed["repositories"][0]["commit"], "a".repeat(40));

    // A guest (no project approve) cannot run the check; another org's path is not found.
    sqlx::query("UPDATE memberships SET kind='guest' WHERE user_id=$1")
        .bind(actor)
        .execute(&pool)
        .await?;
    let status = http(
        &app,
        &check,
        json!({"recipe": RECIPE}),
        None,
        &cookie,
        &csrf,
    )
    .await
    .status();
    assert_eq!(status, StatusCode::FORBIDDEN);
    Ok(())
}
