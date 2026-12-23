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
        description: None,
        media: Vec::new(),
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
    let rules = studio_db::test_util::access_rules(&pool, org).await?;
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
            "max/raise-me conflicts with main in file with spaces.txt. Merge main into max/raise-me, resolve the conflicts, and push: the change follows the branch."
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

    // Raising, approving, rejecting and merging are audited and change nobody's access.
    // The repeated r1 and the approval of the held change record nothing.
    assert_eq!(studio_db::test_util::access_rules(&pool, org).await?, rules);
    for (action, times) in [
        ("source.raise", 4),
        ("source.approve", 3),
        ("source.reject", 1),
    ] {
        let audited: i64 =
            sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE org_id=$1 AND action=$2")
                .bind(org)
                .bind(action)
                .fetch_one(&pool)
                .await?;
        assert_eq!(audited, times, "{action}");
    }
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
            description: None,
            media: Vec::new(),
        },
    )
    .await?;
    let merge = |change: &Change| change.merge.clone().map(|m| (m.clean, m.conflicts));
    let old_push: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "UPDATE source_submissions SET head_pushed_at=now()-interval '8 days' WHERE id=$1 RETURNING head_pushed_at",
    ).bind(id).fetch_one(&pool).await?;
    let same_head = raise_as(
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
            description: Some("A description edit at the same head".into()),
            media: Vec::new(),
        },
    )
    .await?;
    assert_eq!(same_head, id);
    // The raise kept the patch and the merge: the first review downloads nothing.
    let raised = transfers();
    let first = submission(&state, org, project, id, true).await?;
    assert_eq!(
        transfers(),
        raised,
        "a new change's first review downloads nothing"
    );
    assert!(
        first
            .diff
            .as_deref()
            .is_some_and(|diff| diff.contains("branch totals"))
    );
    assert_eq!(merge(&first), Some((true, Vec::new())));

    // Main moves with a file the branch does not touch: the review loads, with its diff,
    // and says the head merges cleanly, without downloading the branch's history.
    let moved = write("unrelated.txt", "unrelated")?;
    git(&repo, &["checkout", "-q", "--detach"])?;
    let deep = super::integration_tests::deep_fetches();
    let review = submission(&state, org, project, id, true).await?;
    assert_eq!(
        super::integration_tests::deep_fetches(),
        deep,
        "a moved base is merged from its three commits"
    );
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

    // Main changes the same file: the review still loads and names the conflicting file,
    // and still downloads no history.
    git(&repo, &["checkout", "-q", "main"])?;
    let conflicting = write("totals.txt", "main totals")?;
    git(&repo, &["checkout", "-q", "--detach"])?;
    let review = submission(&state, org, project, id, true).await?;
    assert!(
        review
            .diff
            .as_deref()
            .is_some_and(|diff| diff.contains("branch totals"))
    );
    assert_eq!(merge(&review), Some((false, vec!["totals.txt".to_owned()])));
    assert_eq!(super::integration_tests::deep_fetches(), deep);
    // Every Studio reads the same kept check: one row for the head, at the newest base.
    let kept: Vec<(String, String)> = sqlx::query_as(
        "SELECT base_sha,landing FROM source_change_landings WHERE repository_id=$1 AND head_sha=$2",
    )
    .bind(repository)
    .bind(&head)
    .fetch_all(&pool)
    .await?;
    assert_eq!(kept, vec![(conflicting.clone(), "conflict".to_owned())]);

    // The Source worker's pass settles it as main moves on, from the same three commits: the
    // change is held for its conflict, and nothing downloads the branch.
    git(&repo, &["checkout", "-q", "main"])?;
    let later = write("later.txt", "later")?;
    git(&repo, &["checkout", "-q", "--detach"])?;
    super::reconcile::pass(&state).await?;
    assert_eq!(super::integration_tests::deep_fetches(), deep);
    let settled: (String, String, String) = sqlx::query_as(
        "SELECT s.state,l.base_sha,l.landing FROM source_submissions s JOIN source_change_landings l ON l.repository_id=s.repository_id AND l.head_sha=s.head_sha WHERE s.id=$1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await?;
    assert_eq!(settled, ("held".to_owned(), later, "conflict".to_owned()));

    // Main is forced back past the base the check was kept at, so the merge base kept with
    // it no longer shows anything. The commit nearest the head that main holds is shown to
    // be their merge base from commit metadata instead: still no branch download.
    git(&repo, &["checkout", "-q", "main"])?;
    git(&repo, &["reset", "-q", "--hard", &moved])?;
    git(&repo, &["checkout", "-q", "--detach"])?;
    let review = submission(&state, org, project, id, true).await?;
    assert_eq!(merge(&review), Some((true, Vec::new())));
    let read = super::integration_tests::deep_fetches();
    assert_eq!(
        read, deep,
        "a base that moved back is merged from three commits"
    );
    let again = submission(&state, org, project, id, true).await?;
    assert_eq!(merge(&again), Some((true, Vec::new())));
    assert_eq!(super::integration_tests::deep_fetches(), read);

    // A patch kept by an older or newer Studio is read from Git again, and kept in this
    // Studio's format.
    sqlx::query("UPDATE source_change_patches SET format=2 WHERE head_sha=$1")
        .bind(&head)
        .execute(&pool)
        .await?;
    let reread = submission(&state, org, project, id, true).await?;
    assert_eq!(reread.diff, again.diff);
    assert!(super::integration_tests::deep_fetches() > read);
    let formats: Vec<i16> = sqlx::query_scalar(
        "SELECT format FROM source_change_patches WHERE head_sha=$1 ORDER BY format",
    )
    .bind(&head)
    .fetch_all(&pool)
    .await?;
    assert_eq!(formats, vec![1, 2]);

    // The member force-pushes the branch: the change follows it to the rewritten head, and
    // the review reads that head's patch (decision ee25dd77, rule 3.5).
    let unchanged_push: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT head_pushed_at FROM source_submissions WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        unchanged_push, old_push,
        "review and base changes do not renew the head"
    );
    git(&repo, &["checkout", "-q", "-B", branch, &moved])?;
    write("totals.txt", "rewritten totals")?;
    let rewritten = git(&repo, &["rev-parse", branch])?;
    git(&repo, &["checkout", "-q", "--detach"])?;
    let pushed = submission(&state, org, project, id, true).await?;
    assert_eq!(pushed.head_sha, rewritten);
    let new_push: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT head_pushed_at FROM source_submissions WHERE id=$1")
            .bind(id)
            .fetch_one(&pool)
            .await?;
    assert!(
        new_push > old_push,
        "following a pushed head renews its age"
    );
    println!(
        "Head push age: review/base changes preserved {old_push}; new head recorded at {new_push}"
    );
    assert!(
        pushed
            .diff
            .as_deref()
            .is_some_and(|diff| diff.contains("rewritten totals")),
        "{:?}",
        pushed.diff
    );
    assert!(
        !pushed.blockers.iter().any(|b| b.contains("raise it again")),
        "{:?}",
        pushed.blockers
    );

    // A change whose patch is over 1 MiB, as removing a large folder makes, is read with
    // every file listed and its diff cut short and marked, and it is approved and merged
    // as the MCP approves it: approval never depends on the patch's size.
    git(&repo, &["checkout", "-q", "-b", "max/large", "main"])?;
    std::fs::create_dir_all(repo.join("vendor"))?;
    for name in ["a.txt", "b.txt", "c.txt"] {
        std::fs::write(
            repo.join("vendor").join(name),
            "line of a large change\n".repeat(30_000),
        )?;
    }
    std::fs::write(repo.join("small.txt"), "a small edit\n")?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "--quiet", "-m", "large change"])?;
    let large = git(&repo, &["rev-parse", "HEAD"])?;
    git(&repo, &["checkout", "-q", "--detach"])?;
    let large_id = raise_as(
        &state,
        actor,
        org,
        project,
        Raise {
            operation_id: Uuid::new_v4(),
            thread_id: thread,
            repository_id: repository,
            branch: "max/large".into(),
            head_sha: large.clone(),
            title: None,
            description: None,
            media: Vec::new(),
        },
    )
    .await?;
    let review = submission(&state, org, project, large_id, true).await?;
    assert_eq!(review.state, "pending", "{:?}", review.blockers);
    assert!(review.can_approve, "{:?}", review.blockers);
    let files = review.files.clone().unwrap_or_default();
    assert_eq!(files.len(), 4, "{files:?}");
    let diff = review.diff.clone().unwrap_or_default();
    assert!(diff.len() <= crate::source::patch_budget::PATCH_BUDGET + 4096);
    assert!(
        diff.contains(crate::source::patch_budget::TOO_LARGE),
        "a cut patch says so"
    );
    for file in &files {
        let path = file["path"].as_str().unwrap_or_default();
        assert!(
            diff.contains(&format!("diff --git a/{path} b/{path}\n")),
            "every listed file has a section: {path}"
        );
    }
    let kept: i64 =
        sqlx::query_scalar("SELECT count(*) FROM source_change_patches WHERE head_sha=$1")
            .bind(&large)
            .fetch_one(&pool)
            .await?;
    assert_eq!(kept, 1, "the cut review is kept like any other");
    let approved = super::super::approve_as(
        &state,
        actor,
        org,
        project,
        &format!("submission:{large_id}"),
        super::super::ApprovalInput {
            operation_id: Uuid::new_v4(),
            head_sha: large.clone(),
            base_sha: review.base_sha.clone(),
            merge_method: None,
        },
    )
    .await?;
    assert_eq!(approved.head_sha, large);
    crate::source::merge::reconcile(&state).await?;
    crate::source::merge::reconcile(&state).await?;
    let merged: String = sqlx::query_scalar("SELECT state FROM source_submissions WHERE id=$1")
        .bind(large_id)
        .fetch_one(&pool)
        .await?;
    assert_eq!(merged, "merged");
    git(&repo, &["merge-base", "--is-ancestor", &large, "main"])?;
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
        description: None,
        media: Vec::new(),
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
                "max/step-4 conflicts with main in max-step-4.txt. Merge main into max/step-4, resolve the conflicts, and push: the change follows the branch."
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
            description: None,
            media: Vec::new(),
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
pub(super) async fn seed(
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
    // A row in another format is not read.
    let other = "c".repeat(40);
    sqlx::query("INSERT INTO source_change_patches(repository_id,base_sha,head_sha,format,files,diff) VALUES($1,$2,$3,2,'[]','new shape')")
        .bind(repository).bind(&base).bind(&other).execute(&pool).await?;
    assert!(
        patch::read(&state, repository, &base, &other)
            .await?
            .is_none()
    );
    // A patch that can't be kept is only logged: the review that read it still answers.
    patch::keep(&state, repository, "not a commit", &head, (&files, "diff")).await;

    // The cleanup: rows a submission names stay, as do recent rows; older rows go, in
    // batches, and so do rows of an older format.
    let named = "d".repeat(40);
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,requested_by,state) VALUES($1,$2,$3,$4,$5,$6,'t',$7,'merged')")
        .bind(Uuid::new_v4()).bind(project).bind(thread).bind(repository).bind(&base).bind(&named).bind(actor).execute(&pool).await?;
    for (head, days) in [
        (named.clone(), 40),
        ("e".repeat(40), 40),
        ("f".repeat(40), 40),
        ("0".repeat(40), 40),
    ] {
        sqlx::query("INSERT INTO source_change_patches(repository_id,base_sha,head_sha,format,files,diff,created_at) VALUES($1,$2,$3,1,'[]','old',now()-make_interval(days=>$4))")
            .bind(repository).bind(&base).bind(&head).bind(days).execute(&pool).await?;
    }
    patch::keep_landing(
        &state,
        repository,
        (&base, &head),
        Some(&base),
        &Landing::Merged,
    )
    .await;
    sqlx::query("INSERT INTO source_change_landings(repository_id,head_sha,base_sha,landing,updated_at) VALUES($1,$2,$3,'clean',now()-interval '40 days')")
        .bind(repository).bind(&other).bind(&base).execute(&pool).await?;
    let deleted = patch::cleanup_for_test(&pool, 1, 2).await?;
    assert_eq!(
        deleted, 4,
        "three old patches nobody names and one old landing"
    );
    let left: Vec<(String, i16)> =
        sqlx::query_as("SELECT head_sha,format FROM source_change_patches ORDER BY head_sha")
            .fetch_all(&pool)
            .await?;
    assert_eq!(
        left,
        vec![(head.clone(), 1), (other.clone(), 2), (named.clone(), 1)]
    );
    let landings: Vec<String> = sqlx::query_scalar("SELECT head_sha FROM source_change_landings")
        .fetch_all(&pool)
        .await?;
    assert_eq!(landings, vec![head.clone()]);
    // A Studio on a newer format deletes the older rows, in batches of one.
    assert_eq!(patch::cleanup_for_test(&pool, 2, 1).await?, 2);
    let left: Vec<String> = sqlx::query_scalar("SELECT head_sha FROM source_change_patches")
        .fetch_all(&pool)
        .await?;
    assert_eq!(left, vec![other]);
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_two_merge_bases_read_the_branch_in_full() -> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_two_merge_bases", two_merge_bases).await
}

