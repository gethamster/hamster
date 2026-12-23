use super::*;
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
    std::fs::write(root.join("source.txt"), contents)?;
    git(root, &["add", "source.txt"])?;
    git(root, &["commit", "--quiet", "-m", contents])?;
    git(root, &["rev-parse", "HEAD"])
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_imported_source_approval_preserves_pins_and_reconciles_retries()
-> anyhow::Result<()> {
    tokio::time::timeout(
        std::time::Duration::from_secs(60),
        studio_db::test_util::isolated("source_imports", exercise),
    )
    .await?
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _environment = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_SANDBOX_ACCESS_TENANT",
        "STUDIO_OUR_GIT_MERGE_TOKEN",
    ]);
    // The database runner launches each ignored test in its own process.
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "source-import-test");
        std::env::set_var("STUDIO_OUR_GIT_MERGE_TOKEN", "isolated-source-fixture");
    }
    let directory = tempfile::tempdir()?;
    let repo = directory.path().join("repo");
    std::fs::create_dir(&repo)?;
    git(&repo, &["init", "--quiet", "--initial-branch=main"])?;
    let pinned = commit(&repo, "pinned dependency")?;
    let head = commit(&repo, "current source")?;
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let exec_path = git(&repo, &["--exec-path"])?;
    let mut daemon = tokio::process::Command::new(FsPath::new(&exec_path).join("git-daemon"))
        .args(["--export-all", "--reuseaddr", "--listen=127.0.0.1"])
        .arg(format!("--port={port}"))
        .arg(format!("--base-path={}", directory.path().display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let address = format!("127.0.0.1:{port}");
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while tokio::net::TcpStream::connect(&address).await.is_err() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await?;
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Source imports','source-imports')",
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
    let repository = Uuid::new_v4();
    let key = repository.simple().to_string();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'source-import-test','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')")
        .bind(repository).bind(format!("source-{repository}")).bind(org).bind(actor)
        .bind(system_provider_library::connection_name(&key))
        .bind(system_provider_library::profile_name(&key))
        .bind(json!({"remote":format!("git://{address}/repo")})).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/repo','main',true)")
        .bind(repository).bind(project).execute(&pool).await?;
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let reviewed = review(
        State(state.clone()),
        user,
        Path((org, project, pinned.clone())),
        Query(Default::default()),
    )
    .await?
    .0;
    assert_eq!(reviewed["baseSha"], head);
    assert_eq!(reviewed["commitSha"], pinned);
    assert!(
        reviewed["diff"]
            .as_str()
            .unwrap()
            .contains("pinned dependency")
    );
    let input = |operation_id, base: &str, source: &str, tree: &str| Approval {
        operation_id,
        repository_id: repository.to_string(),
        base_sha: base.into(),
        commit_sha: source.into(),
        tree_sha: tree.into(),
    };
    let tree = reviewed["treeSha"].as_str().unwrap();
    let operation = Uuid::new_v4();
    assert!(matches!(
        review(
            State(state.clone()),
            CurrentUser {
                user_id: Uuid::new_v4(),
                session_id: Uuid::new_v4()
            },
            Path((org, project, pinned.clone())),
            Query(Default::default())
        )
        .await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        approve(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(input(operation, &head, &pinned, &"a".repeat(40)))
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let moved = commit(&repo, "concurrent public contribution")?;
    assert!(matches!(
        approve(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(input(operation, &head, &pinned, tree))
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let refs = git(&repo, &["show-ref"])?;
    let rules = crate::source::changes::access_rules(&pool, org).await?;
    let (first, retry) = tokio::join!(
        approve(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(input(operation, &moved, &pinned, tree))
        ),
        approve(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(input(operation, &moved, &pinned, tree))
        )
    );
    let first = first?.0;
    assert_eq!(first, retry?.0);
    assert_eq!(
        crate::source::changes::access_rules(&pool, org).await?,
        rules
    );
    assert_eq!(refs, git(&repo, &["show-ref"])?);
    let next = commit(&repo, "contribution after approval")?;
    assert_eq!(
        first,
        approve(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(input(Uuid::new_v4(), &moved, &pinned, tree)),
        )
        .await?
        .0,
        "an already approved tuple needs no new write after the head advances"
    );
    assert_eq!(
        first,
        approve(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(input(operation, &moved, &pinned, tree))
        )
        .await?
        .0
    );
    assert!(matches!(
        approve(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(input(operation, &next, &next, tree))
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT commit_sha,tree_sha FROM source_merged_revisions WHERE project_id=$1",
    )
    .bind(project)
    .fetch_all(&pool)
    .await?;
    assert_eq!(rows, vec![(pinned.clone(), tree.into())]);
    sqlx::query("UPDATE provider_connections SET state='revoked' WHERE id=$1")
        .bind(repository)
        .execute(&pool)
        .await?;
    assert!(matches!(
        approve(
            State(state),
            user,
            Path((org, project)),
            Json(input(operation, &moved, &pinned, tree))
        )
        .await,
        Err(AppError::Unavailable(_))
    ));
    daemon.kill().await?;
    Ok(())
}
