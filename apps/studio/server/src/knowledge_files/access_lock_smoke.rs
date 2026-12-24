//! What sharing the organization's revision row keeps: access cannot change under a check in
//! progress, and a check that comes after a withdrawal is refused.
use super::connections_smoke::{World, on_studio_pool};
use super::*;
use crate::authz::Authorization;
use anyhow::Context;
use std::time::{Duration, Instant};

const HELD: Duration = Duration::from_millis(400);

/// Withdraws the owner's membership, as Settings > People does for another member.
async fn withdraw(world: &World) -> AppResult<()> {
    let mut tx = world.state.pool.begin().await?;
    sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR UPDATE")
        .bind(world.org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
        .bind(world.org)
        .bind(world.owner)
        .execute(&mut *tx)
        .await?;
    Authorization::bump_in_tx(
        &mut tx,
        world.org,
        world.owner,
        world.org,
        "membership.suspended",
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(())
}

async fn check(authz: &Authorization, world: &World, tx: &mut sqlx::PgConnection) -> AppResult<()> {
    authz
        .check_in_tx(tx, world.owner, world.org, world.project, "edit")
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_withdrawn_member_is_refused_at_the_same_moment_with_either_lock()
-> anyhow::Result<()> {
    for shared in [false, true] {
        on_studio_pool("access_lock", 12, |world| async move {
            let authz = if shared {
                world.state.authz.sharing_revision()
            } else {
                Authorization::clone(&world.state.authz)
            };
            // A write in progress, checked before the withdrawal, holds it off until it commits.
            let mut write = world.state.pool.begin().await?;
            check(&authz, &world, &mut write).await?;
            let withdrawal = tokio::spawn({
                let world = world.clone();
                async move {
                    let result = withdraw(&world).await;
                    (result, Instant::now())
                }
            });
            tokio::time::sleep(HELD).await;
            anyhow::ensure!(
                !withdrawal.is_finished(),
                "access changed in the middle of a write (shared: {shared})"
            );
            check(&authz, &world, &mut write).await?;
            let committed = Instant::now();
            write.commit().await?;
            let (result, withdrawn) = withdrawal.await?;
            result?;
            anyhow::ensure!(withdrawn >= committed);
            // The next write is refused, on its own check.
            let mut next = world.state.pool.begin().await?;
            anyhow::ensure!(
                matches!(
                    check(&authz, &world, &mut next).await,
                    Err(AppError::Forbidden)
                ),
                "a withdrawn member could still write (shared: {shared})"
            );
            Ok(())
        })
        .await?;
        on_studio_pool("access_lock_after", 12, |world| async move {
            let authz = if shared {
                world.state.authz.sharing_revision()
            } else {
                Authorization::clone(&world.state.authz)
            };
            // A withdrawal in progress: the write waits for it, and is refused once it commits.
            let mut withdrawal = world.state.pool.begin().await?;
            sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
                .bind(world.org)
                .bind(world.owner)
                .execute(&mut *withdrawal)
                .await?;
            Authorization::bump_in_tx(
                &mut withdrawal,
                world.org,
                world.owner,
                world.org,
                "membership.suspended",
                json!({}),
            )
            .await?;
            let write = tokio::spawn({
                let (world, authz) = (world.clone(), authz.clone());
                async move {
                    let mut tx = world.state.pool.begin().await?;
                    check(&authz, &world, &mut tx).await
                }
            });
            tokio::time::sleep(HELD).await;
            anyhow::ensure!(
                !write.is_finished(),
                "a write passed a withdrawal in progress"
            );
            withdrawal.commit().await?;
            anyhow::ensure!(
                matches!(write.await?, Err(AppError::Forbidden)),
                "a write that waited for the withdrawal was let through (shared: {shared})"
            );
            Ok(())
        })
        .await?;
    }
    Ok(())
}

/// Shared checks let each other through. A stream of them must still let a withdrawal in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_stream_of_shared_checks_does_not_keep_a_withdrawal_waiting()
-> anyhow::Result<()> {
    on_studio_pool("access_lock_stream", 12, |world| async move {
        let authz = world.state.authz.sharing_revision();
        let mut first = world.state.pool.begin().await?;
        check(&authz, &world, &mut first).await?;
        let mut second = world.state.pool.begin().await?;
        let at = Instant::now();
        check(&authz, &world, &mut second).await?;
        anyhow::ensure!(at.elapsed() < Duration::from_secs(1), "one check waited for another");
        first.commit().await?;
        second.commit().await?;

        let readers: Vec<_> = (0..9)
            .map(|_| {
                let (world, authz) = (world.clone(), authz.clone());
                tokio::spawn(async move {
                    let mut checks = 0;
                    loop {
                        let mut tx = world.state.pool.begin().await?;
                        match check(&authz, &world, &mut tx).await {
                            Ok(()) => checks += 1,
                            Err(AppError::Forbidden) => return Ok::<_, AppError>(checks),
                            Err(error) => return Err(error),
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        tx.commit().await?;
                    }
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let at = Instant::now();
        tokio::time::timeout(Duration::from_secs(9), withdraw(&world)).await??;
        let waited = at.elapsed();
        let mut checks = 0;
        for reader in readers {
            checks += reader.await??;
        }
        println!("MEASURE a withdrawal beside nine members checking without a pause ({checks} checks): {waited:?}");
        anyhow::ensure!(waited < Duration::from_secs(2), "the withdrawal waited {waited:?}");
        Ok(())
    })
    .await
}

/// Asks for the row alone, as a change does, and keeps it for no time.
fn change(world: &std::sync::Arc<World>) -> tokio::task::JoinHandle<AppResult<()>> {
    let world = world.clone();
    tokio::spawn(async move {
        let mut tx = world.state.pool.begin().await?;
        check(&world.state.authz, &world, &mut tx).await?;
        tx.commit().await?;
        Ok(())
    })
}

/// A request that shares the row may make a call that shares it on another connection. A change
/// that waits between the two holds that call up for a moment, not for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_check_inside_another_passes_the_change_that_waits_between_them()
-> anyhow::Result<()> {
    on_studio_pool("access_lock_nested", 12, |world| async move {
        let authz = world.state.authz.sharing_revision();
        let mut outer = world.state.pool.begin().await?;
        check(&authz, &world, &mut outer).await?;
        let waiting = change(&world);
        tokio::time::sleep(HELD).await;
        let mut inner = world.state.pool.begin().await?;
        let at = Instant::now();
        tokio::time::timeout(Duration::from_secs(5), check(&authz, &world, &mut inner))
            .await
            .context("the inner check waited for its own caller")??;
        println!(
            "MEASURE a check inside another, with a change between them: {:?}",
            at.elapsed()
        );
        anyhow::ensure!(!waiting.is_finished(), "a change passed two checks");
        inner.commit().await?;
        outer.commit().await?;
        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .context("the change did not get its turn")???;
        Ok(())
    })
    .await
}

/// A slow transaction shares the row and a change waits behind it. A request that makes several
/// checks meanwhile is held up once, not once for each check.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_change_behind_a_slow_check_holds_a_request_up_only_once() -> anyhow::Result<()>
{
    on_studio_pool("access_lock_slow", 12, |world| async move {
        let authz = world.state.authz.sharing_revision();
        let mut slow = world.state.pool.begin().await?;
        check(&authz, &world, &mut slow).await?;
        let waiting = change(&world);
        tokio::time::sleep(HELD).await;
        let at = Instant::now();
        for _ in 0..5 {
            let mut tx = world.state.pool.begin().await?;
            tokio::time::timeout(Duration::from_secs(5), check(&authz, &world, &mut tx))
                .await
                .context("a check waited for the slow transaction")??;
            tx.commit().await?;
        }
        let waited = at.elapsed();
        println!("MEASURE five checks behind a waiting change and a slow check: {waited:?}");
        anyhow::ensure!(
            !waiting.is_finished(),
            "a change passed a check in progress"
        );
        anyhow::ensure!(
            waited < Duration::from_secs(2),
            "five checks waited {waited:?}"
        );
        slow.commit().await?;
        tokio::time::timeout(Duration::from_secs(5), waiting)
            .await
            .context("the change did not get its turn")???;
        Ok(())
    })
    .await
}

/// A transaction that wrote before its check already holds the organization's row, by the
/// foreign key of what it wrote. A change that waits for it must not make it wait in turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_write_before_its_check_does_not_block_a_waiting_change() -> anyhow::Result<()> {
    on_studio_pool("access_lock_written", 12, |world| async move {
        for authz in [
            Authorization::clone(&world.state.authz),
            world.state.authz.sharing_revision(),
        ] {
            let shared = authz.shares_revision();
            let mut write = world.state.pool.begin().await?;
            Authorization::audit_in_tx(
                &mut write,
                world.org,
                world.owner,
                world.project,
                "test.written",
                json!({}),
            )
            .await?;
            let waiting = change(&world);
            tokio::time::sleep(HELD).await;
            anyhow::ensure!(
                !waiting.is_finished(),
                "the change did not wait for the write (shared: {shared})"
            );
            tokio::time::timeout(Duration::from_secs(5), check(&authz, &world, &mut write))
                .await
                .with_context(|| format!("the write waited for the change (shared: {shared})"))?
                .with_context(|| format!("the write's check (shared: {shared})"))?;
            write.commit().await?;
            tokio::time::timeout(Duration::from_secs(5), waiting)
                .await
                .with_context(|| format!("the change got no turn (shared: {shared})"))???;
        }
        Ok(())
    })
    .await
}

/// The reads of Studio that only share the organization's row.
const READS: [&str; 8] = [
    "people.list",
    "organization.list",
    "guidance.list",
    "guidance.get",
    "organization.directory",
    "teammates.list",
    "messages.list",
    "messages.get",
];

/// What each of [`READS`] needs: who asks, and the skill and the message it opens.
#[derive(Clone)]
struct Reader {
    context: crate::intelligence::ExecutionContext,
    grant: crate::agent_access::Grant,
    skill: Uuid,
    message: Uuid,
}

impl Reader {
    async fn new(world: &World) -> anyhow::Result<Self> {
        // SAFETY: database smokes run one at a time. Teammate messages need the service secret.
        unsafe { std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "m".repeat(48)) };
        let teammate = Uuid::new_v4();
        let mut tx = world.state.pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Teammate')")
            .bind(teammate)
            .execute(&mut *tx)
            .await
            .context("setup: add the teammate")?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(world.org)
            .bind(teammate)
            .execute(&mut *tx)
            .await
            .context("setup: make the teammate a member")?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$3,'user',$4,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
            .bind(Uuid::new_v4())
            .bind(world.org)
            .bind(world.project)
            .bind(teammate)
            .execute(&mut *tx)
            .await
            .context("setup: let the teammate into the project")?;
        tx.commit().await?;
        // The owner alone. Asked for the project, the teammate would be in the audience, and
        // what belongs to the organization may not reach somebody who reads one project only.
        let context =
            || crate::intelligence::browser_context(&world.state, world.owner, world.org, None);
        let skill = crate::intelligence::execute(
            &world.state,
            &context().await.context("setup: open the owner's context")?,
            "guidance.put",
            json!({
                "operationId": Uuid::new_v4(),
                "name": "shared-reads",
                "title": "Ship safely",
                "description": "How the team ships.",
                "markdown": "Check the evidence.",
                "enabled": true,
            }),
        )
        .await
        .context("setup: guidance.put")?;
        let grant = crate::agent_access::Grant {
            id: Uuid::new_v4(),
            actor_id: world.owner,
            org_id: world.org,
            project_id: world.project,
            client_id: "test".into(),
        };
        let sent = crate::team_messages::execute(
            &world.state,
            &grant,
            "messages.send",
            &json!({"operationId": "shared-reads", "memberId": teammate, "body": "Ready."}),
        )
        .await
        .context("setup: messages.send")?;
        Ok(Self {
            // A new skill moves the access rules on, so this one is read last.
            context: context()
                .await
                .context("setup: open the owner's context again")?,
            grant,
            skill: serde_json::from_value(skill["id"].clone())
                .context("setup: the id of the new skill")?,
            message: serde_json::from_value(sent["messageId"].clone())
                .context("setup: the id of the sent message")?,
        })
    }

    async fn read(&self, world: &World, operation: &str) -> AppResult<serde_json::Value> {
        if operation.starts_with("messages.") || operation == "teammates.list" {
            let args = match operation {
                "messages.get" => json!({"messageId": self.message}),
                _ => json!({}),
            };
            return crate::team_messages::execute(&world.state, &self.grant, operation, &args)
                .await;
        }
        let args = match operation {
            "guidance.get" => json!({"id": self.skill}),
            _ => json!({}),
        };
        crate::intelligence::execute(&world.state, &self.context, operation, args).await
    }
}

/// Reads go on beside another check that takes its time, a write waits for it, and a read that
/// meets a withdrawal waits for that and is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_reads_pass_each_other_and_are_refused_after_a_withdrawal() -> anyhow::Result<()> {
    on_studio_pool("access_lock_reads", 12, |world| async move {
        let reader = Reader::new(&world).await?;
        let mut other = world.state.pool.begin().await?;
        check(&world.state.authz.sharing_revision(), &world, &mut other)
            .await
            .context("the other check, which takes its time")?;
        for operation in READS {
            tokio::time::timeout(Duration::from_secs(3), reader.read(&world, operation))
                .await
                .with_context(|| format!("{operation} waited for another check"))?
                .with_context(|| format!("{operation} beside another check"))?;
        }
        let write = tokio::spawn({
            let (world, reader) = (world.clone(), reader.clone());
            async move {
                crate::team_messages::execute(
                    &world.state,
                    &reader.grant,
                    "messages.respond",
                    &json!({"operationId": "answer", "messageId": reader.message}),
                )
                .await
            }
        });
        tokio::time::sleep(HELD).await;
        anyhow::ensure!(
            !write.is_finished(),
            "a write shared the organization's row"
        );
        other.commit().await?;
        // The sender is no recipient, so the answer is refused, but only after its turn came.
        let answer = write.await.context("the write ended early")?;
        anyhow::ensure!(
            matches!(answer, Err(AppError::NotFound)),
            "messages.respond after its turn came: {answer:?}"
        );

        let mut withdrawal = world.state.pool.begin().await?;
        sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
            .bind(world.org)
            .bind(world.owner)
            .execute(&mut *withdrawal)
            .await
            .context("the withdrawal: end the membership")?;
        Authorization::bump_in_tx(
            &mut withdrawal,
            world.org,
            world.owner,
            world.org,
            "membership.suspended",
            json!({}),
        )
        .await
        .context("the withdrawal: move the access rules on")?;
        let waiting: Vec<_> = READS
            .into_iter()
            .map(|operation| {
                let (world, reader) = (world.clone(), reader.clone());
                let read = tokio::spawn(async move { reader.read(&world, operation).await });
                (operation, read)
            })
            .collect();
        tokio::time::sleep(HELD).await;
        for (operation, read) in &waiting {
            anyhow::ensure!(
                !read.is_finished(),
                "{operation} passed a withdrawal in progress"
            );
        }
        withdrawal
            .commit()
            .await
            .context("the withdrawal: commit")?;
        for (operation, read) in waiting {
            let answer = read
                .await
                .with_context(|| format!("{operation} ended early"))?;
            anyhow::ensure!(
                matches!(answer, Err(AppError::Forbidden)),
                "{operation} after the withdrawal: {answer:?}"
            );
        }
        Ok(())
    })
    .await
}

/// The media a message shows is checked before the message locks the organization, so it needs no
/// second connection while others wait for that lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_message_that_shows_media_needs_only_one_connection() -> anyhow::Result<()> {
    on_studio_pool("message_media", 1, |world| async move {
        let grant = crate::agent_access::Grant {
            id: Uuid::new_v4(),
            actor_id: world.owner,
            org_id: world.org,
            project_id: world.project,
            client_id: "test".into(),
        };
        let at = Instant::now();
        let sent = crate::team_messages::execute(
            &world.state,
            &grant,
            "messages.send",
            &json!({
                "operationId": "media",
                "memberId": Uuid::new_v4(),
                "body": "See this.",
                "mediaIds": [Uuid::new_v4()],
            }),
        )
        .await;
        anyhow::ensure!(
            matches!(&sent, Err(AppError::Invalid(said)) if said.contains("not an uploaded item")),
            "{sent:?}"
        );
        let waited = at.elapsed();
        anyhow::ensure!(
            waited < Duration::from_secs(5),
            "the check waited {waited:?} for a second connection"
        );
        Ok(())
    })
    .await
}

/// A publication staged on a head that has moved publishes nothing, and staged again it does so
/// once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; run alone"]
async fn postgres_s3_a_moved_head_means_a_new_try_never_a_lost_or_doubled_publish()
-> anyhow::Result<()> {
    on_studio_pool("staged_head", 12, |world| async move {
        world.publish("first").await?;
        let storage = Storage::configured()?;
        let upserts = || {
            vec![(
                Uuid::from_u128(7),
                "notes/staged.md".to_owned(),
                "---\ntype: note\ntitle: \"Staged\"\n---\nStaged.\n".to_owned(),
            )]
        };
        let stage = async || {
            let on = head(&world.state, world.project).await?;
            stage_system(
                &world.state,
                world.project,
                world.owner,
                "staged-once",
                on,
                upserts(),
                &storage,
            )
            .await
        };
        let old = stage().await?;
        world.publish("second").await?;
        let moved = head(&world.state, world.project).await?;
        let mut tx = world.state.pool.begin().await?;
        anyhow::ensure!(commit_staged_tx(&mut tx, &old).await?.is_none());
        tx.commit().await?;
        anyhow::ensure!(
            head(&world.state, world.project).await? == moved,
            "published over a newer head"
        );

        let (one, two) = (stage().await?, stage().await?);
        let mut tx = world.state.pool.begin().await?;
        let (revision, replayed) = commit_staged_tx(&mut tx, &one)
            .await?
            .expect("the head is current");
        tx.commit().await?;
        anyhow::ensure!(!replayed);
        let mut tx = world.state.pool.begin().await?;
        let again = commit_staged_tx(&mut tx, &two).await?;
        tx.commit().await?;
        anyhow::ensure!(
            again == Some((revision, true)),
            "the same change published twice"
        );
        let files = load_unchecked(&world.state, world.project, None, &storage)
            .await?
            .files;
        anyhow::ensure!(
            files.len() == 5,
            "both earlier publications and this one: {}",
            files.len()
        );
        Ok(())
    })
    .await
}