/// Commit metadata shows a merge base only when it is the one merge base. After criss-cross
/// merges a head and main have two, so a review, a held thread's read and the pass each read
/// the branch in full, once, and give what Git gives.
async fn two_merge_bases(pool: sqlx::PgPool) -> anyhow::Result<()> {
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
    sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)").bind(thread).bind(project)
        .bind(json!([{"provider":"our_git","repositoryId":repository.to_string(),"fullName":"fixture/repo","defaultBranch":"main","remote":remote}])).execute(&pool).await?;
    let write = |path: &str, text: &str| -> anyhow::Result<String> {
        std::fs::write(repo.join(path), text)?;
        git(&repo, &["add", "."])?;
        git(&repo, &["commit", "--quiet", "-m", text])?;
        git(&repo, &["rev-parse", "HEAD"])
    };
    let (raised, threaded) = ("max/criss-cross", format!("threads/{thread}"));
    // Each branch starts from main with its own commit; main moves; each merges main and
    // goes on.
    let mut firsts = Vec::new();
    for branch in [raised, threaded.as_str()] {
        git(&repo, &["checkout", "-q", "-b", branch, "main"])?;
        firsts.push(write(
            &format!("{}.txt", branch.replace('/', "-")),
            "first",
        )?);
    }
    git(&repo, &["checkout", "-q", "main"])?;
    write("main.txt", "main one")?;
    for branch in [raised, threaded.as_str()] {
        git(&repo, &["checkout", "-q", branch])?;
        git(&repo, &["merge", "--quiet", "--no-edit", "main"])?;
        write(&format!("{}.txt", branch.replace('/', "-")), "second")?;
    }
    let head = git(&repo, &["rev-parse", raised])?;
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
            branch: raised.into(),
            head_sha: head.clone(),
            title: None,
            description: None,
            media: Vec::new(),
        },
    )
    .await?;
    // Main merges each branch's first commit, and moves on: two merge bases each.
    for first in &firsts {
        git(&repo, &["merge", "--quiet", "--no-edit", first])?;
    }
    let main = write("main.txt", "main two")?;
    let bases = git(&repo, &["merge-base", "--all", &main, &head])?;
    assert_eq!(bases.lines().count(), 2, "{bases}");
    git(&repo, &["checkout", "-q", "--detach"])?;

    let deep = super::integration_tests::deep_fetches();
    let review = submission(&state, org, project, id, true).await?;
    assert!(
        super::integration_tests::deep_fetches() > deep,
        "read in full"
    );
    assert_eq!(review.merge.map(|m| m.clean), Some(true));

    let deep = super::integration_tests::deep_fetches();
    let read = super::thread(&state, org, project, thread, Some(repository), true).await?;
    assert!(
        super::integration_tests::deep_fetches() > deep,
        "read in full"
    );
    let merged = git(&repo, &["rev-parse", &threaded])?;
    assert_eq!(
        (read.state.as_str(), read.head_sha.as_str()),
        ("available", merged.as_str())
    );
    assert_eq!(git(&repo, &["rev-parse", &format!("{merged}^2")])?, main);

    git(&repo, &["checkout", "-q", "main"])?;
    write("main.txt", "main three")?;
    git(&repo, &["checkout", "-q", "--detach"])?;
    let deep = super::integration_tests::deep_fetches();
    super::reconcile::pass(&state).await?;
    assert!(
        super::integration_tests::deep_fetches() > deep,
        "the pass reads the raised branch in full"
    );
    let settled: String = sqlx::query_scalar("SELECT state FROM source_submissions WHERE id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await?;
    assert_eq!(settled, "pending");
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_named_reviewer_gets_one_approval_card_and_an_approver_gets_none()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_raise_approval_dm", approval_dm).await
}

