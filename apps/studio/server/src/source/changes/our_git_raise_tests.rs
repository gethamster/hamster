//! A member raises a branch they pushed to Our Git as a change on a thread that has no
//! delivery sandbox, and Studio reviews, holds, rejects and merges it without ever writing
//! to or deleting that branch.
use super::integration_tests::{commit, git, http_fixture};
use super::*;
use crate::source::{
    changes::rejection::{RejectInput, reject_as},
    raise::{Raise, raise_as},
    submissions::{Approval, approve_as},
};

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_raised_branch_is_reviewed_held_and_merged_but_never_written()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_raised_branch", exercise).await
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
    commit(&repo, "original")?;
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (project, thread, repository) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (remote, server, _) = http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    seed(&pool, org, actor, project, thread, repository, &remote).await?;
    // The member's branch, pushed to Our Git. The fixture serves `repo` itself, which stays
    // on a scratch branch so Studio's merge into main is accepted.
    let branch = "max/raise-me";
    git(&repo, &["checkout", "-q", "-b", branch])?;
    let first = commit(&repo, "first change")?;
    git(&repo, &["checkout", "-q", "-b", "scratch", "main"])?;
    let raise = |key: &str, branch: &str, head: &str| Raise {
        operation_id: Uuid::new_v5(&Uuid::NAMESPACE_OID, key.as_bytes()),
        thread_id: thread,
        repository_id: repository,
        branch: branch.into(),
        head_sha: head.into(),
    };
    let refused = |result: crate::error::AppResult<Uuid>| match result {
        Err(AppError::ConflictWithRecovery { recovery, .. }) => recovery,
        other => panic!("expected a refusal with a recovery, got {other:?}"),
    };

    // Each refusal names its one next step.
    let sandbox = format!("threads/{thread}");
    let recovery =
        refused(raise_as(&state, actor, org, project, raise("r0", &sandbox, &first)).await);
    assert!(recovery.contains("branch of your own"), "{recovery}");
    let recovery = refused(
        raise_as(
            &state,
            actor,
            org,
            project,
            raise("r0", "max/never-pushed", &first),
        )
        .await,
    );
    assert_eq!(
        recovery,
        "Push max/never-pushed to Our Git, then raise it again."
    );
    let recovery = refused(
        raise_as(
            &state,
            actor,
            org,
            project,
            raise("r0", branch, &"0".repeat(40)),
        )
        .await,
    );
    assert!(
        recovery.starts_with("Read the head of max/raise-me again"),
        "{recovery}"
    );
    git(&repo, &["branch", "max/empty", "main"])?;
    let main = git(&repo, &["rev-parse", "main"])?;
    let recovery =
        refused(raise_as(&state, actor, org, project, raise("r0", "max/empty", &main)).await);
    assert!(
        recovery.starts_with("Commit your change on max/empty"),
        "{recovery}"
    );

    // Raised on a thread with no source binding: pending, frozen at the head, and the same
    // key again is the same change.
    let id = raise_as(&state, actor, org, project, raise("r1", branch, &first)).await?;
    assert_eq!(
        id,
        raise_as(&state, actor, org, project, raise("r1", branch, &first)).await?
    );
    let change = submission(&state, org, project, id, true).await?;
    assert_eq!(
        (change.state.as_str(), change.branch.as_str()),
        ("pending", branch)
    );
    assert_eq!(change.thread_id, Some(thread));
    assert!(
        change
            .diff
            .as_deref()
            .is_some_and(|diff| diff.contains("first change"))
    );
    let listed = recorded(&state, org, project).await?;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, format!("submission:{id}"));
    assert_eq!(listed[0].branch, branch);

    // An approval of the first head is dropped when the branch is raised again at a newer
    // head: the same change is frozen again and waits for approval.
    approve_as(
        &state,
        actor,
        org,
        project,
        id,
        Approval {
            head_sha: first.clone(),
        },
    )
    .await?;
    git(&repo, &["checkout", "-q", branch])?;
    let second = commit(&repo, "second change")?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    assert_eq!(
        id,
        raise_as(&state, actor, org, project, raise("r2", branch, &second)).await?
    );
    let (status, head, approved): (String, String, Option<Uuid>) =
        sqlx::query_as("SELECT state,head_sha,approved_by FROM source_submissions WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        (status.as_str(), head.as_str(), approved),
        ("pending", second.as_str(), None)
    );

    // The base moves before the approved change merges: it is held with the member's next
    // step, and neither the merge worker nor the thread pass writes to the branch.
    approve_as(
        &state,
        actor,
        org,
        project,
        id,
        Approval {
            head_sha: second.clone(),
        },
    )
    .await?;
    git(&repo, &["checkout", "-q", "main"])?;
    std::fs::write(repo.join("base.txt"), "base moved")?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "--quiet", "-m", "base moved"])?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    crate::source::merge::reconcile(&state).await?;
    reconcile::pass(&state).await?;
    let held = submission(&state, org, project, id, true).await?;
    assert_eq!(held.state, "held");
    assert_eq!(
        held.blockers,
        ["Merge the base branch into max/raise-me, push, and raise it again."]
    );
    assert_eq!(
        git(&repo, &["rev-parse", branch])?,
        second,
        "Studio never writes to the branch"
    );

    // Rejecting it keeps the branch.
    let rejected = reject_as(
        &state,
        actor,
        org,
        project,
        &format!("submission:{id}"),
        RejectInput {
            operation_id: Uuid::new_v4(),
            head_sha: second.clone(),
        },
    )
    .await?;
    assert_eq!(rejected.state, "rejected");
    assert_eq!(
        git(&repo, &["rev-parse", branch])?,
        second,
        "rejection keeps the branch"
    );

    // The member merges the base and raises it again: a new change, which merges into main.
    git(&repo, &["checkout", "-q", branch])?;
    git(&repo, &["merge", "--quiet", "--no-edit", "main"])?;
    let third = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    let again = raise_as(&state, actor, org, project, raise("r3", branch, &third)).await?;
    assert_ne!(again, id);
    approve_as(
        &state,
        actor,
        org,
        project,
        again,
        Approval {
            head_sha: third.clone(),
        },
    )
    .await?;
    crate::source::merge::reconcile(&state).await?;
    crate::source::merge::reconcile(&state).await?;
    let merged: String = sqlx::query_scalar("SELECT state FROM source_submissions WHERE id=$1")
        .bind(again)
        .fetch_one(&pool)
        .await?;
    assert_eq!(merged, "merged");
    git(&repo, &["merge-base", "--is-ancestor", &third, "main"])?;
    assert_eq!(
        git(&repo, &["rev-parse", branch])?,
        third,
        "merging keeps the branch"
    );
    server.abort();
    Ok(())
}

/// A project with one selected Our Git repository the actor may read, write and merge, and
/// a thread on it with no delivery sandbox and no source binding.
async fn seed(
    pool: &sqlx::PgPool,
    org: Uuid,
    actor: Uuid,
    project: Uuid,
    thread: Uuid,
    repository: Uuid,
    remote: &str,
) -> anyhow::Result<()> {
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Raised','raised')")
        .bind(project)
        .bind(org)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(pool).await?;
    let role = Uuid::new_v4();
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Git fixture',ARRAY['read','git_read','git_write','git_merge'])")
        .bind(role).bind(org).execute(pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(actor).bind(role).execute(pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'thread',$4,$5)")
        .bind(thread).bind(org).bind(project).bind(actor).bind(json!({"title":"Raise a branch"})).execute(pool).await?;
    let key = repository.simple().to_string();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')")
        .bind(repository).bind(format!("source-{repository}")).bind(org).bind(actor)
        .bind(system_provider_library::connection_name(&key)).bind(system_provider_library::profile_name(&key)).bind(json!({"remote":remote})).execute(pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/repo','main',true)")
        .bind(repository).bind(project).execute(pool).await?;
    Ok(())
}
