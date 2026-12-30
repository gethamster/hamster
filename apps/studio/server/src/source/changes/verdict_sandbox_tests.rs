//! A queued check whose thread has no sandbox left ends with its reason. It asks for no new
//! sandbox, because Studio places none for completed work.
use super::Fixture;
use crate::error::AppError;
use crate::source::changes::verdict_refresh::{NO_SANDBOX, Queued, queue_current, queue_merge};
use crate::source::changes::{
    RefreshInput, detail_serialized, refresh_verdict, verdict_blocks_merge,
};
use crate::team_work::minion::{idle_one, lifecycle_action};
use crate::team_work::preview::SANDBOX_GONE;
use serde_json::json;
use std::time::Duration;
use uuid::Uuid;

/// A thread's environment: its phase, sandbox and wake.
type Environment = (String, Option<String>, bool);

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_check_without_a_sandbox_fails_with_its_reason() -> anyhow::Result<()> {
    studio_db::test_util::isolated("verdict_no_sandbox", deleted_sandbox).await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_checks_stranded_by_an_earlier_studio_end_once() -> anyhow::Result<()> {
    studio_db::test_util::isolated("verdict_stranded", stranded).await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_check_waits_as_long_as_its_wake() -> anyhow::Result<()> {
    studio_db::test_util::isolated("verdict_long_wake", long_wake).await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_check_ends_when_its_wake_finds_the_sandbox_gone() -> anyhow::Result<()> {
    studio_db::test_util::isolated("verdict_wake_gone", wake_finds_it_gone).await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_trying_again_never_waits_long_for_a_held_environment() -> anyhow::Result<()> {
    studio_db::test_util::isolated("verdict_held_retry", held_environment).await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_check_that_keeps_failing_lets_its_sandbox_sleep() -> anyhow::Result<()> {
    studio_db::test_util::isolated("verdict_rests", rests).await
}

/// The change's check failed three times for one cause. Main moves again: no sandbox wakes,
/// the change shows the check as unavailable with its cause and stays blocked as before. A
/// person who tries again wakes the sandbox at once.
async fn rests(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    let (thread, id, head) = fixture.review("rests.md", "suspended", true).await?;
    fixture.verdict_mode("enforce").await?;
    fixture.waiting_check(id, &head).await?;
    sqlx::query("UPDATE verdict_refresh_jobs SET failure='Cause.',repeated_failure='Cause.',repeated_count=3,repeated_at=now() WHERE submission_id=$1")
        .bind(id).execute(&pool).await?;
    let merged = "c".repeat(40);
    let moved = |to: String| {
        let pool = pool.clone();
        async move {
            sqlx::query("UPDATE source_submissions SET head_sha=$2 WHERE id=$1")
                .bind(id)
                .bind(to)
                .execute(&pool)
                .await
        }
    };
    moved(merged.clone()).await?;
    let mut tx = pool.begin().await?;
    assert_eq!(queue_merge(&mut tx, id, &head).await?, Queued::Rests);
    tx.commit().await?;
    assert!(!fixture.environment(thread).await?.2, "no wake is asked");
    let (at, why) = fixture.job(id).await?;
    assert_eq!(at, merged);
    let why = why.unwrap_or_default();
    assert!(
        why.starts_with("This check failed 3 times for the same reason."),
        "{why}"
    );
    assert!(why.ends_with("Cause."), "{why}");
    assert!(
        fixture.blocks(id, &merged).await?,
        "the merge rule is as before"
    );

    moved(head.clone()).await?;
    sqlx::query("UPDATE verdict_refresh_jobs SET desired_head=$2 WHERE submission_id=$1")
        .bind(id)
        .bind(&head)
        .execute(&pool)
        .await?;
    let shown = fixture.shown(id).await?;
    assert_eq!(shown["verdict"], "unavailable", "{shown}");
    assert!(shown.to_string().contains("failed 3 times"), "{shown}");
    fixture.try_again(id, &head).await?;
    assert!(fixture.environment(thread).await?.2, "the sandbox wakes");
    assert_eq!(fixture.job(id).await?, (head, None));
    fixture.server.abort();
    Ok(())
}

impl Fixture {
    /// A completed thread with a pending review and a trusted contract. Its environment is in
    /// `phase`, and names a sandbox only when `sandbox` says so.
    async fn review(
        &self,
        name: &str,
        phase: &str,
        sandbox: bool,
    ) -> anyhow::Result<(Uuid, Uuid, String)> {
        let (thread, head) = self.thread(name).await?;
        let id = self.submit(thread, &head, "pending").await?;
        self.frozen(thread, &"a".repeat(64)).await?;
        sqlx::query("UPDATE team_delivery_environments SET phase=$2,sandbox_id=CASE WHEN $3 THEN sandbox_id END,sandbox_name=CASE WHEN $3 THEN sandbox_name END WHERE thread_id=$1")
            .bind(thread).bind(phase).bind(sandbox).execute(&self.pool).await?;
        Ok((thread, id, head))
    }

    async fn environment(&self, thread: Uuid) -> anyhow::Result<Environment> {
        Ok(sqlx::query_as("SELECT phase,sandbox_id,wake_requested_at IS NOT NULL FROM team_delivery_environments WHERE thread_id=$1")
            .bind(thread).fetch_one(&self.pool).await?)
    }

    /// The head a change's check is for, and why it failed.
    async fn job(&self, id: Uuid) -> anyhow::Result<(String, Option<String>)> {
        Ok(sqlx::query_as(
            "SELECT desired_head,failure FROM verdict_refresh_jobs WHERE submission_id=$1",
        )
        .bind(id)
        .fetch_one(&self.pool)
        .await?)
    }

    async fn queue(&self, id: Uuid) -> anyhow::Result<Queued> {
        let mut tx = self.pool.begin().await?;
        let queued = queue_current(&mut tx, id, false).await?;
        tx.commit().await?;
        Ok(queued)
    }

    /// A check that waits, as an earlier Studio left it.
    async fn waiting_check(&self, id: Uuid, head: &str) -> anyhow::Result<()> {
        sqlx::query("INSERT INTO verdict_refresh_jobs(submission_id,desired_head,freeze_id) VALUES($1,$2,'scope-freeze:' || repeat('a',64))")
            .bind(id).bind(head).execute(&self.pool).await?;
        Ok(())
    }

    async fn try_again(&self, id: Uuid, head: &str) -> crate::error::AppResult<serde_json::Value> {
        refresh_verdict(
            axum::extract::State(self.state.clone()),
            crate::auth::CurrentUser {
                user_id: self.actor,
                session_id: Uuid::new_v4(),
            },
            axum::extract::Path((self.org, self.project, format!("submission:{id}"))),
            axum::Json(RefreshInput {
                head_sha: head.into(),
            }),
        )
        .await
        .map(|answer| answer.0)
    }

    /// What the change's page says about its Verdict.
    async fn shown(&self, id: Uuid) -> anyhow::Result<serde_json::Value> {
        let change = format!("submission:{id}");
        let (body, _) = detail_serialized(&self.state, self.actor, self.org, self.project, &change)
            .await
            .map_err(|error| anyhow::anyhow!("read the change: {error}"))?;
        Ok(serde_json::from_slice::<serde_json::Value>(&body)?["verdict"].clone())
    }

    async fn blocks(&self, id: Uuid, head: &str) -> anyhow::Result<bool> {
        verdict_blocks_merge(&self.state, self.actor, self.org, self.project, id, head)
            .await
            .map_err(|error| anyhow::anyhow!("read the merge rule: {error}"))
    }
}

/// The environment is held as a message being sent holds it. Trying again lets the
/// organization go within the bound, changes nothing, and works once the holder is done.
async fn held_environment(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    let (thread, id, head) = fixture.review("held.md", "active", true).await?;
    let mut held = pool.begin().await?;
    anyhow::ensure!(crate::team_work::minion::admission_ready(&mut held, thread).await?);
    let refused = tokio::time::timeout(Duration::from_secs(15), fixture.try_again(id, &head)).await;
    held.commit().await?;
    let refused = refused
        .map_err(|_| anyhow::anyhow!("trying again waited for the held environment"))?
        .expect_err("the environment is held");
    assert!(
        matches!(&refused, AppError::Unavailable(why) if why == crate::team_work::THREAD_BUSY),
        "{refused:?}"
    );
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM verdict_refresh_jobs")
        .fetch_one(&pool)
        .await?;
    assert_eq!(jobs, 0, "a refused try changes nothing");

    let queued = fixture
        .try_again(id, &head)
        .await
        .map_err(|error| anyhow::anyhow!("try again: {error}"))?;
    assert_eq!(queued["queued"], true);
    fixture.server.abort();
    Ok(())
}

async fn deleted_sandbox(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    let failed = Some(NO_SANDBOX.to_owned());
    // `requested` without a sandbox is what an earlier Studio left behind. The owner deletes
    // the last three soon, whether or not a wake is asked for.
    for (name, phase, sandbox, lost, retire) in [
        ("deleted.md", "retired", true, None, None),
        ("stranded.md", "requested", false, None, None),
        ("lost.md", "lost", true, Some("sandbox deleted"), None),
        ("gone.md", "suspended", true, Some(SANDBOX_GONE), None),
        ("evicted.md", "suspended", true, None, Some("capacity")),
    ] {
        let (thread, id, head) = fixture.review(name, phase, sandbox).await?;
        sqlx::query("UPDATE team_delivery_environments SET lost_reason=$2,retire_reason=$3 WHERE thread_id=$1")
            .bind(thread).bind(lost).bind(retire).execute(&pool).await?;
        let before = fixture.environment(thread).await?;
        assert_eq!(fixture.queue(id).await?, Queued::NoSandbox, "{phase}");
        assert_eq!(fixture.job(id).await?, (head.clone(), failed.clone()));

        // "Try again" says the same each time, and the change never reads "running".
        for _ in 0..2 {
            match fixture.try_again(id, &head).await {
                Err(AppError::Conflict(reason)) => assert_eq!(reason, NO_SANDBOX, "{phase}"),
                other => panic!("{phase}: expected a refusal, got {other:?}"),
            }
            assert_eq!(fixture.job(id).await?, (head.clone(), failed.clone()));
            let shown = fixture.shown(id).await?;
            assert_eq!(shown["verdict"], "unavailable", "{phase}: {shown}");
            assert_eq!(shown["summary"], NO_SANDBOX, "{phase}: {shown}");
            assert_eq!(
                shown["next_step"].is_string(),
                shown["merge"]["allowed"] == false,
                "{phase}: a blocked change names its way on: {shown}"
            );
            assert_eq!(shown["actions"], serde_json::json!([]), "{phase}: {shown}");
        }

        // The next commit on main gives the change a new head, and the same answer for it.
        sqlx::query("UPDATE source_submissions SET head_sha=repeat('b',40) WHERE id=$1")
            .bind(id)
            .execute(&pool)
            .await?;
        assert_eq!(fixture.queue(id).await?, Queued::NoSandbox, "{phase}");
        assert_eq!(fixture.job(id).await?, ("b".repeat(40), failed.clone()));
        assert_eq!(
            fixture.environment(thread).await?,
            before,
            "{phase}: no sandbox is asked for"
        );
    }

    // A sandbox that still exists is woken for its check, as before.
    let (thread, id, head) = fixture.review("kept.md", "suspended", true).await?;
    assert_eq!(fixture.queue(id).await?, Queued::Waits);
    assert_eq!(fixture.job(id).await?, (head.clone(), None));
    assert_eq!(
        fixture.environment(thread).await?,
        ("suspended".into(), Some(thread.to_string()), true)
    );

    // The failed check holds a merge exactly where the running one did: only while the
    // project enforces Verdict.
    for (mode, blocked) in [("enforce", true), ("report", false)] {
        fixture.verdict_mode(mode).await?;
        for failure in [None, Some(NO_SANDBOX)] {
            sqlx::query("UPDATE verdict_refresh_jobs SET failure=$2 WHERE submission_id=$1")
                .bind(id)
                .bind(failure)
                .execute(&pool)
                .await?;
            assert_eq!(
                fixture.blocks(id, &head).await?,
                blocked,
                "{mode} {failure:?}"
            );
            let shown = fixture.shown(id).await?;
            assert_eq!(
                shown["next_step"].is_string(),
                blocked && failure.is_some(),
                "{mode} {failure:?}: {shown}"
            );
        }
    }
    fixture
        .approve(id, &head)
        .await
        .map_err(|error| anyhow::anyhow!("approve with a failed check: {error}"))?;
    assert_eq!(fixture.row(id).await?.0, "approved");
    fixture.server.abort();
    Ok(())
}

/// A wake may wait long for a place, and its check waits with it: it does not end as one
/// without a sandbox, and once the sandbox runs it stays up long enough to take the check.
async fn long_wake(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    let (thread, id, head) = fixture.review("waiting.md", "suspended", true).await?;
    assert_eq!(fixture.queue(id).await?, Queued::Waits);
    let asked: String = sqlx::query_scalar("UPDATE team_delivery_environments SET wake_requested_at=now()-interval '3 hours' WHERE thread_id=$1 RETURNING wake_requested_at::text")
        .bind(thread).fetch_one(&pool).await?;
    let waiting = ("suspended".to_owned(), Some(thread.to_string()), true);
    // Another Studio starts, and main moves on: the check is still only waiting, and the
    // wake keeps its turn.
    tokio::time::timeout(
        Duration::from_secs(30),
        crate::team_work::settle_checks_without_sandbox(fixture.state.clone()),
    )
    .await?;
    assert_eq!(fixture.job(id).await?, (head, None));
    let next = "b".repeat(40);
    sqlx::query("UPDATE source_submissions SET head_sha=$2 WHERE id=$1")
        .bind(id)
        .bind(&next)
        .execute(&pool)
        .await?;
    assert_eq!(fixture.queue(id).await?, Queued::Waits);
    assert_eq!(fixture.job(id).await?, (next.clone(), None));
    assert_eq!(fixture.environment(thread).await?, waiting);
    let kept: String = sqlx::query_scalar(
        "SELECT wake_requested_at::text FROM team_delivery_environments WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await?;
    assert_eq!(kept, asked, "a newer check does not lose the wake's turn");

    // A place came free three hours after the check was queued. The woken sandbox has no
    // message, so Studio asks it to stop at once; the check holds that off.
    sqlx::query("UPDATE verdict_refresh_jobs SET updated_at=now()-interval '3 hours'")
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_delivery_environments SET phase='starting',wake_requested_at=NULL WHERE thread_id=$1")
        .bind(thread).execute(&pool).await?;
    sqlx::query("UPDATE team_work SET workspace_observation=jsonb_build_object('generation',1,'draftCheckpoint',repeat('a',64)) WHERE thread_id=$1")
        .bind(thread).execute(&pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,$3,'refresh','http://127.0.0.1:1/')")
        .bind(Uuid::new_v4()).bind(thread).bind(thread.to_string()).execute(&pool).await?;
    lifecycle_action(
        &fixture.state,
        &json!({"action":"ready","threadId":thread,"generation":1}),
    )
    .await
    .map_err(|error| anyhow::anyhow!("ready: {error}"))?;
    let asked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM team_delivery_suspensions WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&pool)
            .await?;
    assert_eq!(asked, 1, "the stop is asked for");
    let idle = || async {
        idle_one(&fixture.state)
            .await
            .map_err(|error| anyhow::anyhow!("idle: {error}"))
    };
    idle().await?;
    assert_eq!(
        fixture.environment(thread).await?.0,
        "active",
        "the sandbox stays up for the check that waited"
    );
    // A check nobody takes does not hold the sandbox forever.
    sqlx::query("UPDATE team_delivery_environments SET updated_at=now()-interval '36 minutes' WHERE thread_id=$1")
        .bind(thread).execute(&pool).await?;
    idle().await?;
    assert_eq!(fixture.environment(thread).await?.0, "suspend_requested");
    fixture.server.abort();
    Ok(())
}

/// The check was queued while the thread kept its sandbox, and the wake found it gone: the
/// thread is retired, and the check says why instead of reading "running".
async fn wake_finds_it_gone(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    let (thread, id, head) = fixture.review("wake.md", "suspended", true).await?;
    // An earlier result of the same thread, and another thread's waiting check, stay.
    let told = fixture.submit(thread, &head, "pending").await?;
    fixture.waiting_check(told, &head).await?;
    sqlx::query(
        "UPDATE verdict_refresh_jobs SET failure='An earlier reason.' WHERE submission_id=$1",
    )
    .bind(told)
    .execute(&pool)
    .await?;
    let (_, other, other_head) = fixture.review("other.md", "suspended", true).await?;
    for change in [id, other] {
        assert_eq!(fixture.queue(change).await?, Queued::Waits);
    }
    let offered = lifecycle_action(
        &fixture.state,
        &json!({"action":"activate","threadId":thread,"generation":2,"sandboxId":"elsewhere",
            "sandboxName":"tm-wake","routeUrl":"http://127.0.0.1:18816/sandboxes/tm-wake/"}),
    )
    .await;
    assert!(
        matches!(offered, Err(AppError::Conflict(_))),
        "a completed thread never continues in another sandbox: {offered:?}"
    );
    assert_eq!(
        fixture.job(id).await?.1,
        None,
        "the check ends with the sandbox, not before"
    );
    lifecycle_action(
        &fixture.state,
        &json!({"action":"retired","threadId":thread,"sandboxId":thread.to_string()}),
    )
    .await
    .map_err(|error| anyhow::anyhow!("retired: {error}"))?;
    assert_eq!(fixture.environment(thread).await?.0, "retired");
    assert_eq!(fixture.job(id).await?, (head, Some(NO_SANDBOX.into())));
    assert_eq!(
        fixture.job(told).await?.1.as_deref(),
        Some("An earlier reason.")
    );
    assert_eq!(fixture.job(other).await?, (other_head, None));
    fixture.server.abort();
    Ok(())
}

async fn stranded(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    let (stuck, waits, head) = fixture.review("stuck.md", "requested", false).await?;
    fixture.waiting_check(waits, &head).await?;
    // An earlier result of the same thread keeps its own reason.
    let told = fixture.submit(stuck, &head, "pending").await?;
    fixture.waiting_check(told, &head).await?;
    sqlx::query(
        "UPDATE verdict_refresh_jobs SET failure='An earlier reason.' WHERE submission_id=$1",
    )
    .bind(told)
    .execute(&pool)
    .await?;

    // Every other thread stays: one that started again and is about to get a sandbox, one
    // whose environment still names a sandbox, and those whose sandbox runs, starts or is kept.
    let mut others = Vec::new();
    for (name, phase, sandbox, state) in [
        ("again.md", "requested", false, "queued"),
        ("ready.md", "requested", false, "ready"),
        ("named.md", "requested", true, "completed"),
        ("starting.md", "starting", true, "completed"),
        ("active.md", "active", true, "completed"),
        ("kept.md", "suspended", true, "completed"),
        ("lost.md", "lost", true, "completed"),
    ] {
        let (thread, id, head) = fixture.review(name, phase, sandbox).await?;
        fixture.waiting_check(id, &head).await?;
        sqlx::query("UPDATE team_work SET state=$2 WHERE thread_id=$1")
            .bind(thread)
            .bind(state)
            .execute(&pool)
            .await?;
        others.push((name, thread, id, head, fixture.environment(thread).await?));
    }

    // The second run is the next start of Studio: it finds nothing left to do.
    let mut settled = None;
    for _ in 0..2 {
        tokio::time::timeout(
            Duration::from_secs(30),
            crate::team_work::settle_checks_without_sandbox(fixture.state.clone()),
        )
        .await?;
        assert_eq!(
            fixture.environment(stuck).await?,
            ("retired".into(), None, false)
        );
        assert_eq!(
            fixture.job(waits).await?,
            (head.clone(), Some(NO_SANDBOX.into()))
        );
        assert_eq!(
            fixture.job(told).await?.1.as_deref(),
            Some("An earlier reason.")
        );
        for (name, thread, id, head, before) in &others {
            assert_eq!(&fixture.environment(*thread).await?, before, "{name}");
            assert_eq!(fixture.job(*id).await?, (head.clone(), None), "{name}");
        }
        let changed: String = sqlx::query_scalar(
            "SELECT e.updated_at::text || j.updated_at::text FROM team_delivery_environments e, verdict_refresh_jobs j WHERE e.thread_id=$1 AND j.submission_id=$2",
        )
        .bind(stuck)
        .bind(waits)
        .fetch_one(&pool)
        .await?;
        assert_eq!(settled.get_or_insert_with(|| changed.clone()), &changed);
    }
    fixture.server.abort();
    Ok(())
}
