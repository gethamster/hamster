//! Slow object storage behind one knowledge call must not take Studio's database connections
//! from everyone else. Each test runs the real call on a pool of Studio's own size and limits
//! while other members' ordinary requests go on.
use super::*;
use crate::db_watch::MAX_CONNECTIONS;
use crate::source::{Provider, RepositoryBinding, require_repository_access};
use anyhow::Context;
use std::sync::{Arc, atomic::Ordering};
use std::time::{Duration, Instant};

pub(super) struct World {
    pub state: AppState,
    pub org: Uuid,
    pub project: Uuid,
    pub owner: Uuid,
}

impl World {
    pub async fn new(pool: sqlx::PgPool) -> anyhow::Result<Self> {
        let config = Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: std::env::var("TEST_DATABASE_URL")?,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "connections".into(),
            smoke_token: Some("connections-smoke".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        });
        let state = AppState {
            authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
            pool,
            config,
        };
        let (project, owner) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = state.pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner')")
            .bind(owner)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
        sqlx::query(
            "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Connections','connections')",
        )
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(Self {
            state,
            org,
            project,
            owner,
        })
    }

    /// Publishes a pair of documents without loading them, so the next read goes to storage.
    pub async fn publish(&self, tag: &str) -> anyhow::Result<Uuid> {
        let file = Uuid::new_v4();
        let text = |title: &str| {
            format!("---\ntype: note\ntitle: \"{title}\"\n---\nGuidance about {title}.\n")
        };
        let head = head(&self.state, self.project).await?;
        let mut tx = self.state.pool.begin().await?;
        apply_system_tx(
            &mut tx,
            self.project,
            self.owner,
            &format!("seed-{tag}"),
            head,
            vec![
                (file, format!("notes/{tag}-a.md"), text(tag)),
                (Uuid::new_v4(), format!("notes/{tag}-b.md"), text(tag)),
            ],
            &Storage::configured()?,
        )
        .await?;
        tx.commit().await?;
        storage::test_clear_read_cache();
        Ok(file)
    }

    /// A running nightly review, as Chief's own calls reach Studio.
    async fn review(&self) -> anyhow::Result<crate::intelligence::ExecutionContext> {
        let conversation = Uuid::new_v4();
        sqlx::query("INSERT INTO knowledge_maintenance_projects(project_id,granted_by,enabled,comparisons,next_review) VALUES($1,$2,true,6,now())")
            .bind(self.project).bind(self.owner).execute(&self.state.pool).await?;
        sqlx::query("INSERT INTO knowledge_maintenance_runs(id,project_id,state,trigger,conversation_id) VALUES($1,$2,'running','scheduled',$3)")
            .bind(Uuid::new_v4()).bind(self.project).bind(conversation).execute(&self.state.pool).await?;
        let mut context = crate::intelligence::browser_context(
            &self.state,
            self.owner,
            self.org,
            Some(self.project),
        )
        .await?;
        context.conversation_id = Some(conversation);
        context.capabilities = maintenance::CAPABILITIES.map(String::from).to_vec();
        Ok(context)
    }

    async fn thread(&self) -> anyhow::Result<Uuid> {
        let thread = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$3,'thread',$4,'{\"title\":\"Slow\"}')")
            .bind(thread).bind(self.org).bind(self.project).bind(self.owner).execute(&self.state.pool).await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Slow','Slow')")
            .bind(thread)
            .execute(&self.state.pool)
            .await?;
        Ok(thread)
    }

    async fn attach(&self, thread: Uuid, file: Uuid) -> AppResult<Value> {
        let authority = Authority {
            actor_id: self.owner,
            org_id: self.org,
            project_id: self.project,
            grant: None,
            native: None,
        };
        thread::attach(&self.state, &authority, thread, file).await
    }

    /// The check a thread's page makes for each of its repositories.
    async fn repository_check(&self) -> AppResult<()> {
        let binding = RepositoryBinding {
            provider: Provider::Github,
            repository_id: "1".into(),
            full_name: "fixture/repo".into(),
            base_branch: "main".into(),
            remote: None,
        };
        require_repository_access(
            &self.state,
            self.owner,
            self.org,
            self.project,
            &binding,
            "git_read",
        )
        .await
    }

    /// An ordinary page read.
    async fn read(&self) -> AppResult<()> {
        sqlx::query_scalar::<_, i32>("SELECT 1")
            .fetch_one(&self.state.pool)
            .await?;
        self.state
            .authz
            .check(self.owner, self.org, self.project, "read")
            .await
    }
}