/// A raise sends an approval card only to a reviewer named on the change. An approver who
/// was not named gets none, and so does the author. Naming someone before the sweep uses the
/// submitted event; naming someone after uses the review request. Taking a reviewer off
/// closes their card, and merging closes the rest. A delivery thread follows the same rule.
/// A conflicting raise sends no card.
async fn approval_dm(pool: sqlx::PgPool) -> anyhow::Result<()> {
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
    let author: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (project, thread, repository) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (remote, server, _) = http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    seed(&pool, org, author, project, thread, repository, &remote).await?;
    let approver = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Approver')")
        .bind(approver)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(approver)
        .execute(&pool)
        .await?;
    let role: Uuid =
        sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND name='Git fixture'")
            .bind(org)
            .fetch_one(&pool)
            .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(approver).bind(role).execute(&pool).await?;
    let (reviewer, late) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Reviewer'),($2,'Late')")
        .bind(reviewer)
        .bind(late)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2),($1,$3)")
        .bind(org)
        .bind(reviewer)
        .bind(late)
        .execute(&pool)
        .await?;
    let (reader, comment) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Read Git',ARRAY['read','git_read']),($3,$2,'Comment',ARRAY['comment'])")
        .bind(reader).bind(org).bind(comment).execute(&pool).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) VALUES($1,$2,$3,'user',$4,$5,'allow'),($6,$2,$3,'user',$7,$5,'allow'),($8,$2,$3,'user',$9,$10,'allow')")
        .bind(Uuid::new_v4()).bind(org).bind(project).bind(reviewer).bind(reader)
        .bind(Uuid::new_v4()).bind(late)
        .bind(Uuid::new_v4()).bind(author).bind(comment)
        .execute(&pool).await?;
    let author_grant = Uuid::new_v4();
    let approver_grant = Uuid::new_v4();
    let reviewer_grant = Uuid::new_v4();
    let late_grant = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Author',$5,now()+interval '1 hour'),($6,$7,$3,$4,'other','Approver',$8,now()+interval '1 hour'),($9,$10,$3,$4,'other','Reviewer',$11,now()+interval '1 hour'),($12,$13,$3,$4,'other','Late',$14,now()+interval '1 hour')")
        .bind(author_grant).bind(author).bind(org).bind(project).bind(Uuid::new_v4().to_string())
        .bind(approver_grant).bind(approver).bind(Uuid::new_v4().to_string())
        .bind(reviewer_grant).bind(reviewer).bind(Uuid::new_v4().to_string())
        .bind(late_grant).bind(late).bind(Uuid::new_v4().to_string())
        .execute(&pool).await?;
    let install = Uuid::new_v4();
    sqlx::query("INSERT INTO chat_installs(id,org_id,provider,workspace_id,app_user_id,token_reference,app_version,project_id,dm_prompts_enabled) VALUES($1,$2,'slack','T1','UBOT','token-ref',5,$3,true)")
        .bind(install).bind(org).bind(project).execute(&pool).await?;
    sqlx::query("INSERT INTO chat_links(id,install_id,external_user_id,actor_id,connection_id) VALUES($1,$2,'UAUTHOR',$3,$4),($5,$2,'UAPPROVER',$6,$7),($8,$2,'UREVIEWER',$9,$10),($11,$2,'ULATE',$12,$13)")
        .bind(Uuid::new_v4()).bind(install).bind(author).bind(author_grant)
        .bind(Uuid::new_v4()).bind(approver).bind(approver_grant)
        .bind(Uuid::new_v4()).bind(reviewer).bind(reviewer_grant)
        .bind(Uuid::new_v4()).bind(late).bind(late_grant)
        .execute(&pool).await?;
    crate::system_mcp::events::chat::ensure(&state).await?;

    let branch = "max/raise-me";
    git(&repo, &["checkout", "-q", "-b", branch])?;
    let head = commit(&repo, "the change")?;
    git(&repo, &["checkout", "-q", "-b", "scratch", "main"])?;
    let id = raise_as(
        &state,
        author,
        org,
        project,
        Raise {
            operation_id: Uuid::new_v5(&Uuid::NAMESPACE_OID, b"approval-dm"),
            thread_id: thread,
            repository_id: repository,
            branch: branch.into(),
            head_sha: head.clone(),
            title: Some("Name the change".into()),
            description: None,
            media: Vec::new(),
        },
    )
    .await?;
    git(&repo, &["checkout", "-q", "main"])?;
    std::fs::write(repo.join("base.txt"), "base moved")?;
    git(&repo, &["add", "."])?;
    git(&repo, &["commit", "--quiet", "-m", "base moved"])?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    let detail = submission(&state, org, project, id, true).await?;
    let summary = super::status::submission_status(&state, org, project, id).await?;
    assert_eq!(
        (
            detail.can_approve,
            detail.state.as_str(),
            detail.blockers.len()
        ),
        (
            summary.can_approve,
            summary.state.as_str(),
            summary.blockers.len()
        )
    );
    assert!(
        detail.can_approve && detail.blockers.is_empty(),
        "a clean base move stays approvable: {} {:?}",
        detail.state,
        detail.blockers
    );

    let sender = crate::webhooks::Sender::loopback();
    let change_id = format!("submission:{id}");
    // Named before this sweep, and older than the subscription cursor, so the card comes
    // from the submitted event rather than the review-request activity.
    {
        let mut tx = pool.begin().await?;
        crate::thread_conversation::record(
            &mut tx,
            crate::thread_conversation::Entry {
                org,
                project: Some(project),
                thread: Some(thread),
                actor: Some(author),
                kind: "review_requested",
                subject: Some(crate::thread_conversation::Subject::Change(&change_id)),
                addressed: vec![reviewer],
                body: None,
                data: json!({"state": "pending"}),
                operation: "review:backdated".into(),
            },
        )
        .await?;
        sqlx::query("UPDATE thread_activity SET created_at=now()-interval '2 days' WHERE org_id=$1 AND operation_id=$2")
            .bind(org).bind("review:backdated").execute(&mut *tx).await?;
        tx.commit().await?;
    }
    crate::system_mcp::events::sweep(&state, &sender).await?;
    let cards = || async {
        sqlx::query_as::<_, (String, String)>(
            "SELECT external_user_id,state FROM chat_prompts WHERE kind='approval' ORDER BY external_user_id,state",
        )
        .fetch_all(&pool)
        .await
    };
    let row = |user: &str, state: &str| (user.to_owned(), state.to_owned());
    assert_eq!(
        cards().await?,
        vec![row("UREVIEWER", "open")],
        "a named reviewer gets one card; the approver and the author get none"
    );
    crate::system_mcp::events::sweep(&state, &sender).await?;
    assert_eq!(cards().await?.len(), 1, "a second sweep adds no card");

    let grant = crate::agent_access::Grant {
        id: author_grant,
        actor_id: author,
        org_id: org,
        project_id: project,
        client_id: "other".into(),
    };
    crate::thread_conversation::operations::execute(
        &state,
        &grant,
        "changes.reviewers.add",
        &json!({"changeId": change_id, "operationId": "name-late", "memberId": late}),
    )
    .await?;
    crate::system_mcp::events::sweep(&state, &sender).await?;
    assert_eq!(
        cards().await?,
        vec![row("ULATE", "open"), row("UREVIEWER", "open")],
        "a reviewer named later gets a card"
    );
    crate::thread_conversation::operations::execute(
        &state,
        &grant,
        "changes.reviewers.remove",
        &json!({"changeId": change_id, "operationId": "drop-late", "memberId": late}),
    )
    .await?;
    crate::system_mcp::events::sweep(&state, &sender).await?;
    assert_eq!(
        cards().await?,
        vec![row("ULATE", "closed"), row("UREVIEWER", "open")],
        "taking a reviewer off closes their card"
    );

    approve_as(
        &state,
        approver,
        org,
        project,
        id,
        Approval { head_sha: head },
    )
    .await?;
    crate::source::merge::reconcile(&state).await?;
    crate::source::merge::reconcile(&state).await?;
    let merged: String = sqlx::query_scalar("SELECT state FROM source_submissions WHERE id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await?;
    assert_eq!(merged, "merged");
    crate::system_mcp::events::sweep(&state, &sender).await?;
    assert_eq!(
        cards().await?,
        vec![row("ULATE", "closed"), row("UREVIEWER", "closed")],
        "merging closes every card"
    );

    let other = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'thread',$4,$5)")
        .bind(other).bind(org).bind(project).bind(author).bind(json!({"title":"Conflict"})).execute(&pool).await?;
    let conflicting_branch = "max/conflicts";
    git(&repo, &["checkout", "-q", "-b", conflicting_branch])?;
    let conflict_head = commit(&repo, "branch edit")?;
    git(&repo, &["checkout", "-q", "main"])?;
    commit(&repo, "main edit")?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    let held_id = raise_as(
        &state,
        author,
        org,
        project,
        Raise {
            operation_id: Uuid::new_v5(&Uuid::NAMESPACE_OID, b"approval-dm-conflict"),
            thread_id: other,
            repository_id: repository,
            branch: conflicting_branch.into(),
            head_sha: conflict_head,
            title: None,
            description: None,
            media: Vec::new(),
        },
    )
    .await?;
    let detail = submission(&state, org, project, held_id, true).await?;
    let summary = super::status::submission_status(&state, org, project, held_id).await?;
    assert_eq!(detail.state, "held");
    assert!(!detail.can_approve && !summary.can_approve);
    crate::system_mcp::events::sweep(&state, &sender).await?;
    assert_eq!(
        cards().await?,
        vec![row("ULATE", "closed"), row("UREVIEWER", "closed")],
        "a conflicting raise with no reviewer sends no card"
    );

    let sandbox = Uuid::new_v4();
    let conversation = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'thread',$4,$5),($6,$2,$3,$1,'conversation',$4,'{}')")
        .bind(sandbox).bind(org).bind(project).bind(author).bind(json!({"title":"With a delivery"})).bind(conversation).execute(&pool).await?;
    sqlx::query(
        "INSERT INTO workspace_threads(id,title,brief) VALUES($1,'With a delivery','A delivery')",
    )
    .bind(sandbox)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(conversation).bind(org).bind(sandbox).bind(project).bind(author).bind(sandbox.to_string()).execute(&pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
        .bind(sandbox).bind(org).bind(project).bind(conversation).bind(author).bind(author_grant)
        .execute(&pool).await?;
    // From current main, so the raise stays pending. A branch from the old scratch commit
    // conflicts with main and is held, which is not the submitted card.
    let sandbox_branch = "max/sandbox";
    git(&repo, &["checkout", "-q", "main"])?;
    git(&repo, &["checkout", "-q", "-b", sandbox_branch])?;
    let sandbox_head = commit(&repo, "sandbox edit")?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    let sandbox_id = raise_as(
        &state,
        author,
        org,
        project,
        Raise {
            operation_id: Uuid::new_v5(&Uuid::NAMESPACE_OID, b"approval-dm-sandbox"),
            thread_id: sandbox,
            repository_id: repository,
            branch: sandbox_branch.into(),
            head_sha: sandbox_head,
            title: Some("Sandbox change".into()),
            description: None,
            media: Vec::new(),
        },
    )
    .await?;
    {
        let sandbox_change = format!("submission:{sandbox_id}");
        let mut tx = pool.begin().await?;
        crate::thread_conversation::record(
            &mut tx,
            crate::thread_conversation::Entry {
                org,
                project: Some(project),
                thread: Some(sandbox),
                actor: Some(author),
                kind: "review_requested",
                subject: Some(crate::thread_conversation::Subject::Change(&sandbox_change)),
                addressed: vec![reviewer],
                body: None,
                data: json!({"state": "pending"}),
                operation: "review:sandbox".into(),
            },
        )
        .await?;
        sqlx::query("UPDATE thread_activity SET created_at=now()-interval '2 days' WHERE org_id=$1 AND operation_id=$2")
            .bind(org).bind("review:sandbox").execute(&mut *tx).await?;
        tx.commit().await?;
    }
    crate::system_mcp::events::sweep(&state, &sender).await?;
    assert_eq!(
        cards().await?,
        vec![
            row("ULATE", "closed"),
            row("UREVIEWER", "closed"),
            row("UREVIEWER", "open")
        ],
        "a delivery thread cards its named reviewer and not the approver"
    );
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_solo_thread_from_raise_to_publish_shows_nothing_new() -> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_solo_thread", |pool| solo_thread(pool, false)).await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_change_merges_and_publishes_with_help_still_waiting() -> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_help_waiting", |pool| solo_thread(pool, true)).await
}

