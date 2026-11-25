use super::super::merge_fixtures::{changed_at, work_of, working_thread};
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

pub(super) struct Fixture {
    pub(super) head: String,
    pub(super) marker: Option<String>,
    pub(super) reviews: usize,
    pub(super) merges: usize,
    pub(super) merged: bool,
    pub(super) lose_review: bool,
    pub(super) lose_merge: bool,
    pub(super) checks_passed: bool,
    pub(super) checks_forbidden: bool,
    /// The pull requests the repository lists.
    pub(super) pulls: Vec<Value>,
    /// The pull request's head branch.
    pub(super) head_ref: String,
    /// When set, the merge call says it started, then waits to be released.
    pub(super) hold_merge: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
}

pub(super) async fn respond(
    State(fixture): State<Arc<Mutex<Fixture>>>,
    Path(path): Path<String>,
    method: axum::http::Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    assert_eq!(headers["authorization"], "Bearer fixture-token");
    let hold = fixture.lock().unwrap().hold_merge.clone();
    if let Some((started, release)) = hold.filter(|_| path.ends_with("/merge")) {
        started.notify_one();
        release.notified().await;
    }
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
    } else if path.ends_with("/pulls") {
        json!(state.pulls)
    } else if path.ends_with("/pulls/7") {
        json!({"number":7,"title":"Fix login","head":{"sha":state.head,"ref":state.head_ref,"repo":{"id":9}},"base":{"sha":"b".repeat(40),"ref":"main","repo":{"id":9}},"state":if state.merged {"closed"}else{"open"},"merged":state.merged,"merged_at":if state.merged{json!("2026-11-06T00:00:00Z")}else{Value::Null},"merge_commit_sha":if state.merged{json!("c".repeat(40))}else{Value::Null},"draft":false,"mergeable":true})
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
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project_id).bind(org).bind(actor).execute(&pool).await?;
    // Grok Run, 14 November 2026: the bot approved the thread's pull request while the
    // thread still ran its checks, and the thread kept running after the merge. The merge
    // ends that work as a stop does; other work in the project stays as it was.
    let thread = working_thread(&pool, actor, org, project_id, "running").await?;
    let branch = format!("system/{}-fix-login", &thread.to_string()[..8]);
    let other = working_thread(&pool, actor, org, project_id, "running").await?;
    let mut settled = Vec::new();
    for lifecycle in ["completed", "failed"] {
        let ended = working_thread(&pool, actor, org, project_id, lifecycle).await?;
        sqlx::query("UPDATE team_deliveries SET state='delivered' WHERE thread_id=$1")
            .bind(ended)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO source_review_operations(id,project_id,actor_id,change_id,head_sha,base_sha,merge_method,stage,head_ref) VALUES($1,$2,$3,$4,'a','b','squash','merged',$5)")
            .bind(Uuid::new_v4()).bind(project_id).bind(actor).bind(format!("github:9:{lifecycle}"))
            .bind(format!("system/{}-earlier", &ended.to_string()[..8])).execute(&pool).await?;
        let before = work_of(&pool, actor, ended).await?;
        // Ended work whose pull request Studio merged reads as that merge.
        assert_eq!(before["attention"]["stage"], "Merged", "{lifecycle}");
        settled.push((ended, before));
    }
    let untouched = work_of(&pool, actor, other).await?;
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
        pulls: Vec::new(),
        head_ref: branch.clone(),
        hold_merge: None,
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
    // GitHub merged it, but Studio has not recorded the merge yet: the work goes on.
    assert_eq!(work_of(&pool, actor, thread).await?["state"], "running");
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
    let ended = json!({
        "state":"stopped",
        "progress":"Its change was merged, so its work ended. Last progress: Running its checks",
        "delivery":"withdrawn/change_merged",
        "binding":"revoked/stopped",
        "attention":{"stage":"Merged","state":"Done","waitingFor":null,"progressBeforeMerge":false},
    });
    assert_eq!(work_of(&pool, actor, thread).await?, ended);
    assert_eq!(work_of(&pool, actor, other).await?, untouched);
    for (settled, before) in &settled {
        assert_eq!(&work_of(&pool, actor, *settled).await?, before);
    }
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
    assert_eq!(work_of(&pool, actor, thread).await?, ended);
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
    assert_eq!(stored["head_ref"], branch);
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
    // A fresh merge ends its thread's work in the same way.
    let fresh = working_thread(&pool, actor, org, project_id, "running").await?;
    {
        let mut fixture = fixture.lock().unwrap();
        fixture.head = "e".repeat(40);
        fixture.checks_passed = true;
        fixture.checks_forbidden = false;
        fixture.head_ref = format!("system/{}-green", &fresh.to_string()[..8]);
    }
    let merged = approve_with(context(), input(Uuid::new_v4(), &"e".repeat(40))).await?;
    assert_eq!(merged.state, "merged");
    assert_eq!(fixture.lock().unwrap().merges, 2);
    assert_eq!(work_of(&pool, actor, fresh).await?, ended);
    assert_eq!(work_of(&pool, actor, other).await?, untouched);
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_thread_pull_request_is_its_github_change_for_an_administrator()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_thread_change", thread_change).await
}