/// How long others waited while `slow` ran, the longest first, and what failed.
struct Others {
    slow: Duration,
    slow_error: Option<String>,
    reads: Duration,
    checks: Duration,
    failed: usize,
    long_holds: usize,
}

/// Runs `slow` on a pool of Studio's size beside sixteen repository checks and an ordinary
/// read every 100 ms.
async fn beside<F, T>(world: &Arc<World>, slow: F) -> anyhow::Result<Others>
where
    F: Future<Output = AppResult<T>> + Send + 'static,
    T: Send + 'static,
{
    use sqlx::Connection;
    storage::TEST_READ_DELAY_MS.store(1500, Ordering::SeqCst);
    let started = Instant::now();
    let slow = tokio::spawn(async move {
        let result = slow.await;
        (
            started.elapsed(),
            result.err().map(|error| error.to_string()),
        )
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    let checks: Vec<_> = (0..16)
        .map(|_| {
            let world = world.clone();
            tokio::spawn(async move {
                let at = Instant::now();
                (world.repository_check().await.is_err(), at.elapsed())
            })
        })
        .collect();
    let reads: Vec<_> = (0..20)
        .map(|n| {
            let world = world.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(100 * n)).await;
                let at = Instant::now();
                (world.read().await.is_err(), at.elapsed())
            })
        })
        .collect();
    // What the watcher that names long transactions sees over the same time.
    let mut watch = sqlx::PgConnection::connect_with(
        &world
            .state
            .pool
            .connect_options()
            .as_ref()
            .clone()
            .application_name("studio-watch"),
    )
    .await?;
    let mut long_holds = 0;
    while !slow.is_finished() {
        long_holds += crate::db_watch::long_transactions(
            &mut watch,
            "studio-connections-test",
            crate::db_watch::LONG_TRANSACTION,
        )
        .await?
        .len();
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let (slow, slow_error) = slow.await?;
    let mut others = Others {
        slow,
        slow_error,
        reads: Duration::ZERO,
        checks: Duration::ZERO,
        failed: 0,
        long_holds,
    };
    for check in checks {
        let (failed, took) = check.await?;
        others.failed += usize::from(failed);
        others.checks = others.checks.max(took);
    }
    for read in reads {
        let (failed, took) = read.await?;
        others.failed += usize::from(failed);
        others.reads = others.reads.max(took);
    }
    storage::TEST_READ_DELAY_MS.store(0, Ordering::SeqCst);
    Ok(others)
}

impl Others {
    fn report(&self, name: &str) {
        println!(
            "MEASURE {name}: took {:?} (error {:?}); longest ordinary read {:?}, longest repository check {:?}, {} of 36 failed, holders over 10 s seen {}",
            self.slow, self.slow_error, self.reads, self.checks, self.failed, self.long_holds
        );
    }

    fn unharmed(&self) -> anyhow::Result<()> {
        anyhow::ensure!(self.slow_error.is_none(), "the slow call itself failed");
        anyhow::ensure!(self.failed == 0, "{} other requests failed", self.failed);
        let limit = Duration::from_secs(1);
        anyhow::ensure!(
            self.reads < limit && self.checks < limit,
            "other requests waited for the slow call"
        );
        Ok(())
    }
}

