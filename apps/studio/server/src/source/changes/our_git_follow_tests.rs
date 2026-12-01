//! A change raised from a member's branch follows that branch: a fast-forward and a force
//! push each move the same change to the new head once, drop an approval of the earlier head
//! and tell the thread; an approval of the earlier head is refused with the head to approve;
//! a deleted branch leaves the change where it was.
use super::integration_tests::{commit, git, http_fixture};
use super::raise_tests::seed;
use super::*;
use crate::source::{
    raise::{Raise, raise_as},
    submissions::{Approval, approve_as},
};

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_raised_change_follows_its_branch_through_a_fast_forward_and_a_force_push()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("changes_follow_branch", exercise).await
}

/// The change's `updated` entries on its thread: the head each moved to, and whether that
/// push rewrote history.
async fn moves(pool: &sqlx::PgPool, id: Uuid) -> anyhow::Result<Vec<(String, bool)>> {
    Ok(sqlx::query_as("SELECT data->>'headSha',(data->>'rewritten')::boolean FROM thread_activity WHERE subject_kind='change' AND subject_id=$1 AND data->>'state'='updated' ORDER BY created_at")
        .bind(format!("submission:{id}"))
        .fetch_all(pool)
        .await?)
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
    let branch = "max/follow-me";
    git(&repo, &["checkout", "-q", "-b", branch])?;
    let first = commit(&repo, "first change")?;
    git(&repo, &["checkout", "-q", "-b", "scratch", "main"])?;
    let raise = |key: &str, branch: &str, head: &str| Raise {
        operation_id: Uuid::new_v5(&Uuid::NAMESPACE_OID, key.as_bytes()),
        thread_id: thread,
        repository_id: repository,
        branch: branch.into(),
        head_sha: head.into(),
        title: Some("Follow the branch".into()),
        description: Some("What changed, why, how it was checked.".into()),
        media: Vec::new(),
    };
    let id = raise_as(&state, actor, org, project, raise("f1", branch, &first)).await?;
    // An approval recorded at the first head, as a held change keeps one until it merges.
    sqlx::query("UPDATE source_submissions SET approved_by=$2,approved_at=now() WHERE id=$1")
        .bind(id)
        .bind(actor)
        .execute(&pool)
        .await?;

    // A fast-forward: the Source worker's pass moves the same change to the new head, once.
    git(&repo, &["checkout", "-q", branch])?;
    let second = commit(&repo, "second change")?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    reconcile::pass(&state).await?;
    reconcile::pass(&state).await?;
    let (status, head, approved, description): (String, String, Option<Uuid>, Option<String>) =
        sqlx::query_as(
            "SELECT state,head_sha,approved_by,description FROM source_submissions WHERE id=$1",
        )
        .bind(id)
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        (status.as_str(), head.as_str(), approved),
        ("pending", second.as_str(), None),
        "the change follows the branch and drops the approval of the earlier head"
    );
    assert_eq!(
        description.as_deref(),
        Some("What changed, why, how it was checked.")
    );
    assert_eq!(moves(&pool, id).await?, [(second.clone(), false)]);
    let change = submission(&state, org, project, id, true).await?;
    assert_eq!(
        change.title, "Follow the branch",
        "the raiser's title stays"
    );
    assert!(change.blockers.is_empty(), "{:?}", change.blockers);
    assert!(change.can_approve);
    assert!(
        change
            .diff
            .as_deref()
            .is_some_and(|diff| diff.contains("second change")),
        "the diff is read at the new head"
    );
    let earlier = change.previous_heads.clone().unwrap_or_default();
    assert_eq!(earlier.len(), 1);
    assert_eq!(earlier[0]["headSha"], first.as_str());
    assert_eq!(earlier[0]["rewritten"], false);

    // Approving the head it moved past is refused, with the head to approve now.
    let refusal = approve_as(
        &state,
        actor,
        org,
        project,
        id,
        Approval {
            head_sha: first.clone(),
        },
    )
    .await;
    match refusal {
        Err(AppError::ConflictWithRecovery { message, .. }) => {
            assert_eq!(
                message,
                format!("{branch} moved to {second}. Approve that head.")
            )
        }
        other => panic!("expected the moved-on refusal, got {other:?}"),
    }

    // A force push that rewrites the branch: a read follows it, and says history was rewritten.
    git(&repo, &["checkout", "-q", branch])?;
    git(&repo, &["reset", "-q", "--hard", "main"])?;
    let third = commit(&repo, "rewritten change")?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    let change = submission(&state, org, project, id, true).await?;
    assert_eq!(change.head_sha, third);
    assert_eq!(change.state, "pending");
    assert!(change.blockers.is_empty(), "{:?}", change.blockers);
    assert_eq!(
        moves(&pool, id).await?,
        [(second.clone(), false), (third.clone(), true)]
    );
    let earlier = change.previous_heads.clone().unwrap_or_default();
    assert_eq!(
        earlier
            .iter()
            .map(|head| (
                head["headSha"].as_str().unwrap_or_default(),
                head["rewritten"] == true
            ))
            .collect::<Vec<_>>(),
        [(first.as_str(), false), (second.as_str(), true)]
    );

    // Approving the new head merges it.
    approve_as(
        &state,
        actor,
        org,
        project,
        id,
        Approval {
            head_sha: third.clone(),
        },
    )
    .await?;
    crate::source::merge::reconcile(&state).await?;
    crate::source::merge::reconcile(&state).await?;
    let merged: String = sqlx::query_scalar("SELECT state FROM source_submissions WHERE id=$1")
        .bind(id)
        .fetch_one(&pool)
        .await?;
    assert_eq!(merged, "merged");
    git(&repo, &["merge-base", "--is-ancestor", &third, "main"])?;

    // A deleted branch leaves its change where it was.
    git(&repo, &["checkout", "-q", "-b", "max/gone", "main"])?;
    let gone_head = commit(&repo, "gone change")?;
    git(&repo, &["checkout", "-q", "scratch"])?;
    let gone = raise_as(
        &state,
        actor,
        org,
        project,
        raise("f2", "max/gone", &gone_head),
    )
    .await?;
    git(&repo, &["branch", "-D", "max/gone"])?;
    reconcile::pass(&state).await?;
    let (status, head): (String, String) =
        sqlx::query_as("SELECT state,head_sha FROM source_submissions WHERE id=$1")
            .bind(gone)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        (status.as_str(), head.as_str()),
        ("pending", gone_head.as_str())
    );
    assert!(moves(&pool, gone).await?.is_empty());
    server.abort();
    Ok(())
}
