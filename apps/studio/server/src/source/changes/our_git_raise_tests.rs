//! A member raises a branch they pushed to Our Git as a change on a thread that has no
//! delivery sandbox, and Studio reviews, merges it past a base that moved, holds it on a
//! conflict, rejects and merges it without ever writing to or deleting that branch.
use super::integration_tests::{commit, git, http_fixture};
use super::*;
use crate::source::{
    changes::rejection::{RejectInput, reject_as},
    raise::{Raise, raise_as},
    submissions::{Approval, approve_as},
};

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_raised_branch_merges_past_a_moved_base_and_is_held_only_on_conflict()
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
        title: None,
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

    // The base moves with an unrelated commit before the approved change merges: the approved
    // head merges into the base as it is now, and nobody writes to the branch.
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
    let moved = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    reconcile::pass(&state).await?;
    crate::source::merge::reconcile(&state).await?;
    crate::source::merge::reconcile(&state).await?;
    let merged: String = sqlx::query_scalar("SELECT state FROM source_submissions WHERE id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await?;
    assert_eq!(merged, "merged");
    assert_eq!(
        git(&repo, &["rev-parse", "main^1", "main^2"])?,
        format!("{moved}\n{second}"),
        "the merge commit joins the moved base and the approved head"
    );
    assert_eq!(
        git(&repo, &["show", "main:base.txt"])?,
        "base moved",
        "the base's own commit is kept"
    );
    assert_eq!(
        git(&repo, &["rev-parse", branch])?,
        second,
        "Studio never writes to the branch"
    );

    // The member goes on, and the base changes the same file: the change is held, its blocker
    // names the conflicting file, approving it records the hold, and the branch is untouched.
    git(&repo, &["checkout", "-q", branch])?;
    let third = commit(&repo, "third change")?;
    git(&repo, &["checkout", "-q", "main"])?;
    commit(&repo, "main edit")?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    let conflicting = raise_as(&state, actor, org, project, raise("r3", branch, &third)).await?;
    assert_ne!(conflicting, id);
    let held = submission(&state, org, project, conflicting, true).await?;
    assert_eq!(held.state, "held");
    assert_eq!(
        held.blockers,
        [
            "max/raise-me conflicts with main in file with spaces.txt. Merge main into max/raise-me, resolve the conflicts, push, and raise it again."
        ]
    );
    let refusal = approve_as(
        &state,
        actor,
        org,
        project,
        conflicting,
        Approval {
            head_sha: third.clone(),
        },
    )
    .await;
    assert!(
        matches!(refusal, Err(AppError::ConflictWithRecovery { .. })),
        "{refusal:?}"
    );
    assert_eq!(
        git(&repo, &["rev-parse", branch])?,
        third,
        "Studio never writes to the branch"
    );

    // Rejecting it keeps the branch.
    let rejected = reject_as(
        &state,
        actor,
        org,
        project,
        &format!("submission:{conflicting}"),
        RejectInput {
            operation_id: Uuid::new_v4(),
            head_sha: third.clone(),
        },
    )
    .await?;
    assert_eq!(rejected.state, "rejected");
    assert_eq!(
        git(&repo, &["rev-parse", branch])?,
        third,
        "rejection keeps the branch"
    );

    // The member merges the base, resolves the conflict and raises it again: a new change,
    // which merges into main.
    git(&repo, &["checkout", "-q", branch])?;
    let _ = git(&repo, &["merge", "--quiet", "--no-edit", "main"]);
    std::fs::write(repo.join("file with spaces.txt"), "resolved")?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "--quiet", "--no-edit"])?;
    let resolved = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    let again = raise_as(&state, actor, org, project, raise("r4", branch, &resolved)).await?;
    assert_ne!(again, conflicting);
    approve_as(
        &state,
        actor,
        org,
        project,
        again,
        Approval {
            head_sha: resolved.clone(),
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
    git(&repo, &["merge-base", "--is-ancestor", &resolved, "main"])?;
    assert_eq!(
        git(&repo, &["rev-parse", branch])?,
        resolved,
        "merging keeps the branch"
    );
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_review_loads_after_its_base_moves_and_says_whether_it_merges()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_review_moved_base", review_moved_base).await
}

/// A change's review reads after main moves under it, with its diff, and says whether its head
/// still merges with main as it is now, or which files conflict.
async fn review_moved_base(pool: sqlx::PgPool) -> anyhow::Result<()> {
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
    let (remote, server, git_requests) =
        http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    let transfers = || git_requests.load(std::sync::atomic::Ordering::SeqCst);
    seed(&pool, org, actor, project, thread, repository, &remote).await?;
    let write = |path: &str, text: &str| -> anyhow::Result<String> {
        std::fs::write(repo.join(path), text)?;
        git(&repo, &["add", "."])?;
        git(&repo, &["commit", "--quiet", "-m", text])?;
        git(&repo, &["rev-parse", "HEAD"])
    };
    let branch = "max/review-me";
    git(&repo, &["checkout", "-q", "-b", branch])?;
    let head = write("totals.txt", "branch totals")?;
    git(&repo, &["checkout", "-q", "main"])?;
    let id = raise_as(
        &state,
        actor,
        org,
        project,
        Raise {
            operation_id: Uuid::new_v4(),
            thread_id: thread,
            repository_id: repository,
            branch: branch.into(),
            head_sha: head.clone(),
            title: None,
        },
    )
    .await?;
    let merge = |change: &Change| change.merge.clone().map(|m| (m.clean, m.conflicts));
    // The raise kept the patch and the merge: the first review downloads nothing.
    let raised = transfers();
    let first = submission(&state, org, project, id, true).await?;
    assert_eq!(transfers(), raised, "a new change's first review downloads nothing");
    assert!(
        first
            .diff
            .as_deref()
            .is_some_and(|diff| diff.contains("branch totals"))
    );
    assert_eq!(merge(&first), Some((true, Vec::new())));

    // Main moves with a file the branch does not touch: the review loads, with its diff,
    // and says the head merges cleanly.
    let moved = write("unrelated.txt", "unrelated")?;
    git(&repo, &["checkout", "-q", "--detach"])?;
    let review = submission(&state, org, project, id, true).await?;
    assert!(
        review
            .diff
            .as_deref()
            .is_some_and(|diff| diff.contains("branch totals"))
    );
    assert_eq!(merge(&review), Some((true, Vec::new())));
    assert_eq!(
        review.merge.as_ref().map(|m| m.base_sha.as_str()),
        Some(moved.as_str())
    );
    // Opening it again reads only the branch heads: the patch and the merge are kept.
    let before = transfers();
    let again = submission(&state, org, project, id, true).await?;
    assert_eq!(transfers(), before, "a repeated review downloads nothing");
    assert_eq!(again.diff, review.diff);
    assert_eq!(again.files, review.files);
    assert_eq!(merge(&again), Some((true, Vec::new())));

    // Main changes the same file: the review still loads and names the conflicting file.
    git(&repo, &["checkout", "-q", "main"])?;
    write("totals.txt", "main totals")?;
    git(&repo, &["checkout", "-q", "--detach"])?;
    let review = submission(&state, org, project, id, true).await?;
    assert!(
        review
            .diff
            .as_deref()
            .is_some_and(|diff| diff.contains("branch totals"))
    );
    assert_eq!(merge(&review), Some((false, vec!["totals.txt".to_owned()])));
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_raised_changes_are_named_by_their_own_work_and_read_without_git()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_raised_names", named).await
}

/// Branches built on each other, as a series of build steps is: each change is named by its own
/// first commit, or by the title its member gave; a change raised behind its base keeps its counts
/// at raise, so its status reads no Git; and a change recorded before that is counted once.
async fn named(pool: sqlx::PgPool) -> anyhow::Result<()> {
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
    let (remote, server, requests) =
        http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    seed(&pool, org, actor, project, thread, repository, &remote).await?;
    let step = |name: &str, from: &str, subjects: &[&str]| -> anyhow::Result<String> {
        git(&repo, &["checkout", "-q", "-b", name, from])?;
        for subject in subjects {
            std::fs::write(repo.join(format!("{name}.txt").replace('/', "-")), subject)?;
            git(&repo, &["add", "."])?;
            git(&repo, &["commit", "--quiet", "-m", subject])?;
        }
        git(&repo, &["rev-parse", "HEAD"])
    };
    let one = step("max/step-1", "main", &["feat: the store", "fix: review"])?;
    let two = step("max/step-2", "max/step-1", &["feat: uploads"])?;
    let three = step("max/step-3", "max/step-2", &["feat: links", "docs: links"])?;
    git(&repo, &["checkout", "-q", "-b", "scratch", "main"])?;
    let raise = |key: &str, branch: &str, head: &str, title: Option<&str>| Raise {
        operation_id: Uuid::new_v5(&Uuid::NAMESPACE_OID, key.as_bytes()),
        thread_id: thread,
        repository_id: repository,
        branch: branch.into(),
        head_sha: head.into(),
        title: title.map(str::to_owned),
    };
    let subject = |id: Uuid| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT file_stats->>'subject' FROM source_submissions WHERE id=$1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
        }
    };
    let first = raise_as(
        &state,
        actor,
        org,
        project,
        raise("n1", "max/step-1", &one, None),
    )
    .await?;
    let second = raise_as(
        &state,
        actor,
        org,
        project,
        raise("n2", "max/step-2", &two, None),
    )
    .await?;
    let third = raise_as(
        &state,
        actor,
        org,
        project,
        raise("n3", "max/step-3", &three, None),
    )
    .await?;
    assert_eq!(subject(first).await?.as_deref(), Some("feat: the store"));
    assert_eq!(subject(second).await?.as_deref(), Some("feat: uploads"));
    assert_eq!(subject(third).await?.as_deref(), Some("feat: links"));

    // A title given when raising names the change, also when raised again at the same head,
    // and a later raise without one keeps it.
    let titled = Some("Member-scoped links");
    assert_eq!(
        third,
        raise_as(
            &state,
            actor,
            org,
            project,
            raise("n3t", "max/step-3", &three, titled)
        )
        .await?
    );
    assert_eq!(
        subject(third).await?.as_deref(),
        Some("Member-scoped links")
    );
    raise_as(
        &state,
        actor,
        org,
        project,
        raise("n3b", "max/step-3", &three, None),
    )
    .await?;
    assert_eq!(
        subject(third).await?.as_deref(),
        Some("Member-scoped links")
    );
    let refused = raise_as(
        &state,
        actor,
        org,
        project,
        raise("n4", "max/step-3", &three, Some("two\nlines")),
    )
    .await;
    assert!(matches!(refused, Err(AppError::Invalid(_))), "{refused:?}");

    // Main changes the file step 4 adds: a branch raised behind it that conflicts is held and
    // keeps its counts and name at raise.
    git(&repo, &["checkout", "-q", "main"])?;
    std::fs::write(repo.join("max-step-4.txt"), "base moved")?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "--quiet", "-m", "base moved"])?;
    let four = step("max/step-4", "max/step-3", &["feat: evidence"])?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    let held = raise_as(
        &state,
        actor,
        org,
        project,
        raise("n5", "max/step-4", &four, None),
    )
    .await?;
    let kept: (String, Option<Value>) =
        sqlx::query_as("SELECT state,file_stats FROM source_submissions WHERE id=$1")
            .bind(held)
            .fetch_one(&pool)
            .await?;
    assert_eq!(kept.0, "held");
    let stats = kept.1.expect("a held raise keeps its counts");
    assert_eq!(stats["subject"], "feat: evidence");
    assert_eq!(stats["files"].as_array().map(Vec::len), Some(4));

    // A branch that copied step 4's commit rather than building on it is named by its own.
    git(&repo, &["checkout", "-q", "-b", "max/step-5", "max/step-3"])?;
    git(&repo, &["cherry-pick", "max/step-4"])?;
    std::fs::write(repo.join("max-step-5.txt"), "feat: reads")?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "--quiet", "-m", "feat: reads"])?;
    let five = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    let copied = raise_as(
        &state,
        actor,
        org,
        project,
        raise("n6", "max/step-5", &five, None),
    )
    .await?;
    assert_eq!(subject(copied).await?.as_deref(), Some("feat: reads"));

    // Its status, read on every poll of the thread, downloads nothing.
    let before = requests.load(std::sync::atomic::Ordering::SeqCst);
    for _ in 0..3 {
        let change = status::submission_status(&state, org, project, held).await?;
        assert_eq!(change.state, "held");
        assert_eq!(change.files.as_ref().map(Vec::len), Some(4));
        assert_eq!(
            change.blockers,
            [
                "max/step-4 conflicts with main in max-step-4.txt. Merge main into max/step-4, resolve the conflicts, push, and raise it again."
            ]
        );
    }
    assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), before);

    // Changes recorded before Studio kept counts at raise, or named by the older rule (here all
    // of them, the first rejected since), are counted and named once at start, oldest first.
    sqlx::query("UPDATE source_submissions SET state='rejected',rejected_at=now() WHERE id=$1")
        .bind(first)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE source_submissions SET file_stats=CASE WHEN id=ANY($1) THEN NULL ELSE file_stats-'subjectFrom'-'commitSubjects' END WHERE thread_id=$2 AND file_stats->>'subjectFrom' IS DISTINCT FROM 'raiser'")
        .bind([second, held])
        .bind(thread)
        .execute(&pool)
        .await?;
    crate::source::keep_change_counts(state.clone()).await;
    assert_eq!(subject(first).await?.as_deref(), Some("feat: the store"));
    assert_eq!(subject(second).await?.as_deref(), Some("feat: uploads"));
    assert_eq!(subject(held).await?.as_deref(), Some("feat: evidence"));
    assert_eq!(subject(copied).await?.as_deref(), Some("feat: reads"));
    assert_eq!(
        subject(third).await?.as_deref(),
        Some("Member-scoped links")
    );
    let before = requests.load(std::sync::atomic::Ordering::SeqCst);
    crate::source::keep_change_counts(state.clone()).await;
    assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), before);
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_the_count_goes_newest_thread_first_and_skips_a_gone_repository_for_good()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_count_order", order).await
}