/// A GitHub repository as the fixtures select it: installation, repository id, full name.
pub(super) type Repo = (i64, i64, &'static str);
/// `owner/repo` (id 9, base `main`) through GitHub App installation 1.
pub(super) const OWNER_REPO: Repo = (1, 9, "owner/repo");

/// An organization with project `repo` selected (base `main`): its state, administrator,
/// organization and project.
pub(super) async fn github_project(
    pool: &sqlx::PgPool,
    (installation, id, name): Repo,
) -> anyhow::Result<(AppState, Uuid, Uuid, Uuid)> {
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'GitHub thread','github-thread')",
    )
    .bind(project)
    .bind(org)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by) VALUES($1,$2,$3,'Organization',$4)")
        .bind(org).bind(installation).bind(name.split('/').next()).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,$3,$4,$5,'main',$6)")
        .bind(project).bind(org).bind(installation).bind(id).bind(name).bind(actor).execute(pool).await?;
    Ok((state, actor, org, project))
}

/// A member of `org` holding `actions` across it, without `manage_org`.
async fn add_member(
    pool: &sqlx::PgPool,
    org: Uuid,
    name: &str,
    actions: &[&str],
) -> anyhow::Result<Uuid> {
    let member = Uuid::new_v4();
    let role = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
        .bind(member)
        .bind(name)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(member)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,$3,$4)")
        .bind(role)
        .bind(org)
        .bind(format!("{name} fixture"))
        .bind(actions)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$2,'user',$3,$4,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(member).bind(role).execute(pool).await?;
    Ok(member)
}

/// A thread of `project` that checked out `repo`.
async fn github_thread(
    pool: &sqlx::PgPool,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    (_, id, name): Repo,
) -> anyhow::Result<Uuid> {
    let thread = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,kind,creator_id,data) VALUES($1,$2,$3,'thread',$4,$5)")
        .bind(thread).bind(org).bind(project).bind(actor).bind(json!({"title":"Green button"})).execute(pool).await?;
    sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)")
        .bind(thread).bind(project)
        .bind(json!([{"provider":"github","repositoryId":id.to_string(),"fullName":name,"defaultBranch":"main"}]))
        .execute(pool).await?;
    Ok(thread)
}

