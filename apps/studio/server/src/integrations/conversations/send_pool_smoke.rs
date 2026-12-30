//! A send uses one database connection from start to finish. A small workspace gives Studio's
//! background runs a pool of one and people's messages a pool of a few, so a send that takes a
//! second connection while it holds the first waits for itself, or for the sends beside it.

use super::fake_harness::{Environment, Harness};
use super::*;
use crate::config::Config;
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::sync::Arc;

/// How long a send of these tests waits for a connection before it gives up.
const ACQUIRE: Duration = Duration::from_secs(3);

pub(super) struct World {
    /// The tests' own connections, apart from those of the sends.
    pub(super) pool: PgPool,
    org: Uuid,
    actor: Uuid,
    project: Uuid,
    thread: Uuid,
    pub(super) harness: Harness,
    runtime: String,
    _environment: Environment,
    _identity: crate::identity_fixture::Fixture,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for World {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl World {
    pub(super) async fn start(pool: PgPool) -> anyhow::Result<Self> {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let (actor, project, thread) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Person A')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Team','team')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$4),($3,$2,$1,$1,'thread',$4)")
            .bind(project)
            .bind(org)
            .bind(thread)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        authz.grant_owner_in_tx(&mut tx, org, thread, actor).await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Small workspace','Does a message need two connections?')")
            .bind(thread)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation) VALUES($1,$2,'active',0)")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let harness = Harness::default();
        let (runtime, server) = harness.serve().await?;
        // SAFETY: database smokes run one at a time; Environment restores these on drop.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", &runtime);
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        }
        let world = Self {
            pool,
            org,
            actor,
            project,
            thread,
            harness,
            runtime,
            _environment,
            _identity,
            server,
        };
        world.move_workspace().await?;
        Ok(world)
    }

    /// The project's workspace moves to another machine, which has the agent's sessions.
    async fn move_workspace(&self) -> anyhow::Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE team_workspace_bindings SET state='revoked',revoked_at=now() WHERE project_id=$1 AND state='active'")
            .bind(self.project)
            .execute(&mut *tx)
            .await?;
        let generation: i64 = sqlx::query_scalar("UPDATE team_workspaces SET generation=generation+1 WHERE project_id=$1 RETURNING generation")
            .bind(self.project)
            .fetch_one(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,$3,'test','test',$4)")
            .bind(Uuid::new_v4())
            .bind(self.project)
            .bind(generation)
            .bind(format!("{}/sandboxes/test/", self.runtime))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Studio with a database pool of `connections`.
    pub(super) async fn studio(&self, connections: u32) -> anyhow::Result<AppState> {
        let pool = PgPoolOptions::new()
            .max_connections(connections)
            .acquire_timeout(ACQUIRE)
            .connect_with(self.pool.connect_options().as_ref().clone())
            .await?;
        Ok(AppState {
            authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
            pool,
            config: Arc::new(Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse()?,
                database_url: String::new(),
                public_origin: "http://localhost".into(),
                web_dir: "web/dist".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "send-pool-smoke".into(),
                smoke_token: Some("synthetic-isolated-token".into()),
                local_container: false,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
        })
    }

    /// A conversation of its own for one task, as background runs have: in the project's
    /// workspace, or for its thread.
    pub(super) async fn conversation(
        &self,
        state: &AppState,
        thread: Option<Uuid>,
        operation: &str,
    ) -> AppResult<Uuid> {
        let project = thread.is_none().then_some(self.project);
        ensure_isolated(state, self.actor, self.org, thread, project, operation).await
    }

    /// Sends one background message, which the agent takes once. The session it went to.
    pub(super) async fn send(
        &self,
        state: &AppState,
        id: Uuid,
        place: &str,
        step: &str,
    ) -> anyhow::Result<String> {
        let before = self.delivered();
        let operation = format!("{place}-{step}");
        let receipt = send_system(state, self.actor, id, &operation, step)
            .await
            .map_err(|error| anyhow::anyhow!("{operation}: {error}"))?;
        assert_eq!(self.delivered(), before + 1, "{operation}");
        Ok(receipt["agentSessionId"]
            .as_str()
            .unwrap_or_default()
            .to_owned())
    }

    fn delivered(&self) -> usize {
        self.harness.messages.lock().unwrap().len()
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL and local harness, no model calls"]
async fn postgres_a_background_send_needs_one_connection() -> anyhow::Result<()> {
    studio_db::test_util::isolated("send_one_connection", one_connection).await
}

async fn one_connection(pool: PgPool) -> anyhow::Result<()> {
    let world = World::start(pool).await?;
    let state = world.studio(1).await?;
    for thread in [None, Some(world.thread)] {
        let place = if thread.is_some() {
            "thread"
        } else {
            "project"
        };
        let id = world.conversation(&state, thread, place).await?;
        let first = world.send(&state, id, place, "first").await?;
        assert_eq!(
            world.send(&state, id, place, "next").await?,
            first,
            "{place}: the session goes on"
        );
        // The machine the session moved to is asked for it.
        world.move_workspace().await?;
        assert_eq!(
            world.send(&state, id, place, "moved").await?,
            first,
            "{place}: the session moved"
        );
        // An ended session is copied and followed by a new one.
        world.harness.end_sessions();
        let second = world.send(&state, id, place, "ended").await?;
        assert_ne!(second, first, "{place}: the session ended");
        let sessions: Vec<(String, String)> = sqlx::query_as("SELECT harness_session_id,state FROM conversation_sessions WHERE conversation_id=$1 ORDER BY generation")
            .bind(id)
            .fetch_all(&world.pool)
            .await?;
        assert_eq!(
            sessions,
            [(first, "ended".to_owned()), (second, "active".to_owned())],
            "{place}"
        );
    }
    state.pool.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL and local harness, no model calls"]
async fn postgres_as_many_sends_as_connections_do_not_wait_for_each_other() -> anyhow::Result<()> {
    studio_db::test_util::isolated("send_full_pool", full_pool).await
}

async fn full_pool(pool: PgPool) -> anyhow::Result<()> {
    const SENDS: usize = 5;
    let world = World::start(pool).await?;
    let state = world.studio(SENDS as u32).await?;
    let mut conversations = Vec::with_capacity(SENDS);
    for index in 0..SENDS {
        let operation = format!("task-{index}");
        conversations.push(world.conversation(&state, None, &operation).await?);
    }
    // Every send holds its connection and waits for its conversation's lock.
    let keys: Vec<String> = conversations
        .iter()
        .map(|id| format!("agent-send:{id}"))
        .collect();
    let mut held = world.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended(k,0)) FROM unnest($1::text[]) k")
        .bind(&keys)
        .execute(&mut *held)
        .await?;
    let sends: Vec<_> = conversations
        .into_iter()
        .map(|id| {
            let (state, actor) = (state.clone(), world.actor);
            // One member's sends of the same name are one operation, whatever the conversation.
            let operation = format!("message-{id}");
            tokio::spawn(async move { send_system(&state, actor, id, &operation, "Begin").await })
        })
        .collect();
    tokio::time::timeout(Duration::from_secs(20), async {
        while waiting(&world.pool, &keys).await? < SENDS as i64 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<_, sqlx::Error>(())
    })
    .await??;
    assert_eq!(state.pool.num_idle(), 0, "the sends hold every connection");
    // Now each of them goes on, with no connection left for any other.
    held.commit().await?;
    for send in sends {
        let receipt = send.await?.map_err(|error| anyhow::anyhow!("{error}"))?;
        assert!(receipt["agentSessionId"].is_string(), "{receipt}");
    }
    assert_eq!(world.delivered(), SENDS);
    state.pool.close().await;
    Ok(())
}

/// How many sends wait for one of the locks `keys`.
async fn waiting(pool: &PgPool, keys: &[String]) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT count(*) FROM pg_locks l JOIN unnest($1::text[]) k ON ((l.classid::bigint<<32)|l.objid::bigint)=hashtextextended(k,0) WHERE l.locktype='advisory' AND l.objsubid=1 AND NOT l.granted")
        .bind(keys)
        .fetch_one(pool)
        .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, no model calls"]
async fn postgres_a_send_keeps_its_lock_while_it_commits() -> anyhow::Result<()> {
    studio_db::test_util::isolated("send_lock", keeps_lock).await
}

async fn keeps_lock(pool: PgPool) -> anyhow::Result<()> {
    let conversation = Uuid::new_v4();
    let key = format!("agent-send:{conversation}");
    sqlx::query("CREATE TABLE notes(note text UNIQUE DEFERRABLE INITIALLY DEFERRED)")
        .execute(&pool)
        .await?;
    // One connection, so what a lock leaves behind on it shows.
    let single = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(ACQUIRE)
        .connect_with(pool.connect_options().as_ref().clone())
        .await?;
    let mut lock = SendLock::take(&single, conversation).await?;
    write(&mut lock, "first").await?;
    assert_eq!(notes(&pool).await?, 0);
    // A second send already waits: it must not get in between.
    let second = tokio::spawn({
        let pool = pool.clone();
        async move { SendLock::take(&pool, conversation).await }
    });
    until_waiting(&pool, &key).await?;
    for _ in 0..3 {
        lock.renew().await?;
        assert_eq!(notes(&pool).await?, 1, "the write is committed");
        assert!(!second.is_finished());
    }
    // What is written and not committed goes with the lock.
    write(&mut lock, "second").await?;
    drop(lock);
    let second = tokio::time::timeout(Duration::from_secs(5), second).await???;
    assert_eq!(notes(&pool).await?, 1);
    second.release().await?;
    // A commit that is refused leaves no lock behind, and the pool goes on.
    let mut lock = SendLock::take(&single, conversation).await?;
    write(&mut lock, "first").await?;
    assert!(lock.renew().await.is_err());
    drop(lock);
    taken_again(&pool, conversation).await?;
    taken_again(&single, conversation).await?;
    single.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, no model calls"]
async fn postgres_a_send_dropped_after_a_refused_commit_leaves_no_lock() -> anyhow::Result<()> {
    studio_db::test_util::isolated("send_dropped", dropped_after_refusal).await
}

/// Postgres reports a refused commit first and is ready for the next request only when it has
/// undone the transaction. A send dropped between the two has read the error already, so the
/// pool finds nothing wrong with the connection and keeps it, with the session's lock on it.
async fn dropped_after_refusal(pool: PgPool) -> anyhow::Result<()> {
    let conversation = Uuid::new_v4();
    sqlx::query("CREATE TABLE notes(note text UNIQUE DEFERRABLE INITIALLY DEFERRED)")
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO notes VALUES('first')")
        .execute(&pool)
        .await?;
    let single = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(ACQUIRE)
        .connect_with(pool.connect_options().as_ref().clone())
        .await?;
    // Dropped at its first wait, then at its second, until it ends before it is dropped.
    for wait in 1.. {
        let mut lock = SendLock::take(&single, conversation).await?;
        write(&mut lock, "first").await?;
        // Undoing these takes Postgres long enough for the send to wait for it.
        sqlx::query("DO $$ BEGIN FOR i IN 1..300 LOOP EXECUTE format('CREATE TABLE undone_%s(n int)',i); END LOOP; END $$")
            .execute(lock.connection())
            .await?;
        let renewed = until_wait(lock.renew(), wait).await;
        drop(lock);
        for (name, pool) in [("another pool", &pool), ("the same pool", &single)] {
            taken_again(pool, conversation)
                .await
                .map_err(|error| anyhow::anyhow!("dropped at wait {wait}, {name}: {error}"))?;
        }
        if let Some(renewed) = renewed {
            assert!(renewed.is_err(), "the commit is refused");
            assert!(wait > 1, "the send was dropped at least once");
            break;
        }
    }
    single.close().await;
    Ok(())
}

/// Runs `work` until it waits for the `wait`th time and drops it there. Its output when it ends
/// before.
async fn until_wait<F: Future>(work: F, wait: usize) -> Option<F::Output> {
    use std::task::Poll;
    let mut work = std::pin::pin!(work);
    let mut waits = 0;
    std::future::poll_fn(|cx| match work.as_mut().poll(cx) {
        Poll::Ready(output) => Poll::Ready(Some(output)),
        Poll::Pending => {
            waits += 1;
            if waits < wait {
                Poll::Pending
            } else {
                Poll::Ready(None)
            }
        }
    })
    .await
}

/// Another send of the conversation gets its lock soon.
async fn taken_again(pool: &PgPool, conversation: Uuid) -> anyhow::Result<()> {
    let take = SendLock::take(pool, conversation);
    let Ok(lock) = tokio::time::timeout(Duration::from_secs(5), take).await else {
        anyhow::bail!("the conversation's lock was left behind");
    };
    lock?.release().await?;
    Ok(())
}

/// Until someone waits for the lock `key`.
async fn until_waiting(pool: &PgPool, key: &str) -> sqlx::Result<()> {
    let keys = [key.to_owned()];
    while waiting(pool, &keys).await? < 1 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    Ok(())
}

async fn write(lock: &mut SendLock, note: &str) -> sqlx::Result<()> {
    sqlx::query("INSERT INTO notes VALUES($1)")
        .bind(note)
        .execute(lock.connection())
        .await?;
    Ok(())
}

async fn notes(pool: &PgPool) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT count(*) FROM notes")
        .fetch_one(pool)
        .await
}
