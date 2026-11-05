//! Real HTTP, Casbin and PostgreSQL contract for the project snapshot record.
use super::*;
use crate::model_access::smoke::{body, get, http, seed};
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use tower::ServiceExt;

fn digest(digit: char) -> String {
    digit.to_string().repeat(64)
}

fn ready(project: Uuid, runtime: &str, image: char) -> Value {
    json!({
        "projectId": project, "runtime": runtime, "status": "ready",
        "fingerprint": format!("sha256:{}", digest('f')), "sourceCommit": "a".repeat(40),
        "image": format!("registry.example/snapshots@sha256:{}", digest(image)),
        "baseImage": format!("registry.example/thread-minion@sha256:{}", digest('c')),
        "trigger": "source", "logTail": "built",
    })
}

async fn project(pool: &sqlx::PgPool, org: Uuid, actor: Uuid, slug: &str) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
        .bind(id)
        .bind(org)
        .bind(slug)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(id).bind(org).bind(actor).execute(pool).await?;
    Ok(id)
}

/// A second signed-in user, demoted to a guest of the organization: guests have
/// no project-level read or approve.
async fn outsider(app: &Router, pool: &sqlx::PgPool) -> anyhow::Result<(String, String)> {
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
                    json!({"identity":"snapshot-outsider"}).to_string(),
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
        .expect("outsider session");
    let session = body(get(app, "/auth/session", &cookie).await).await;
    let csrf = session["csrfToken"].as_str().expect("csrf").to_owned();
    let user: Uuid = session["user"]["id"].as_str().expect("user").parse()?;
    sqlx::query("UPDATE memberships SET kind='guest' WHERE user_id=$1")
        .bind(user)
        .execute(pool)
        .await?;
    Ok((cookie, csrf))
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated PostgreSQL schema"]
async fn postgres_project_snapshot_record_authority() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("project_snapshots", 5).await?;
    let result = exercise(scratch.pool()).await;
    scratch.drop().await?;
    result
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let identity = crate::identity_fixture::Fixture::start().await?;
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
    let (project, other) = (
        project(&pool, org, actor, "snap-a").await?,
        project(&pool, org, actor, "snap-b").await?,
    );
    let owner = identity.token("sandbox-owner");
    let runtime_service = identity.token("runtime");
    let base = format!("/api/v1/organizations/{org}/projects/{project}/snapshots");
    let record = "/internal/project-snapshots/record";

    // Only the lifecycle owner records results; a member or another service cannot.
    let first = ready(project, "docker", '1');
    assert_eq!(
        http(&app, record, first.clone(), None, &cookie, &csrf)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        http(&app, record, first.clone(), Some(&runtime_service), "", "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let recorded = http(&app, record, first.clone(), Some(&owner), "", "").await;
    assert_eq!(recorded.status(), StatusCode::OK);
    let recorded = body(recorded).await;
    assert_eq!(recorded["snapshot"]["current"]["image"], first["image"]);
    assert_eq!(recorded["snapshot"]["build"]["status"], "ready");

    // Records are validated and bound to an existing project.
    for (field, value) in [
        ("image", json!("registry.example/snapshots:latest")),
        ("image", Value::Null),
        ("baseImage", json!("thread-minion")),
        ("sourceCommit", json!("main")),
        ("fingerprint", json!("")),
        ("runtime", json!("kata")),
    ] {
        let mut invalid = first.clone();
        invalid[field] = value.clone();
        let status = http(&app, record, invalid, Some(&owner), "", "")
            .await
            .status();
        assert!(status.is_client_error(), "{field}={value}: {status}");
    }
    let mut failed_with_image = first.clone();
    failed_with_image["status"] = json!("failed");
    assert_eq!(
        http(&app, record, failed_with_image, Some(&owner), "", "")
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        http(
            &app,
            record,
            ready(Uuid::new_v4(), "docker", '1'),
            Some(&owner),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );

    // Members with project read see it; a guest does not.
    let listed = body(get(&app, &base, &cookie).await).await;
    assert_eq!(listed["snapshots"][0]["runtime"], "docker");
    assert_eq!(listed["snapshots"][0]["current"]["image"], first["image"]);
    let (outsider_cookie, outsider_csrf) = outsider(&app, &pool).await?;
    assert_eq!(
        get(&app, &base, &outsider_cookie).await.status(),
        StatusCode::FORBIDDEN
    );
    let rebuild = format!("{base}/rebuild");
    assert_eq!(
        http(
            &app,
            &rebuild,
            json!({"runtime":"docker"}),
            None,
            &outsider_cookie,
            &outsider_csrf
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    // A project of another organization is not reachable through this one.
    let foreign = format!(
        "/api/v1/organizations/{org}/projects/{}/snapshots",
        Uuid::new_v4()
    );
    assert!(
        get(&app, &foreign, &cookie)
            .await
            .status()
            .is_client_error()
    );

    // A rebuild request keeps the current snapshot and is queued for the builder.
    let requested = http(
        &app,
        &rebuild,
        json!({"runtime":"docker"}),
        None,
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(requested.status(), StatusCode::OK);
    let requested = body(requested).await;
    assert_eq!(requested["snapshot"]["build"]["status"], "requested");
    assert_eq!(requested["snapshot"]["build"]["requestedBy"], json!(actor));
    assert_eq!(requested["snapshot"]["current"]["image"], first["image"]);
    let again = http(
        &app,
        &rebuild,
        json!({"runtime":"docker"}),
        None,
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(again.status(), StatusCode::OK, "a queued request is kept");
    let queue = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/internal/project-snapshots/requests")
                .header("authorization", format!("Bearer {owner}"))
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(queue.status(), StatusCode::OK);
    let queue = body(queue).await;
    assert_eq!(queue["requests"].as_array().map(Vec::len), Some(1));
    assert_eq!(queue["requests"][0]["projectId"], json!(project));
    let member_queue = get(&app, "/internal/project-snapshots/requests", &cookie).await;
    assert_eq!(member_queue.status(), StatusCode::UNAUTHORIZED);

    // A running build refuses another request; a failed one keeps the last good image.
    let mut building = ready(project, "docker", '2');
    building["status"] = json!("building");
    building["image"] = Value::Null;
    building["baseImage"] = Value::Null;
    assert_eq!(
        http(&app, record, building, Some(&owner), "", "")
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        http(
            &app,
            &rebuild,
            json!({"runtime":"docker"}),
            None,
            &cookie,
            &csrf
        )
        .await
        .status(),
        StatusCode::CONFLICT
    );
    // A late result of an earlier attempt never replaces the running build.
    let mut late = ready(project, "docker", '9');
    late["sourceCommit"] = json!("b".repeat(40));
    assert_eq!(
        http(&app, record, late, Some(&owner), "", "")
            .await
            .status(),
        StatusCode::CONFLICT
    );
    // A build whose owner stopped without a result does not block members forever.
    sqlx::query(
        "UPDATE project_snapshots SET build_started_at=now()-interval '3 hours' WHERE project_id=$1",
    )
    .bind(project)
    .execute(&pool)
    .await?;
    let requested = http(
        &app,
        &rebuild,
        json!({"runtime":"docker"}),
        None,
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(
        requested.status(),
        StatusCode::OK,
        "a stale build is replaced"
    );
    assert_eq!(
        body(requested).await["snapshot"]["build"]["status"],
        "requested"
    );
    let running = current(&pool, project, SnapshotRuntime::Docker).await?;
    assert_eq!(
        running.as_ref().map(|s| s.image.as_str()),
        first["image"].as_str(),
        "threads keep the last ready snapshot while a build runs"
    );
    let mut failed = ready(project, "docker", '2');
    failed["status"] = json!("failed");
    failed["image"] = Value::Null;
    failed["baseImage"] = Value::Null;
    failed["logTail"] = json!(format!(
        "{}Authorization: Bearer secret-token-123\ntail-end",
        "x".repeat(20_000)
    ));
    let failed = body(http(&app, record, failed, Some(&owner), "", "").await).await;
    assert_eq!(failed["snapshot"]["build"]["status"], "failed");
    assert_eq!(failed["snapshot"]["current"]["image"], first["image"]);
    let log = failed["snapshot"]["build"]["logTail"]
        .as_str()
        .expect("log");
    assert!(log.len() <= LOG_TAIL_BYTES && log.ends_with("tail-end"));
    assert!(
        !log.contains("secret-token-123"),
        "the stored tail has no credentials"
    );
    let second = ready(project, "docker", '3');
    http(&app, record, second.clone(), Some(&owner), "", "").await;
    assert_eq!(
        current(&pool, project, SnapshotRuntime::Docker)
            .await?
            .map(|s| s.image),
        second["image"].as_str().map(str::to_owned)
    );

    // Placement: only the thread's own project's template, on the named runtime.
    let template = template_for(project);
    let placed = for_placement(&pool, project, Some(&template), Some("docker"))
        .await?
        .expect("ready docker snapshot");
    assert_eq!(placed.project, project);
    assert_eq!(Some(placed.image.as_str()), second["image"].as_str());
    assert_eq!(
        Some(placed.base_image.as_str()),
        second["baseImage"].as_str()
    );
    assert_eq!(
        for_placement(&pool, project, Some(&template), Some("standard")).await?,
        None,
        "another runtime's record is not offered"
    );
    for (template, runtime) in [
        (template_for(other), Some("docker")),
        (template.clone(), Some("kata")),
        (template.clone(), None),
        (format!("{template}0"), Some("docker")),
        (template.to_uppercase(), Some("docker")),
        ("thread-minion".to_owned(), Some("docker")),
    ] {
        assert!(
            matches!(
                for_placement(&pool, project, Some(&template), runtime).await,
                Err(AppError::Forbidden)
            ),
            "{template} {runtime:?}"
        );
    }
    assert_eq!(for_placement(&pool, project, None, None).await?, None);
    assert_eq!(
        for_placement(&pool, other, Some(&template_for(other)), Some("docker")).await?,
        None,
        "a project without a record has no snapshot"
    );
    // Deleting a project deletes its records.
    sqlx::query(
        "WITH r AS (DELETE FROM resources WHERE project_id=$1) DELETE FROM projects WHERE id=$1",
    )
    .bind(project)
    .execute(&pool)
    .await?;
    assert_eq!(
        current(&pool, project, SnapshotRuntime::Docker).await?,
        None
    );
    Ok(())
}

#[test]
fn references_and_tails_are_bounded() {
    assert!(pinned(&format!(
        "registry.example/a@sha256:{}",
        digest('1')
    )));
    assert!(!pinned("registry.example/a:tag"));
    assert!(!pinned(&format!("@sha256:{}", digest('1'))));
    assert!(!pinned(&format!(
        "https://registry.example/a@sha256:{}",
        digest('1')
    )));
    assert!(base_reference(&format!("sha256:{}", digest('c'))));
    assert!(!base_reference("sha256:abc"));
    let log = format!("{}é-end", "x".repeat(LOG_TAIL_BYTES));
    let kept = tail(&log);
    assert!(kept.len() <= LOG_TAIL_BYTES && kept.ends_with("é-end"));
    assert_eq!(template_for(Uuid::nil()), "snap-00000000000000");
}
