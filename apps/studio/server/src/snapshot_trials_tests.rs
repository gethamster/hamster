//! Real HTTP, Casbin and PostgreSQL contract for project snapshot trials.
use super::*;
use crate::model_access::smoke::{body, get, http, seed};
use axum::http::StatusCode;

/// A recipe the shared recipe check accepts.
const RECIPE: &str = "ARG BASE\nFROM ${BASE}\nCOPY go.mod go.sum /tmp/deps/\n\
    RUN go mod download && chown -R 1000:1000 /sandbox/go\nWORKDIR /sandbox\n";

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated PostgreSQL schema"]
async fn postgres_project_snapshot_trials() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("project_snapshot_trials", 5).await?;
    let result = exercise(scratch.pool()).await;
    scratch.drop().await?;
    result
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let identity = crate::identity_fixture::Fixture::start().await?;
    let (state, _, cookie, session) = seed(pool.clone()).await?;
    let app = Router::new()
        .merge(crate::auth::router())
        .merge(crate::project_snapshots::router())
        .with_state(state.clone());
    let actor: Uuid = session["user"]["id"].as_str().expect("user").parse()?;
    let org: Uuid = session["organizations"][0]["id"]
        .as_str()
        .expect("org")
        .parse()?;
    let csrf = session["csrfToken"].as_str().expect("csrf").to_owned();
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Trials','trials')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,7,'fixture','Organization')")
        .bind(org).execute(&pool).await?;
    // Two linked repositories; link order (not name order) is stage order.
    for (id, name, added) in [(20, "o/zeta", "1 hour"), (10, "o/alpha", "1 minute")] {
        sqlx::query(&format!("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_at) VALUES($1,$2,7,$3,$4,'main',now() - interval '{added}')"))
            .bind(project).bind(org).bind(id as i64).bind(name).execute(&pool).await?;
    }
    let owner = identity.token("sandbox-owner");
    let trials = format!("/api/v1/organizations/{org}/projects/{project}/snapshots/trials");
    let commit = "c".repeat(40);
    let request = json!({"runtime":"docker","repositoryId":"10","commit":commit});

    // Invalid requests: unknown or missing repository (two are linked), a short
    // commit, an oversized recipe, a recipe with a NUL byte.
    for invalid in [
        json!({"runtime":"docker","repositoryId":"99","commit":commit}),
        json!({"runtime":"docker","commit":commit}),
        json!({"runtime":"docker","repositoryId":"10","commit":"main"}),
        json!({"runtime":"docker","repositoryId":"10","commit":commit,"recipe":"x".repeat(crate::project_recipes::MAX_UPLOAD_BYTES + 1)}),
        json!({"runtime":"docker","repositoryId":"10","commit":commit,"recipe":format!("{RECIPE}\0")}),
    ] {
        let response = http(&app, &trials, invalid.clone(), None, &cookie, &csrf).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{invalid}");
    }

    // Accepted, then a second concurrent trial conflicts.
    let accepted = http(&app, &trials, request.clone(), None, &cookie, &csrf).await;
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);
    let trial = body(accepted).await["trial"].clone();
    assert_eq!(trial["status"], "requested");
    assert_eq!(trial["repositoryId"], "10");
    assert_eq!(trial["commit"], commit);
    assert_eq!(trial["recipeSource"], "repo");
    assert!(trial["recipeSha256"].is_null());
    let second = http(&app, &trials, request.clone(), None, &cookie, &csrf).await;
    assert_eq!(second.status(), StatusCode::CONFLICT);
    let id = trial["id"].as_str().expect("id").to_owned();
    let read = body(get(&app, &format!("{trials}/{id}"), &cookie).await).await;
    assert_eq!(read["trial"], trial);

    // Only the owner claims; the claim carries the repositories in link order.
    let claim = "/internal/project-snapshot-trials/claim";
    let runtimes =
        json!({"runtimes":[{"runtime":"docker","baseImage":format!("sha256:{}", "c".repeat(64))}]});
    assert_eq!(
        http(&app, claim, runtimes.clone(), None, &cookie, &csrf)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let claimed = body(http(&app, claim, runtimes.clone(), Some(&owner), "", "").await).await;
    assert_eq!(claimed["claim"]["trial"]["id"], json!(id));
    assert_eq!(claimed["claim"]["trial"]["status"], "building");
    assert_eq!(claimed["claim"]["projectId"], json!(project));
    let names: Vec<&str> = claimed["claim"]["repositories"]
        .as_array()
        .expect("repositories")
        .iter()
        .map(|r| r["fullName"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["o/zeta", "o/alpha"]);
    assert!(claimed["claim"]["recipe"].is_null());
    let nothing = body(http(&app, claim, runtimes.clone(), Some(&owner), "", "").await).await;
    assert!(nothing["claim"].is_null());

    // The result is recorded once; the project's snapshot record is untouched.
    let record = format!("/internal/project-snapshot-trials/{id}/record");
    let passed = json!({"status":"passed","logTail":"checked","recipeSha256":"e".repeat(64)});
    let recorded = body(http(&app, &record, passed.clone(), Some(&owner), "", "").await).await;
    assert_eq!(recorded["trial"]["status"], "passed");
    assert_eq!(recorded["trial"]["recipeSha256"], "e".repeat(64));
    assert!(recorded["trial"]["finishedAt"].is_string());
    assert_eq!(
        http(&app, &record, passed, Some(&owner), "", "")
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let snapshots: i64 =
        sqlx::query_scalar("SELECT count(*) FROM project_snapshots WHERE project_id=$1")
            .bind(project)
            .fetch_one(&pool)
            .await?;
    assert_eq!(snapshots, 0, "a trial never records a snapshot");

    // An uploaded recipe the shared recipe check refuses is not queued: the
    // member gets the check's report.
    let mut refused = request.clone();
    refused["recipe"] = json!("FROM node:22\nCOPY . /app\nCMD [\"node\",\"/app\"]\n");
    let response = http(&app, &trials, refused, None, &cookie, &csrf).await;
    assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let refusal = body(response).await;
    assert_eq!(refusal["report"]["ok"], false);
    assert_eq!(refusal["report"]["productionLike"], true);

    // An uploaded recipe is kept with its digest and handed to the owner.
    let recipe = RECIPE;
    let mut upload = request.clone();
    upload["recipe"] = json!(recipe);
    let uploaded = body(http(&app, &trials, upload, None, &cookie, &csrf).await).await;
    assert_eq!(uploaded["trial"]["recipeSource"], "upload");
    assert_eq!(
        uploaded["trial"]["recipeSha256"],
        hex::encode(Sha256::digest(recipe.as_bytes()))
    );
    let claimed = body(http(&app, claim, runtimes.clone(), Some(&owner), "", "").await).await;
    assert_eq!(
        claimed["claim"]["recipe"],
        base64::engine::general_purpose::STANDARD.encode(recipe)
    );
    let id = claimed["claim"]["trial"]["id"].as_str().unwrap();
    let failed = body(
        http(
            &app,
            &format!("/internal/project-snapshot-trials/{id}/record"),
            json!({"status":"failed","logTail":"The image build failed"}),
            Some(&owner),
            "",
            "",
        )
        .await,
    )
    .await;
    assert_eq!(failed["trial"]["status"], "failed");
    assert_eq!(failed["trial"]["logTail"], "The image build failed");
    // "Add to repository" needs a passed trial of exactly this recipe and repository.
    let failed_id: Uuid = id.parse()?;
    assert!(
        require_passed_upload(&state, project, failed_id, "10", recipe)
            .await
            .is_err()
    );
    let mut upload = request.clone();
    upload["recipe"] = json!(recipe);
    let uploaded = body(http(&app, &trials, upload, None, &cookie, &csrf).await).await;
    let passed_id: Uuid = uploaded["trial"]["id"].as_str().unwrap().parse()?;
    body(http(&app, claim, runtimes.clone(), Some(&owner), "", "").await).await;
    let passed = body(
        http(
            &app,
            &format!("/internal/project-snapshot-trials/{passed_id}/record"),
            json!({"status":"passed","logTail":"checked"}),
            Some(&owner),
            "",
            "",
        )
        .await,
    )
    .await;
    assert_eq!(passed["trial"]["status"], "passed");
    require_passed_upload(&state, project, passed_id, "10", recipe).await?;
    for (repository, attached, other_project) in [
        ("20", recipe, project),
        ("10", "ARG BASE\nFROM ${BASE}\nWORKDIR /sandbox\n", project),
        ("10", recipe, Uuid::new_v4()),
    ] {
        assert!(
            require_passed_upload(&state, other_project, passed_id, repository, attached)
                .await
                .is_err(),
            "{repository} {other_project}"
        );
    }

    // A trial nobody claimed for over an hour is failed, so it no longer blocks
    // the project; only the claim that holds the lease may record.
    let stale: Uuid = sqlx::query_scalar("INSERT INTO project_snapshot_trials(project_id,runtime,repository_id,source_commit,recipe_source,requested_at) VALUES($1,'docker','10',$2,'repo',now() - interval '2 hours') RETURNING id")
        .bind(project).bind(&commit).fetch_one(&pool).await?;
    let fresh = body(http(&app, &trials, request.clone(), None, &cookie, &csrf).await).await;
    let expired: (String, Option<String>) =
        sqlx::query_as("SELECT status,log_tail FROM project_snapshot_trials WHERE id=$1")
            .bind(stale)
            .fetch_one(&pool)
            .await?;
    assert_eq!(expired.0, "failed");
    assert!(expired.1.unwrap_or_default().starts_with("Expired"));
    let claimed = body(http(&app, claim, runtimes.clone(), Some(&owner), "", "").await).await;
    let id = claimed["claim"]["trial"]["id"].as_str().unwrap();
    assert_eq!(id, fresh["trial"]["id"].as_str().unwrap());
    let record = format!("/internal/project-snapshot-trials/{id}/record");
    let secret = format!("ghp_{}", "a".repeat(36));
    let stale_claim = json!({"status":"passed","claimedAt":"2000-01-01T00:00:00Z"});
    assert_eq!(
        http(&app, &record, stale_claim, Some(&owner), "", "")
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let own = json!({"status":"failed","logTail":format!("token {secret} end"),
        "claimedAt":claimed["claim"]["trial"]["startedAt"]});
    let done = body(http(&app, &record, own, Some(&owner), "", "").await).await;
    assert_eq!(done["trial"]["status"], "failed");
    let log = done["trial"]["logTail"].as_str().unwrap();
    assert!(
        !log.contains(&secret) && log.contains("[redacted]"),
        "{log}"
    );

    // Ten trials an hour per project.
    sqlx::query("INSERT INTO project_snapshot_trials(project_id,runtime,repository_id,source_commit,recipe_source,status) SELECT $1,'docker','10',$2,'repo','failed' FROM generate_series(1,7)")
        .bind(project).bind(&commit).execute(&pool).await?;
    let limited = http(&app, &trials, request, None, &cookie, &csrf).await;
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    Ok(())
}