/// A thread's pull request URL names its change only in one of the project's selected
/// repositories, and only a member with `manage_org` reads it, as on the Releases page. Any
/// other member who reads the thread gets the address of the pull request on its own branch.
async fn thread_change(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, actor, org, project) = github_project(&pool, OWNER_REPO).await?;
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
    let reader = add_member(&pool, org, "Git reader", &["read", "git_read"]).await?;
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
    // The address alone: the pull request GitHub lists on the thread's own branch, open or
    // merged, never another thread's branch, a fork's or a branch naming no thread.
    let thread = github_thread(&pool, actor, org, project, OWNER_REPO).await?;
    let own = &thread.to_string()[..8];
    let pull = |number: u64, branch: &str, head_repo: i64, merged: bool| {
        json!({"number":number,"html_url":format!("https://github.com/owner/repo/pull/{number}"),
            "head":{"sha":"a".repeat(40),"ref":branch,"repo":{"id":head_repo}},
            "base":{"sha":"b".repeat(40),"ref":"main","repo":{"id":9}},
            "state":if merged {"closed"} else {"open"},"merged_at":if merged {json!("2026-11-13T00:00:00Z")} else {Value::Null}})
    };
    let others = [
        pull(7, "fix-login", 9, false),
        pull(8, "system/0badc0de-green", 9, false),
        pull(10, &format!("system/{own}-fork"), 10, false),
    ];
    let fixture = Arc::new(Mutex::new(Fixture {
        head: "a".repeat(40),
        marker: None,
        reviews: 0,
        merges: 0,
        merged: false,
        lose_review: false,
        lose_merge: false,
        checks_passed: true,
        checks_forbidden: false,
        pulls: Vec::new(),
        head_ref: "fix-login".into(),
        hold_merge: None,
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let app = GitHubApp::fixture(&format!("http://{}", listener.local_addr()?));
    let router = Router::new()
        .route("/{*path}", any(respond))
        .with_state(fixture.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let repo = Repository::load(&pool, org, project, None)
        .await?
        .pop()
        .expect("owner/repo");
    let address = "https://github.com/owner/repo/pull/109";
    for merged in [false, true] {
        let mut pulls = vec![pull(109, &format!("system/{own}-green"), 9, merged)];
        pulls.extend(others.iter().cloned());
        fixture.lock().unwrap().pulls = pulls;
        assert_eq!(
            thread_repository_pull_requests(&app, &repo, "fixture-token", thread).await?,
            [address],
            "merged: {merged}"
        );
    }
    fixture.lock().unwrap().pulls = others.to_vec();
    assert!(
        thread_repository_pull_requests(&app, &repo, "fixture-token", thread)
            .await?
            .is_empty()
    );
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_pull_request_is_a_change_or_an_address() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_change_or_address", change_or_address).await
}

/// One reading of the member's permissions decides whether a thread's pull request comes back
/// as a change or as an address alone, so a reader never gets it twice, which would keep the
/// summary's link. Studio reads both as the GitHub App, which this process lacks: a lookup
/// shows as its failure, never as a skip.
async fn change_or_address(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, actor, org, project) = github_project(&pool, OWNER_REPO).await?;
    let thread = github_thread(&pool, actor, org, project, OWNER_REPO).await?;
    let linked = ["https://github.com/owner/repo/pull/7".to_owned()];
    // The administrator's change carries the address: no address list.
    let (changes, addresses) =
        super::super::thread_changes(&state, actor, org, project, thread, &linked).await?;
    assert!(changes.is_err(), "the change is looked up");
    assert!(addresses?.is_empty());
    for reader in [
        add_member(&pool, org, "Git reader", &["read", "git_read"]).await?,
        add_member(&pool, org, "Reader", &["read"]).await?,
    ] {
        let (changes, addresses) =
            super::super::thread_changes(&state, reader, org, project, thread, &linked).await?;
        assert!(changes?.is_empty(), "no change on GitHub");
        assert!(addresses.is_err(), "the address is looked up");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_thread_reader_hears_its_pull_request_was_unread() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_thread_reader", thread_reader).await
}

/// A member who reads the thread without `manage_org` gets the address of its pull request
/// from GitHub, so a lookup that fails tells them so, as it tells an administrator, and never
/// gives them the change.
async fn thread_reader(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, actor, org, project) = github_project(&pool, OWNER_REPO).await?;
    let thread = github_thread(&pool, actor, org, project, OWNER_REPO).await?;
    let linked = "https://github.com/owner/repo/pull/7";
    for reader in [
        add_member(&pool, org, "Git reader", &["read", "git_read"]).await?,
        add_member(&pool, org, "Reader", &["read"]).await?,
    ] {
        let mut status = json!({"pullRequest": linked, "pullRequests": [linked]});
        crate::team_work::add_source_changes(&state, reader, org, project, thread, &mut status)
            .await;
        assert_eq!(
            status[crate::team_work::CHANGE_UNAVAILABLE],
            true,
            "{status}"
        );
        assert_eq!(status["pullRequest"], linked, "{status}");
        assert!(status["sourceChange"].is_null(), "{status}");
        assert_eq!(status["sourceChanges"], json!([]), "{status}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_thread_reader_of_a_gone_pull_request_reads_what_an_administrator_reads()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_thread_gone", thread_gone).await
}

/// GitHub answers 404 for the thread's pull requests: an administrator reading the change
/// and a reader reading its address both get nothing, and neither is told the read failed.
async fn thread_gone(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use system_github_authority::fake;
    let _environment = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_GITHUB_APP_ID",
        "STUDIO_GITHUB_APP_SLUG",
        "STUDIO_GITHUB_CLIENT_ID",
        "STUDIO_GITHUB_CLIENT_SECRET",
        "STUDIO_GITHUB_PRIVATE_KEY",
        "STUDIO_GITHUB_API_URL",
    ]);
    let (github, api) = fake::GitHub::serve().await?;
    crate::system_mcp::events::roleplay_eval::setup_eval::github_app(&github, &api).await?;
    // The fake's tenant App installation 9 holds `acme/two` (id 2).
    let acme_two = (9, 2, "acme/two");
    let (state, actor, org, project) = github_project(&pool, acme_two).await?;
    // The binder's linked account: the fake's `writer`, who pushes everywhere.
    sqlx::query(
        "INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,$2,'writer')",
    )
    .bind(actor)
    .bind(fake::USER_ID as i64)
    .execute(&pool)
    .await?;
    let thread = github_thread(&pool, actor, org, project, acme_two).await?;
    let linked = "https://github.com/acme/two/pull/7";
    let reader = add_member(&pool, org, "Reader", &["read"]).await?;
    for (member, role) in [(actor, "administrator"), (reader, "reader")] {
        let mut status = json!({"pullRequest": linked, "pullRequests": [linked]});
        crate::team_work::add_source_changes(&state, member, org, project, thread, &mut status)
            .await;
        assert!(
            status[crate::team_work::CHANGE_UNAVAILABLE].is_null(),
            "{role}: {status}"
        );
        assert_eq!(status["sourceChanges"], json!([]), "{role}: {status}");
    }
    assert!(
        !github.calls("GET", "acme/two/pulls").is_empty(),
        "the reader's addresses were looked up"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_github_merge_ends_only_its_own_threads_work() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_merge_own_thread", merge_own_thread).await
}

/// A recorded merge ends only the work of the thread whose branch the pull request is.
/// Thread B's earlier pull request merged and B works on a follow-up on a new branch (a
/// follow-up still reaches running work, `wake_for_follow_up`): merging thread A's pull
/// request leaves B as it was, with nothing for the events sweep to read.
async fn merge_own_thread(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, actor, org, project) = github_project(&pool, OWNER_REPO).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&pool).await?;
    let own = working_thread(&pool, actor, org, project, "running").await?;
    let follow_up = working_thread(&pool, actor, org, project, "running").await?;
    sqlx::query("INSERT INTO source_review_operations(id,project_id,actor_id,change_id,head_sha,base_sha,merge_method,stage,head_ref) VALUES($1,$2,$3,'github:9:6','a','b','squash','merged',$4)")
        .bind(Uuid::new_v4()).bind(project).bind(actor)
        .bind(format!("system/{}-first", &follow_up.to_string()[..8])).execute(&pool).await?;
    let (untouched, at) = (
        work_of(&pool, actor, follow_up).await?,
        changed_at(&pool, follow_up).await?,
    );
    let fixture = Arc::new(Mutex::new(Fixture {
        head: "a".repeat(40),
        marker: None,
        reviews: 0,
        merges: 0,
        merged: false,
        lose_review: false,
        lose_merge: false,
        checks_passed: true,
        checks_forbidden: false,
        pulls: Vec::new(),
        head_ref: format!("system/{}-green", &own.to_string()[..8]),
        hold_merge: None,
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let app = GitHubApp::fixture(&format!("http://{}", listener.local_addr()?));
    let router = Router::new()
        .route("/{*path}", any(respond))
        .with_state(fixture.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let repo = Repository::load(&pool, org, project, None)
        .await?
        .pop()
        .expect("owner/repo");
    let review = Review {
        state: &state,
        actor,
        org,
        project_id: project,
        repository: &repo,
        number: 7,
        app: &app,
        token: "fixture-token",
    };
    let input = ApprovalInput {
        operation_id: Uuid::new_v4(),
        head_sha: "a".repeat(40),
        base_sha: Some("b".repeat(40)),
        merge_method: None,
    };
    assert_eq!(approve_with(review, input).await?.state, "merged");
    assert_eq!(work_of(&pool, actor, own).await?["state"], "stopped");
    assert_eq!(work_of(&pool, actor, follow_up).await?, untouched);
    assert_eq!(changed_at(&pool, follow_up).await?, at);
    server.abort();
    Ok(())
}