/// Runs `exercise` on a pool of `connections` with Studio's own wait limit and settings.
pub(super) async fn on_studio_pool<F, Fut>(
    prefix: &str,
    connections: u32,
    exercise: F,
) -> anyhow::Result<()>
where
    F: FnOnce(Arc<World>) -> Fut,
    Fut: Future<Output = anyhow::Result<()>>,
{
    let scratch = studio_db::test_util::TestSchema::create(prefix, 2).await?;
    let result = async {
        let pool = crate::db_watch::pool_options(connections)
            .connect_with(
                scratch
                    .options()
                    .application_name("studio-connections-test"),
            )
            .await?;
        let world = Arc::new(World::new(pool.clone()).await?);
        let result = exercise(world).await;
        pool.close().await;
        result
    }
    .await;
    scratch.drop().await?;
    result
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; run alone"]
async fn postgres_s3_slow_storage_in_the_nightly_review_holds_nobody_back() -> anyhow::Result<()> {
    on_studio_pool("connections_review", MAX_CONNECTIONS, |world| async move {
        world.publish("first").await?;
        let context = world.review().await?;
        let state = world.state.clone();
        let others = beside(&world, async move {
            maintenance::execute(&state, &context, "knowledge.dream_read", json!({})).await
        })
        .await?;
        others.report("nightly review reads its documents");
        others.unharmed()
    })
    .await
}

/// Each call that once asked for a second connection while it held one, on a pool that has only
/// one. It would wait for itself until the pool refuses it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; run alone"]
async fn postgres_s3_no_call_asks_for_a_second_connection_while_it_holds_one() -> anyhow::Result<()>
{
    on_studio_pool("connections_one", 1, |world| async move {
        let file = world.publish("first").await?;
        let thread = world.thread().await?;
        let mut refused = Vec::new();
        let mut answered = |name: &str, answer: AppResult<Value>| {
            let waited = matches!(&answer, Err(AppError::Database(sqlx::Error::PoolTimedOut)));
            println!(
                "MEASURE {name} on one connection: {}",
                match &answer {
                    Ok(_) => "answered".to_owned(),
                    Err(error) => format!("{error:?}"),
                }
            );
            if waited {
                refused.push(name.to_owned());
            }
            answer
        };

        let context = world.review().await?;
        let read =
            maintenance::execute(&world.state, &context, "knowledge.dream_read", json!({})).await;
        answered("the nightly review", read).ok();
        answered("a document put on a thread", world.attach(thread, file).await).ok();

        let suggestion = Uuid::new_v4();
        sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,title,reference,state,thread_id,start_actor_id) VALUES($1,$2,$3,'feedback:one','feedback','Slow page','{}','started',$4,$5)")
            .bind(suggestion).bind(world.org).bind(world.project).bind(thread).bind(world.owner)
            .execute(&world.state.pool).await?;
        let started = crate::signal_discovery::start_suggested(
            &world.state, world.owner, world.org, world.project, suggestion,
        )
        .await;
        answered("a suggested thread", started).ok();

        let request = json!({"threadId":thread,"action":"build","payload":{},"expectedVersion":1});
        sqlx::query("INSERT INTO commands(org_id,actor_id,operation_id,kind,payload_hash,request,state) VALUES($1,$2,'one','external:build','hash',$3,'pending')")
            .bind(world.org).bind(world.owner).bind(&request).execute(&world.state.pool).await?;
        let build = crate::workspace::commands::execute_agent(
            &world.state,
            world.owner,
            thread,
            serde_json::from_value(json!({"operationId":"one","expectedVersion":1,"action":"build","payload":{}}))?,
        )
        .await;
        let build = answered("the build command", build);
        anyhow::ensure!(refused.is_empty(), "waited for themselves: {refused:?}");
        anyhow::ensure!(
            matches!(build, Err(AppError::Conflict(_))),
            "a recorded build that is not finished stays read-only"
        );
        Ok(())
    })
    .await
}

