//! A rejected thread change stays rejected however old the rejection is, on a Git host that
//! refuses to delete branches, and an open change follows its thread to a new head.
use super::integration_tests::{git, http_fixture};
use crate::{auth::CurrentUser, source::changes};
use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde_json::{Value, json};
use std::path::Path as FsPath;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_an_old_rejection_stays_rejected_and_an_open_change_follows_its_thread()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_our_git_rejected", exercise).await
}

fn commit(root: &FsPath, path: &str, contents: &str) -> anyhow::Result<String> {
    std::fs::write(root.join(path), contents)?;
    git(root, &["add", "."])?;
    git(
        root,
        &["commit", "--quiet", "-m", &format!("{path}: {contents}")],
    )?;
    git(root, &["rev-parse", "HEAD"])
}

/// The listed changes of one thread.
fn of_thread(listed: &Value, thread: Uuid) -> Vec<Value> {
    listed["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["threadId"] == json!(thread))
        .cloned()
        .collect()
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _environment = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_OUR_GIT_MERGE_TOKEN",
    ]);
    unsafe {
        std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "source-review-fixture");
    }
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    std::fs::create_dir(&repo)?;
    git(&repo, &["init", "--quiet", "--initial-branch=main"])?;
    // Like Foundry's `retain-history` rule: the host refuses every branch delete.
    git(&repo, &["config", "receive.denyDeletes", "true"])?;
    commit(&repo, "README.md", "readme")?;
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (project, repository) = (Uuid::new_v4(), Uuid::new_v4());
    let (remote, _server, _) =
        http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Rejected','rejected')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&pool).await?;
    let git_role = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Git contributor fixture',ARRAY['git_read','git_write','git_merge'])")
        .bind(git_role).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(actor).bind(git_role).execute(&pool).await?;
    let key = repository.simple().to_string();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')")
        .bind(repository).bind(format!("source-{repository}")).bind(org).bind(actor)
        .bind(system_provider_library::connection_name(&key)).bind(system_provider_library::profile_name(&key)).bind(json!({"remote":remote})).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/repo','main',true)").bind(repository).bind(project).execute(&pool).await?;
    let thread_on = |title: &'static str| {
        let pool = pool.clone();
        let remote = remote.clone();
        async move {
            let thread = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,project_id,kind,creator_id,data) VALUES($1,$2,$3,'thread',$4,$5)")
                .bind(thread).bind(org).bind(project).bind(actor).bind(json!({"title":title})).execute(&pool).await?;
            sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)").bind(thread).bind(project)
                .bind(json!([{"provider":"our_git","repositoryId":repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":remote}])).execute(&pool).await?;
            Ok::<_, anyhow::Error>(thread)
        }
    };
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let list = || {
        changes::list(
            State(state.clone()),
            user,
            Path((org, project)),
            Query(Default::default()),
        )
    };

    // A thread changes a file; its change is rejected, and main moves on after it.
    let rejected = thread_on("Measure a sandbox wake").await?;
    let rejected_branch = format!("threads/{rejected}");
    git(&repo, &["checkout", "-q", "-b", &rejected_branch, "main"])?;
    let rejected_head = commit(&repo, "measured.md", "woke in 40 s")?;
    git(&repo, &["checkout", "-q", "main"])?;
    let refused = changes::reject(
        State(state.clone()),
        user,
        Path((org, project, format!("thread:{rejected}"))),
        Json(super::super::rejection::RejectInput {
            operation_id: Uuid::new_v4(),
            head_sha: rejected_head.clone(),
        }),
    )
    .await?
    .0;
    assert_eq!(refused.state, "rejected");
    assert_eq!(
        git(&repo, &["rev-parse", &rejected_branch])?,
        rejected_head,
        "the host refused to delete the rejected branch"
    );
    commit(&repo, "main.md", "main moved")?;

    // Fifty newer changes push the rejection out of the most recent submissions the list reads.
    // All of it is in the past, so what the test does next is newer again.
    sqlx::query(
        "UPDATE source_submissions SET updated_at=now()-interval '1 hour' WHERE thread_id=$1",
    )
    .bind(rejected)
    .execute(&pool)
    .await?;
    let busy = thread_on("A busy thread").await?;
    for n in 0..50 {
        sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,rejected_by,rejected_at,updated_at) VALUES($1,$2,$3,$4,$5,$6,$5,'rejected',$7,$7,now(),now()-make_interval(secs=>$8))")
            .bind(Uuid::new_v4()).bind(project).bind(busy).bind(repository)
            .bind(format!("{:040x}", n + 1)).bind(format!("{:040x}", n + 1000)).bind(actor).bind(f64::from(n + 1))
            .execute(&pool).await?;
    }

    // The rejected change is not listed again as held, and the pass leaves its branch alone.
    let listed = list().await?.0;
    assert_eq!(
        of_thread(&listed, rejected),
        Vec::<Value>::new(),
        "an old rejection is not listed as a held change"
    );
    super::reconcile::pass(&state).await?;
    assert_eq!(
        git(&repo, &["rev-parse", &rejected_branch])?,
        rejected_head,
        "a rejected change is not brought up to date"
    );
    assert!(of_thread(&list().await?.0, rejected).is_empty());

    // A thread's change is submitted; the thread then commits more work on top of it.
    let working = thread_on("Tidy the README").await?;
    let working_branch = format!("threads/{working}");
    git(&repo, &["checkout", "-q", "-b", &working_branch, "main"])?;
    let first = commit(&repo, "README.md", "tidied")?;
    git(&repo, &["checkout", "-q", "main"])?;
    let submitted = changes::review(
        State(state.clone()),
        user,
        Path((org, project, format!("thread:{working}"))),
        Json(changes::ReviewInput {
            operation_id: Uuid::new_v4(),
            head_sha: first.clone(),
            title: None,
            description: None,
        }),
    )
    .await?
    .0;
    assert_eq!(
        (submitted.state.as_str(), submitted.head_sha.as_str()),
        ("pending", first.as_str())
    );
    git(&repo, &["checkout", "-q", &working_branch])?;
    let second = commit(&repo, "README.md", "tidied twice")?;
    git(&repo, &["checkout", "-q", "main"])?;

    // The pass moves the same change to the thread's new head: nobody raises it again.
    super::reconcile::pass(&state).await?;
    let moved = of_thread(&list().await?.0, working);
    assert_eq!(moved.len(), 1, "{moved:#?}");
    assert_eq!(moved[0]["id"], json!(submitted.id));
    assert_eq!(moved[0]["state"], json!("pending"));
    assert_eq!(moved[0]["headSha"], json!(second));

    // A thread is rejected at a head that already contains main; the host keeps its branch.
    // Its thread shows the rejection, not the same head offered again.
    let current = thread_on("Note the wake").await?;
    let current_branch = format!("threads/{current}");
    git(&repo, &["checkout", "-q", "-b", &current_branch, "main"])?;
    let current_head = commit(&repo, "noted.md", "noted")?;
    git(&repo, &["checkout", "-q", "main"])?;
    let _ = changes::reject(
        State(state.clone()),
        user,
        Path((org, project, format!("thread:{current}"))),
        Json(super::super::rejection::RejectInput {
            operation_id: Uuid::new_v4(),
            head_sha: current_head.clone(),
        }),
    )
    .await?;
    let shown = thread_view(&state, actor, org, project, current).await?;
    assert_eq!(
        shown,
        vec![json!("rejected")],
        "the thread shows its rejection"
    );

    // A thread whose work main already holds, through other commits, offers nothing.
    let landed = thread_on("Already on main").await?;
    let landed_branch = format!("threads/{landed}");
    git(&repo, &["checkout", "-q", "-b", &landed_branch, "main"])?;
    commit(&repo, "shared.md", "the same work")?;
    git(&repo, &["checkout", "-q", "main"])?;
    commit(&repo, "shared.md", "the same work")?;
    commit(&repo, "later.md", "main moves on")?;
    super::reconcile::pass(&state).await?;
    let landed_head = git(&repo, &["rev-parse", &landed_branch])?;
    assert!(
        of_thread(&list().await?.0, landed).is_empty(),
        "a thread with no changes of its own is not listed"
    );
    let shown = thread_view(&state, actor, org, project, landed).await?;
    assert!(
        shown
            .iter()
            .all(|state| *state != json!("available") && *state != json!("pending")),
        "a thread with no changes of its own offers none: {shown:?}"
    );
    let submitted = changes::review(
        State(state.clone()),
        user,
        Path((org, project, format!("thread:{landed}"))),
        Json(changes::ReviewInput {
            operation_id: Uuid::new_v4(),
            head_sha: landed_head,
            title: None,
            description: None,
        }),
    )
    .await;
    assert!(
        matches!(submitted, Err(crate::error::AppError::Conflict(_))),
        "a thread with no changes of its own can't be submitted: {:?}",
        submitted.map(|change| change.0.state)
    );
    Ok(())
}

/// The states of the changes a thread's view shows.
async fn thread_view(
    state: &crate::AppState,
    actor: Uuid,
    org: Uuid,
    project: Uuid,
    thread: Uuid,
) -> anyhow::Result<Vec<Value>> {
    let (shown, _) = changes::thread_changes(state, actor, org, project, thread, &[]).await?;
    Ok(shown?
        .into_iter()
        .map(|change| change.summary["state"].clone())
        .collect())
}
