//! Retakes against Postgres and the object store: a walkthrough item sent again for its place
//! replaces the one there completely or not at all, never waits for itself, and racing
//! retakes leave exactly the one recorded last.
use super::*;
use crate::media::tests::{png, state, thread};
use std::time::Duration;

/// Well above a replacement on a busy test database, well below the suite's own limit.
const LIMIT: Duration = Duration::from_secs(20);

struct Delivery {
    state: AppState,
    context: ExecutionContext,
    binding: minion::Binding,
    project: Uuid,
}

impl Delivery {
    async fn start(pool: &sqlx::PgPool) -> anyhow::Result<Self> {
        let state = state(pool, crate::authz::Authorization::new(pool.clone()).await?);
        let (actor, project) = (Uuid::new_v4(), Uuid::new_v4());
        let (conversation, grant) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        tx.commit().await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Retake','retake')")
            .bind(project)
            .bind(org)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)")
            .bind(project).bind(org).bind(actor).execute(pool).await?;
        let thread = thread(pool, org, project, actor).await;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Retake','Retake')")
            .bind(thread)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Retake',$5,now()+interval '1 hour')")
            .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
            .bind(conversation).bind(org).bind(project).bind(thread).bind(actor).execute(pool).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,application_id) VALUES($1,$2,$3,$4,$5,'retake','system-agent')")
            .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).execute(pool).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
            .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(pool).await?;
        Ok(Self {
            state,
            context: ExecutionContext {
                organization_id: org,
                actor_id: actor,
                initiating_actor_id: actor,
                conversation_id: Some(conversation),
                audience: vec![actor],
                project_id: Some(project),
                resource_id: Some(thread),
                policy_revision: 0,
                external_grant_id: Some(grant),
                capabilities: vec![],
            },
            binding: minion::Binding {
                id: Uuid::new_v4(),
                thread,
                conversation,
                org,
                actor,
                grant,
                generation: 1,
                sandbox_id: "sandbox-retake".into(),
                sandbox_name: "tm-retake".into(),
            },
            project,
        })
    }

    /// Sends a picture `width` wide for `index`, within [`LIMIT`]; returns its item. When it
    /// takes longer, the error says which rows PostgreSQL's waiting connections wait for.
    async fn send(&self, index: u64, operation: &str, width: u32) -> anyhow::Result<Uuid> {
        let args = json!({"operationId":operation,"index":index,"kind":"image","caption":operation,
            "data":base64::engine::general_purpose::STANDARD.encode(png(width, 48))});
        let saving = save(&self.state, &self.context, &self.binding, &args);
        tokio::pin!(saving);
        match tokio::time::timeout(LIMIT, &mut saving).await {
            Ok(saved) => {
                let saved = saved.map_err(|error| anyhow::anyhow!("{operation}: {error:?}"))?;
                Ok(saved["screenshot"]["id"].as_str().unwrap().parse()?)
            }
            // `saving` is still held here, so its connections still wait as they did.
            Err(_) => anyhow::bail!(
                "{operation} did not finish within {LIMIT:?}; waiting: {:#?}",
                waiting(&self.state.pool).await?
            ),
        }
    }

    /// The media live at `index`, whatever recorded them.
    async fn live(&self, index: i64) -> anyhow::Result<Vec<Uuid>> {
        Ok(sqlx::query_scalar("SELECT a.media_id FROM media_attachments a JOIN media m ON m.id=a.media_id WHERE a.target_kind='thread' AND a.target_id=$1 AND a.source='walkthrough' AND a.generation=1 AND a.walkthrough_index=$2 AND a.removed_at IS NULL AND m.state<>'deleted'")
            .bind(self.binding.thread.to_string())
            .bind(index)
            .fetch_all(&self.state.pool)
            .await?)
    }

    /// The item recorded last at `index`.
    async fn newest(&self, index: i64) -> anyhow::Result<Uuid> {
        let id: String = sqlx::query_scalar("SELECT data->>'id' FROM audit_events WHERE resource_id=$1 AND action=$2 AND (data->>'index')::bigint=$3 ORDER BY id DESC LIMIT 1")
            .bind(self.binding.thread)
            .bind(ACTION)
            .bind(index)
            .fetch_one(&self.state.pool)
            .await?;
        Ok(id.parse()?)
    }

    /// The items the thread shows, by index.
    async fn shown(&self) -> anyhow::Result<Vec<(u64, Uuid)>> {
        list(&self.state, self.binding.org, self.binding.thread)
            .await?
            .iter()
            .map(|shot| {
                Ok((
                    shot["index"].as_u64().unwrap(),
                    shot["id"].as_str().unwrap().parse()?,
                ))
            })
            .collect()
    }

    async fn state_of(&self, media: Uuid) -> anyhow::Result<(String, i64)> {
        Ok(sqlx::query_as("SELECT m.state,(SELECT count(*) FROM media_attachments a WHERE a.media_id=m.id AND a.removed_at IS NULL) FROM media m WHERE m.id=$1")
            .bind(media)
            .fetch_one(&self.state.pool)
            .await?)
    }
}

