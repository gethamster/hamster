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
        json!({"number":7,"title":"Fix login","html_url":"https://github.com/owner/repo/pull/7","user":{"login":"author"},"body":"Fix login flow.","head":{"sha":state.head,"ref":state.head_ref,"repo":{"id":9}},"base":{"sha":"b".repeat(40),"ref":"main","repo":{"id":9}},"state":if state.merged {"closed"}else{"open"},"merged":state.merged,"merged_at":if state.merged{json!("2026-11-06T00:00:00Z")}else{Value::Null},"merge_commit_sha":if state.merged{json!("c".repeat(40))}else{Value::Null},"draft":false,"mergeable":true})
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
    let row = read_pr(&pool, &app, &repo, 7, "fixture-token").await?;
    let mut missing_checks = project(&row, &repo, true);
    attach_details(&pool, &app, &repo, 7, "fixture-token", &mut missing_checks).await?;
    assert!(missing_checks.files.is_some());
    assert!(!missing_checks.can_approve);
    assert!(
        missing_checks
            .blockers
            .iter()
            .any(|text| text.contains("could not be verified"))
    );
    let rules = studio_db::test_util::access_rules(&pool, org).await?;
    let merged = approve_with(context(), input(operation, &"a".repeat(40))).await?;
    assert_eq!(studio_db::test_util::access_rules(&pool, org).await?, rules);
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
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3) ON CONFLICT DO NOTHING")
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
/// repositories, and only a member with `manage_org`, or with `git_read` and read access to
/// the repository on GitHub, reads it, as on the Releases page. Any other member who reads
/// the thread gets the address of the pull request on its own branch.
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
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3) ON CONFLICT DO NOTHING")
        .bind(project)
        .bind(org)
        .bind(actor)
        .execute(&pool)
        .await?;
    // A member who reads Git without reach never reads the pull request.
    let reader = add_member(&pool, org, "Git reader", &["read", "git_read"]).await?;
    let plain_reader = add_member(&pool, org, "Plain reader", &["read"]).await?;
    let thread = Uuid::new_v4();
    let url = Some("https://github.com/owner/repo/pull/7");
    for member in [reader, plain_reader, Uuid::new_v4()] {
        assert!(
            super::super::thread_change(&state, member, org, project, thread, url)
                .await?
                .is_none(),
            "no reach, no pull request"
        );
    }
    // With reach set, `git_read` reaches the GitHub lookup (same error as admin with no App);
    // `read` without `git_read` still reads nothing even with reach set.
    super::super::cache::set_reach(reader, 9, crate::github::repositories::Reach::Write);
    super::super::cache::set_reach(plain_reader, 9, crate::github::repositories::Reach::Write);
    assert!(
        super::super::thread_change(&state, reader, org, project, thread, url)
            .await
            .is_err(),
        "git_read with reach reaches GitHub lookup"
    );
    assert!(
        super::super::thread_change(&state, plain_reader, org, project, thread, url)
            .await?
            .is_none(),
        "read without git_read reads nothing even with reach"
    );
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
        super::super::cache::invalidate_project(project);
        assert_eq!(
            thread_repository_pull_requests(&pool, project, &app, &repo, "fixture-token", thread)
                .await?,
            [address],
            "merged: {merged}"
        );
    }
    fixture.lock().unwrap().pulls = others.to_vec();
    super::super::cache::invalidate_project(project);
    assert!(
        thread_repository_pull_requests(&pool, project, &app, &repo, "fixture-token", thread)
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

// ============================================================================
// Phase 1 external (GitHub) PR adoption DB tests (§8 items 1-13, 15)
// ============================================================================

struct AdoptFixture {
    head: String,
    base_sha: String,
    base_ref: String,
    base_repo_id: i64,
    head_ref: String,
    head_repo_id: i64,
    number: u64,
    title: String,
    body: String,
    draft: bool,
    closed: bool,
    merged: bool,
    checks_passed: bool,
    files: Vec<Value>,
    pr_calls: usize,
    merges: usize,
    extra_open_pulls: Vec<Value>,
    last_pulls_query: Option<String>,
}

impl AdoptFixture {
    fn open(head: &str, branch: &str) -> Self {
        Self {
            head: head.to_owned(),
            base_sha: "b".repeat(40),
            base_ref: "main".into(),
            base_repo_id: 9,
            head_ref: branch.to_owned(),
            head_repo_id: 9,
            number: 7,
            title: "Adopt external PR".into(),
            body: "Not checked here: fixture test.".into(),
            draft: false,
            closed: false,
            merged: false,
            checks_passed: true,
            files: vec![json!({
                "filename": "src/app.rs",
                "status": "modified",
                "additions": 2,
                "deletions": 1,
                "patch": "@@ -1 +1 @@\n-old\n+new"
            })],
            pr_calls: 0,
            merges: 0,
            extra_open_pulls: Vec::new(),
            last_pulls_query: None,
        }
    }

    fn pr_json(&self) -> Value {
        let state = if self.merged || self.closed {
            "closed"
        } else {
            "open"
        };
        json!({
            "number": self.number,
            "title": self.title,
            "body": self.body,
            "html_url": format!("https://github.com/owner/repo/pull/{}", self.number),
            "user": {"login": "edwin"},
            "head": {"sha": self.head, "ref": self.head_ref, "repo": {"id": self.head_repo_id}},
            "base": {"sha": self.base_sha, "ref": self.base_ref, "repo": {"id": self.base_repo_id}},
            "state": state,
            "merged": self.merged,
            "merged_at": if self.merged { json!("2026-12-07T00:00:00Z") } else { Value::Null },
            "merge_commit_sha": if self.merged { json!("c".repeat(40)) } else { Value::Null },
            "draft": self.draft,
            "mergeable": true,
        })
    }
}

async fn respond_adopt(
    State(fixture): State<Arc<Mutex<AdoptFixture>>>,
    Path(path): Path<String>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
    method: axum::http::Method,
    body: Bytes,
) -> Response {
    // Authority endpoints (App key mode)
    if path == "app/installations/1" {
        return axum::Json(json!({
            "id": 1,
            "app_id": 1,
            "account": {"login": "owner", "type": "Organization"},
            "permissions": {"contents": "write", "metadata": "read", "pull_requests": "write", "checks": "read"}
        }))
        .into_response();
    }
    if path == "app/installations/1/access_tokens" {
        return (
            StatusCode::CREATED,
            axum::Json(json!({
                "token": "ghs_adopt_fixture",
                "expires_at": "2099-01-01T00:00:00Z",
                "permissions": {"contents": "write", "metadata": "read", "pull_requests": "write", "checks": "read"},
                "repositories": [{"id": 9, "full_name": "owner/repo", "default_branch": "main", "private": true}]
            })),
        )
            .into_response();
    }
    if path == "installation/token" && method == Method::DELETE {
        return StatusCode::NO_CONTENT.into_response();
    }
    if path.starts_with("repositories/") {
        return axum::Json(json!({"id": 9, "full_name": "owner/repo"})).into_response();
    }
    if path.starts_with("user/") {
        return axum::Json(json!({"id": 42, "login": "binder"})).into_response();
    }
    if path.contains("/collaborators/") && path.ends_with("/permission") {
        return axum::Json(json!({
            "permission": "write",
            "user": {"id": 42, "login": "binder"}
        }))
        .into_response();
    }

    let mut state = fixture.lock().unwrap();
    if path.contains("/git/commits/") {
        return axum::Json(json!({"sha": "c".repeat(40), "tree": {"sha": "e".repeat(40)}}))
            .into_response();
    }
    if path.ends_with("/check-runs") {
        return axum::Json(json!({
            "total_count": 1,
            "check_runs": [{
                "name": "test",
                "status": "completed",
                "conclusion": if state.checks_passed { "success" } else { "failure" }
            }]
        }))
        .into_response();
    }
    if path.ends_with("/status") {
        return axum::Json(json!({"total_count": 0, "statuses": []})).into_response();
    }
    if path.ends_with("/files") {
        state.pr_calls += 1;
        return axum::Json(json!(state.files)).into_response();
    }
    if path.ends_with("/reviews") {
        if method == Method::POST {
            return axum::Json(json!({"id": 1})).into_response();
        }
        return axum::Json(json!([])).into_response();
    }
    if path.ends_with("/merge") {
        let payload: Value = serde_json::from_slice(&body).unwrap_or_default();
        if payload["sha"].as_str() != Some(state.head.as_str()) {
            return StatusCode::CONFLICT.into_response();
        }
        state.merges += 1;
        state.merged = true;
        return axum::Json(json!({"merged": true, "sha": "c".repeat(40)})).into_response();
    }
    if path.ends_with("/pulls") {
        state.pr_calls += 1;
        state.last_pulls_query = query;
        let mut rows = Vec::new();
        if !state.merged && !state.closed {
            rows.push(state.pr_json());
        }
        rows.extend(state.extra_open_pulls.clone());
        return axum::Json(json!(rows)).into_response();
    }
    if path.contains("/pulls/") {
        state.pr_calls += 1;
        let num_str = path.rsplit('/').next().unwrap_or_default();
        if num_str == state.number.to_string() {
            return axum::Json(state.pr_json()).into_response();
        }
        return StatusCode::NOT_FOUND.into_response();
    }
    axum::Json(json!({"allow_squash_merge": true})).into_response()
}

async fn start_adopt_fixture(
    fixture: Arc<Mutex<AdoptFixture>>,
) -> anyhow::Result<(
    tokio::task::JoinHandle<()>,
    crate::github::app::TestAppGuard,
)> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let api = format!("http://{}", listener.local_addr()?);
    let router = Router::new()
        .route("/{*path}", any(respond_adopt))
        .with_state(fixture);
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let app = Arc::new(GitHubApp::fixture(&api));
    let guard = crate::github::app::install_test_app(app);
    Ok((server, guard))
}

