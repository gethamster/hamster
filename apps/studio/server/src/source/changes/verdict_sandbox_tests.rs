//! A queued check whose thread has no sandbox left ends with its reason. It asks for no new
//! sandbox, because Studio places none for completed work.
use super::Fixture;
use crate::error::AppError;
use crate::source::changes::verdict_refresh::{NO_SANDBOX, Queued, queue_current};
use crate::source::changes::{
    RefreshInput, detail_serialized, refresh_verdict, verdict_blocks_merge,
};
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

async fn deleted_sandbox(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let fixture = Fixture::new(pool.clone()).await?;
    let failed = Some(NO_SANDBOX.to_owned());
    // `requested` without a sandbox is what an earlier Studio left behind.
    for (name, phase) in [("deleted.md", "retired"), ("stranded.md", "requested")] {
        let (thread, id, head) = fixture.review(name, phase, phase == "retired").await?;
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