/// The start-up count names the most recently active thread's changes first, each thread's in
/// the order they were raised, and marks a change whose repository is no longer connected so
/// later starts leave it out instead of warning about it again.
async fn order(pool: sqlx::PgPool) -> anyhow::Result<()> {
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
    let (project, older, repository) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (remote, server, requests) =
        http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    seed(&pool, org, actor, project, older, repository, &remote).await?;
    let newer = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'thread',$4,$5)")
        .bind(newer).bind(org).bind(project).bind(actor).bind(json!({"title":"Newer"})).execute(&pool).await?;
    let branch = |name: &str, subject: &str| -> anyhow::Result<String> {
        git(&repo, &["checkout", "-q", "-b", name, "main"])?;
        std::fs::write(
            repo.join(format!("{}.txt", name.replace('/', "-"))),
            subject,
        )?;
        git(&repo, &["add", "."])?;
        git(&repo, &["commit", "--quiet", "-m", subject])?;
        git(&repo, &["rev-parse", "HEAD"])
    };
    let heads = [
        branch("max/old-1", "feat: old one")?,
        branch("max/old-2", "feat: old two")?,
        branch("max/new-1", "feat: new one")?,
    ];
    git(&repo, &["checkout", "-q", "-b", "scratch", "main"])?;
    let mut raised = Vec::new();
    for (i, (thread, name)) in [
        (older, "max/old-1"),
        (older, "max/old-2"),
        (newer, "max/new-1"),
    ]
    .into_iter()
    .enumerate()
    {
        let raise = Raise {
            operation_id: Uuid::new_v5(&Uuid::NAMESPACE_OID, format!("order-{i}").as_bytes()),
            thread_id: thread,
            repository_id: repository,
            branch: name.into(),
            head_sha: heads[i].clone(),
            title: None,
        };
        raised.push(raise_as(&state, actor, org, project, raise).await?);
    }
    // All three recorded before counts were kept; the older thread's first change was raised
    // first of all, but the newer thread is the one people opened last.
    sqlx::query("UPDATE source_submissions SET file_stats=NULL WHERE id=ANY($1)")
        .bind(&raised)
        .execute(&pool)
        .await?;
    let pending: Vec<Uuid> =
        sqlx::query_scalar(&format!("SELECT id FROM ({}) pending", backfill::PENDING))
            .bind(10_i64)
            .bind(Vec::<Uuid>::new())
            .fetch_all(&pool)
            .await?;
    assert_eq!(pending, [raised[2], raised[0], raised[1]]);

    // The repository is no longer selected for the project: the change cannot be counted, is
    // marked once, and the next start reads no Git and marks nothing again.
    crate::source::keep_change_counts(state.clone()).await;
    let subjects: Vec<Option<String>> = sqlx::query_scalar("SELECT file_stats->>'subject' FROM source_submissions WHERE id=ANY($1) ORDER BY created_at")
        .bind(&raised)
        .fetch_all(&pool)
        .await?;
    assert_eq!(
        subjects,
        [
            Some("feat: old one".into()),
            Some("feat: old two".into()),
            Some("feat: new one".into())
        ]
    );
    sqlx::query("UPDATE source_submissions SET file_stats=NULL WHERE id=$1")
        .bind(raised[0])
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE our_git_repositories SET selected=false WHERE id=$1")
        .bind(repository)
        .execute(&pool)
        .await?;
    let before = requests.load(std::sync::atomic::Ordering::SeqCst);
    crate::source::keep_change_counts(state.clone()).await;
    let marked: Option<Value> =
        sqlx::query_scalar("SELECT file_stats FROM source_submissions WHERE id=$1")
            .bind(raised[0])
            .fetch_one(&pool)
            .await?;
    assert_eq!(marked, Some(json!({"skipped": "repository"})));
    let left: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM ({}) pending",
        backfill::PENDING
    ))
    .bind(10_i64)
    .bind(Vec::<Uuid>::new())
    .fetch_one(&pool)
    .await?;
    assert_eq!(left, 0, "a marked change is left out for good");
    assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), before);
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

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_kept_patch_is_written_once_and_read_only_in_its_format() -> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_kept_patch", kept_patch).await
}