/// Each lock a blocked connection of this database holds or waits for on a row, with its
/// statement. A row lock that waits holds a `tuple` lock on the row's table: `organizations`
/// with `AccessShareLock` is a foreign key check (`FOR KEY SHARE`).
async fn waiting(pool: &sqlx::PgPool) -> anyhow::Result<Vec<String>> {
    Ok(sqlx::query_scalar("SELECT format('%s %s on %s, granted %s, in: %s',l.locktype,l.mode,COALESCE(l.relation::regclass::text,'a transaction'),l.granted,left(regexp_replace(s.query,'\\s+',' ','g'),160)) FROM pg_stat_activity s JOIN pg_locks l ON l.pid=s.pid WHERE s.datname=current_database() AND cardinality(pg_blocking_pids(s.pid))>0 AND (l.locktype='tuple' OR NOT l.granted) ORDER BY s.pid,l.locktype")
        .fetch_all(pool)
        .await?)
}

/// Returns once `sessions` connections wait for a lock of `holder`, or of one that waits for it.
/// Other tests of the same database are not counted.
async fn blocked(pool: &sqlx::PgPool, holder: i32, sessions: i64) -> anyhow::Result<()> {
    let end = tokio::time::Instant::now() + LIMIT;
    loop {
        let now: i64 = sqlx::query_scalar("WITH RECURSIVE queue(pid) AS (SELECT $1::int4 UNION SELECT s.pid FROM pg_stat_activity s JOIN queue q ON q.pid=ANY(pg_blocking_pids(s.pid))) SELECT count(*)-1 FROM queue")
            .bind(holder)
            .fetch_one(pool)
            .await?;
        if now >= sessions {
            return Ok(());
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < end,
            "{now} of {sessions} connections wait: {:#?}",
            waiting(pool).await?
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_a_walkthrough_retake_replaces_the_item_at_its_place() -> anyhow::Result<()> {
    studio_db::test_util::isolated("walkthrough_retake", |pool| async move {
        let delivery = Delivery::start(&pool).await?;
        // On nothing but this thread: its replacement deletes it.
        let first = delivery.send(0, "first", 64).await?;
        let kept = delivery.send(1, "kept", 65).await?;
        let retake = delivery.send(0, "retake", 66).await?;
        assert_eq!(delivery.live(0).await?, [retake]);
        assert_eq!(delivery.state_of(first).await?, ("deleted".into(), 0));
        assert_eq!(delivery.shown().await?, [(0, retake), (1, kept)]);

        // Also on another thread: its replacement detaches it there too.
        let elsewhere = thread(
            &pool,
            delivery.binding.org,
            delivery.project,
            delivery.binding.actor,
        )
        .await;
        media::attach(
            &delivery.state,
            delivery.binding.actor,
            retake,
            media::Target::new(media::TargetRef::Thread(elsewhere), media::Source::Upload),
        )
        .await?;
        assert_eq!(delivery.state_of(retake).await?, ("ready".into(), 2));
        let last = delivery.send(0, "last", 67).await?;
        assert_eq!(delivery.state_of(retake).await?, ("deleted".into(), 0));
        assert_eq!(delivery.shown().await?, [(0, last), (1, kept)]);

        // A retry gets the item it stored, and followers hear of each item once.
        assert_eq!(delivery.send(0, "last", 67).await?, last);
        let told: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='media'",
        )
        .bind(delivery.binding.thread)
        .fetch_one(&pool)
        .await?;
        assert_eq!(told, 4);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_racing_walkthrough_retakes_leave_the_one_recorded_last() -> anyhow::Result<()> {
    studio_db::test_util::isolated("walkthrough_race", |pool| async move {
        let delivery = Delivery::start(&pool).await?;
        delivery.send(0, "first", 64).await?;
        for round in 0..8 {
            let (left, right) = (format!("left-{round}"), format!("right-{round}"));
            // A member's own upload to the thread, and its removal, take the same locks.
            let member = async {
                let bytes = png(80 + round, 50);
                let target = media::Target::new(
                    media::TargetRef::Thread(delivery.binding.thread),
                    media::Source::Upload,
                );
                let new = crate::media::tests::new(
                    delivery.binding.org,
                    delivery.project,
                    delivery.binding.actor,
                    &bytes,
                    "image/png",
                    vec![target],
                );
                let item = media::create(&delivery.state, new).await?;
                media::finish(&delivery.state, item.id, delivery.binding.actor, bytes).await?;
                for attachment in media::attachments(&delivery.state, item.id).await? {
                    media::detach(&delivery.state, delivery.binding.actor, attachment.id).await?;
                }
                anyhow::Ok(())
            };
            let (left, right, member) = tokio::join!(
                delivery.send(0, &left, 100 + round),
                delivery.send(0, &right, 200 + round),
                tokio::time::timeout(LIMIT, member),
            );
            let (left, right) = (left?, right?);
            member??;
            let newest = delivery.newest(0).await?;
            assert!([left, right].contains(&newest), "round {round}");
            assert_eq!(
                delivery.live(0).await?,
                [newest],
                "round {round}: one item, the last recorded"
            );
            assert_eq!(delivery.shown().await?, [(0, newest)], "round {round}");
            let replaced = if newest == left { right } else { left };
            assert_eq!(
                delivery.state_of(replaced).await?,
                ("deleted".into(), 0),
                "round {round}"
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_a_failed_walkthrough_retake_keeps_the_item_it_would_replace() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("walkthrough_failed", |pool| async move {
        let delivery = Delivery::start(&pool).await?;
        let first = delivery.send(0, "first", 64).await?;
        // The old item cannot be detached, as when Studio stops in the middle of a retake.
        sqlx::raw_sql(
            "CREATE FUNCTION keep_attachments() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'kept'; END $$;
             CREATE TRIGGER keep_attachments BEFORE UPDATE OF removed_at ON media_attachments FOR EACH ROW EXECUTE FUNCTION keep_attachments();",
        )
        .execute(&pool)
        .await?;
        assert!(delivery.send(0, "retake", 66).await.is_err(), "the agent hears that it failed");
        assert_eq!(delivery.live(0).await?, [first], "nothing half replaced");
        assert_eq!(delivery.newest(0).await?, first, "and nothing recorded");
        assert_eq!(delivery.shown().await?, [(0, first)]);

        // The same operation again completes the retake.
        sqlx::raw_sql("DROP TRIGGER keep_attachments ON media_attachments")
            .execute(&pool)
            .await?;
        let retake = delivery.send(0, "retake", 66).await?;
        assert_eq!(delivery.live(0).await?, [retake]);
        Ok(())
    })
    .await
}

/// A member removes the old picture while the agent replaces it. Each comes second once: it
/// starts while the other is halfway and holds its locks, and waits instead of ending both in
/// a deadlock.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL and S3 endpoint"]
async fn postgres_a_walkthrough_retake_and_a_deletion_of_the_old_item_both_finish()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("walkthrough_delete", |pool| async move {
        let delivery = Delivery::start(&pool).await?;
        for (index, retake_first) in [(0, true), (1, false)] {
            let old = delivery.send(index, &format!("old-{index}"), 64).await?;
            let attachment = media::attachments(&delivery.state, old).await?[0].id;
            // Stops the first one after it locked the organization: the retake at the thread's
            // work, the deletion at the item.
            let mut stop = pool.begin().await?;
            let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *stop)
                .await?;
            let (row, id) = if retake_first {
                (
                    "SELECT 1 FROM team_work WHERE thread_id=$1 FOR UPDATE",
                    delivery.binding.thread,
                )
            } else {
                ("SELECT 1 FROM media WHERE id=$1 FOR UPDATE", old)
            };
            sqlx::query(row).bind(id).execute(&mut *stop).await?;
            let retake = async {
                if !retake_first {
                    blocked(&pool, holder, 1).await?;
                }
                delivery.send(index, &format!("retake-{index}"), 66).await
            };
            let deletion = async {
                if retake_first {
                    blocked(&pool, holder, 1).await?;
                }
                let deletion = media::detach(&delivery.state, delivery.binding.actor, attachment);
                anyhow::Ok(tokio::time::timeout(LIMIT, deletion).await??)
            };
            let release = async {
                blocked(&pool, holder, 2).await?;
                stop.rollback().await?;
                anyhow::Ok(())
            };
            let (retake, deletion, release) = tokio::join!(retake, deletion, release);
            release?;
            let (retake, deletion) = (retake?, deletion?);
            assert!(deletion.media_deleted, "retake first: {retake_first}");
            assert_eq!(delivery.state_of(old).await?, ("deleted".into(), 0));
            assert_eq!(delivery.live(index as i64).await?, [retake]);
            assert_eq!(delivery.newest(index as i64).await?, retake);
        }
        Ok(())
    })
    .await
}