async fn setup_adopt_thread(
    state: &AppState,
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    creator: Uuid,
    title: &str,
    private: bool,
) -> anyhow::Result<Uuid> {
    let thread = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id,data)
         VALUES($1,$2,$3,$3,'thread',$4,$5,$6)",
    )
    .bind(thread)
    .bind(org)
    .bind(project)
    .bind(private)
    .bind(creator)
    .bind(json!({"title": title}))
    .execute(&mut *tx)
    .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, thread, creator)
        .await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,'Brief')")
        .bind(thread)
        .bind(title)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(thread)
}

async fn record_join(
    pool: &sqlx::PgPool,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
    actor: Uuid,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO thread_activity(id,org_id,project_id,thread_id,actor_id,kind,data,operation_id)
         VALUES($1,$2,$3,$4,$5,'joined',$6,$7)",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .bind(project)
    .bind(thread)
    .bind(actor)
    .bind(json!({"repository":"owner/repo","branch":"edwin/topic"}))
    .bind(format!("join:{thread}:{actor}:{}", Uuid::new_v4()))
    .execute(pool)
    .await?;
    Ok(())
}

fn test_grant(actor: Uuid, org: Uuid, project: Uuid) -> crate::agent_access::Grant {
    crate::agent_access::Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "local-session".into(),
    }
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_an_instance_admin_can_approve_a_selected_github_pull_request()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_admin_approve", |pool| async move {
        let (state, admin, org, project) = github_project(&pool, OWNER_REPO).await?;
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,42,'binder','{\"1\":[9]}')")
            .bind(admin)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(admin).execute(&pool).await?;
        let head = "a".repeat(40);
        let fixture = Arc::new(Mutex::new(AdoptFixture::open(&head, "review/topic")));
        let (server, _app_guard) = start_adopt_fixture(fixture.clone()).await?;
        let grant = test_grant(admin, org, project);
        let change = super::super::change_as_member(&state, &grant, "github:9:7").await?;
        assert_eq!(change["canApprove"], true);
        let merged = super::super::approve_as_member(
            &state, &grant, "github:9:7", head, Some("b".repeat(40)), None, Uuid::new_v4(),
        )
        .await?;
        assert_eq!(merged["state"], "merged");
        assert_eq!(fixture.lock().unwrap().merges, 1);
        server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_adopt_external_pr_lifecycle_and_guards() -> anyhow::Result<()> {
    studio_db::test_util::isolated("adopt_ext_lifecycle", |pool| async move {
        let (state, admin, org, project) = github_project(&pool, OWNER_REPO).await?;
        // Link the binder (`admin`) so authority minting succeeds.
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,42,'binder','{\"1\":[9]}')")
            .bind(admin)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(admin).execute(&pool).await?;

        let writer = add_member(&pool, org, "Writer", &["read", "git_read", "git_write"]).await?;
        let head1 = "a".repeat(40);
        let head2 = "d".repeat(40);
        let fixture = Arc::new(Mutex::new(AdoptFixture::open(&head1, "edwin/topic")));
        let (server, _app_guard) = start_adopt_fixture(fixture.clone()).await?;

        let thread1 = setup_adopt_thread(&state, &pool, org, project, admin, "Thread One", false).await?;
        let thread2 = setup_adopt_thread(&state, &pool, org, project, admin, "Thread Two", false).await?;
        let private_thread = setup_adopt_thread(&state, &pool, org, project, admin, "Secret Thread", true).await?;
        record_join(&pool, org, project, thread1, writer).await?;
        record_join(&pool, org, project, thread2, writer).await?;
        super::super::cache::set_reach(writer, 9, crate::github::repositories::Reach::Write);
        super::super::cache::set_reach(admin, 9, crate::github::repositories::Reach::Write);

        let grant = test_grant(writer, org, project);
        let key1 = Uuid::new_v4();

        // 1. Idempotent re-raise: adopt twice with one key -> one row, same receipt.
        let rules = studio_db::test_util::access_rules(&pool, org).await?;
        let r1 = super::super::raise_as_member(
            &state,
            &grant,
            thread1,
            "9".into(),
            "edwin/topic".into(),
            None, head1.clone(),
            Some("Ignored title".into()),
            Some("7".into()),
            Some("Initial description.".into()),
            Vec::new(),
            key1,
        )
        .await?;
        assert_eq!(studio_db::test_util::access_rules(&pool, org).await?, rules);
        assert_eq!(r1["changeId"], "github:9:7");
        assert_eq!(r1["state"], "pending");
        assert_eq!(r1["prUrl"], "https://github.com/owner/repo/pull/7");

        let r1_again = super::super::raise_as_member(
            &state,
            &grant,
            thread1,
            "9".into(),
            "edwin/topic".into(),
            None, head1.clone(),
            None,
            Some("7".into()),
            Some("Initial description.".into()),
            Vec::new(),
            key1,
        )
        .await?;
        assert_eq!(r1_again["changeId"], r1["changeId"]);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_external_changes")
            .fetch_one(&pool)
            .await?;
        assert_eq!(count, 1);

        // New key after new head -> same row, description replaced, second `raised` entry.
        fixture.lock().unwrap().head = head2.clone();
        let key2 = Uuid::new_v4();
        let r2 = super::super::raise_as_member(
            &state,
            &grant,
            thread1,
            "9".into(),
            "edwin/topic".into(),
            None, head2.clone(),
            None,
            None, // omit number: resolved via ?head= query
            Some("Updated description.".into()),
            Vec::new(),
            key2,
        )
        .await?;
        assert_eq!(r2["changeId"], "github:9:7");
        assert_eq!(r2["headSha"], head2);
        let entries: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='change' AND data->>'state'='raised'",
        )
        .bind(thread1)
        .fetch_one(&pool)
        .await?;
        assert_eq!(entries, 2);

        // Re-raise without body keeps description.
        let key3 = Uuid::new_v4();
        let _ = super::super::raise_as_member(
            &state,
            &grant,
            thread1,
            "9".into(),
            "edwin/topic".into(),
            None, head2.clone(),
            None,
            Some("7".into()),
            None,
            Vec::new(),
            key3,
        )
        .await?;
        let desc: Option<String> = sqlx::query_scalar(
            "SELECT description FROM thread_external_changes WHERE thread_id=$1",
        )
        .bind(thread1)
        .fetch_one(&pool)
        .await?;
        assert_eq!(desc.as_deref(), Some("Updated description."));

        // 2. One key, one pull request: key reused for another number -> conflict.
        fixture.lock().unwrap().number = 8;
        let reuse_err = super::super::raise_as_member(
            &state,
            &grant,
            thread1,
            "9".into(),
            "edwin/topic".into(),
            None, head2.clone(),
            None,
            Some("8".into()),
            None,
            Vec::new(),
            key3,
        )
        .await;
        assert!(
            matches!(reuse_err, Err(AppError::Conflict(_))),
            "reused key for another PR must conflict: {reuse_err:?}"
        );
        fixture.lock().unwrap().number = 7;

        // 3. One pull request, one thread: adopting on thread2 refused and names Thread One.
        let other_err = super::super::raise_as_member(
            &state,
            &grant,
            thread2,
            "9".into(),
            "edwin/topic".into(),
            None, head2.clone(),
            None,
            Some("7".into()),
            None,
            Vec::new(),
            Uuid::new_v4(),
        )
        .await;
        assert!(
            matches!(&other_err, Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("Thread One")),
            "{other_err:?}"
        );

        // Caller who cannot read the first thread gets no title leaked.
        fixture.lock().unwrap().number = 11;
        let admin_grant = test_grant(admin, org, project);
        let _ = super::super::raise_as_member(
            &state,
            &admin_grant,
            private_thread,
            "9".into(),
            "edwin/topic".into(),
            None, head2.clone(),
            None,
            Some("11".into()),
            None,
            Vec::new(),
            Uuid::new_v4(),
        )
        .await?;
        let blind_err = super::super::raise_as_member(
            &state,
            &grant,
            thread2,
            "9".into(),
            "edwin/topic".into(),
            None, head2.clone(),
            None,
            Some("11".into()),
            None,
            Vec::new(),
            Uuid::new_v4(),
        )
        .await;
        assert!(
            matches!(&blind_err, Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("another thread") && !message.contains("Secret Thread")),
            "{blind_err:?}"
        );

        // 4. Strict guards at adopt: fork, cross-repo base, self-target, closed, stale head, unselected repo, another project's repo, another tenant's thread.
        fixture.lock().unwrap().number = 12;
        fixture.lock().unwrap().head_repo_id = 999; // fork
        assert!(matches!(
            super::super::raise_as_member(&state, &grant, thread2, "9".into(), "edwin/topic".into(), None, head2.clone(), None, Some("12".into()), None, Vec::new(), Uuid::new_v4()).await,
            Err(AppError::ConflictWithRecovery { .. })
        ));
        fixture.lock().unwrap().head_repo_id = 9;
        fixture.lock().unwrap().base_repo_id = 999; // cross-repo base
        assert!(matches!(
            super::super::raise_as_member(&state, &grant, thread2, "9".into(), "edwin/topic".into(), None, head2.clone(), None, Some("12".into()), None, Vec::new(), Uuid::new_v4()).await,
            Err(AppError::ConflictWithRecovery { .. })
        ));
        fixture.lock().unwrap().base_repo_id = 9;
        fixture.lock().unwrap().base_ref = "edwin/topic".into(); // self-targeting (base.ref == head.ref)
        assert!(matches!(
            super::super::raise_as_member(&state, &grant, thread2, "9".into(), "edwin/topic".into(), None, head2.clone(), None, Some("12".into()), None, Vec::new(), Uuid::new_v4()).await,
            Err(AppError::ConflictWithRecovery { .. })
        ));
        fixture.lock().unwrap().base_ref = "main".into();
        fixture.lock().unwrap().closed = true; // closed
        assert!(matches!(
            super::super::raise_as_member(&state, &grant, thread2, "9".into(), "edwin/topic".into(), None, head2.clone(), None, Some("12".into()), None, Vec::new(), Uuid::new_v4()).await,
            Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("closed")
        ));
        fixture.lock().unwrap().closed = false;
        // Stale head
        assert!(matches!(
            super::super::raise_as_member(&state, &grant, thread2, "9".into(), "edwin/topic".into(), None, "f".repeat(40), None, Some("12".into()), None, Vec::new(), Uuid::new_v4()).await,
            Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("is now at")
        ));
        // Unselected repository
        assert!(matches!(
            super::super::raise_as_member(&state, &grant, thread2, "9999".into(), "edwin/topic".into(), None, head2.clone(), None, Some("12".into()), None, Vec::new(), Uuid::new_v4()).await,
            Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("no repository")
        ));
        // Another project's repository
        let other_project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other','other')")
            .bind(other_project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,1,77,'owner/other','main',$3)")
            .bind(other_project).bind(org).bind(admin).execute(&pool).await?;
        assert!(matches!(
            super::super::raise_as_member(&state, &grant, thread2, "77".into(), "edwin/topic".into(), None, head2.clone(), None, Some("12".into()), None, Vec::new(), Uuid::new_v4()).await,
            Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("no repository")
        ));
        // Another tenant's thread
        let mut other_tx = pool.begin().await?;
        let other_org = state.authz.bootstrap_org_in_tx(&mut other_tx, admin).await?;
        let other_org_project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'OP','op')")
            .bind(other_org_project).bind(other_org).execute(&mut *other_tx).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(other_org_project).bind(other_org).bind(admin).execute(&mut *other_tx).await?;
        other_tx.commit().await?;
        let foreign_thread = setup_adopt_thread(&state, &pool, other_org, other_org_project, admin, "Foreign", false).await?;
        assert!(matches!(
            super::super::raise_as_member(&state, &grant, foreign_thread, "9".into(), "edwin/topic".into(), None, head2.clone(), None, Some("12".into()), None, Vec::new(), Uuid::new_v4()).await,
            Err(AppError::NotFound | AppError::Forbidden)
        ));

        server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_adopt_external_pr_confused_deputy_matrix() -> anyhow::Result<()> {
    studio_db::test_util::isolated("adopt_ext_confused_deputy", |pool| async move {
        let (state, admin, org, project) = github_project(&pool, OWNER_REPO).await?;
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,42,'binder','{\"1\":[9]}')")
            .bind(admin)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(admin).execute(&pool).await?;

        let head = "a".repeat(40);
        let fixture = Arc::new(Mutex::new(AdoptFixture::open(&head, "edwin/topic")));
        let (server, _app_guard) = start_adopt_fixture(fixture.clone()).await?;
        let thread = setup_adopt_thread(&state, &pool, org, project, admin, "Deputy Thread", false).await?;

        let writer_no_reach = add_member(&pool, org, "Writer no reach", &["read", "git_read", "git_write"]).await?;
        let reader_only = add_member(&pool, org, "Reader only", &["read"]).await?;
        let git_reader = add_member(&pool, org, "Git reader", &["read", "git_read"]).await?;
        let writer_unjoined = add_member(&pool, org, "Writer unjoined", &["read", "git_read", "git_write"]).await?;
        let merger_no_reach = add_member(&pool, org, "Merger no reach", &["read", "git_read", "git_merge"]).await?;
        let merger_read_reach = add_member(&pool, org, "Merger read reach", &["read", "git_read", "git_merge"]).await?;
        let merger_write_reach = add_member(&pool, org, "Merger write reach", &["read", "git_read", "git_merge"]).await?;

        record_join(&pool, org, project, thread, writer_no_reach).await?;
        record_join(&pool, org, project, thread, reader_only).await?;

        // 5. Confused deputy, raise:
        // git_write + no reach -> refused, no row, fixture saw 0 calls with binder token.
        let calls_before = fixture.lock().unwrap().pr_calls;
        let err = super::super::raise_as_member(
            &state,
            &test_grant(writer_no_reach, org, project),
            thread,
            "9".into(),
            "edwin/topic".into(),
            None, head.clone(),
            None,
            Some("7".into()),
            None,
            Vec::new(),
            Uuid::new_v4(),
        )
        .await;
        assert!(
            matches!(&err, Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("no access")),
            "{err:?}"
        );
        assert_eq!(
            fixture.lock().unwrap().pr_calls,
            calls_before,
            "binder token must not be used before caller reach passes"
        );

        // reach without git_write -> forbidden.
        super::super::cache::set_reach(reader_only, 9, crate::github::repositories::Reach::Write);
        assert!(matches!(
            super::super::raise_as_member(
                &state,
                &test_grant(reader_only, org, project),
                thread,
                "9".into(),
                "edwin/topic".into(),
                None, head.clone(),
                None,
                Some("7".into()),
                None,
                Vec::new(),
                Uuid::new_v4(),
            )
            .await,
            Err(AppError::Forbidden)
        ));

        // reach + git_write without join -> join refusal; after join -> adopted.
        super::super::cache::set_reach(writer_unjoined, 9, crate::github::repositories::Reach::Write);
        let unjoined_err = super::super::raise_as_member(
            &state,
            &test_grant(writer_unjoined, org, project),
            thread,
            "9".into(),
            "edwin/topic".into(),
            None, head.clone(),
            None,
            Some("7".into()),
            None,
            Vec::new(),
            Uuid::new_v4(),
        )
        .await;
        assert!(
            matches!(&unjoined_err, Err(AppError::ConflictWithRecovery { message, .. }) if message.contains("not joined")),
            "{unjoined_err:?}"
        );
        record_join(&pool, org, project, thread, writer_unjoined).await?;
        let adopted = super::super::raise_as_member(
            &state,
            &test_grant(writer_unjoined, org, project),
            thread,
            "9".into(),
            "edwin/topic".into(),
            None, head.clone(),
            None,
            Some("7".into()),
            None,
            Vec::new(),
            Uuid::new_v4(),
        )
        .await?;
        assert_eq!(adopted["changeId"], "github:9:7");

        // 6. Confused deputy, read:
        // git_read without reach -> forbidden, readable false, readable_batch empty, thread shows address only.
        assert!(matches!(
            super::super::change_as_member(&state, &test_grant(git_reader, org, project), "github:9:7").await,
            Err(AppError::Forbidden)
        ));
        assert!(!super::super::readable(&state, git_reader, org, project, "github:9:7").await?);
        assert!(
            super::super::readable_batch(&state, git_reader, org, project, &["github:9:7".into()])
                .await?
                .is_empty()
        );
        let (changes, addresses) =
            super::super::thread_changes(&state, git_reader, org, project, thread, &[]).await?;
        assert!(changes?.is_empty());
        assert_eq!(addresses?, vec!["https://github.com/owner/repo/pull/7"]);

        // git_read + Reach::Read -> readable, no duplicate address, canApprove false.
        super::super::cache::set_reach(git_reader, 9, crate::github::repositories::Reach::Read);
        let read_change =
            super::super::change_as_member(&state, &test_grant(git_reader, org, project), "github:9:7").await?;
        assert_eq!(read_change["id"], "github:9:7");
        assert_eq!(read_change["canApprove"], false);
        let (changes, addresses) =
            super::super::thread_changes(&state, git_reader, org, project, thread, &[]).await?;
        assert_eq!(changes?.len(), 1);
        assert!(addresses?.is_empty(), "must not duplicate address when change is returned");

        // git_read + Reach::Write -> still readable with canApprove false.
        super::super::cache::set_reach(git_reader, 9, crate::github::repositories::Reach::Write);
        let write_reach_read =
            super::super::change_as_member(&state, &test_grant(git_reader, org, project), "github:9:7").await?;
        assert_eq!(write_reach_read["id"], "github:9:7");
        assert_eq!(write_reach_read["canApprove"], false);

        // reach without git_read -> forbidden.
        assert!(matches!(
            super::super::change_as_member(&state, &test_grant(reader_only, org, project), "github:9:7").await,
            Err(AppError::Forbidden)
        ));

        // admin -> readable with no reach entry.
        let admin_read =
            super::super::change_as_member(&state, &test_grant(admin, org, project), "github:9:7").await?;
        assert_eq!(admin_read["id"], "github:9:7");
        assert_eq!(admin_read["canApprove"], true);

        // 7. Confused deputy, merge:
        // git_merge without reach -> refused before claim, 0 source_review_operations rows.
        assert!(matches!(
            super::super::approve_as_member(
                &state,
                &test_grant(merger_no_reach, org, project),
                "github:9:7",
                head.clone(),
                Some("b".repeat(40)),
                None,
                Uuid::new_v4(),
            )
            .await,
            Err(AppError::Forbidden)
        ));
        let ops: i64 = sqlx::query_scalar("SELECT count(*) FROM source_review_operations")
            .fetch_one(&pool)
            .await?;
        assert_eq!(ops, 0, "no claim row may be written when caller has no reach");

        // git_read + reach -> approve forbidden.
        assert!(matches!(
            super::super::approve_as_member(
                &state,
                &test_grant(git_reader, org, project),
                "github:9:7",
                head.clone(),
                Some("b".repeat(40)),
                None,
                Uuid::new_v4(),
            )
            .await,
            Err(AppError::Forbidden)
        ));

        // git_merge + Reach::Read -> forbidden.
        super::super::cache::set_reach(merger_read_reach, 9, crate::github::repositories::Reach::Read);
        assert!(matches!(
            super::super::approve_as_member(
                &state,
                &test_grant(merger_read_reach, org, project),
                "github:9:7",
                head.clone(),
                Some("b".repeat(40)),
                None,
                Uuid::new_v4(),
            )
            .await,
            Err(AppError::Forbidden)
        ));

        // git_merge + Reach::Write -> merged!
        super::super::cache::set_reach(merger_write_reach, 9, crate::github::repositories::Reach::Write);
        let merged = super::super::approve_as_member(
            &state,
            &test_grant(merger_write_reach, org, project),
            "github:9:7",
            head.clone(),
            Some("b".repeat(40)),
            None,
            Uuid::new_v4(),
        )
        .await?;
        assert_eq!(merged["state"], "merged");

        // 10. Merge in Studio marks thread_external_changes.merged_at and records one `merged` entry.
        let merged_at: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
            "SELECT merged_at FROM thread_external_changes WHERE thread_id=$1",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await?;
        assert!(merged_at.is_some());
        let merged_entries: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='change' AND data->>'state'='merged'",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await?;
        assert_eq!(merged_entries, 1);

        server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_adopt_external_pr_stale_merge_reconcile_unavailable_and_comment_guard()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("adopt_ext_thread_integration", |pool| async move {
        let (state, admin, org, project) = github_project(&pool, OWNER_REPO).await?;
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,42,'binder','{\"1\":[9]}')")
            .bind(admin)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(admin).execute(&pool).await?;

        let head_a = "a".repeat(40);
        let head_b = "b".repeat(40);
        let fixture = Arc::new(Mutex::new(AdoptFixture::open(&head_a, "edwin/feature")));
        let (server, _app_guard) = start_adopt_fixture(fixture.clone()).await?;

        // Thread with running delivery work + linked PR on non-delivery branch (#13).
        let working = working_thread(&pool, admin, org, project, "running").await?;
        {
            let mut tx = pool.begin().await?;
            state
                .authz
                .grant_owner_in_tx(&mut tx, org, working, admin)
                .await?;
            tx.commit().await?;
        }
        let local_thread = setup_adopt_thread(&state, &pool, org, project, admin, "Local Session Thread", false).await?;
        super::super::cache::set_reach(admin, 9, crate::github::repositories::Reach::Write);
        let admin_grant = test_grant(admin, org, project);

        // Adopt PR #7 on local_thread with no explicit description (falls back to PR body).
        let _ = super::super::raise_as_member(
            &state,
            &admin_grant,
            local_thread,
            "9".into(),
            "edwin/feature".into(),
            None,
            head_a.clone(),
            None,
            Some("7".into()),
            None,
            Vec::new(),
            Uuid::new_v4(),
        )
        .await?;

        // 9. Linked PR is thread's change on non-delivery branch with thread_id and PR body fallback.
        let detail = super::super::change_as_member(&state, &admin_grant, "github:9:7").await?;
        assert_eq!(detail["threadId"], json!(local_thread));
        assert_eq!(detail["description"], "Not checked here: fixture test.");
        let (tc, _) =
            super::super::thread_changes(&state, admin, org, project, local_thread, &[]).await?;
        let tc = tc?;
        assert_eq!(tc.len(), 1);
        assert_eq!(tc[0].summary["id"], "github:9:7");

        // 15. Comment on a github: change with a thread is refused and names the PR URL.
        let comment_err = crate::thread_conversation::operations::execute(
            &state,
            &admin_grant,
            "changes.comment",
            &json!({
                "changeId": "github:9:7",
                "operationId": "c1",
                "body": "Looks good"
            }),
        )
        .await;
        assert!(
            matches!(&comment_err, Err(AppError::Invalid(msg)) if msg.contains("https://github.com/owner/repo/pull/7")),
            "{comment_err:?}"
        );

        // A failed check stops the merge, and the thread says which one instead of asking for a
        // review; the raiser is asked, and approval is refused with the same words.
        super::super::cache::invalidate_project(project);
        fixture.lock().unwrap().checks_passed = false;
        let failed = super::super::change_as_member(&state, &admin_grant, "github:9:7").await?;
        assert_eq!(failed["canApprove"], false);
        assert_eq!(failed["checksWait"]["label"], "Checks failed");
        assert_eq!(failed["blockers"][0], failed["checksWait"]["message"]);
        let mut status = crate::team_work::status(&state, admin, org, local_thread).await?;
        crate::team_work::add_source_changes(&state, admin, org, project, local_thread, &mut status)
            .await;
        assert_eq!(status["attention"]["stage"], "Checks failed", "{status}");
        assert_eq!(status["attention"]["waitingFor"]["kind"], "change_checks");
        assert_eq!(status["attention"]["waitingFor"]["actorIds"], json!([admin]));
        assert_eq!(status["attention"]["status"]["detail"], failed["blockers"][0]);
        let mut listed =
            super::super::changes_as_member(&state, &admin_grant, &[], None, None).await?;
        super::super::read_listed_checks(&state, &admin_grant, &mut listed).await;
        assert_eq!(listed["changes"][0]["canApprove"], false, "{listed}");
        assert_eq!(listed["changes"][0]["checksWait"]["label"], "Checks failed");
        // A Slack list says the same on the thread's row, and leaves other threads as they are.
        let asks = json!({"stage":"Review the change","state":"Needs you","waitingFor":{"kind":"change_review"}});
        let mut rows = [local_thread, Uuid::new_v4()]
            .map(|id| json!({"id":id,"stage":asks["stage"],"teamWork":{"attention":asks}}));
        crate::team_work::name_listed_checks(&state, admin, &listed, rows.iter_mut()).await;
        assert_eq!(rows[0]["stage"], "Checks failed", "{listed}");
        assert_eq!(rows[1]["stage"], "Review the change");
        let refused = super::super::approve_as_member(
            &state,
            &admin_grant,
            "github:9:7",
            head_a.clone(),
            Some("b".repeat(40)),
            None,
            Uuid::new_v4(),
        )
        .await;
        assert!(
            matches!(&refused, Err(AppError::Conflict(message)) if message.starts_with("Checks failed: test.")),
            "{refused:?}"
        );
        assert_eq!(fixture.lock().unwrap().merges, 0);
        fixture.lock().unwrap().checks_passed = true;
        super::super::cache::invalidate_project(project);

        // 8. Push-after-review: fixture moves PR to head B -> approve at head A is refused as stale.
        fixture.lock().unwrap().head = head_b.clone();
        let stale_err = super::super::approve_as_member(
            &state,
            &admin_grant,
            "github:9:7",
            head_a.clone(),
            Some("b".repeat(40)),
            None,
            Uuid::new_v4(),
        )
        .await;
        assert!(matches!(stale_err, Err(AppError::Conflict(_))), "{stale_err:?}");
        assert_eq!(fixture.lock().unwrap().merges, 0);

        // 11. Merged on GitHub completes on the very first thread read (lazy reconcile
        // updates both `thread_external_changes.merged_at` and `status["attention"]`).
        fixture.lock().unwrap().merged = true;
        let mut first_status = crate::team_work::status(&state, admin, org, local_thread).await?;
        assert_eq!(first_status["attention"]["waitingFor"]["kind"], "change_review");
        crate::team_work::add_source_changes(
            &state,
            admin,
            org,
            project,
            local_thread,
            &mut first_status,
        )
        .await;
        assert_eq!(first_status["sourceChange"]["state"], "merged");
        assert_eq!(
            first_status["attention"]["state"], "Done",
            "first read after host-side merge must refresh attention to Done: {first_status}"
        );
        assert_eq!(first_status["attention"]["status"]["key"], "done");
        let merged_at: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
            "SELECT merged_at FROM thread_external_changes WHERE thread_id=$1",
        )
        .bind(local_thread)
        .fetch_one(&pool)
        .await?;
        assert!(merged_at.is_some());
        assert!(
            crate::team_work::status::is_thread_done(&pool, local_thread, "discovery", None)
                .await?,
            "local_thread must read done after merged external PR is reconciled"
        );
        // Second read adds no duplicate merged entry.
        let _ = super::super::thread_changes(&state, admin, org, project, local_thread, &[]).await?;
        let merged_entries: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='change' AND data->>'state'='merged'",
        )
        .bind(local_thread)
        .fetch_one(&pool)
        .await?;
        assert_eq!(merged_entries, 1);

        // 13. Merging a linked PR on a non-delivery branch does NOT stop running delivery work.
        {
            let mut f = fixture.lock().unwrap();
            f.number = 8;
            f.merged = false;
            f.head = head_a.clone();
            f.head_ref = "edwin/side-fix".into();
        }
        let _ = super::super::raise_as_member(
            &state,
            &admin_grant,
            working,
            "9".into(),
            "edwin/side-fix".into(),
            None,
            head_a.clone(),
            None,
            Some("8".into()),
            None,
            Vec::new(),
            Uuid::new_v4(),
        )
        .await?;
        let merged_side = super::super::approve_as_member(
            &state,
            &admin_grant,
            "github:9:8",
            head_a.clone(),
            Some("b".repeat(40)),
            None,
            Uuid::new_v4(),
        )
        .await?;
        assert_eq!(merged_side["state"], "merged");
        assert_eq!(
            work_of(&pool, admin, working).await?["state"],
            "running",
            "linked external PR merge must not stop delivery work"
        );

        // 12. Base branch change keeps an adopted same-repo PR readable (with its actual baseBranch);
        // turning it into a fork or deselecting the repo returns an unavailable stub with a reason.
        fixture.lock().unwrap().number = 7;
        sqlx::query("UPDATE project_repositories SET base_branch='release' WHERE project_id=$1 AND repository_id=9")
            .bind(project)
            .execute(&pool)
            .await?;
        let (tc, _) =
            super::super::thread_changes(&state, admin, org, project, local_thread, &[]).await?;
        let tc = tc?;
        assert_eq!(tc[0].summary["state"], "merged");
        assert_eq!(tc[0].summary["baseBranch"], "main");
        fixture.lock().unwrap().head_repo_id = 999;
        let (tc, _) =
            super::super::thread_changes(&state, admin, org, project, local_thread, &[]).await?;
        let tc = tc?;
        assert_eq!(tc[0].summary["state"], "unavailable");
        assert!(
            tc[0].summary["reason"]
                .as_str()
                .unwrap_or_default()
                .contains("no longer between branches"),
            "{}",
            tc[0].summary
        );
        fixture.lock().unwrap().head_repo_id = 9;
        sqlx::query("DELETE FROM project_repositories WHERE project_id=$1 AND repository_id=9")
            .bind(project)
            .execute(&pool)
            .await?;
        let (tc, _) =
            super::super::thread_changes(&state, admin, org, project, local_thread, &[]).await?;
        let tc = tc?;
        assert_eq!(tc[0].summary["state"], "unavailable");
        assert!(
            tc[0].summary["reason"]
                .as_str()
                .unwrap_or_default()
                .contains("no longer one of this project's repositories"),
            "{}",
            tc[0].summary
        );

        server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_adopt_external_pr_stacked_workflow() -> anyhow::Result<()> {
    studio_db::test_util::isolated("adopt_ext_stacked", |pool| async move {
        let (state, admin, org, project) = github_project(&pool, OWNER_REPO).await?;
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,42,'binder','{\"1\":[9]}')")
            .bind(admin)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(admin).execute(&pool).await?;

        let writer = add_member(&pool, org, "Stacked Writer", &["read", "git_read", "git_write"]).await?;
        let merger = add_member(&pool, org, "Stacked Merger", &["read", "git_read", "git_merge"]).await?;
        let head1 = "a".repeat(40);
        let base1 = "b".repeat(40);
        let head2 = "d".repeat(40);
        let retargeted_base = "e".repeat(40);

        let mut f = AdoptFixture::open(&head1, "feat/part-2");
        f.number = 21;
        f.base_ref = "feat/part-1".into();
        f.base_sha = base1.clone();
        f.title = "Part 2 stacked on part 1".into();
        let fixture = Arc::new(Mutex::new(f));
        let (server, _app_guard) = start_adopt_fixture(fixture.clone()).await?;

        let thread = setup_adopt_thread(&state, &pool, org, project, admin, "Stacked PR Thread", false).await?;
        record_join(&pool, org, project, thread, writer).await?;
        super::super::cache::set_reach(writer, 9, crate::github::repositories::Reach::Write);
        super::super::cache::set_reach(merger, 9, crate::github::repositories::Reach::Write);
        super::super::cache::set_reach(admin, 9, crate::github::repositories::Reach::Write);

        let writer_grant = test_grant(writer, org, project);
        let merger_grant = test_grant(merger, org, project);

        // Non-adopted stacked PR is NOT readable via change_as_member (non-adopted requires base==main).
        assert!(matches!(
            super::super::change_as_member(&state, &merger_grant, "github:9:21").await,
            Err(AppError::NotFound)
        ));

        // 1. Multiple open PRs for the same head branch without `number` refuses and asks for `number=<n>`.
        {
            let mut st = fixture.lock().unwrap();
            let mut second = st.pr_json();
            second["number"] = json!(22);
            second["base"]["ref"] = json!("main");
            st.extra_open_pulls = vec![second];
        }
        let multi_err = super::super::raise_as_member(
            &state,
            &writer_grant,
            thread,
            "9".into(),
            "feat/part-2".into(),
            None,
            head1.clone(),
            None,
            None,
            None,
            Vec::new(),
            Uuid::new_v4(),
        )
        .await;
        assert!(
            matches!(&multi_err, Err(AppError::ConflictWithRecovery { message, recovery }) if message.contains("more than one open pull request") && recovery.contains("number=<n>")),
            "{multi_err:?}"
        );
        // Verify the lookup query omitted `base=`.
        let query = fixture
            .lock()
            .unwrap()
            .last_pulls_query
            .clone()
            .unwrap_or_default();
        assert!(
            query.contains("head=owner%3Afeat%2Fpart-2") && !query.contains("base="),
            "lookup without number must not restrict base=: {query}"
        );
        fixture.lock().unwrap().extra_open_pulls.clear();

        // 2. Adopt stacked PR WITHOUT `number` succeeds and reports actual `baseBranch`.
        let adopted_no_num = super::super::raise_as_member(
            &state,
            &writer_grant,
            thread,
            "9".into(),
            "feat/part-2".into(),
            None,
            head1.clone(),
            None,
            None,
            Some("Stacked on feat/part-1.".into()),
            Vec::new(),
            Uuid::new_v4(),
        )
        .await?;
        assert_eq!(adopted_no_num["changeId"], "github:9:21");
        assert_eq!(adopted_no_num["baseBranch"], "feat/part-1");
        assert_eq!(adopted_no_num["branch"], "feat/part-2");

        // 3. Re-raise WITH `number` also succeeds.
        let adopted_with_num = super::super::raise_as_member(
            &state,
            &writer_grant,
            thread,
            "9".into(),
            "feat/part-2".into(),
            None,
            head1.clone(),
            None,
            Some("21".into()),
            None,
            Vec::new(),
            Uuid::new_v4(),
        )
        .await?;
        assert_eq!(adopted_with_num["changeId"], "github:9:21");
        assert_eq!(adopted_with_num["baseBranch"], "feat/part-1");

        // 4. Reading on thread, detail, and project list surfaces actual `baseBranch` ("feat/part-1", not "main").
        let detail = super::super::change_as_member(&state, &merger_grant, "github:9:21").await?;
        assert_eq!(detail["id"], "github:9:21");
        assert_eq!(detail["baseBranch"], "feat/part-1");
        assert_eq!(detail["branch"], "feat/part-2");
        assert_eq!(detail["baseSha"], base1);
        assert_eq!(detail["canApprove"], true);

        let (tc, _) =
            super::super::thread_changes(&state, merger, org, project, thread, &[]).await?;
        let tc = tc?;
        assert_eq!(tc.len(), 1);
        assert_eq!(tc[0].summary["id"], "github:9:21");
        assert_eq!(tc[0].summary["baseBranch"], "feat/part-1");

        let (listed, errors) = super::list(&state, org, project, None).await?;
        assert!(errors.is_empty(), "{errors:?}");
        let listed_stacked = listed.iter().find(|c| c.id == "github:9:21");
        assert_eq!(
            listed_stacked.map(|c| c.base_branch.as_str()),
            Some("feat/part-1"),
            "open adopted stacked PR should appear in project list with its actual baseBranch"
        );

        // 5. Retargeting base after review refuses merge (base.sha pinned).
        {
            let mut st = fixture.lock().unwrap();
            st.base_ref = "main".into();
            st.base_sha = retargeted_base.clone();
        }
        let retarget_err = super::super::approve_as_member(
            &state,
            &merger_grant,
            "github:9:21",
            head1.clone(),
            Some(base1.clone()),
            None,
            Uuid::new_v4(),
        )
        .await;
        assert!(
            matches!(retarget_err, Err(AppError::Conflict(_))),
            "retargeted base must refuse merge: {retarget_err:?}"
        );
        assert_eq!(fixture.lock().unwrap().merges, 0);

        // Restore original base, then push new head after review -> refuses merge (head.sha pinned).
        {
            let mut st = fixture.lock().unwrap();
            st.base_ref = "feat/part-1".into();
            st.base_sha = base1.clone();
            st.head = head2.clone();
        }
        let pushed_err = super::super::approve_as_member(
            &state,
            &merger_grant,
            "github:9:21",
            head1.clone(),
            Some(base1.clone()),
            None,
            Uuid::new_v4(),
        )
        .await;
        assert!(
            matches!(pushed_err, Err(AppError::Conflict(_))),
            "pushed head after review must refuse merge: {pushed_err:?}"
        );
        assert_eq!(fixture.lock().unwrap().merges, 0);

        // 6. Approving with matching head.sha and base.sha merges cleanly into `feat/part-1`.
        let merged = super::super::approve_as_member(
            &state,
            &merger_grant,
            "github:9:21",
            head2.clone(),
            Some(base1.clone()),
            None,
            Uuid::new_v4(),
        )
        .await?;
        assert_eq!(merged["state"], "merged");
        assert_eq!(fixture.lock().unwrap().merges, 1);
        let merged_detail =
            super::super::change_as_member(&state, &merger_grant, "github:9:21").await?;
        assert_eq!(merged_detail["state"], "merged");
        assert_eq!(merged_detail["baseBranch"], "feat/part-1");

        let recorded_branch_ref: String = sqlx::query_scalar(
            "SELECT branch_ref FROM source_merged_revisions WHERE project_id=$1 AND approval_reference='github:21'",
        )
        .bind(project)
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            recorded_branch_ref, "refs/heads/feat/part-1",
            "merged revision must record the stacked base branch, not main"
        );

        server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_submit_thread_head_github_defer_open_and_adopt() -> anyhow::Result<()> {
    use axum::{
        Json,
        extract::Path as AxumPath,
        routing::{get, post},
    };
    use system_github_authority::wire;

    studio_db::test_util::isolated("submit_gh_delivery", |pool| async move {
        let (state, admin, org, project) = github_project(&pool, OWNER_REPO).await?;
        sqlx::query(
            "INSERT INTO member_github_accounts(user_id,github_user_id,login,reach)
             VALUES($1,42,'binder','{\"1\":[9]}')",
        )
        .bind(admin)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id)
             VALUES($1,$2,$1,$2,'project',$3)",
        )
        .bind(project)
        .bind(org)
        .bind(admin)
        .execute(&pool)
        .await?;

        let thread = setup_adopt_thread(&state, &pool, org, project, admin, "Banner Fix", false).await?;
        let conversation = Uuid::new_v4();
        let grant = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at)
             VALUES($1,$2,$3,$4,'other','GH submit',$5,now()+interval '1 hour')",
        )
        .bind(grant)
        .bind(admin)
        .bind(org)
        .bind(project)
        .bind(grant.to_string())
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id)
             VALUES($1,$2,$3,$4,'conversation',$5)",
        )
        .bind(conversation)
        .bind(org)
        .bind(project)
        .bind(thread)
        .bind(admin)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id)
             VALUES($1,$2,$3,$4,$5,$6,'minion-session','system-agent')",
        )
        .bind(conversation)
        .bind(org)
        .bind(thread)
        .bind(project)
        .bind(admin)
        .bind(thread.to_string())
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state)
             VALUES($1,$2,$3,$4,$5,$6,'start','fixture','running')",
        )
        .bind(thread)
        .bind(org)
        .bind(project)
        .bind(conversation)
        .bind(admin)
        .bind(grant)
        .execute(&pool)
        .await?;
        sqlx::query(
            "INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name)
             VALUES($1,'openshell','active',1,$2,'tm-gh-submit')",
        )
        .bind(thread)
        .bind(thread.to_string())
        .execute(&pool)
        .await?;

        // Two ready media items on the project to attach as evidence.
        let media_before = Uuid::new_v4();
        let media_after = Uuid::new_v4();
        for (id, sha, caption) in [
            (media_before, "a".repeat(64), "Banner before"),
            (media_after, "b".repeat(64), "Banner after"),
        ] {
            let obj = json!({"store": "s3", "key": format!("k/{id}"), "version": "v1", "sha256": sha});
            sqlx::query(
                "INSERT INTO media(id,org_id,project_id,uploader_id,kind,media_type,size,sha256,caption,object,state,ready_at)
                 VALUES($1,$2,$3,$4,'image','image/png',10,$5,$6,$7,'ready',now())",
            )
            .bind(id)
            .bind(org)
            .bind(project)
            .bind(admin)
            .bind(sha)
            .bind(caption)
            .bind(obj)
            .execute(&pool)
            .await?;
        }

        let head = "e".repeat(40);
        let delivery_branch = format!("system/{}-fix-banner", &thread.to_string()[..8]);

        #[derive(Default)]
        struct MockState {
            open_calls: usize,
            pulls: Vec<Value>,
        }
        let mock = Arc::new(Mutex::new(MockState::default()));

        let gh_files = json!([{
            "filename": "apps/studio/web/src/Banner.tsx",
            "status": "modified",
            "additions": 4,
            "deletions": 1,
            "patch": "@@ -1 +1 @@\n-old\n+new"
        }]);

        let gh_router = Router::new()
            .route(
                "/repos/owner/repo/pulls",
                get({
                    let mock = mock.clone();
                    move || async move { Json(mock.lock().unwrap().pulls.clone()) }
                }),
            )
            .route(
                "/repos/owner/repo/pulls/{number}",
                get({
                    let mock = mock.clone();
                    move |AxumPath(number): AxumPath<u64>| async move {
                        let st = mock.lock().unwrap();
                        st.pulls
                            .iter()
                            .find(|pr| pr["number"].as_u64() == Some(number))
                            .cloned()
                            .map(|pr| Json(pr).into_response())
                            .unwrap_or_else(|| StatusCode::NOT_FOUND.into_response())
                    }
                }),
            )
            .route(
                "/repos/owner/repo/pulls/{number}/files",
                get({
                    let gh_files = gh_files.clone();
                    move || async move { Json(gh_files.clone()) }
                }),
            )
            .route(
                "/repos/owner/repo/compare/{spec}",
                get({
                    let head = head.clone();
                    let gh_files = gh_files.clone();
                    move || async move {
                        Json(json!({
                            "ahead_by": 1,
                            "total_commits": 1,
                            "commits": [{"sha": head}],
                            "files": gh_files,
                        }))
                    }
                }),
            );
        let gh_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let gh_api = format!("http://{}", gh_listener.local_addr()?);
        let gh_server = tokio::spawn(async move { axum::serve(gh_listener, gh_router).await.unwrap() });

        let identity = system_identity::test_util::IdentityFixture::start().await;
        let sa_router = Router::new()
            .route(
                wire::route::INSTALLATION,
                get(|| async {
                    Json(json!({
                        "id": 1,
                        "app_id": 1,
                        "account": {"login": "owner", "type": "Organization"},
                        "permissions": {"contents": "write", "pull_requests": "write"}
                    }))
                }),
            )
            .route(
                wire::route::TOKENS,
                post(|Json(req): Json<wire::TokensRequest>| async move {
                    let outcomes = vec![system_github_authority::Outcome::Write; req.binders.len()];
                    Json(json!({
                        "outcomes": outcomes,
                        "token": {
                            "token": "ghs_test_review",
                            "expires_at": "2099-01-01T00:00:00Z",
                            "repositories": [{
                                "id": 9,
                                "full_name": "owner/repo",
                                "default_branch": "main",
                                "private": false
                            }]
                        }
                    }))
                }),
            )
            .route(
                wire::route::CHECKS,
                post(|Json(req): Json<wire::ChecksRequest>| async move {
                    let outcomes = vec![system_github_authority::Outcome::Write; req.binders.len()];
                    let levels = vec![Some("write"); req.binders.len()];
                    Json(json!({
                        "outcomes": outcomes,
                        "token": null,
                        "levels": levels
                    }))
                }),
            )
            .route(
                wire::route::PULLS,
                post({
                    let mock = mock.clone();
                    let head = head.clone();
                    move |Json(req): Json<wire::OpenPullRequest>| async move {
                        let mut st = mock.lock().unwrap();
                        st.open_calls += 1;
                        let number = 50 + st.open_calls as u64;
                        let url = format!("https://github.com/{}/pull/{number}", req.full_name);
                        st.pulls.push(json!({
                            "number": number,
                            "title": req.title,
                            "body": req.body.clone().unwrap_or_default(),
                            "html_url": url,
                            "state": "open",
                            "draft": false,
                            "merged": false,
                            "merged_at": null,
                            "head": {"sha": head, "ref": req.head, "repo": {"id": req.repository_id}},
                            "base": {"sha": "c".repeat(40), "ref": req.base, "repo": {"id": req.repository_id}},
                            "user": {"login": "binder"}
                        }));
                        Json(wire::OpenedPullRequest {
                            number,
                            url,
                            author_id: 42,
                        })
                    }
                }),
            );
        let sa_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let sa_endpoint = format!("http://{}", sa_listener.local_addr()?);
        let sa_server = tokio::spawn(async move { axum::serve(sa_listener, sa_router).await.unwrap() });

        let sa_client = crate::github::access::Client::new(
            crate::sandbox_access::SandboxAccess::new(
                sa_endpoint,
                "tenant-test".into(),
                None,
                identity.path.clone(),
            ),
        );
        let app = Arc::new(GitHubApp::with_authority(
            &gh_api,
            crate::github::authority::Authority::Access(sa_client),
        ));
        let _app_guard = crate::github::app::install_test_app(app);

        super::super::cache::set_reach(admin, 9, crate::github::repositories::Reach::Write);

        let context = crate::intelligence::ExecutionContext {
            organization_id: org,
            actor_id: admin,
            initiating_actor_id: admin,
            conversation_id: Some(conversation),
            audience: vec![admin],
            project_id: Some(project),
            resource_id: Some(thread),
            policy_revision: 0,
            external_grant_id: Some(grant),
            capabilities: Vec::new(),
        };

        // 1. Non-delivery branch name is rejected.
        let bad_branch = super::super::submit_thread_head(
            &state,
            &context,
            1,
            thread,
            &json!({
                "headSha": head,
                "repositoryId": "9",
                "branch": "feature/not-this-thread",
                "title": "Fix banner",
                "description": "Updated banner.",
                "deferIfShortOfEvidence": true
            }),
        )
        .await;
        assert!(matches!(bad_branch, Err(AppError::Invalid(_))), "{bad_branch:?}");
        assert_eq!(mock.lock().unwrap().open_calls, 0);

        // 2. deferIfShortOfEvidence=true + .tsx + 0 media -> deferred, 0 open_pull_request calls.
        let deferred = super::super::submit_thread_head(
            &state,
            &context,
            1,
            thread,
            &json!({
                "headSha": head,
                "repositoryId": "9",
                "branch": delivery_branch,
                "title": "Fix banner",
                "description": "Updated banner copy.",
                "mediaIds": [],
                "deferIfShortOfEvidence": true
            }),
        )
        .await?;
        assert_eq!(deferred["state"], "deferred", "{deferred}");
        assert_eq!(deferred["evidenceCheck"]["state"], "missing", "{deferred}");
        assert_eq!(deferred["evidenceCheck"]["required"], 2, "{deferred}");
        assert_eq!(deferred["evidenceCheck"]["attached"], 0, "{deferred}");
        assert_eq!(mock.lock().unwrap().open_calls, 0);

        // 3. With 2 media attached -> opens PR, inserts thread_external_changes, attaches mediaIds.
        let opened = super::super::submit_thread_head(
            &state,
            &context,
            1,
            thread,
            &json!({
                "headSha": head,
                "repositoryId": "9",
                "branch": delivery_branch,
                "title": "Fix banner",
                "description": "Updated banner copy.",
                "mediaIds": [media_before, media_after],
                "deferIfShortOfEvidence": true
            }),
        )
        .await?;
        assert_eq!(opened["action"], "opened", "{opened}");
        assert_eq!(opened["prUrl"], "https://github.com/owner/repo/pull/51", "{opened}");
        assert_eq!(opened["pullRequest"], "https://github.com/owner/repo/pull/51", "{opened}");
        assert_eq!(opened["evidenceCheck"]["state"], "attached", "{opened}");
        assert_eq!(mock.lock().unwrap().open_calls, 1);

        let linked_rows: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM thread_external_changes WHERE project_id=$1 AND thread_id=$2 AND external_change_id='51'",
        )
        .bind(project)
        .bind(thread)
        .fetch_one(&pool)
        .await?;
        assert_eq!(linked_rows, 1);

        let attached_media: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM media_attachments WHERE target_kind='change' AND target_id='github:9:51'",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(attached_media, 2);

        // 4. Re-run with existing open PR adopts without creating a duplicate PR.
        let adopted = super::super::submit_thread_head(
            &state,
            &context,
            1,
            thread,
            &json!({
                "headSha": head,
                "repositoryId": "9",
                "branch": delivery_branch,
                "title": "Fix banner",
                "description": "Updated banner copy.",
                "mediaIds": [media_before, media_after],
                "deferIfShortOfEvidence": false
            }),
        )
        .await?;
        assert_eq!(adopted["action"], "adopted", "{adopted}");
        assert_eq!(adopted["prUrl"], "https://github.com/owner/repo/pull/51", "{adopted}");
        assert_eq!(mock.lock().unwrap().open_calls, 1, "no duplicate PR opened");

        // 5. Once a delivery reported its result, a later one adds its words to the change's.
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) SELECT gen_random_uuid(),org_id,project_id,id,'document',creator_id,'{\"deliveryOperationId\":\"first\"}' FROM resources WHERE id=$1")
            .bind(thread)
            .execute(&pool)
            .await?;
        super::super::submit_thread_head(
            &state,
            &context,
            1,
            thread,
            &json!({
                "headSha": head,
                "repositoryId": "9",
                "branch": delivery_branch,
                "title": "Shorten banner",
                "description": "The banner is shorter.",
                "mediaIds": [],
                "deferIfShortOfEvidence": false
            }),
        )
        .await?;
        let told: String = sqlx::query_scalar(
            "SELECT description FROM thread_external_changes WHERE thread_id=$1",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await?;
        assert_eq!(told, "Updated banner copy.\n\nUpdate: The banner is shorter.");

        // 6. Of two corrections at once, neither loses its words.
        let mut first = pool.begin().await?;
        sqlx::query("UPDATE thread_external_changes SET description='Updated banner copy.\n\nUpdate: The first.' WHERE thread_id=$1")
            .bind(thread)
            .execute(&mut *first)
            .await?;
        let args = json!({
            "headSha": head,
            "repositoryId": "9",
            "branch": delivery_branch,
            "description": "The second.",
            "mediaIds": [],
            "deferIfShortOfEvidence": false
        });
        tokio::try_join!(
            async {
                super::super::submit_thread_head(&state, &context, 1, thread, &args).await?;
                Ok(())
            },
            async {
                while !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock')")
                    .fetch_one(&pool)
                    .await?
                {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
                first.commit().await?;
                Ok::<_, anyhow::Error>(())
            }
        )?;
        let told: String = sqlx::query_scalar(
            "SELECT description FROM thread_external_changes WHERE thread_id=$1",
        )
        .bind(thread)
        .fetch_one(&pool)
        .await?;
        assert_eq!(told, "Updated banner copy.\n\nUpdate: The first.\n\nUpdate: The second.");

        gh_server.abort();
        sa_server.abort();
        Ok(())
    })
    .await
}

#[path = "github_rename_tests.rs"]
mod rename_tests;

#[path = "github_merged_link_tests.rs"]
mod merged_link;