/// Two first reviews at once keep one row without an error, and a row of another format is not
/// read: its review reads Git again.
async fn kept_patch(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (project, thread, repository) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    seed(
        &pool,
        org,
        actor,
        project,
        thread,
        repository,
        "http://127.0.0.1:9/x.git",
    )
    .await?;
    let (base, head) = ("a".repeat(40), "b".repeat(40));
    let files = vec![json!({"path": "a.rs", "additions": 1, "deletions": 0})];
    let (first, second) = (
        patch::keep(&state, repository, &base, &head, (&files, "diff one")),
        patch::keep(&state, repository, &base, &head, (&files, "diff two")),
    );
    tokio::join!(first, second);
    let kept = patch::read(&state, repository, &base, &head).await?;
    let (read_files, diff) = kept.expect("kept");
    assert_eq!(read_files, files);
    assert!(diff == "diff one" || diff == "diff two");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM source_change_patches")
        .fetch_one(&pool)
        .await?;
    assert_eq!(rows, 1);
    let other = "c".repeat(40);
    sqlx::query("INSERT INTO source_change_patches(repository_id,base_sha,head_sha,format,files,diff) VALUES($1,$2,$3,0,'[]','old shape')")
        .bind(repository).bind(&base).bind(&other).execute(&pool).await?;
    assert!(
        patch::read(&state, repository, &base, &other)
            .await?
            .is_none()
    );
    Ok(())
}
