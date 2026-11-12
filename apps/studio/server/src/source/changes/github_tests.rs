use super::*;
use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
};
use std::sync::{Arc, Mutex};

struct Fixture {
    head: String,
    marker: Option<String>,
    reviews: usize,
    merges: usize,
    merged: bool,
    lose_review: bool,
    lose_merge: bool,
    checks_passed: bool,
    checks_forbidden: bool,
}

async fn respond(
    State(fixture): State<Arc<Mutex<Fixture>>>,
    Path(path): Path<String>,
    method: axum::http::Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    assert_eq!(headers["authorization"], "Bearer fixture-token");
    let mut state = fixture.lock().unwrap();
    let result = if path.contains("/git/commits/") {
        json!({"sha":"c".repeat(40),"tree":{"sha":"e".repeat(40)}})
    } else if path.ends_with("/check-runs") {
        if state.checks_forbidden {
            return StatusCode::FORBIDDEN.into_response();
        }
        json!({"total_count":1,"check_runs":[{"name":"test","status":"completed","conclusion":if state.checks_passed {"success"} else {"failure"}}]})
    } else if path.ends_with("/status") {
        json!({"total_count":0,"statuses":[]})
    } else if path.ends_with("/files") {
        json!([{"filename":"src/app.rs","status":"modified","additions":2,"deletions":1,"patch":"@@ -1 +1 @@\n-old\n+new"}])
    } else if path.ends_with("/reviews") {
        if method == Method::POST {
            let payload: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(payload["commit_id"], state.head);
            state.reviews += 1;
            state.marker = payload["body"].as_str().map(str::to_owned);
            if state.lose_review {
                state.lose_review = false;
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            json!({"id":1})
        } else {
            state.marker.as_ref().map_or(json!([]),|marker|json!([{"commit_id":state.head,"state":"APPROVED","body":marker,"user":{"login":"fixture[bot]"}}]))
        }
    } else if path.ends_with("/merge") {
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["sha"], state.head);
        assert_eq!(payload["merge_method"], "squash");
        state.merges += 1;
        state.merged = true;
        if state.lose_merge {
            state.lose_merge = false;
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        json!({"merged":true,"sha":"c".repeat(40)})
    } else if path.ends_with("/pulls/7") {
        json!({"number":7,"title":"Fix login","head":{"sha":state.head,"ref":"fix-login","repo":{"id":9}},"base":{"sha":"b".repeat(40),"ref":"main","repo":{"id":9}},"state":if state.merged {"closed"}else{"open"},"merged":state.merged,"merged_at":if state.merged{json!("2026-11-06T00:00:00Z")}else{Value::Null},"merge_commit_sha":if state.merged{json!("c".repeat(40))}else{Value::Null},"draft":false,"mergeable":true})
    } else {
        json!({"allow_squash_merge":true})
    };
    axum::Json(result).into_response()
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_github_review_reconciles_uncertain_effects_and_rejects_stale_inputs()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_review", exercise).await
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'GitHub review','github-review')",
    )
    .bind(project_id)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,1,'owner','Organization',$2)").bind(org).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,1,9,'owner/repo','main',$3)").bind(project_id).bind(org).bind(actor).execute(&pool).await?;
    let fixture = Arc::new(Mutex::new(Fixture {
        head: "a".repeat(40),
        marker: None,
        reviews: 0,
        merges: 0,
        merged: false,
        lose_review: true,
        lose_merge: true,
        checks_passed: true,
        checks_forbidden: false,
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let app = GitHubApp::fixture(&format!("http://{}", listener.local_addr()?));
    let router = Router::new()
        .route("/{*path}", any(respond))
        .with_state(fixture.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let repo = Repository {
        binder: crate::github::authority::BinderRow {
            repository_id: 9,
            installation_id: 1,
            full_name: "owner/repo".into(),
            added_by: Some(actor),
            github_user_id: None,
            login: None,
        },
        branch: "main".into(),
    };
    let operation = Uuid::new_v4();
    let input = |id, head: &str| ApprovalInput {
        operation_id: id,
        head_sha: head.into(),
        base_sha: Some("b".repeat(40)),
        merge_method: None,
    };
    let context = || Review {
        state: &state,
        actor,
        org,
        project_id,
        repository: &repo,
        number: 7,
        app: &app,
        token: "fixture-token",
    };
    assert!(
        approve_with(context(), input(operation, &"a".repeat(40)))
            .await
            .is_err()
    );
    assert_eq!(fixture.lock().unwrap().reviews, 1);
    assert_eq!(fixture.lock().unwrap().merges, 0);
    assert!(
        approve_with(context(), input(operation, &"a".repeat(40)))
            .await
            .is_err()
    );
    assert_eq!(fixture.lock().unwrap().reviews, 1);
    assert_eq!(fixture.lock().unwrap().merges, 1);
    fixture.lock().unwrap().checks_forbidden = true;
    let row = read_pr(&app, &repo, 7, "fixture-token").await?;
    let mut missing_checks = project(&row, &repo, true);
    attach_details(&app, &repo, 7, "fixture-token", &mut missing_checks).await?;
    assert!(missing_checks.files.is_some());
    assert!(!missing_checks.can_approve);
    assert!(
        missing_checks
            .blockers
            .iter()
            .any(|text| text.contains("could not be verified"))
    );
    let merged = approve_with(context(), input(operation, &"a".repeat(40))).await?;
    assert_eq!(merged.state, "merged");
    assert_eq!(merged.merge_sha, Some("c".repeat(40)));
    let merged_at = "SELECT updated_at FROM source_review_operations WHERE id=$1";
    let first: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(merged_at)
        .bind(operation)
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        approve_with(context(), input(operation, &"a".repeat(40)))
            .await?
            .state,
        "merged"
    );
    // A replayed approval keeps the time of the merge: a thread's attention compares it
    // with later retries.
    let replayed: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(merged_at)
        .bind(operation)
        .fetch_one(&pool)
        .await?;
    assert_eq!(first, replayed);
    assert!(matches!(
        approve_with(context(), input(operation, &"d".repeat(40))).await,
        Err(AppError::Conflict(_))
    ));
    let stored: Value =
        sqlx::query_scalar("SELECT to_jsonb(o) FROM source_review_operations o WHERE id=$1")
            .bind(operation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(stored["stage"], "merged");
    // The head branch names the pull request's delivery thread (`team_work/attention.rs`).
    assert_eq!(stored["head_ref"], "fix-login");
    assert!(!stored.to_string().contains("fixture-token"));
    let accepted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM source_merged_revisions WHERE project_id=$1 AND commit_sha=$2",
    )
    .bind(project_id)
    .bind("c".repeat(40))
    .fetch_one(&pool)
    .await?;
    assert_eq!(
        accepted, 1,
        "reconciled GitHub merges immediately become approved build inputs"
    );
    {
        let mut fixture = fixture.lock().unwrap();
        fixture.merged = false;
        fixture.head = "d".repeat(40);
        fixture.checks_passed = false;
    }
    assert!(matches!(
        approve_with(context(), input(Uuid::new_v4(), &"a".repeat(40))).await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        approve_with(context(), input(Uuid::new_v4(), &"d".repeat(40))).await,
        Err(AppError::Conflict(_))
    ));
    assert_eq!(fixture.lock().unwrap().reviews, 1);
    assert_eq!(fixture.lock().unwrap().merges, 1);
    assert!(matches!(
        super::super::authorize(&state, Uuid::new_v4(), org, project_id).await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        super::super::authorize(&state, actor, org, Uuid::new_v4()).await,
        Err(AppError::NotFound)
    ));
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_thread_pull_request_is_its_github_change_for_an_administrator()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_thread_change", thread_change).await
}

/// A thread's pull request URL names its change only in one of the project's selected
/// repositories, and only a member with `manage_org` reads it, as on the Releases page.
async fn thread_change(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'GitHub thread','github-thread')",
    )
    .bind(project)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,1,'owner','Organization',$2)").bind(org).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,1,9,'owner/repo','main',$3)").bind(project).bind(org).bind(actor).execute(&pool).await?;
    for (url, change) in [
        ("https://github.com/owner/repo/pull/7", Some((9, 7))),
        ("https://github.com/Owner/Repo/pull/42", Some((9, 42))),
        ("https://github.com/owner/other/pull/7", None),
        ("https://github.com/owner/repo/pull/0", None),
        ("https://github.com/owner/repo/issues/7", None),
        ("https://gitlab.com/owner/repo/pull/7", None),
    ] {
        assert_eq!(
            pull_request(&state, org, project, url).await?,
            change,
            "{url}"
        );
    }
    assert_eq!(
        pull_request(
            &state,
            org,
            Uuid::new_v4(),
            "https://github.com/owner/repo/pull/7"
        )
        .await?,
        None,
        "another project's repositories name nothing"
    );
    // A member who reads Git but can't manage the organization never reads the pull request.
    let reader = Uuid::new_v4();
    let role = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Git reader')")
        .bind(reader)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(reader)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Git reader fixture',ARRAY['read','git_read'])")
        .bind(role).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$2,'user',$3,$4,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(reader).bind(role).execute(&pool).await?;
    let thread = Uuid::new_v4();
    let url = Some("https://github.com/owner/repo/pull/7");
    for member in [reader, Uuid::new_v4()] {
        assert!(
            super::super::thread_change(&state, member, org, project, thread, url)
                .await?
                .is_none(),
            "no manage_org, no pull request"
        );
    }
    assert!(
        super::super::thread_change(&state, actor, org, project, thread, None)
            .await?
            .is_none(),
        "a thread without a pull request has no change"
    );
    // The administrator's read goes to GitHub for the pull request (`detail`), which this
    // process has no GitHub App for: the change is looked up, never skipped.
    assert!(
        super::super::thread_change(&state, actor, org, project, thread, url)
            .await
            .is_err()
    );
    Ok(())
}