/// The vocabulary's own background steps and a person's corrections, on the single connection a
/// small workspace gives its background work. The review step once logged a pool timeout there
/// every twenty seconds, and such a workspace never learned a term.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; run alone"]
async fn postgres_s3_vocabulary_works_on_a_single_connection() -> anyhow::Result<()> {
    use crate::vocabulary::{dreaming, evidence, seed, terms};
    on_studio_pool("connections_vocabulary", 1, |world| async move {
        world.publish("first").await?;
        let (state, org, project, owner) = (&world.state, world.org, world.project, world.owner);
        let mut failed = Vec::new();
        let mut step = |name: &str, at: Instant, error: Option<String>| {
            println!(
                "MEASURE {name} on one connection: {} after {:?}",
                error.as_deref().unwrap_or("done"),
                at.elapsed()
            );
            if error.is_some() {
                failed.push(name.to_owned());
            }
        };

        let at = Instant::now();
        let seeded = seed::seed(state, org, project).await;
        step(
            "the starter terms",
            at,
            seeded.err().map(|e| format!("{e:?}")),
        );
        // New text and a review due: the claim reads the project's terms, and a run starts.
        evidence::record(
            state,
            org,
            project,
            evidence::Source::Thread,
            "message:connections/one",
            Some(owner),
            "A harbour is where ships are loaded.",
        )
        .await?;
        sqlx::query("UPDATE vocabulary_settings SET next_due_at=now()-interval '1 minute',review_due_at=now()-interval '1 minute' WHERE project_id=$1")
            .bind(project).execute(&state.pool).await?;
        let at = Instant::now();
        let run = dreaming::claim(state).await;
        let claimed = match &run {
            Ok(Some(run)) => Some(run.id),
            _ => None,
        };
        step(
            "the vocabulary review",
            at,
            run.err().map(|e| format!("{e:?}")),
        );

        let mut written = Vec::new();
        for name in ["Harbour", "Quay"] {
            let draft = terms::Draft {
                preferred: name.into(),
                definition: "Where ships are loaded.".into(),
                ..terms::Draft::default()
            };
            let at = Instant::now();
            let term = terms::correct(
                state,
                org,
                project,
                owner,
                None,
                &draft,
                "studio:test",
                &format!("correct-{name}"),
            )
            .await;
            written.extend(
                term.as_ref()
                    .ok()
                    .and_then(|t| t["term"].as_str()?.parse::<Uuid>().ok()),
            );
            step("a person's term", at, term.err().map(|e| format!("{e:?}")));
        }
        if let [first, second] = written[..] {
            let change: Uuid =
                sqlx::query_scalar("SELECT id FROM vocabulary_changes WHERE term_id=$1")
                    .bind(first)
                    .fetch_one(&state.pool)
                    .await?;
            let at = Instant::now();
            let undone = terms::undo(state, org, project, owner, change).await;
            step("an undo", at, undone.err().map(|e| format!("{e:?}")));
            anyhow::ensure!(
                matches!(
                    terms::undo(state, org, project, owner, change).await,
                    Err(AppError::Conflict(_))
                ),
                "a change is undone once"
            );
            let at = Instant::now();
            let retired = terms::not_a_term(state, org, project, owner, second).await;
            step("not a term", at, retired.err().map(|e| format!("{e:?}")));
        }
        anyhow::ensure!(failed.is_empty(), "waited for themselves: {failed:?}");
        let claimed = claimed.context("the due review was not claimed")?;
        let (texts, terms): (i32, i32) = sqlx::query_as(
            "SELECT cardinality(evidence_ids),cardinality(review_ids) FROM vocabulary_runs WHERE id=$1",
        )
        .bind(claimed)
        .fetch_one(&state.pool)
        .await?;
        anyhow::ensure!(texts == 1 && terms > 0, "the run reads the text and reviews terms: {texts}, {terms}");
        Ok(())
    })
    .await
}