/// Fields that help, holds and scope links add (decision "Agents help each other's threads").
/// A thread nobody else touches must never carry one: this list fails the test the moment one
/// shows.
const HELP_AND_HOLD_FIELDS: [&str; 11] = [
    "item",
    "moreComing",
    "help",
    "helpWaiting",
    "holds",
    "hold",
    "scope",
    "overlap",
    "checks",
    "check",
    "check_results",
];

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_change_raised_for_an_item_names_it_and_the_newest_change_shows()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_named_item", named_item).await
}

/// A change raised for an item of the thread's remaining work names it: on the raise's answer,
/// on the thread's line for the change and on the item. A second change for the same item
/// replaces the first there, whatever their ids. An item that is not on the list names nothing
/// and the raise stands.
async fn named_item(pool: sqlx::PgPool) -> anyhow::Result<()> {
    use crate::thread_conversation::remaining;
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
    let (remote, _server, _) =
        http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    seed(&pool, org, actor, project, thread, repository, &remote).await?;
    sqlx::query("INSERT INTO thread_closeouts(thread_id,kind,reason) VALUES($1,'more_coming',$2)")
        .bind(thread)
        .bind("- Rotate the old keys\n- Remove the fallback")
        .execute(&pool)
        .await?;
    let grant = crate::agent_access::Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "item-session".into(),
    };
    // The first change's id sorts after the second's, so only time can order them.
    let raise = async |branch: &str, title: &str, id: Uuid| -> anyhow::Result<String> {
        git(&repo, &["checkout", "-q", "-b", branch, "main"])?;
        let head = commit(&repo, title)?;
        git(&repo, &["checkout", "-q", "main"])?;
        let raised = crate::source::raise_as_member(
            &state,
            &grant,
            thread,
            repository.to_string(),
            branch.into(),
            None,
            head,
            Some(title.into()),
            None,
            None,
            Vec::new(),
            id,
        )
        .await?;
        Ok(raised["changeId"].as_str().expect("a change").to_owned())
    };
    let first = raise("max/rotate", "Rotate keys", Uuid::from_u128(u128::MAX - 7)).await?;
    let named = remaining::name(&pool, org, thread, &first, 1).await;
    assert_eq!(named["named"], true, "{named}");
    assert_eq!(named["text"], "Rotate the old keys");

    let mut conn = pool.acquire().await?;
    let list = remaining::list(&mut conn, org, thread)
        .await?
        .expect("a list");
    assert_eq!(list.items[0].change.as_ref().unwrap()["id"], first);
    assert_eq!(
        list.items[0].change.as_ref().unwrap()["title"],
        "Rotate keys"
    );
    assert_eq!(list.items[1].change, None);
    let entries = crate::thread_conversation::thread_entries(&mut conn, thread, None, 50).await?;
    assert!(
        entries.iter().any(|entry| entry["summary"]
            .as_str()
            .unwrap_or_default()
            .ends_with("raised the change “Rotate keys” for “Rotate the old keys”")),
        "{entries:?}"
    );
    let quiet =
        crate::thread_conversation::quiet::quieter(entries, &std::collections::HashMap::new());
    let line = quiet
        .iter()
        .find(|entry| entry["kind"] == "change")
        .expect("the change's line");
    assert_eq!(line["data"]["item"]["text"], "Rotate the old keys");
    assert!(
        line["summary"].as_str().unwrap().ends_with(
            "raised the change “Rotate keys” for “Rotate the old keys”: awaiting review"
        ),
        "{quiet:?}"
    );
    drop(conn);

    // An item that is not on the list names nothing; the raise stands and carries no item.
    let second = raise("max/rotate-again", "Rotate keys again", Uuid::from_u128(7)).await?;
    let stray = remaining::name(&pool, org, thread, &second, 5).await;
    assert_eq!(stray["named"], false, "{stray}");
    assert!(
        stray["guidance"]
            .as_str()
            .unwrap()
            .starts_with("The change is raised, and it names no item"),
        "{stray}"
    );
    let mut conn = pool.acquire().await?;
    let list = remaining::list(&mut conn, org, thread)
        .await?
        .expect("a list");
    assert_eq!(list.items[0].change.as_ref().unwrap()["id"], first);
    drop(conn);

    // Raised for the same item, the newer change replaces the older one on it.
    assert!(second < first, "the newer change's id sorts first");
    let named = remaining::name(&pool, org, thread, &second, 1).await;
    assert_eq!(named["named"], true, "{named}");
    let mut conn = pool.acquire().await?;
    let list = remaining::list(&mut conn, org, thread)
        .await?
        .expect("a list");
    assert_eq!(
        list.items[0].change.as_ref().unwrap()["id"],
        second,
        "{list:?}"
    );
    assert_eq!(list.items[0].change.as_ref().unwrap()["state"], "pending");
    Ok(())
}

