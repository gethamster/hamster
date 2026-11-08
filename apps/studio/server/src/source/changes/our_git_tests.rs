use super::*;
use crate::{auth::CurrentUser, source::changes};
use axum::{
    Json,
    extract::{Path, Query, State},
};
use std::{
    path::Path as FsPath,
    process::{Command, Stdio},
};

fn git(root: &FsPath, args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Source fixture")
        .env("GIT_AUTHOR_EMAIL", "source@localhost")
        .env("GIT_COMMITTER_NAME", "Source fixture")
        .env("GIT_COMMITTER_EMAIL", "source@localhost")
        .output()?;
    anyhow::ensure!(output.status.success(), "fixture Git operation failed");
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

fn commit(root: &FsPath, contents: &str) -> anyhow::Result<String> {
    std::fs::write(root.join("file with spaces.txt"), contents)?;
    git(root, &["add", "."])?;
    git(root, &["commit", "--quiet", "-m", contents])?;
    git(root, &["rev-parse", "HEAD"])
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_discovery_is_read_only_and_review_freezes_exact_source() -> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_our_git", exercise).await
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    unsafe {
        std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "source-review-fixture");
    }
    let root = tempfile::tempdir()?;
    let repo = root.path().join("repo");
    std::fs::create_dir(&repo)?;
    git(&repo, &["init", "--quiet", "--initial-branch=main"])?;
    let base = commit(&repo, "original")?;
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let repository = Uuid::new_v4();
    let branch = format!("threads/{thread}");
    git(&repo, &["checkout", "-q", "-b", &branch])?;
    let head = commit(&repo, "first change")?;
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let executable = git(&repo, &["--exec-path"])?;
    let network_log = tempfile::tempfile()?;
    let mut daemon = tokio::process::Command::new(FsPath::new(&executable).join("git-daemon"))
        .args([
            "--export-all",
            "--reuseaddr",
            "--verbose",
            "--listen=127.0.0.1",
        ])
        .arg(format!("--port={port}"))
        .arg(format!("--base-path={}", root.path().display()))
        .stdout(Stdio::null())
        .stderr(Stdio::from(network_log.try_clone()?))
        .kill_on_drop(true)
        .spawn()?;
    let address = format!("127.0.0.1:{port}");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while tokio::net::TcpStream::connect(&address).await.is_err() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Source changes','source-changes')",
    )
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
    sqlx::query("INSERT INTO resources(id,org_id,project_id,kind,creator_id,data) VALUES($1,$2,$3,'thread',$4,$5)").bind(thread).bind(org).bind(project).bind(actor).bind(json!({"title":"Fix login"})).execute(&pool).await?;
    let key = repository.simple().to_string();
    let remote = format!("git://{address}/repo");
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')")
        .bind(repository).bind(format!("source-{repository}")).bind(org).bind(actor)
        .bind(system_provider_library::connection_name(&key)).bind(system_provider_library::profile_name(&key)).bind(json!({"remote":remote})).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/repo','main',true)").bind(repository).bind(project).execute(&pool).await?;
    sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)").bind(thread).bind(project)
        .bind(json!([{"provider":"our_git","repositoryId":repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":remote}])).execute(&pool).await?;
    // Listing twenty changed threads must transfer their shared Git objects only once.
    let mut other_branches = Vec::new();
    for index in 0..19 {
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,kind,creator_id,data) VALUES($1,$2,$3,'thread',$4,$5)")
            .bind(other).bind(org).bind(project).bind(actor).bind(json!({"title":format!("Other {index}")})).execute(&pool).await?;
        sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)")
            .bind(other).bind(project).bind(json!([{"provider":"our_git","repositoryId":repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":remote}])).execute(&pool).await?;
        let other_branch = format!("threads/{other}");
        git(&repo, &["checkout", "-q", "-b", &other_branch, "main"])?;
        commit(&repo, &format!("other change {index}"))?;
        git(&repo, &["checkout", "-q", &branch])?;
        other_branches.push(other_branch);
    }
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let started = std::time::Instant::now();
    let discovered = changes::list(
        State(state.clone()),
        user,
        Path((org, project)),
        Query(Default::default()),
    )
    .await?
    .0;
    use std::io::{Read, Seek};
    let mut log = network_log.try_clone()?;
    log.rewind()?;
    let mut requests = String::new();
    log.read_to_string(&mut requests)?;
    assert_eq!(
        requests.matches("Request upload-pack").count(),
        2,
        "{requests}"
    );
    eprintln!(
        "20-thread discovery: {:?}, 2 Git connections",
        started.elapsed()
    );
    let discovered = discovered["changes"].as_array().unwrap();
    assert_eq!(discovered.len(), 20);
    let original = discovered
        .iter()
        .find(|change| change["id"] == format!("thread:{thread}"))
        .unwrap();
    assert_eq!(original["title"], "Fix login");
    assert_eq!(original["state"], "available");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM source_submissions")
            .fetch_one(&pool)
            .await?,
        0
    );
    for other_branch in other_branches {
        git(&repo, &["branch", "-D", &other_branch])?;
    }
    let missing = changes::list(
        State(state.clone()),
        user,
        Path((org, project)),
        Query(Default::default()),
    )
    .await?
    .0;
    assert_eq!(missing["changes"].as_array().unwrap().len(), 1);
    assert!(missing["errors"].as_array().unwrap().is_empty());
    let operation = Uuid::new_v4();
    let id = format!("thread:{thread}");
    let review = || changes::ReviewInput {
        operation_id: operation,
        head_sha: head.clone(),
    };
    let frozen = changes::review(
        State(state.clone()),
        user,
        Path((org, project, id.clone())),
        Json(review()),
    )
    .await?
    .0;
    assert_eq!(frozen.id, format!("submission:{operation}"));
    assert_eq!(frozen.base_sha, Some(base.clone()));
    assert!(frozen.diff.as_ref().unwrap().contains("first change"));
    assert_eq!(
        frozen.files.as_ref().unwrap()[0]["path"],
        "file with spaces.txt"
    );
    let _ = changes::review(
        State(state.clone()),
        user,
        Path((org, project, id)),
        Json(review()),
    )
    .await?;
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM source_submissions")
            .fetch_one(&pool)
            .await?,
        1
    );
    let next = commit(&repo, "second change")?;
    let stale = changes::detail(
        State(state.clone()),
        user,
        Path((org, project, frozen.id.clone())),
    )
    .await?
    .0;
    assert_eq!(stale.head_sha, head);
    assert!(!stale.can_approve);
    assert!(!stale.diff.unwrap().contains("second change"));
    assert!(matches!(
        changes::approve(
            State(state.clone()),
            user,
            Path((org, project, frozen.id)),
            Json(changes::ApprovalInput {
                operation_id: Uuid::new_v4(),
                head_sha: head,
                base_sha: None,
                merge_method: None
            })
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    git(&repo, &["checkout", "-q", "main"])?;
    git(&repo, &["merge", "--ff-only", &branch])?;
    assert_eq!(git(&repo, &["rev-parse", "main"])?, next);
    let merged = super::thread(&state, org, project, thread, false).await?;
    assert_eq!(merged.state, "merged");
    assert!(!merged.can_review);
    let accepted = Uuid::new_v4();
    let tree = git(&repo, &["rev-parse", &format!("{base}^{{tree}}")])?;
    sqlx::query("INSERT INTO source_merged_revisions(id,project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at) VALUES($1,$2,'our_git',$3,'refs/heads/main',$4,$5,'our_git:import:fixture',now())")
        .bind(accepted).bind(project).bind(repository.to_string()).bind(&base).bind(tree).execute(&pool).await?;
    let count_requests = || -> anyhow::Result<usize> {
        let mut log = network_log.try_clone()?;
        log.rewind()?;
        let mut requests = String::new();
        log.read_to_string(&mut requests)?;
        Ok(requests.matches("Request upload-pack").count())
    };
    let requests_before = count_requests()?;
    let started = std::time::Instant::now();
    let history = changes::list(
        State(state.clone()),
        user,
        Path((org, project)),
        Query(changes::ChangeListQuery { recorded: true }),
    )
    .await?
    .0;
    assert_eq!(count_requests()?, requests_before);
    eprintln!(
        "Recorded changes: {:?}, 0 Git connections",
        started.elapsed()
    );
    assert!(
        history["changes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|change| change["id"] == format!("revision:{accepted}")
                && change["canReview"] == false)
    );
    let imported = changes::detail(
        State(state.clone()),
        user,
        Path((org, project, format!("revision:{accepted}"))),
    )
    .await?
    .0;
    assert_eq!(imported.head_sha, base);
    assert_eq!(imported.title, "original");
    assert!(!imported.can_approve);
    assert!(matches!(
        changes::detail(
            State(state),
            user,
            Path((org, Uuid::new_v4(), format!("thread:{thread}")))
        )
        .await,
        Err(AppError::NotFound)
    ));
    daemon.kill().await?;
    Ok(())
}
