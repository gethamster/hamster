//! An open change whose exact head is already on its base is recorded merged
//! (`our_git::landed`), by the Source pass and by the merge worker.
use super::super::merge_fixtures::{work_of, working_thread};
use super::integration_tests::{commit, git, http_fixture};
use super::*;
use serde_json::json;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_an_open_change_already_on_its_base_is_recorded_merged() -> anyhow::Result<()> {
    studio_db::test_util::isolated("our_git_landed", landed).await
}

/// A commit that adds its own file, so each thread's work merges without a conflict.
fn work(repo: &std::path::Path, file: &str) -> anyhow::Result<String> {
    std::fs::write(repo.join(file), file)?;
    git(repo, &["add", "."])?;
    git(repo, &["commit", "--quiet", "-m", file])?;
    git(repo, &["rev-parse", "HEAD"])
}

async fn state_of(pool: &sqlx::PgPool, id: Uuid) -> anyhow::Result<String> {
    Ok(
        sqlx::query_scalar("SELECT state FROM source_submissions WHERE id=$1")
            .bind(id)
            .fetch_one(pool)
            .await?,
    )
}

/// Foundry, 29 November 2026: a thread's work was accepted and held when main moved, then
/// landed through a second submission of the same head. The first stayed held in "Needs
/// attention", and rejecting it said "already merged". The Source pass now records it merged.
/// An approved change whose head main already holds is recorded merged, not held.
async fn landed(pool: sqlx::PgPool) -> anyhow::Result<()> {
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
    let base = commit(&repo, "original")?;
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (project, repository) = (Uuid::new_v4(), Uuid::new_v4());
    let (remote, server, _) = http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Landed','landed')")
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
    let held_thread = working_thread(&pool, actor, org, project, "completed").await?;
    let approved_thread = working_thread(&pool, actor, org, project, "running").await?;
    let mut heads = Vec::new();
    for thread in [held_thread, approved_thread] {
        sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)").bind(thread).bind(project)
            .bind(json!([{"provider":"our_git","repositoryId":repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":remote}])).execute(&pool).await?;
        let branch = format!("threads/{thread}");
        git(&repo, &["checkout", "-q", "-b", &branch, &base])?;
        let head = work(&repo, &format!("{thread}.md"))?;
        let tree = git(&repo, &["rev-parse", &format!("{head}^{{tree}}")])?;
        // The same head lands on main through another route.
        git(&repo, &["checkout", "-q", "main"])?;
        git(
            &repo,
            &["merge", "-q", "--no-ff", "-m", "landed elsewhere", &branch],
        )?;
        heads.push((head, tree));
    }
    let (held, approved, merged_twin) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    for (id, thread, (head, tree), recorded) in [
        (held, held_thread, &heads[0], "held"),
        (merged_twin, held_thread, &heads[0], "merged"),
        (approved, approved_thread, &heads[1], "approved"),
    ] {
        sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,state,approved_by,approved_at) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$8,now())")
            .bind(id).bind(project).bind(thread).bind(repository).bind(&base).bind(head).bind(tree).bind(actor).bind(recorded).execute(&pool).await?;
    }
    // The merge worker finds main already holds the approved head: merged, not held, and
    // the thread's work ends as a merge ends it.
    crate::source::merge::reconcile(&state).await?;
    assert_eq!(state_of(&pool, approved).await?, "merged");
    assert_eq!(
        work_of(&pool, actor, approved_thread).await?["state"],
        "stopped"
    );
    // The Source pass records the held one merged, and its read no longer asks anyone.
    reconcile::pass(&state).await?;
    assert_eq!(state_of(&pool, held).await?, "merged");
    let read = submission(&state, org, project, held, false).await?;
    assert_eq!(read.state, "merged");
    assert!(read.blockers.is_empty());
    assert!(!read.can_reject);
    // A change whose head main does not hold stays open.
    let open_thread = working_thread(&pool, actor, org, project, "completed").await?;
    sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)").bind(open_thread).bind(project)
        .bind(json!([{"provider":"our_git","repositoryId":repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":remote}])).execute(&pool).await?;
    git(
        &repo,
        &["checkout", "-q", "-b", &format!("threads/{open_thread}")],
    )?;
    let head = work(&repo, "not-on-main.md")?;
    let tree = git(&repo, &["rev-parse", &format!("{head}^{{tree}}")])?;
    git(&repo, &["checkout", "-q", "main"])?;
    let pending = Uuid::new_v4();
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,state) VALUES($1,$2,$3,$4,$5,$6,$7,$8,'pending')")
        .bind(pending).bind(project).bind(open_thread).bind(repository).bind(&base).bind(&heads[0].0).bind(&heads[0].1).bind(actor).execute(&pool).await?;
    let mut revision = pool.begin().await?;
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *revision)
        .await?;
    sqlx::query("UPDATE source_submissions SET head_sha=$2,tree_sha=$3 WHERE id=$1")
        .bind(pending)
        .bind(&head)
        .bind(&tree)
        .execute(&mut *revision)
        .await?;
    let pass = super::landed::pass(&state);
    let publish_revision = async {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))",
            )
            .bind(holder)
            .fetch_one(&pool)
            .await?
            {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            revision.commit().await
        })
        .await??;
        anyhow::Ok(())
    };
    let (settled, published) = tokio::join!(pass, publish_revision);
    published?;
    settled?;
    assert_eq!(state_of(&pool, pending).await?, "pending");
    reconcile::pass(&state).await?;
    assert_eq!(state_of(&pool, pending).await?, "pending");
    server.abort();
    Ok(())
}