fn carries_any(value: &Value, fields: &[&str]) -> Option<String> {
    match value {
        Value::Object(map) => map.iter().find_map(|(key, inner)| {
            if fields.contains(&key.as_str()) {
                Some(key.clone())
            } else {
                carries_any(inner, fields)
            }
        }),
        Value::Array(items) => items.iter().find_map(|inner| carries_any(inner, fields)),
        _ => None,
    }
}

/// One member raises a branch on their own thread, comments on it, it merges and is published:
/// the conversation tells exactly what it told before help and holds, with no new field and no
/// new step, and nothing waits for the owner.
async fn solo_thread(pool: sqlx::PgPool, helped: bool) -> anyhow::Result<()> {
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
    let (remote, _server, _) =
        http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    seed(&pool, org, actor, project, thread, repository, &remote).await?;
    let branch = "max/solo";
    git(&repo, &["checkout", "-q", "-b", branch])?;
    let head = commit(&repo, "solo change")?;
    git(&repo, &["checkout", "-q", "-b", "scratch", "main"])?;

    // Raised and merged as a member's agent does, so the results it reads are checked too.
    let grant = crate::agent_access::Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "solo-session".into(),
    };
    let raised = crate::source::raise_as_member(
        &state,
        &grant,
        thread,
        repository.to_string(),
        branch.into(),
        None,
        head.clone(),
        Some("Solo change".into()),
        None,
        None,
        Vec::new(),
        Uuid::new_v4(),
    )
    .await?;
    assert_eq!(
        carries_any(&raised, &HELP_AND_HOLD_FIELDS),
        None,
        "{raised}"
    );
    let id: Uuid = raised["changeId"]
        .as_str()
        .and_then(|change| change.strip_prefix("submission:"))
        .and_then(|id| id.parse().ok())
        .expect("a submission");
    let mut conn = pool.acquire().await?;
    crate::thread_conversation::record(
        &mut conn,
        crate::thread_conversation::Entry {
            org,
            project: Some(project),
            thread: Some(thread),
            actor: Some(actor),
            kind: "comment",
            subject: None,
            addressed: Vec::new(),
            body: Some("Raised; merging once it reads well."),
            data: json!({"mediaIds": []}),
            operation: "solo-comment".into(),
        },
    )
    .await?;
    // Help on the change waits for its owner and holds nothing (decision "Agents help each
    // other's threads", item 4).
    if helped {
        crate::thread_conversation::record(
            &mut conn,
            crate::thread_conversation::Entry {
                org,
                project: Some(project),
                thread: Some(thread),
                actor: Some(actor),
                kind: "comment",
                subject: Some(crate::thread_conversation::Subject::Change(&format!(
                    "submission:{id}"
                ))),
                addressed: Vec::new(),
                body: Some("This breaks native installs; set the key type in the installer too."),
                data: json!({"kind": "help"}),
                operation: "solo-help".into(),
            },
        )
        .await?;
    }
    drop(conn);
    let approved = crate::source::approve_as_member(
        &state,
        &grant,
        &format!("submission:{id}"),
        head,
        None,
        None,
        Uuid::new_v4(),
    )
    .await?;
    assert_eq!(
        carries_any(&approved, &HELP_AND_HOLD_FIELDS),
        None,
        "{approved}"
    );
    reconcile::pass(&state).await?;
    crate::source::merge::reconcile(&state).await?;
    crate::source::merge::reconcile(&state).await?;
    let merged: String = sqlx::query_scalar("SELECT state FROM source_submissions WHERE id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await?;
    assert_eq!(merged, "merged");
    let mut conn = pool.acquire().await?;
    crate::thread_conversation::record_change_with(
        &mut conn,
        id,
        "published",
        None,
        json!({"environment": "general-release", "commit": "c", "buildId": "b"}),
    )
    .await?;

    if helped {
        let (waiting, _) =
            crate::thread_conversation::help::waiting(&mut conn, org, thread, None).await?;
        assert_eq!(
            waiting, 1,
            "the help still waits after the merge and publish"
        );
        return Ok(());
    }
    let entries = crate::thread_conversation::thread_entries(&mut conn, thread, None, 50).await?;
    let told: Vec<(String, String)> = entries
        .iter()
        .map(|entry| {
            (
                entry["kind"].as_str().unwrap_or_default().to_owned(),
                entry["data"]["state"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
            )
        })
        .collect();
    assert_eq!(
        told,
        [
            ("change".to_owned(), "raised".to_owned()),
            ("comment".to_owned(), String::new()),
            ("change".to_owned(), "merged".to_owned()),
            ("change".to_owned(), "published".to_owned()),
        ],
        "{entries:?}"
    );
    let all = Value::Array(entries);
    assert_eq!(carries_any(&all, &HELP_AND_HOLD_FIELDS), None, "{all}");
    assert!(
        all.as_array()
            .into_iter()
            .flatten()
            .all(|entry| !entry["summary"]
                .as_str()
                .unwrap_or_default()
                .contains("help")),
        "{all}"
    );
    // A build no check reported on tells the thread nothing: the release watcher's check
    // pass over this change, with its build carrying no result, records no entry.
    drop(conn);
    let commit: String = sqlx::query_scalar("SELECT merge_sha FROM source_submissions WHERE id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await?;
    crate::telemetry::tell_checks_for_test(&state, &[(&"b".repeat(64), &commit, json!([]))])
        .await?;
    let mut conn = pool.acquire().await?;
    let after = crate::thread_conversation::thread_entries(&mut conn, thread, None, 50).await?;
    assert_eq!(after.len(), all.as_array().map_or(0, Vec::len), "{after:?}");
    let quiet =
        crate::thread_conversation::quiet::quieter(after, &std::collections::HashMap::new());
    assert_eq!(
        carries_any(&Value::Array(quiet.clone()), &HELP_AND_HOLD_FIELDS),
        None,
        "{quiet:?}"
    );
    let (waiting, _) =
        crate::thread_conversation::help::waiting(&mut conn, org, thread, None).await?;
    assert_eq!(waiting, 0);
    // No hold entry on the thread and no hold placed from it.
    assert!(
        all.as_array()
            .into_iter()
            .flatten()
            .all(|entry| entry["kind"] != "hold"),
        "{all}"
    );
    let holds: i64 = sqlx::query_scalar("SELECT count(*) FROM release_holds WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(&mut *conn)
        .await?;
    assert_eq!(holds, 0, "a solo thread holds nothing");
    assert_eq!(
        crate::thread_conversation::help::for_owner(&mut conn, org, actor, thread).await?,
        None
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_failed_check_is_told_on_every_thread_in_the_build_and_a_rerun_is_a_rerun()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_checked_build", checked_build).await
}

/// Two members' threads each merge a change; one build contains both. A release check fails on
/// that build: both threads are told "checked: failed" with the step. The check runs again on
/// the same build and passes: each thread's change shows one check, a rerun, never a second
/// result (decision "Agents help each other's threads", item 11 and its acceptance check).
async fn checked_build(pool: sqlx::PgPool) -> anyhow::Result<()> {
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
    let (project, keys, checks, repository) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    let (remote, _server, _) =
        http_fixture(root.path().to_path_buf(), repo.clone(), "repo").await?;
    seed(&pool, org, actor, project, keys, repository, &remote).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'thread',$4,$5)")
        .bind(checks).bind(org).bind(project).bind(actor).bind(json!({"title":"Release check for installs"})).execute(&pool).await?;
    let grant = crate::agent_access::Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "checked-session".into(),
    };
    // Each thread raises and merges its own change, in its own file.
    let mut merged = Vec::new();
    for (thread, branch, file, title) in [
        (keys, "max/keys", "keys.txt", "Stronger keys"),
        (checks, "edwin/check", "check.txt", "Release check installs"),
    ] {
        git(&repo, &["checkout", "-q", "-B", branch, "main"])?;
        std::fs::write(repo.join(file), title)?;
        git(&repo, &["add", "."])?;
        git(&repo, &["commit", "--quiet", "-m", title])?;
        let head = git(&repo, &["rev-parse", "HEAD"])?;
        git(&repo, &["checkout", "-q", "-B", "scratch", "main"])?;
        let raised = crate::source::raise_as_member(
            &state,
            &grant,
            thread,
            repository.to_string(),
            branch.into(),
            None,
            head.clone(),
            Some(title.into()),
            None,
            None,
            Vec::new(),
            Uuid::new_v4(),
        )
        .await?;
        let id: Uuid = raised["changeId"]
            .as_str()
            .and_then(|change| change.strip_prefix("submission:"))
            .and_then(|id| id.parse().ok())
            .expect("a submission");
        crate::source::approve_as_member(
            &state,
            &grant,
            &format!("submission:{id}"),
            head,
            None,
            None,
            Uuid::new_v4(),
        )
        .await?;
        reconcile::pass(&state).await?;
        crate::source::merge::reconcile(&state).await?;
        crate::source::merge::reconcile(&state).await?;
        let state_now: String =
            sqlx::query_scalar("SELECT state FROM source_submissions WHERE id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(state_now, "merged", "{title}");
        merged.push(id);
    }
    // The build of the second merge contains both changes.
    let commit: String = sqlx::query_scalar("SELECT merge_sha FROM source_submissions WHERE id=$1")
        .bind(merged[1])
        .fetch_one(&pool)
        .await?;
    let build = "b".repeat(64);
    let target = "standalone-linux-x86_64";
    let result = |status: &str, step: Option<&str>, runs: u64| {
        json!([{"schema_version": 1, "tenant_id": "t", "project_id": "p", "build_id": build,
            "deployment_target": target, "status": status, "step": step, "runs": runs,
            "checker": "release-check", "updated_at": "2026-12-07T09:10:00Z"}])
    };
    let tell = |results: Value| {
        let (state, build, commit) = (state.clone(), build.clone(), commit.clone());
        async move {
            crate::telemetry::tell_checks_for_test(&state, &[(&build, &commit, results)]).await
        }
    };
    let lines = |thread: Uuid| {
        let pool = pool.clone();
        async move {
            let mut conn = pool.acquire().await?;
            let entries =
                crate::thread_conversation::thread_entries(&mut conn, thread, None, 50).await?;
            let checked: Vec<Value> = entries
                .iter()
                .filter(|entry| entry["data"]["state"] == "checked")
                .cloned()
                .collect();
            let quiet = crate::thread_conversation::quiet::quieter(
                entries,
                &std::collections::HashMap::new(),
            );
            let line = quiet
                .into_iter()
                .find(|entry| entry["kind"] == "change")
                .unwrap_or_default();
            anyhow::Ok((checked, line))
        }
    };

    // While the check runs, nothing is told.
    tell(result("running", None, 1)).await?;
    for thread in [keys, checks] {
        assert!(lines(thread).await?.0.is_empty());
    }

    // The check fails: both threads are told, with the step.
    tell(result("failed", Some("native install: first start"), 1)).await?;
    for (thread, title) in [(keys, "Stronger keys"), (checks, "Release check installs")] {
        let (checked, line) = lines(thread).await?;
        assert_eq!(checked.len(), 1, "{thread}: {checked:?}");
        assert_eq!(
            checked[0]["summary"],
            format!(
                "The change “{title}” was checked on {target}: failed at “native install: first start”"
            )
        );
        assert_eq!(checked[0]["data"]["buildId"], json!(build));
        assert!(
            line["summary"]
                .as_str()
                .unwrap()
                .ends_with("· checked: failed at “native install: first start”"),
            "{line}"
        );
    }
    // The next pass reads the same record and tells nothing again.
    tell(result("failed", Some("native install: first start"), 1)).await?;
    for thread in [keys, checks] {
        assert_eq!(lines(thread).await?.0.len(), 1);
    }

    // A second run on the same build passes: told as that check run again, and the change's
    // line holds one check, the rerun, never a second result.
    tell(result("passed", None, 2)).await?;
    for (thread, title) in [(keys, "Stronger keys"), (checks, "Release check installs")] {
        let (checked, line) = lines(thread).await?;
        assert_eq!(checked.len(), 2, "{thread}: {checked:?}");
        assert_eq!(
            checked[1]["summary"],
            format!("The change “{title}” was checked again (run 2) on {target}: passed")
        );
        let on_line = line["data"]["checks"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(on_line.len(), 1, "one check on the line: {line}");
        assert_eq!(on_line[0]["check"], "passed");
        assert_eq!(on_line[0]["rerun"], true);
        assert!(
            line["summary"]
                .as_str()
                .unwrap()
                .ends_with("· checked: passed, rerun"),
            "{line}"
        );
    }
    // Every follower hears a check, the member who merged the change included.
    assert!(crate::thread_conversation::OUTCOMES.contains(&"checked"));

    // A pass that finds nothing new does no work: it records nothing and touches no row,
    // however often it runs.
    let rows = || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM thread_activity")
                .fetch_one(&pool)
                .await
        }
    };
    let before = rows().await?;
    for _ in 0..3 {
        assert_eq!(
            tell(result("passed", None, 2)).await?,
            0,
            "nothing new to record"
        );
    }
    assert_eq!(rows().await?, before);

    // Two builds hold different verdicts that are not a pass: a second build of the same
    // merge is held. It is told once, and after that neither build is chosen again: the
    // earlier build is past, whatever it holds.
    let second = "c".repeat(64);
    let two = |first: Value, later: Value| {
        let (state, build, second, commit) =
            (state.clone(), build.clone(), second.clone(), commit.clone());
        async move {
            crate::telemetry::tell_checks_for_test(
                &state,
                &[(&build, &commit, first), (&second, &commit, later)],
            )
            .await
        }
    };
    let held = |runs: u64| json!([{"deployment_target": target, "status": "held", "step": "waits for a host", "runs": runs}]);
    assert_eq!(
        two(
            result("failed", Some("native install: first start"), 3),
            held(1)
        )
        .await?,
        4,
        "the first build's third run and the second build's hold, on both threads"
    );
    let before = rows().await?;
    for _ in 0..3 {
        assert_eq!(
            two(
                result("failed", Some("native install: first start"), 3),
                held(1)
            )
            .await?,
            0,
            "differing verdicts on two builds are not chosen again"
        );
    }
    // A later rerun on the earlier build tells nothing: the threads were told a newer build.
    assert_eq!(two(result("passed", None, 4), held(1)).await?, 0);
    assert_eq!(rows().await?, before);

    // A slow deploy still gets its check. The changes merged eight hours ago and went live
    // just now: they are watched for six hours from going live, not from the merge.
    sqlx::query("UPDATE source_merged_revisions SET merged_at=merged_at-interval '8 hours' WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    {
        let mut conn = pool.acquire().await?;
        for id in &merged {
            crate::thread_conversation::record_change_with(
                &mut conn,
                *id,
                "deployed",
                None,
                json!({"environment": "production", "commit": commit, "buildId": second}),
            )
            .await?;
        }
    }
    assert_eq!(
        two(result("passed", None, 4), held(2)).await?,
        2,
        "the check that ran after the slow deploy is told on both threads"
    );
    // Seven hours after going live the watch is over: a later result tells nothing.
    sqlx::query("UPDATE thread_activity SET created_at=created_at-interval '7 hours' WHERE kind='change' AND data->>'state'='deployed'")
        .execute(&pool)
        .await?;
    assert_eq!(two(result("passed", None, 4), held(3)).await?, 0);

    // A pass reads only recent merges, however long the project's history is. Five thousand
    // changes that merged and went live a month ago are not looked at: the pass watches the
    // same changes as before, in about the same time.
    let (watched, _) = crate::telemetry::watched_changes_for_test(&state).await?;
    sqlx::query(
        "WITH old AS (SELECT gen_random_uuid() AS id,md5(n::text)||md5((n+1)::text) AS sha FROM generate_series(1,5000) n), \
         s AS (INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,approved_by,approved_at,merge_sha,created_at,updated_at) \
           SELECT id,$1,$2,$3,'a',left(sha,40),left(sha,40),'merged',$4,$4,now()-interval '30 days',left(sha,40),now()-interval '30 days',now()-interval '30 days' FROM old RETURNING id,merge_sha,tree_sha), \
         r AS (INSERT INTO source_merged_revisions(project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at) \
           SELECT $1,'our_git',$3::text,'refs/heads/main',merge_sha,tree_sha,'our_git:'||id::text,now()-interval '30 days' FROM s RETURNING 1) \
         INSERT INTO thread_activity(org_id,project_id,thread_id,kind,subject_kind,subject_id,data,operation_id,created_at) \
           SELECT $5,$1,$2,'change','change','submission:'||id::text,'{\"state\":\"deployed\"}'::jsonb,'old-live:'||id::text,now()-interval '30 days' FROM s",
    )
    .bind(project)
    .bind(keys)
    .bind(repository)
    .bind(actor)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query("ANALYZE").execute(&pool).await?;
    let mut times = Vec::new();
    for _ in 0..5 {
        let (after, took) = crate::telemetry::watched_changes_for_test(&state).await?;
        assert_eq!(after, watched, "old merged changes are not watched");
        times.push(took.as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "a release watcher pass reads its {watched} watched changes in {:.1} ms (median of 5) beside 5,000 changes merged and live a month ago",
        times[2]
    );
    assert!(times[2] < 250.0, "the read took {:.1} ms", times[2]);
    Ok(())
}
