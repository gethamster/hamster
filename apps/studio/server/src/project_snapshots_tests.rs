//! Real HTTP, Casbin and PostgreSQL contract for the project snapshot record.
use super::*;
use crate::model_access::smoke::{body, get, http, seed};
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use tower::ServiceExt;

/// The sandbox access tenant the Postgres test runs as.
const TENANT: &str = "snapshot-test";

fn digest(digit: char) -> String {
    digit.to_string().repeat(64)
}

fn ready(project: Uuid, runtime: &str, image: char) -> Value {
    json!({
        "projectId": project, "runtime": runtime, "status": "ready",
        "fingerprint": format!("sha256:{}", digest('f')), "sourceCommit": "a".repeat(40),
        "image": format!("registry.example/snapshots/{TENANT}/{}@sha256:{}", project.hyphenated(), digest(image)),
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

/// Links a GitHub repository: the snapshot is built from a linked repository's recipe.
async fn link(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    repository: i64,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,7,'fixture','Organization') ON CONFLICT DO NOTHING")
        .bind(org).execute(pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,7,$3,'o/app','main')")
        .bind(project).bind(org).bind(repository).execute(pool).await?;
    Ok(())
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
    // SAFETY: this ignored Postgres test runs alone (--exact --test-threads=1).
    unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", TENANT) };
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
        // Another tenant's or another project's repository.
        (
            "image",
            json!(format!(
                "registry.example/snapshots/other-tenant/{}@sha256:{}",
                project.hyphenated(),
                digest('1')
            )),
        ),
        (
            "image",
            json!(format!(
                "registry.example/snapshots/{TENANT}/{}@sha256:{}",
                other.hyphenated(),
                digest('1')
            )),
        ),
        (
            "image",
            json!(format!(
                "{TENANT}/{}@sha256:{}",
                project.hyphenated(),
                digest('1')
            )),
        ),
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
    assert!(listed["permissions"]["rebuild"].is_boolean());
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

    // A project without a linked repository has nothing to build.
    let unlinked = http(
        &app,
        &rebuild,
        json!({"runtime":"docker"}),
        None,
        &cookie,
        &csrf,
    )
    .await;
    assert_eq!(unlinked.status(), StatusCode::CONFLICT);
    link(&pool, org, project, 41).await?;
    link(&pool, org, other, 42).await?;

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
    claims(&app, &pool, &owner, &cookie, &csrf, org, other).await?;
    runtimes_tests::exercise(&app, &pool, &owner, &cookie, &csrf, org, actor).await?;
    source_scope(
        &app,
        &pool,
        &owner,
        &runtime_service,
        &cookie,
        &csrf,
        project,
    )
    .await?;
    let idle = self::project(&pool, org, actor, "snap-idle").await?;
    let request = json!({"projectId": idle, "repositoryId": "1"});
    assert_eq!(
        http(&app, SOURCE, request, Some(&owner), "", "")
            .await
            .status(),
        StatusCode::FORBIDDEN,
        "no source for a project without a running build or trial"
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

const SOURCE: &str = "/internal/project-snapshots/source";

/// Only the lifecycle owner reads a source, and only of a project with a
/// running build: here `project`, which has no linked repository.
async fn source_scope(
    app: &Router,
    pool: &sqlx::PgPool,
    owner: &str,
    service: &str,
    cookie: &str,
    csrf: &str,
    project: Uuid,
) -> anyhow::Result<()> {
    sqlx::query("UPDATE project_snapshots SET build_status='building' WHERE project_id=$1")
        .bind(project)
        .execute(pool)
        .await?;
    let request = json!({"projectId": project, "repositoryId": "1"});
    let status = |response: axum::response::Response| response.status();
    assert_eq!(
        status(http(app, SOURCE, request.clone(), None, cookie, csrf).await),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        status(http(app, SOURCE, request.clone(), Some(service), "", "").await),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        status(http(app, SOURCE, request, Some(owner), "", "").await),
        StatusCode::NOT_FOUND,
        "only the project's own repositories"
    );
    assert_eq!(
        status(
            http(
                app,
                SOURCE,
                json!({"projectId": project, "repositoryId": "1", "commit": "main"}),
                Some(owner),
                "",
                ""
            )
            .await
        ),
        StatusCode::BAD_REQUEST
    );
    Ok(())
}

#[path = "project_snapshot_runtimes_tests.rs"]
mod runtimes_tests;

/// The builder's queue: atomic claims, the lease, coalesced triggers, base
/// changes, no recipe, and the build sandbox's placement authorization.
async fn claims(
    app: &Router,
    pool: &sqlx::PgPool,
    owner: &str,
    cookie: &str,
    csrf: &str,
    org: Uuid,
    project: Uuid,
) -> anyhow::Result<()> {
    let claim = "/internal/project-snapshots/claim";
    let base = format!("registry.example/thread-minion@sha256:{}", digest('c'));
    let runtimes = json!({"runtimes":[{"runtime":"docker","baseImage":base}]});
    assert_eq!(
        http(app, claim, runtimes.clone(), None, cookie, csrf)
            .await
            .status(),
        StatusCode::UNAUTHORIZED,
        "only the lifecycle owner claims builds"
    );
    // Nothing queued for this project yet (the first project's request is earlier work).
    let rebuild = format!("/api/v1/organizations/{org}/projects/{project}/snapshots/rebuild");
    let clicks = futures::future::join_all((0..4).map(|_| {
        http(
            app,
            &rebuild,
            json!({"runtime":"docker"}),
            None,
            cookie,
            csrf,
        )
    }))
    .await;
    assert!(
        clicks.iter().all(|r| r.status() == StatusCode::OK),
        "concurrent clicks queue once"
    );
    // The repository is unlinked after the request: the claim carries none.
    sqlx::query("DELETE FROM project_repositories WHERE project_id=$1")
        .bind(project)
        .execute(pool)
        .await?;
    // Concurrent claims: exactly one owner gets each queued build.
    let mut claimed = Vec::new();
    loop {
        let round = futures::future::join_all(
            (0..3).map(|_| http(app, claim, runtimes.clone(), Some(owner), "", "")),
        )
        .await;
        let mut got = Vec::new();
        for response in round {
            assert_eq!(response.status(), StatusCode::OK);
            let value = body(response).await;
            if !value["claim"].is_null() {
                got.push(value["claim"]["snapshot"]["projectId"].clone());
            }
        }
        if got.is_empty() {
            break;
        }
        claimed.extend(got);
    }
    assert_eq!(
        claimed.iter().filter(|id| **id == json!(project)).count(),
        1,
        "one build per project and runtime: {claimed:?}"
    );
    // Once the owner reported its runtimes, a request for another is refused.
    let standard = http(
        app,
        &rebuild,
        json!({"runtime":"standard"}),
        None,
        cookie,
        csrf,
    )
    .await;
    assert_eq!(standard.status(), StatusCode::CONFLICT);
    // One queued before that (for example before Studio's first claim after a
    // restart) ends at the next claim instead of waiting.
    sqlx::query(
        "INSERT INTO project_snapshots(project_id,runtime,build_status,build_trigger) VALUES($1,'standard','requested','manual')",
    )
    .bind(project)
    .execute(pool)
    .await?;
    http(app, claim, runtimes.clone(), Some(owner), "", "").await;
    let waiting: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT build_status,build_log_tail FROM project_snapshots WHERE project_id=$1 AND runtime='standard'",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    assert_eq!(
        waiting,
        [("failed".to_owned(), Some(absent_runtime("standard")))],
        "no stuck standard request: it fails and stays visible"
    );
    // A building record is not claimed again until its lease expires.
    sqlx::query("UPDATE project_snapshots SET build_started_at=now() - interval '61 minutes' WHERE project_id=$1")
        .bind(project)
        .execute(pool)
        .await?;
    let reclaimed = body(http(app, claim, runtimes.clone(), Some(owner), "", "").await).await;
    assert_eq!(reclaimed["claim"]["snapshot"]["projectId"], json!(project));
    assert_eq!(
        reclaimed["claim"]["snapshot"]["build"]["status"],
        "building"
    );
    assert_eq!(
        reclaimed["claim"]["repositories"],
        json!([]),
        "the project has no repository"
    );
    // A running build's candidate waits in <repository>/candidate: only that
    // path is accepted, only the verification template places it, and it is
    // never a ready snapshot.
    let served = format!(
        "registry.example/snapshots/{TENANT}/{}",
        project.hyphenated()
    );
    let candidate = format!("{served}/candidate@sha256:{}", digest('5'));
    let candidate_body = |image: &str| json!({"projectId": project, "runtime": "docker", "image": image, "baseImage": base});
    for image in [
        format!("{served}@sha256:{}", digest('5')),
        format!("{served}/other@sha256:{}", digest('5')),
    ] {
        assert_eq!(
            http(
                app,
                "/internal/project-snapshots/candidate",
                candidate_body(&image),
                Some(owner),
                "",
                ""
            )
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        http(
            app,
            "/internal/project-snapshots/candidate",
            candidate_body(&candidate),
            Some(owner),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::OK
    );
    let placed = candidate_for_placement(
        pool,
        project,
        Some(&verify_template_for(project)),
        Some("docker"),
    )
    .await?;
    assert_eq!(placed.map(|c| c.image), Some(candidate.clone()));
    assert!(
        candidate_for_placement(pool, project, Some(&template_for(project)), Some("docker"))
            .await
            .is_err()
    );
    let mut as_ready = ready(project, "docker", '5');
    as_ready["image"] = json!(candidate);
    assert_eq!(
        http(
            app,
            "/internal/project-snapshots/record",
            as_ready,
            Some(owner),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST,
        "a candidate is never recorded as the served snapshot"
    );
    // A result that names an earlier claim (its lease was taken over) is refused,
    // whatever its status; the current claim records even though the claimed
    // record has no fingerprint yet.
    let claimed_at = reclaimed["claim"]["snapshot"]["build"]["startedAt"].clone();
    let mut stale = ready(project, "docker", '6');
    stale["claimedAt"] = json!("2000-01-01T00:00:00Z");
    let stale_none = json!({"projectId": project, "runtime": "docker", "status": "none",
        "claimedAt": "2000-01-01T00:00:00Z"});
    for stale in [stale, stale_none] {
        assert_eq!(
            http(
                app,
                "/internal/project-snapshots/record",
                stale,
                Some(owner),
                "",
                ""
            )
            .await
            .status(),
            StatusCode::CONFLICT,
            "a superseded claim never records"
        );
    }
    // No recipe (here: no repository) leaves no record.
    let none = body(
        http(
            app,
            "/internal/project-snapshots/record",
            json!({"projectId": project, "runtime": "docker", "status": "none",
                "claimedAt": claimed_at}),
            Some(owner),
            "",
            "",
        )
        .await,
    )
    .await;
    assert!(none["snapshot"].is_null());
    assert!(snapshots(pool, project).await?.is_empty());
    // A ready snapshot on an earlier thread image is rebuilt once per base change,
    // on every runtime the owner reports.
    http(
        app,
        "/internal/project-snapshots/record",
        ready(project, "docker", '7'),
        Some(owner),
        "",
        "",
    )
    .await;
    let newer = format!("registry.example/thread-minion@sha256:{}", digest('d'));
    let both = json!({"runtimes":[{"runtime":"docker","baseImage":newer},{"runtime":"standard","baseImage":newer}]});
    let mut ours = Vec::new();
    let mut docker_claimed_at = Value::Null;
    loop {
        let next = body(http(app, claim, both.clone(), Some(owner), "", "").await).await;
        let snapshot = &next["claim"]["snapshot"];
        if snapshot.is_null() {
            break;
        }
        if snapshot["projectId"] == json!(project) {
            if snapshot["runtime"] == "docker" {
                docker_claimed_at = snapshot["build"]["startedAt"].clone();
            }
            ours.push((
                snapshot["runtime"].clone(),
                snapshot["build"]["trigger"].clone(),
            ));
        }
    }
    ours.sort_by_key(|r| r.0.to_string());
    assert_eq!(
        ours,
        [
            (json!("docker"), json!("base")),
            (json!("standard"), json!("base"))
        ]
    );
    // A failed base build is not requeued by the next claim (no loop).
    let mut failed = ready(project, "docker", '8');
    failed["status"] = json!("failed");
    failed["image"] = Value::Null;
    failed["baseImage"] = Value::Null;
    failed["claimedAt"] = docker_claimed_at;
    assert_eq!(
        http(
            app,
            "/internal/project-snapshots/record",
            failed,
            Some(owner),
            "",
            "",
        )
        .await
        .status(),
        StatusCode::OK,
        "the claim records its result"
    );
    let after = body(http(app, claim, both, Some(owner), "", "").await).await;
    assert!(after["claim"].is_null(), "{after}");
    // A new default-branch commit requeues a source build; the same commit does not.
    sqlx::query("UPDATE project_snapshots SET build_status='ready' WHERE project_id=$1")
        .bind(project)
        .execute(pool)
        .await?;
    // docker last built commit a; standard never finished a build.
    assert_eq!(
        source_changed(pool, project, "r1", &"a".repeat(40), false).await?,
        1
    );
    assert_eq!(
        source_changed(pool, project, "r1", &"b".repeat(40), false).await?,
        1
    );
    assert_eq!(
        source_changed(pool, project, "r1", &"b".repeat(40), false).await?,
        0,
        "coalesced"
    );
    // A snapshot of two repositories records both; only a new head of either
    // requeues it, and the read API returns them in stage order.
    let source = |id: &str, commit: char, recipe: bool| {
        json!({"repositoryId": id, "fullName": format!("o/{id}"), "provider": "github",
               "commit": commit.to_string().repeat(40), "recipe": recipe,
               "recipeSha256": recipe.then(|| digest('e'))})
    };
    sqlx::query("DELETE FROM project_snapshots WHERE project_id=$1 AND runtime='standard'")
        .bind(project)
        .execute(pool)
        .await?;
    let mut chained = ready(project, "docker", '9');
    chained["sources"] = json!([source("r1", 'c', true), source("r2", 'd', false)]);
    let recorded = body(
        http(
            app,
            "/internal/project-snapshots/record",
            chained.clone(),
            Some(owner),
            "",
            "",
        )
        .await,
    )
    .await;
    assert_eq!(
        recorded["snapshot"]["current"]["sources"],
        chained["sources"]
    );
    assert_eq!(recorded["snapshot"]["build"]["sources"], chained["sources"]);
    sqlx::query("UPDATE project_snapshots SET build_status='ready' WHERE project_id=$1")
        .bind(project)
        .execute(pool)
        .await?;
    assert_eq!(
        source_changed(pool, project, "r1", &"c".repeat(40), false).await?,
        0
    );
    assert_eq!(
        source_changed(pool, project, "r2", &"d".repeat(40), false).await?,
        0
    );
    assert_eq!(
        source_changed(pool, project, "r2", &"e".repeat(40), false).await?,
        1,
        "the second repository moved"
    );
    let mut eleven = ready(project, "docker", '9');
    eleven["sources"] = json!(
        (0..11)
            .map(|i| source(&format!("r{i}"), 'c', true))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        http(
            app,
            "/internal/project-snapshots/record",
            eleven,
            Some(owner),
            "",
            ""
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST,
        "at most ten repositories"
    );
    Ok(())
}

#[test]
fn snapshot_images_are_bound_to_tenant_and_project() {
    let project = Uuid::new_v4();
    let image = |repository: String| format!("{repository}@sha256:{}", digest('1'));
    let ours = format!("host/p/snapshots/t/{}", project.hyphenated());
    assert!(bound(&image(ours), "t", project));
    for repository in [
        format!("host/p/snapshots/u/{}", project.hyphenated()),
        format!("host/p/snapshots/t/{}", Uuid::new_v4().hyphenated()),
        format!("t/{}", project.hyphenated()),
        format!("host/p/snapshots/t/{}/x", project.hyphenated()),
        format!("host/p/snapshots/t/{}", project.simple()),
    ] {
        assert!(
            !bound(&image(repository.clone()), "t", project),
            "{repository}"
        );
    }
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
