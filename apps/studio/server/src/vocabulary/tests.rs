//! PostgreSQL + S3 contract for project-mode dreaming (ADR 0012): capture, claim,
//! snapshot, whole-batch verification, automatic apply with receipts and a feed entry,
//! replay, undo with suppression, human corrections, holds for private-only names,
//! staleness, the pause, and separation from private dreaming. Proposals are scripted.
use super::*;
use crate::intelligence::{ExecutionContext, browser_context};
use crate::knowledge_files::{self, Storage};
use anyhow::Context;
use sqlx::PgPool;
use std::sync::Arc;

mod closed;
mod refused_text;

struct World {
    state: AppState,
    org: Uuid,
    project: Uuid,
    alice: Uuid,
    bob: Uuid,
}

async fn world(pool: PgPool) -> anyhow::Result<World> {
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: String::new(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "product-vocabulary".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let (alice, bob) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    for (id, name) in [(alice, "Alice"), (bob, "Bob")] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
            .bind(id)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, alice).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
        .bind(org)
        .bind(bob)
        .execute(&mut *tx)
        .await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, org, bob)
        .await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Product','product')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(alice).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(World {
        state,
        org,
        project,
        alice,
        bob,
    })
}

impl World {
    /// A conversation as Studio creates it: a private Chief session, or a project thread's.
    async fn conversation(&self, user: Uuid, thread: bool) -> anyhow::Result<Uuid> {
        self.conversation_in(user, thread, self.project).await
    }
    async fn conversation_in(
        &self,
        user: Uuid,
        thread: bool,
        project: Uuid,
    ) -> anyhow::Result<Uuid> {
        let id = Uuid::new_v4();
        let mut tx = self.state.pool.begin().await?;
        let thread_id = if thread {
            let thread = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',false,$4)")
                .bind(thread).bind(self.org).bind(project).bind(user).execute(&mut *tx).await?;
            Some(thread)
        } else {
            None
        };
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$4,$2,'conversation',$5,$3)")
            .bind(id).bind(self.org).bind(user).bind(project).bind(!thread).execute(&mut *tx).await?;
        self.state
            .authz
            .grant_owner_in_tx(&mut tx, self.org, id, user)
            .await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,thread_id,creator_id,creation_operation,application_id) VALUES($1,$2,$5,$6,$3,$4,'system-agent')")
            .bind(id).bind(self.org).bind(user).bind(format!("test-{id}")).bind(project).bind(thread_id).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(id)
    }
    async fn say(&self, user: Uuid, conversation: Uuid, text: &str) -> anyhow::Result<String> {
        let operation = format!("message-{}", Uuid::new_v4());
        sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,$4,'agent_message','test',$5,'complete')")
            .bind(self.org).bind(conversation).bind(user).bind(&operation)
            .bind(json!({"text":text,"sourceKind":"human"})).execute(&self.state.pool).await?;
        evidence::capture_message(&self.state, self.org, user, conversation, &operation, text)
            .await;
        Ok(operation)
    }
    async fn direct(&self) -> anyhow::Result<ExecutionContext> {
        let mut ctx = browser_context(&self.state, self.alice, self.org, None).await?;
        ctx.capabilities.push(dreaming::DIRECT.into());
        Ok(ctx)
    }
    async fn claim(&self) -> anyhow::Result<dreaming::Claimed> {
        sqlx::query("UPDATE vocabulary_settings SET next_due_at=now()-interval '1 minute' WHERE project_id=$1")
            .bind(self.project).execute(&self.state.pool).await?;
        dreaming::claim(&self.state)
            .await?
            .context("a due vocabulary run")
    }
    async fn snapshot(&self, run: Uuid) -> anyhow::Result<Value> {
        Ok(dreaming::snapshot(&self.state, &self.direct().await?, &json!({"runId":run})).await?)
    }
    async fn propose(&self, proposal: Value) -> AppResult<Value> {
        dreaming::propose(
            &self.state,
            &self.direct().await.map_err(AppError::Internal)?,
            &proposal,
        )
        .await
    }
    fn evidence_id(snapshot: &Value, text: &str) -> Value {
        snapshot["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["text"].as_str().is_some_and(|t| t.contains(text)))
            .map(|e| e["evidenceId"].clone())
            .unwrap_or(Value::Null)
    }
    /// The state of a message's text, whether it is still kept, and its judged tries.
    async fn text(&self, operation: &str) -> anyhow::Result<(String, bool, i64)> {
        Ok(sqlx::query_as("SELECT state,excerpt IS NOT NULL,attempts FROM vocabulary_evidence WHERE project_id=$1 AND reference LIKE '%/'||$2")
            .bind(self.project).bind(operation).fetch_one(&self.state.pool).await?)
    }
    async fn term(
        &self,
        preferred: &str,
    ) -> anyhow::Result<
        Option<(
            Uuid,
            knowledge_files::okf::TermSpec,
            Option<knowledge_files::okf::Status>,
        )>,
    > {
        let graph = knowledge_files::system_graph(&self.state, self.project).await?;
        Ok(graph.nodes.values().find_map(|n| {
            let c = n.concept.as_ref()?;
            let t = c.term.as_ref()?;
            (t.preferred == preferred).then(|| (n.id, t.clone(), c.status))
        }))
    }
}

async fn isolated<F, Fut>(name: &str, exercise: F) -> anyhow::Result<()>
where
    F: FnOnce(World) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = anyhow::Result<()>> + Send + 'static,
{
    studio_db::test_util::isolated(
        name,
        |pool| async move { exercise(world(pool).await?).await },
    )
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_runs_learn_apply_undo_and_hold() -> anyhow::Result<()> {
    isolated("vocabulary_runs", |w| async move {
        let _ = Storage::configured()?;
        // Capture: a project thread message is shared; a person's own session is private.
        let thread = w.conversation(w.alice, true).await?;
        let alices = w.conversation(w.alice, false).await?;
        let bobs = w.conversation(w.bob, false).await?;
        w.say(w.alice, thread, "A pitch is the agreed thing we build, and it is split into tasks.").await?;
        w.say(w.alice, alices, "Lighthouse is behind schedule.").await?;
        w.say(w.bob, bobs, "Bob's private codename is Nightjar.").await?;
        // A session belongs to its own project: a name Alice uses in another project's
        // session never becomes evidence here, even though this project could use it.
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other','other')")
            .bind(other).bind(w.org).execute(&w.state.pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(other).bind(w.org).bind(w.alice).execute(&w.state.pool).await?;
        let elsewhere = w.conversation_in(w.alice, false, other).await?;
        w.say(w.alice, elsewhere, "We call the overview card the Brief Summary.").await?;
        let there: i64 = sqlx::query_scalar("SELECT count(*) FROM vocabulary_evidence WHERE project_id=$1 AND private")
            .bind(other).fetch_one(&w.state.pool).await?;
        assert_eq!(there, 1);
        let counts: Vec<(bool, i64)> = sqlx::query_as("SELECT private,count(*) FROM vocabulary_evidence WHERE project_id=$1 GROUP BY private ORDER BY private")
            .bind(w.project).fetch_all(&w.state.pool).await?;
        assert_eq!(counts, vec![(false, 1), (true, 2)]);

        // A run reads shared evidence and at most one author's private evidence.
        let run = w.claim().await?;
        assert_eq!(run.actor, w.alice);
        let snapshot = w.snapshot(run.id).await?;
        let texts: Vec<&str> = snapshot["evidence"].as_array().unwrap().iter().filter_map(|e| e["text"].as_str()).collect();
        assert!(texts.iter().any(|t| t.contains("pitch")) && texts.iter().any(|t| t.contains("Lighthouse")));
        assert!(!texts.iter().any(|t| t.contains("Nightjar")), "another person's private text is never offered");
        let shared = World::evidence_id(&snapshot, "pitch");

        // A batch with nothing sound left is rejected whole; its evidence is released. (A sound
        // operation beside a refused one is kept: verify.rs tests that.)
        let rejected = w.propose(json!({"runId":run.id,"operations":[
            {"op":"createTerm","term":{"preferred":"RC","definition":"An invented name."},"evidence":[shared]}]})).await?;
        assert_eq!(rejected["outcome"], "rejected");
        assert_eq!(rejected["reasons"][0]["code"], "name_not_in_evidence");
        assert!(w.term("Pitch").await?.is_none());

        // The next run applies a valid batch automatically; a private-only name is held.
        let run = w.claim().await?;
        let snapshot = w.snapshot(run.id).await?;
        let shared = World::evidence_id(&snapshot, "pitch");
        let private = World::evidence_id(&snapshot, "Lighthouse");
        let proposal = json!({"runId":run.id,"operations":[
            {"op":"createTerm","term":{"preferred":"Pitch","aliases":[],"definition":"The agreed thing we build, split into tasks."},"evidence":[shared]},
            {"op":"createTerm","term":{"preferred":"Lighthouse","definition":"Lighthouse is behind schedule."},"evidence":[private]}]});
        let applied = w.propose(proposal.clone()).await?;
        assert_eq!(applied["outcome"], "applied", "{applied}");
        assert_eq!(applied["held"][0]["name"], "Lighthouse");
        let (pitch, spec, status) = w.term("Pitch").await?.context("Pitch applied")?;
        assert_eq!(status, Some(knowledge_files::okf::Status::Accepted));
        assert_eq!(spec.origin, knowledge_files::okf::Origin::Learned);
        assert!(w.term("Lighthouse").await?.is_none(), "held, not published");
        let (receipt, channel): (Uuid, Option<String>) = sqlx::query_as("SELECT actor_id,channel FROM knowledge_file_acceptances WHERE project_id=$1 AND file_id=$2")
            .bind(w.project).bind(pitch).fetch_one(&w.state.pool).await?;
        assert_eq!(receipt, knowledge_files::acceptance::SYSTEM_VOCABULARY);
        assert_eq!(channel.as_deref(), Some(knowledge_files::acceptance::Channel::System.as_str()));
        let held: i64 = sqlx::query_scalar("SELECT count(*) FROM vocabulary_evidence WHERE project_id=$1 AND state='held'").bind(w.project).fetch_one(&w.state.pool).await?;
        assert_eq!(held, 1);
        // A duplicate callback replays; a different proposal for the settled run conflicts.
        assert_eq!(w.propose(proposal).await?, applied);
        assert!(matches!(w.propose(json!({"runId":run.id,"noChange":{"reason":"x"}})).await, Err(AppError::Conflict(_))));
        // So does one that names a term which is gone by now: the run did record something.
        assert!(matches!(w.propose(json!({"runId":run.id,"operations":[{"op":"reviewed","term":"Nothing"}]})).await, Err(AppError::Conflict(_))));

        // The feed shows the change; Undo retires the created term and suppresses it.
        let change: Uuid = sqlx::query_scalar("SELECT id FROM vocabulary_changes WHERE project_id=$1 AND term_id=$2 AND operation='create'")
            .bind(w.project).bind(pitch).fetch_one(&w.state.pool).await?;
        terms::undo(&w.state, w.org, w.project, w.bob, change).await?;
        assert_eq!(w.term("Pitch").await?.context("kept as history")?.2, Some(knowledge_files::okf::Status::Retired));
        assert!(matches!(terms::undo(&w.state, w.org, w.project, w.bob, change).await, Err(AppError::Conflict(_))));
        // The same wording is not learned again.
        w.say(w.alice, thread, "Every pitch needs an owner.").await?;
        let run = w.claim().await?;
        let snapshot = w.snapshot(run.id).await?;
        let again = World::evidence_id(&snapshot, "owner");
        let refused = w.propose(json!({"runId":run.id,"operations":[
            {"op":"createTerm","term":{"preferred":"Pitch","definition":"Every pitch needs an owner."},"evidence":[again]}]})).await?;
        assert_eq!(refused["outcome"], "rejected");
        assert_eq!(refused["reasons"][0]["code"], "suppressed", "{refused}");

        // A person's correction is human-made; learning may not rewrite it.
        terms::correct(&w.state, w.org, w.project, w.alice, None, &terms::Draft {
            preferred: "Task".into(), definition: "One piece of work in a pitch.".into(), ..terms::Draft::default()
        }, "studio:test", "correct-task").await?;
        let (task, spec, _) = w.term("Task").await?.context("Task corrected")?;
        assert_eq!(spec.origin, knowledge_files::okf::Origin::Human);
        let run = w.claim().await?;
        let snapshot = w.snapshot(run.id).await?;
        let sha = snapshot["terms"].as_array().unwrap().iter().find(|t| t["id"] == json!(task)).unwrap()["expectedSha"].clone();
        let evidence = snapshot["evidence"][0]["evidenceId"].clone();
        // An empty ID is refused by field and leaves the run open; the next try may use the name.
        let empty = w.propose(json!({"runId":run.id,"operations":[
            {"op":"mergeTerms","keep":"","retire":"","evidence":[evidence]}]})).await;
        assert!(matches!(&empty, Err(AppError::Invalid(m)) if m.contains("no term in keep and retire")), "{empty:?}");
        let rewrite = w.propose(json!({"runId":run.id,"operations":[
            {"op":"reviseTerm","target":"Task","expectedSha":sha,"patch":{"definition":"Every pitch needs an owner."},"evidence":[evidence]}]})).await?;
        assert_eq!(rewrite["reasons"][0]["code"], "human_made", "{rewrite}");

        // Paused projects are never claimed; private dreaming keeps its own slots.
        settings::update(&w.state, w.org, w.project, w.alice, Some(true), None).await?;
        w.say(w.alice, thread, "A pitch has a deadline.").await?;
        sqlx::query("UPDATE vocabulary_settings SET next_due_at=now()-interval '1 minute' WHERE project_id=$1").bind(w.project).execute(&w.state.pool).await?;
        assert!(dreaming::claim(&w.state).await?.is_none(), "paused");
        settings::update(&w.state, w.org, w.project, w.alice, Some(false), None).await?;
        let active = w.claim().await?;
        let memory_active: i64 = sqlx::query_scalar("SELECT count(*) FROM memory_dream_runs WHERE state='proposing'").fetch_one(&w.state.pool).await?;
        assert_eq!(memory_active, 0, "vocabulary runs never occupy private dreaming's slots");
        // Knowledge that moved after the snapshot makes the run stale, not applied.
        terms::correct(&w.state, w.org, w.project, w.alice, Some(task), &terms::Draft {
            preferred: "Task".into(), aliases: vec!["work item".into()], definition: "One piece of work in a pitch.".into(), ..terms::Draft::default()
        }, "studio:test", "correct-task-2").await?;
        let stale = w.propose(json!({"runId":active.id,"noChange":{"reason":"nothing new"}})).await?;
        assert_eq!(stale["outcome"], "stale");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_seeds_bootstraps_by_area_and_learning_overrides_seed()
-> anyhow::Result<()> {
    isolated("vocabulary_seed", |w| async move {
        // Every project starts with the seed terms, once.
        seed::seed_pending(&w.state).await?;
        seed::seed_pending(&w.state).await?;
        for name in ["Brief", "Spec", "Plan", "Task", "Release"] {
            let (_, spec, status) = w.term(name).await?.with_context(|| format!("seed {name}"))?;
            assert_eq!(spec.origin, knowledge_files::okf::Origin::Seed);
            assert_eq!(status, Some(knowledge_files::okf::Status::Accepted));
        }
        let seeds: i64 = sqlx::query_scalar("SELECT count(*) FROM vocabulary_changes WHERE project_id=$1 AND operation='seed'")
            .bind(w.project).fetch_one(&w.state.pool).await?;
        assert_eq!(seeds, 5, "seeded once");
        // A first inventory bootstraps area by area: one area per run.
        let tree = system_product_inventory::MemoryTree {
            files: [
                ("db/0001.sql", "CREATE TABLE tickets (id uuid, title text);"),
                ("web/src/ticket.ts", "export interface Ticket {}\nexport function closeTicket() {}"),
            ]
            .into_iter()
            .map(|(p, c)| (p.to_owned(), c.as_bytes().to_vec()))
            .collect(),
        };
        let inventory = system_product_inventory::scan("acme/app", "c1", &tree, &system_product_inventory::default_scanners());
        let areas = seed::bootstrap(&w.state, w.org, w.project, &inventory).await?;
        assert!(areas >= 2, "{areas}");
        settings::due_now(&w.state, w.org, w.project, "bootstrap").await?;
        let run = dreaming::claim(&w.state).await?.context("bootstrap run")?;
        let leased: Vec<Uuid> = sqlx::query_scalar("SELECT evidence_ids FROM vocabulary_runs WHERE id=$1")
            .bind(run.id).fetch_one(&w.state.pool).await?;
        assert_eq!(leased.len(), 1, "one area per bootstrap run");
        let mode: String = sqlx::query_scalar("SELECT mode FROM vocabulary_runs WHERE id=$1").bind(run.id).fetch_one(&w.state.pool).await?;
        assert_eq!(mode, "bootstrap");
        let status = dreaming::status(&w.state, w.project).await?;
        assert!(status["bootstrap"]["areas"].as_i64().unwrap() >= 2);
        w.snapshot(run.id).await?;
        w.propose(json!({"runId":run.id,"noChange":{"reason":"area read"}})).await?;
        // vocab-010: the team says ticket, never task; learning replaces the seed name.
        sqlx::query("UPDATE vocabulary_evidence SET state='settled' WHERE project_id=$1 AND state='pending'")
            .bind(w.project).execute(&w.state.pool).await?;
        let thread = w.conversation(w.alice, true).await?;
        w.say(w.alice, thread, "Close the ticket when it ships; every ticket needs a reviewer.").await?;
        let run = w.claim().await?;
        let snapshot = w.snapshot(run.id).await?;
        let (task, _, _) = w.term("Task").await?.context("seed Task")?;
        let sha = snapshot["terms"].as_array().unwrap().iter().find(|t| t["id"] == json!(task)).unwrap()["expectedSha"].clone();
        let evidence = World::evidence_id(&snapshot, "ticket");
        let applied = w.propose(json!({"runId":run.id,"operations":[
            {"op":"reviseTerm","target":task,"expectedSha":sha,"patch":{"preferred":"Ticket"},"evidence":[evidence]}]})).await?;
        assert_eq!(applied["outcome"], "applied", "{applied}");
        let (same, spec, _) = w.term("Ticket").await?.context("renamed")?;
        assert_eq!(same, task, "the term keeps its stable ID");
        assert_eq!(spec.origin, knowledge_files::okf::Origin::Learned);
        assert!(spec.aliases.contains(&"Task".to_owned()));
        // Undo restores the seed and suppresses the change.
        let change: Uuid = sqlx::query_scalar("SELECT id FROM vocabulary_changes WHERE project_id=$1 AND term_id=$2 AND operation='revise'")
            .bind(w.project).bind(task).fetch_one(&w.state.pool).await?;
        terms::undo(&w.state, w.org, w.project, w.alice, change).await?;
        let (_, restored, _) = w.term("Task").await?.context("seed restored")?;
        assert_eq!(restored.origin, knowledge_files::okf::Origin::Seed);
        let suppressed: i64 = sqlx::query_scalar("SELECT count(*) FROM vocabulary_suppressions WHERE project_id=$1 AND reason='undo'")
            .bind(w.project).fetch_one(&w.state.pool).await?;
        assert_eq!(suppressed, 1);
        Ok(())
    })
    .await
}

/// A run nobody could send, that ran out of time or that a restart ended says nothing about what
/// it was to read. Its evidence keeps its text, waits longer each time, and is set aside after
/// three such runs. Only judged proposals use evidence up.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_evidence_outlives_runs_that_gave_no_answer() -> anyhow::Result<()> {
    isolated("vocabulary_unanswered", |w| async move {
        use crate::integrations::conversations::fake_harness::Environment;
        let _environment = Environment::capture();
        // SAFETY: isolated database smokes run serially; Environment restores these.
        unsafe { std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", "{}") };
        let pool = w.state.pool.clone();
        let thread = w.conversation(w.alice, true).await?;
        w.say(w.alice, thread, "A pitch is the agreed thing we build.").await?;
        sqlx::query("UPDATE vocabulary_settings SET review_due_at=now()+interval '1 day'").execute(&pool).await?;
        let evidence = || async {
            sqlx::query_as::<_, (String, i64, bool)>("SELECT state,attempts,excerpt IS NOT NULL FROM vocabulary_evidence")
                .fetch_one(&pool).await
        };
        let due = || async {
            sqlx::query("UPDATE vocabulary_settings SET next_due_at=now()-interval '1 minute'").execute(&pool).await
        };
        let hours = || async {
            sqlx::query_scalar::<_, f64>("SELECT extract(epoch FROM next_due_at-now())::float8/3600 FROM vocabulary_settings")
                .fetch_one(&pool).await
        };
        let runs = || async {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM vocabulary_runs").fetch_one(&pool).await
        };
        let kept = ("pending".to_owned(), 0, true);

        // Two failed sends, then a run whose lease ran out before it was delivered.
        due().await?;
        dreaming::tick(&w.state, &w.state).await?;
        assert_eq!(evidence().await?, kept, "after one failed send");
        let first = hours().await?;
        dreaming::tick(&w.state, &w.state).await?;
        assert_eq!(runs().await?, 1, "a failing send does not repeat at once");
        due().await?;
        dreaming::tick(&w.state, &w.state).await?;
        assert_eq!(evidence().await?, kept, "after two failed sends");
        assert!(hours().await? >= first * 1.9, "the second wait is longer: {first} then {}", hours().await?);
        due().await?;
        dreaming::claim(&w.state).await?.context("a due run")?;
        let lapse = |error: Option<&'static str>| {
            let pool = pool.clone();
            async move {
                sqlx::query("UPDATE vocabulary_runs SET lease_until=now()-interval '1 second',dispatch_operation='op',error=$1 WHERE state='proposing'")
                    .bind(error).execute(&pool).await
            }
        };
        lapse(Some("Dispatch pending: the agent is starting")).await?;
        assert_eq!(dreaming::expire_leases(&w.state).await?, 1);
        assert_eq!(evidence().await?, kept, "after a run that was never delivered");
        let reason: String = sqlx::query_scalar("SELECT error FROM vocabulary_runs WHERE state='expired'").fetch_one(&pool).await?;
        assert!(reason.contains("never delivered. Dispatch pending: the agent is starting"), "{reason}");

        // As the release before counted them: three runs, two of them on the evidence as attempts.
        sqlx::query("UPDATE vocabulary_evidence SET attempts=2,unanswered=0").execute(&pool).await?;
        let order = |when: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query(&format!("INSERT INTO evidence_recounts(kind,requested_at) VALUES('vocabulary',{when}) ON CONFLICT(kind) DO UPDATE SET requested_at=EXCLUDED.requested_at"))
                    .execute(&pool).await
            }
        };
        order("now()-interval '1 day'").await?;
        assert_eq!(dreaming::separate_unanswered(&w.state).await?, 0, "runs that ended after the migration were counted right");
        // Two Studios that start together carry out one order once.
        order("now()").await?;
        let (one, two) = tokio::join!(dreaming::separate_unanswered(&w.state), dreaming::separate_unanswered(&w.state));
        assert_eq!(one? + two?, 1);
        let tried: i64 = sqlx::query_scalar("SELECT attempts+unanswered FROM vocabulary_evidence").fetch_one(&pool).await?;
        assert_eq!(tried, 2, "the correction gives no try back, so it starts no run");
        assert_eq!(evidence().await?, kept, "attempts from runs without an answer are given back");
        sqlx::query("UPDATE vocabulary_evidence SET attempts=2,unanswered=0").execute(&pool).await?;
        assert_eq!(dreaming::separate_unanswered(&w.state).await?, 0, "a later start changes nothing");
        assert_eq!(evidence().await?.1, 2);
        sqlx::query("UPDATE vocabulary_evidence SET unanswered=3").execute(&pool).await?;

        // Set aside: no further run starts for it, and people can see how much waits.
        due().await?;
        assert!(dreaming::claim(&w.state).await?.is_none(), "set aside after three runs");
        assert_eq!(runs().await?, 3);
        assert_eq!(dreaming::status(&w.state, w.project).await?["setAside"], 1);
        // However much is set aside, it takes no room from new evidence and loses no text to it.
        sqlx::query("INSERT INTO vocabulary_evidence(id,org_id,project_id,source,reference,private,author_id,excerpt,digest,expires_at,unanswered) SELECT gen_random_uuid(),org_id,project_id,source,'aside:'||n,private,author_id,excerpt,digest,expires_at,3 FROM vocabulary_evidence,generate_series(1,$1) n")
            .bind(evidence::PENDING_LIMIT as i32).execute(&pool).await?;
        w.say(w.alice, thread, "A slice is one step of a pitch.").await?;
        let kept_text: i64 = sqlx::query_scalar("SELECT count(*) FROM vocabulary_evidence WHERE state='pending' AND excerpt IS NOT NULL").fetch_one(&pool).await?;
        assert_eq!(kept_text, evidence::PENDING_LIMIT + 2, "nothing dropped for the limit");
        sqlx::query("DELETE FROM vocabulary_evidence WHERE reference LIKE 'aside:%' OR excerpt LIKE 'A slice%'").execute(&pool).await?;
        // Evidence kept this way still ends with its retention.
        let mut tx = pool.begin().await?;
        sqlx::query("UPDATE vocabulary_evidence SET expires_at=now()").execute(&mut *tx).await?;
        tx.commit().await?;
        evidence::expire(&w.state).await?;
        let gone = evidence().await?;
        assert_eq!((gone.0.as_str(), gone.2), ("expired", false));

        // A judged proposal still uses it up: the third refusal deletes the text.
        sqlx::query("UPDATE vocabulary_evidence SET state='pending',excerpt='A pitch is the agreed thing we build.',expires_at=now()+interval '1 day',attempts=0,unanswered=0")
            .execute(&pool).await?;
        for refusal in 1..=3_i64 {
            due().await?;
            let run = dreaming::claim(&w.state).await?.context("a due run")?;
            let snapshot = w.snapshot(run.id).await?;
            let cited = World::evidence_id(&snapshot, "pitch");
            let refused = w.propose(json!({"runId":run.id,"operations":[{"op":"createTerm","term":{"preferred":"Nightjar","definition":"A name nobody used."},"evidence":[cited]}]})).await?;
            assert_eq!(refused["outcome"], "rejected", "{refused}");
            let left = evidence().await?;
            assert_eq!((left.1, left.2), (refusal, refusal < 3), "after refusal {refusal}: {left:?}");
        }
        // A run the agent had taken and never answered counts as ours too.
        sqlx::query("UPDATE vocabulary_evidence SET state='pending',excerpt='A pitch is the agreed thing we build.',attempts=2,unanswered=0")
            .execute(&pool).await?;
        due().await?;
        dreaming::claim(&w.state).await?.context("a due run")?;
        lapse(None).await?;
        dreaming::expire_leases(&w.state).await?;
        assert_eq!(evidence().await?, ("pending".into(), 2, true));
        Ok(())
    })
    .await
}

/// What runs without an answer set aside waits for a run again once one is answered, as far as
/// there is room, and only so much of it is kept. What goes over the limit is counted.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_set_aside_comes_back_after_an_answer_and_is_bounded()
-> anyhow::Result<()> {
    isolated("vocabulary_taken_up", |w| async move {
        let pool = w.state.pool.clone();
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other','other')")
            .bind(other).bind(w.org).execute(&pool).await?;
        let thread = w.conversation(w.alice, true).await?;
        for text in ["A pitch is the agreed thing we build.", "A slice is one step of a pitch."] {
            w.say(w.alice, thread, text).await?;
        }
        sqlx::query("UPDATE vocabulary_settings SET review_due_at=now()+interval '1 day'").execute(&pool).await?;
        let copies = |project: Uuid, name: &'static str, author: Option<Uuid>, count: i64| {
            let pool = pool.clone();
            async move {
                sqlx::query("INSERT INTO vocabulary_evidence(id,org_id,project_id,source,reference,private,author_id,excerpt,digest,expires_at,unanswered) SELECT gen_random_uuid(),org_id,$1,source,$2||n,private,$3,excerpt,digest,expires_at,3 FROM vocabulary_evidence,generate_series(1,$4) n WHERE excerpt LIKE 'A pitch%' AND reference LIKE 'message:%'")
                    .bind(project).bind(name).bind(author).bind(count).execute(&pool).await
            }
        };
        copies(other, "elsewhere:", Some(w.alice), 1).await?;
        sqlx::query("UPDATE vocabulary_evidence SET unanswered=3").execute(&pool).await?;
        // Texts kept in this project: waiting for a run, and set aside.
        let texts = || async {
            sqlx::query_as::<_, (i64, i64)>("SELECT count(*) FILTER (WHERE attempts+unanswered<3),count(*) FILTER (WHERE attempts+unanswered>=3) FROM vocabulary_evidence WHERE project_id=$1 AND state='pending' AND excerpt IS NOT NULL")
                .bind(w.project).fetch_one(&pool).await
        };
        let answer = |cites: &'static str| {
            let w = &w;
            async move {
                let run = w.claim().await?;
                let snapshot = w.snapshot(run.id).await?;
                assert_eq!(snapshot["evidence"].as_array().map(Vec::len), Some(1), "only what is not set aside");
                let cited = World::evidence_id(&snapshot, cites);
                let answered = w.propose(json!({"runId":run.id,"operations":[{"op":"createTerm","term":{"preferred":"Nightjar","definition":"A name nobody used."},"evidence":[cited]}]})).await?;
                assert_eq!(answered["outcome"], "rejected", "{answered}");
                anyhow::Ok(())
            }
        };
        assert_eq!(texts().await?, (0, 2));

        // A refused answer is an answer: the project's own texts wait again, no other's.
        w.say(w.alice, thread, "A crew ships a slice.").await?;
        answer("crew").await?;
        assert_eq!(texts().await?, (3, 0));
        let elsewhere: i64 = sqlx::query_scalar("SELECT unanswered FROM vocabulary_evidence WHERE project_id=$1").bind(other).fetch_one(&pool).await?;
        assert_eq!(elsewhere, 3);
        let next = w.claim().await?;
        assert_eq!(w.snapshot(next.id).await?["evidence"].as_array().map(Vec::len), Some(3));
        sqlx::query("UPDATE vocabulary_runs SET state='stale' WHERE id=$1").bind(next.id).execute(&pool).await?;

        // More than there is room for: some come back, the rest stay set aside, none is lost.
        sqlx::query("UPDATE vocabulary_evidence SET state='pending',run_id=NULL,unanswered=3 WHERE project_id=$1").bind(w.project).execute(&pool).await?;
        copies(w.project, "aside:", Some(w.alice), evidence::PENDING_LIMIT).await?;
        w.say(w.alice, thread, "A bet is a pitch we chose.").await?;
        answer("A bet").await?;
        let room = evidence::PENDING_LIMIT - record::HEADROOM;
        assert_eq!(texts().await?, (room, evidence::PENDING_LIMIT + 4 - room));
        assert_eq!(dreaming::status(&w.state, w.project).await?["dropped"], 0);

        // A run that sets one more aside keeps the limit: agent-written text goes first, then the
        // oldest, and the status counts all of it.
        sqlx::query("UPDATE vocabulary_evidence SET unanswered=3 WHERE project_id=$1").bind(w.project).execute(&pool).await?;
        copies(w.project, "agent:", None, 1).await?;
        w.say(w.alice, thread, "A cooldown follows each cycle.").await?;
        sqlx::query("UPDATE vocabulary_evidence SET unanswered=2 WHERE excerpt LIKE 'A cooldown%'").execute(&pool).await?;
        w.claim().await?;
        sqlx::query("UPDATE vocabulary_runs SET lease_until=now()-interval '1 second' WHERE state='proposing'").execute(&pool).await?;
        assert_eq!(dreaming::expire_leases(&w.state).await?, 1);
        assert_eq!(texts().await?, (0, evidence::PENDING_LIMIT));
        let status = dreaming::status(&w.state, w.project).await?;
        assert_eq!((status["setAside"].as_i64(), status["dropped"].as_i64()), (Some(evidence::PENDING_LIMIT), Some(6)), "{status}");
        let kept: (bool, bool) = sqlx::query_as("SELECT bool_or(excerpt LIKE 'A cooldown%'),bool_or(author_id IS NULL) FROM vocabulary_evidence WHERE project_id=$1 AND state='pending' AND excerpt IS NOT NULL")
            .bind(w.project).fetch_one(&pool).await?;
        assert_eq!(kept, (true, false), "the newest words of a person stay, agent-written text goes");
        Ok(())
    })
    .await
}

/// What the model gets of a tool result: all of it up to 64 KiB, else the first half of that
/// (`bounded` in apps/agent/src/redaction.rs).
fn as_the_model_gets_it(result: &Value) -> String {
    let mut text = result.to_string();
    if text.len() > 64 * 1024 {
        let end = (0..=32 * 1024)
            .rev()
            .find(|at| text.is_char_boundary(*at))
            .unwrap_or(0);
        text.truncate(end);
    }
    text
}

/// In a project with 400 documents, mostly terms, a run is given every text it is to learn from,
/// the terms those texts name, and a way to read the terms that were left out.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_of_400_documents_still_learns_from_every_text() -> anyhow::Result<()>
{
    isolated("vocabulary_large", |w| async move {
        const FIRST: [&str; 20] = [
            "Billing", "Release", "Customer", "Support", "Invoice", "Shipping", "Access", "Partner",
            "Storage", "Payroll", "Audit", "Booking", "Pricing", "Contract", "Harvest", "Garden",
            "Library", "Museum", "Theatre", "Kitchen",
        ];
        const SECOND: [&str; 20] = [
            "window", "ticket", "queue", "ledger", "profile", "batch", "review", "token", "route",
            "bundle", "alert", "policy", "owner", "draft", "folder", "summary", "counter", "marker",
            "outline", "basket",
        ];
        let mut head = None;
        for first in FIRST {
            let mut files = Vec::new();
            for second in SECOND {
                let id = Uuid::new_v4();
                let spec = terms::Draft {
                    preferred: format!("{first} {second}"),
                    definition: format!(
                        "The {second} the {first} team keeps for one account, from the day it is opened until the day it is closed."
                    ),
                    ..terms::Draft::default()
                }
                .spec(knowledge_files::okf::Origin::Learned);
                let content = terms::render(terms::Render {
                    id,
                    previous: None,
                    spec: &spec,
                    status: knowledge_files::okf::Status::Accepted,
                    sources: &["seed:test".to_owned()],
                    note: "Test vocabulary.",
                    capture_id: None,
                })?;
                let path = format!("vocabulary/{first}-{second}.md").to_lowercase();
                files.push((id, path, content));
            }
            let mut tx = w.state.pool.begin().await?;
            settings::ensure(&mut tx, w.org, w.project).await?;
            head = Some(
                terms::apply(
                    &mut tx,
                    w.org,
                    w.project,
                    None,
                    terms::system_actor(),
                    head,
                    &format!("test-terms-{first}"),
                    "Test vocabulary.",
                    files,
                    &[],
                )
                .await?,
            );
            tx.commit().await?;
        }
        let thread = w.conversation(w.alice, true).await?;
        for at in 0..9 {
            let told = format!("Note {at} about the week. ").repeat(30);
            w.say(w.alice, thread, &told).await?;
        }
        w.say(w.alice, thread, "A crew is the group that ships a slice. It opens the Museum ledger.").await?;

        let run = w.claim().await?;
        let snapshot = w.snapshot(run.id).await?;
        let given = as_the_model_gets_it(&snapshot);
        let evidence: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM vocabulary_evidence WHERE run_id=$1")
            .bind(run.id).fetch_all(&w.state.pool).await?;
        assert_eq!(evidence.len(), 10);
        for id in &evidence {
            assert!(
                given.contains(&format!("\"evidenceId\":\"{id}\"")),
                "the model is not given text {id}; the snapshot has {} bytes", snapshot.to_string().len()
            );
        }
        assert!(given.contains("A crew is the group that ships a slice."), "the last text is given");
        assert!(given.contains("\"proposalShape\""), "the model is told how to answer");

        // The term a text names is there in full, and the ones left out are named and can be read.
        let full = |answer: &Value, name: &str| {
            answer["terms"].as_array().into_iter().flatten().find(|t| t["preferred"] == name).cloned()
        };
        let named = full(&snapshot, "Museum ledger").context("the term a text names")?;
        assert!(named["expectedSha"].is_string() && named["definition"].is_string(), "{named}");
        let left_out = snapshot["moreTerms"]["names"].as_array().context("names of the other terms")?;
        let shown = snapshot["terms"].as_array().map_or(0, Vec::len);
        let unlisted = snapshot["moreTerms"]["notListed"].as_u64().unwrap_or(0) as usize;
        assert_eq!(shown + left_out.len() + unlisted, 400, "no term is left out in silence");
        let other = left_out[0].as_str().context("a name")?;
        let answer = dreaming::snapshot(
            &w.state,
            &w.direct().await?,
            &json!({"runId":run.id,"terms":[other, "No such term"]}),
        )
        .await?;
        assert!(full(&answer, other).is_some_and(|t| t["expectedSha"].is_string()), "{answer}");
        assert_eq!(answer["notFound"], json!(["No such term"]));

        // What it learns from the last text is applied.
        let crew = World::evidence_id(&snapshot, "A crew is");
        let applied = w.propose(json!({"runId":run.id,"operations":[
            {"op":"createTerm","term":{"preferred":"Crew","definition":"The group that ships a slice."},"evidence":[crew]}]})).await?;
        assert_eq!(applied["outcome"], "applied", "{applied}");
        assert!(w.term("Crew").await?.is_some());
        Ok(())
    })
    .await
}

/// An answered run settles its texts and deletes them, so it takes no more than it is given whole,
/// and one whose texts do not fit its snapshot ends with every text kept.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_run_never_settles_a_text_it_was_not_given() -> anyhow::Result<()> {
    isolated("vocabulary_unread", |w| async move {
        let texts = |state: &'static str| {
            let pool = w.state.pool.clone();
            async move {
                sqlx::query_scalar::<_, Option<String>>("SELECT excerpt FROM vocabulary_evidence WHERE state=$1 ORDER BY captured_at,id")
                    .bind(state).fetch_all(&pool).await
            }
        };
        let thread = w.conversation(w.alice, true).await?;
        for at in 0..20 {
            let long: String = format!("Note {at} about the week. ").repeat(200);
            w.say(w.alice, thread, &long).await?;
        }
        let run = w.claim().await?;
        let snapshot = w.snapshot(run.id).await?;
        let given = snapshot["evidence"].as_array().context("texts")?;
        assert_eq!(given.len(), 14, "a run takes the texts it can read whole");
        for text in given {
            let length = text["text"].as_str().map_or(0, |t| t.chars().count());
            assert_eq!(length, evidence::EXCERPT, "no text is cut: {text}");
        }
        w.propose(json!({"runId":run.id,"noChange":{"reason":"nothing to learn"}})).await?;
        assert_eq!(texts("settled").await?, vec![None; 14]);
        let waiting = texts("pending").await?;
        assert!(waiting.len() == 6 && waiting.iter().all(Option::is_some), "the others wait");

        // Texts one snapshot cannot hold, as an earlier Studio could give one run: none is lost.
        let run = w.claim().await?;
        sqlx::query("UPDATE vocabulary_evidence SET excerpt=repeat(chr(1),4000) WHERE run_id=$1")
            .bind(run.id).execute(&w.state.pool).await?;
        let refused = w.snapshot(run.id).await;
        assert!(refused.is_err(), "part of the texts is not given: {refused:?}");
        let answered = w.propose(json!({"runId":run.id,"noChange":{"reason":"nothing to learn"}})).await;
        assert!(matches!(answered, Err(AppError::Conflict(_))), "{answered:?}");
        let ended: String = sqlx::query_scalar("SELECT state FROM vocabulary_runs WHERE id=$1")
            .bind(run.id).fetch_one(&w.state.pool).await?;
        assert_eq!(ended, "failed");
        let waiting = texts("pending").await?;
        assert!(waiting.len() == 6 && waiting.iter().all(Option::is_some), "every text is kept");

        // It does not fail like that again: the next runs take fewer, here one text at a time.
        for left in (0..6).rev() {
            let run = w.claim().await?;
            let snapshot = w.snapshot(run.id).await?;
            let given = snapshot["evidence"].as_array().context("texts")?;
            assert_eq!(given.len(), 1);
            assert_eq!(given[0]["text"].as_str().map(str::len), Some(4_000), "the text is whole");
            w.propose(json!({"runId":run.id,"noChange":{"reason":"nothing to learn"}})).await?;
            assert_eq!(texts("pending").await?.len(), left);
        }
        Ok(())
    })
    .await
}

/// A run that never got its snapshot has read none of its texts, so its answer settles none.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_answer_without_its_snapshot_settles_no_text() -> anyhow::Result<()>
{
    isolated("vocabulary_not_read", |w| async move {
        let texts = || async {
            sqlx::query_as::<_, (String, bool)>("SELECT state,excerpt IS NOT NULL FROM vocabulary_evidence ORDER BY captured_at,id")
                .fetch_all(&w.state.pool).await
        };
        let thread = w.conversation(w.alice, true).await?;
        w.say(w.alice, thread, "A crew is the group that ships a slice.").await?;
        w.say(w.alice, thread, "A slice is one part of the work.").await?;
        let both = |state: &str, kept: bool| vec![(state.to_owned(), kept); 2];
        let nothing = |run: Uuid| json!({"runId":run,"noChange":{"reason":"nothing to learn"}});

        // It answers at once, and again after it read only some terms.
        let run = w.claim().await?;
        let skipped = w.propose(nothing(run.id)).await;
        assert!(matches!(&skipped, Err(AppError::Invalid(why)) if why.contains("vocabulary_dream_snapshot")), "{skipped:?}");
        dreaming::snapshot(&w.state, &w.direct().await?, &json!({"runId":run.id,"terms":["Crew"]})).await?;
        let terms_only = w.propose(nothing(run.id)).await;
        assert!(matches!(&terms_only, Err(AppError::Invalid(_))), "{terms_only:?}");
        assert_eq!(texts().await?, both("claimed", true));

        // If it stops there, its texts wait for the next run.
        sqlx::query("UPDATE vocabulary_runs SET lease_until=now()-interval '1 second' WHERE id=$1")
            .bind(run.id).execute(&w.state.pool).await?;
        dreaming::expire_leases(&w.state).await?;
        assert_eq!(texts().await?, both("pending", true));

        // The refusal ends nothing: once the run reads its snapshot, its answer counts.
        let run = w.claim().await?;
        assert!(w.propose(nothing(run.id)).await.is_err());
        w.snapshot(run.id).await?;
        let answered = w.propose(nothing(run.id)).await?;
        assert_eq!(answered["outcome"], "no_change", "{answered}");
        assert_eq!(texts().await?, both("settled", false));
        Ok(())
    })
    .await
}

/// Seeding and one whole step of the loop on a background pool of one connection, as a small
/// workspace has. Each once held that connection and asked the pool for another, so neither ever
/// finished there: no starter term was added and no run was sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_seeds_and_sends_a_run_on_one_background_connection()
-> anyhow::Result<()> {
    use crate::integrations::conversations::fake_harness::{Environment, Harness};
    let scratch = studio_db::test_util::TestSchema::create("vocabulary_one_connection", 2).await?;
    let result = async {
        let w = world(
            crate::db_watch::pool_options(5)
                .connect_with(scratch.options())
                .await?,
        )
        .await?;
        let small = crate::db_watch::pool_options(1)
            .connect_with(scratch.options())
            .await?;
        let background = AppState {
            authz: Arc::new(w.state.authz.on_pool(small.clone())),
            pool: small,
            config: w.state.config.clone(),
        };
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let harness = Harness::default();
        let (runtime, server) = harness.serve().await?;
        // SAFETY: isolated database smokes run serially; Environment restores these.
        unsafe {
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({w.org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
            std::env::set_var("STUDIO_HARNESS_URL", &runtime);
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        }
        sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation) VALUES($1,$2,'active',1)")
            .bind(w.project).bind(w.org).execute(&w.state.pool).await?;
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'test','test',$3)")
            .bind(Uuid::new_v4()).bind(w.project).bind(format!("{runtime}/sandboxes/test/"))
            .execute(&w.state.pool).await?;
        // The project has published knowledge, so both steps read it.
        knowledge_files::apply_system(
            &w.state,
            w.project,
            w.alice,
            "seed-one-connection",
            vec![(
                Uuid::new_v4(),
                "notes/one.md".into(),
                "---\ntype: note\ntitle: \"One\"\n---\nOne connection.\n".into(),
            )],
            &Storage::configured()?,
        )
        .await?;

        let at = std::time::Instant::now();
        seed::seed_pending(&background).await?;
        let seeded = w.term("Task").await?.is_some();
        println!("MEASURE seeding on one connection: done {seeded}, after {:?}", at.elapsed());

        // New text starts the run, and a review is due with it, so the claim reads knowledge.
        let thread = w.conversation(w.alice, true).await?;
        w.say(w.alice, thread, "A pitch is the agreed thing we build.").await?;
        settings::due_now(&w.state, w.org, w.project, "schedule").await?;
        sqlx::query("UPDATE vocabulary_settings SET review_due_at=now()-interval '1 minute' WHERE project_id=$1")
            .bind(w.project).execute(&w.state.pool).await?;
        let at = std::time::Instant::now();
        let step = dreaming::tick(&background, &w.state).await;
        let run: Option<(String, Option<String>)> =
            sqlx::query_as("SELECT state,error FROM vocabulary_runs WHERE project_id=$1")
                .bind(w.project).fetch_optional(&w.state.pool).await?;
        let sent = harness.messages.lock().unwrap().len();
        println!("MEASURE one step on one connection: {step:?}, run {run:?}, sent {sent}, after {:?}", at.elapsed());
        server.abort();
        anyhow::ensure!(seeded, "the starter terms were not added");
        step?;
        anyhow::ensure!(run == Some(("proposing".into(), None)), "the run was not sent: {run:?}");
        anyhow::ensure!(sent == 1, "one message starts the run, {sent} were sent");
        Ok(())
    }
    .await;
    scratch.drop().await?;
    result
}

/// What was set aside while runs failed is taken up again once a run is answered: one item a day
/// tries, and its answer brings back the rest.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_set_aside_is_taken_up_once_runs_are_answered() -> anyhow::Result<()>
{
    isolated("vocabulary_taken_up", |w| async move {
        use crate::integrations::conversations::fake_harness::Environment;
        let _environment = Environment::capture();
        // SAFETY: isolated database smokes run serially; Environment restores these.
        unsafe { std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", "{}") };
        let pool = w.state.pool.clone();
        let thread = w.conversation(w.alice, true).await?;
        for text in ["A pitch is the agreed thing we build.", "A slice is one step of a pitch.", "A crew ships a slice."] {
            w.say(w.alice, thread, text).await?;
        }
        sqlx::query("UPDATE vocabulary_settings SET review_due_at=now()+interval '1 day',next_due_at=now()+interval '5 hours'").execute(&pool).await?;
        sqlx::query("UPDATE vocabulary_evidence SET unanswered=3").execute(&pool).await?;
        let counts = || async {
            sqlx::query_as::<_, (i64, i64)>("SELECT (SELECT count(*) FROM vocabulary_runs),(SELECT count(*) FROM vocabulary_evidence WHERE state='pending' AND excerpt IS NOT NULL AND attempts+unanswered>=3)")
                .fetch_one(&pool).await
        };
        // The try cannot be sent: that item is set aside again, and none starts within a day.
        dreaming::tick(&w.state, &w.state).await?;
        assert_eq!(counts().await?, (1, 3), "one item tried, and set aside again");
        sqlx::query("UPDATE vocabulary_settings SET next_due_at=now()").execute(&pool).await?;
        dreaming::tick(&w.state, &w.state).await?;
        assert_eq!(counts().await?, (1, 3), "no second try within a day");

        // A day later the try is answered, and the others wait for a run again.
        sqlx::query("UPDATE vocabulary_runs SET created_at=now()-interval '25 hours'").execute(&pool).await?;
        dreaming::tick(&w.state, &w.state).await?;
        assert_eq!(counts().await?.0, 2);
        sqlx::query("UPDATE vocabulary_evidence SET unanswered=2 WHERE id=(SELECT id FROM vocabulary_evidence ORDER BY captured_at,id LIMIT 1)").execute(&pool).await?;
        sqlx::query("UPDATE vocabulary_settings SET next_due_at=now()").execute(&pool).await?;
        let run = dreaming::claim(&w.state).await?.context("the tried item")?;
        let leased: i64 = sqlx::query_scalar("SELECT cardinality(evidence_ids)::bigint FROM vocabulary_runs WHERE id=$1").bind(run.id).fetch_one(&pool).await?;
        assert_eq!(leased, 1, "only the tried item");
        let snapshot = w.snapshot(run.id).await?;
        let cited = World::evidence_id(&snapshot, "pitch");
        let answered = w.propose(json!({"runId":run.id,"operations":[{"op":"createTerm","term":{"preferred":"Nightjar","definition":"A name nobody used."},"evidence":[cited]}]})).await?;
        assert_eq!(answered["outcome"], "rejected", "{answered}");
        assert_eq!(counts().await?, (3, 0), "nothing is set aside any more");
        assert_eq!(dreaming::status(&w.state, w.project).await?["setAside"], 0);
        sqlx::query("UPDATE vocabulary_settings SET next_due_at=now()").execute(&pool).await?;
        let next = dreaming::claim(&w.state).await?.context("a run over all of it")?;
        let leased: i64 = sqlx::query_scalar("SELECT cardinality(evidence_ids)::bigint FROM vocabulary_runs WHERE id=$1").bind(next.id).fetch_one(&pool).await?;
        assert_eq!(leased, 3);
        Ok(())
    })
    .await
}

/// Two replicas claim at the same moment with two projects due: one run starts, its project's
/// text is taken once, and the other project's text still waits.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_two_claims_at_once_start_one_run() -> anyhow::Result<()> {
    isolated("vocabulary_two_claims", |w| async move {
        let pool = w.state.pool.clone();
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other','other')")
            .bind(other).bind(w.org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(other).bind(w.org).bind(w.alice).execute(&pool).await?;
        for project in [w.project, other] {
            let thread = w.conversation_in(w.alice, true, project).await?;
            for text in ["A pitch is the agreed thing we build.", "A slice is one step of a pitch."] {
                w.say(w.alice, thread, text).await?;
            }
        }
        sqlx::query("UPDATE vocabulary_settings SET review_due_at=now()+interval '1 day',next_due_at=now()-interval '1 minute'").execute(&pool).await?;
        let waiting: i64 = sqlx::query_scalar("SELECT count(DISTINCT project_id) FROM vocabulary_evidence WHERE state='pending'").fetch_one(&pool).await?;
        assert_eq!(waiting, 2, "both projects are due");

        let run = one_claim_of_two(&w).await?;
        let taken: Vec<(Uuid, String, Option<Uuid>, i64)> = sqlx::query_as("SELECT project_id,state,run_id,count(*) FROM vocabulary_evidence GROUP BY 1,2,3 ORDER BY state")
            .fetch_all(&pool).await?;
        let left = if run.project == w.project { other } else { w.project };
        assert_eq!(taken, vec![(run.project, "claimed".into(), Some(run.id), 2), (left, "pending".into(), None, 2)]);
        Ok(())
    })
    .await
}

/// The same with a review due, where both claims first read the project's knowledge, outside
/// the claim, and then try again.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_two_claims_at_once_start_one_review() -> anyhow::Result<()> {
    isolated("vocabulary_two_reviews", |w| async move {
        seed::seed_pending(&w.state).await?;
        assert!(w.term("Task").await?.is_some(), "the project has terms to review");
        let thread = w.conversation(w.alice, true).await?;
        w.say(w.alice, thread, "A pitch is the agreed thing we build.").await?;
        settings::due_now(&w.state, w.org, w.project, "schedule").await?;
        sqlx::query("UPDATE vocabulary_settings SET review_due_at=now()-interval '1 minute'")
            .execute(&w.state.pool).await?;

        let run = one_claim_of_two(&w).await?;
        let (reviewed, due): (i32, bool) = sqlx::query_as("SELECT cardinality(r.review_ids),s.review_due_at<=now() FROM vocabulary_runs r JOIN vocabulary_settings s USING(project_id) WHERE r.id=$1")
            .bind(run.id).fetch_one(&w.state.pool).await?;
        assert!(reviewed > 0, "the run reviews terms");
        assert!(!due, "the day's review is used up once");
        Ok(())
    })
    .await
}

/// Without new text no run starts and no conversation with the agent is opened. Studio retires
/// what nobody used for 90 days and leaves people's terms and used ones alone.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_review_without_new_text_starts_no_run() -> anyhow::Result<()> {
    isolated("vocabulary_quiet_review", |w| async move {
        use knowledge_files::okf::Status;
        let pool = w.state.pool.clone();
        seed::seed_pending(&w.state).await?;
        let brief = w.term("Brief").await?.context("a starter term")?.0;
        terms::correct(&w.state, w.org, w.project, w.alice, Some(brief), &terms::Draft {
            preferred: "Brief".into(),
            definition: "Our one-page start of a piece of work.".into(),
            ..terms::Draft::default()
        }, "studio:test", "correct-brief").await?;
        let task = w.term("Task").await?.context("a starter term")?.0;
        sqlx::query("UPDATE vocabulary_changes SET created_at=now()-interval '91 days' WHERE term_id<>$1")
            .bind(task).execute(&pool).await?;
        let due = "UPDATE vocabulary_settings SET review_due_at=now()-interval '1 minute',next_due_at=now()-interval '1 minute'";
        sqlx::query(due).execute(&pool).await?;

        assert!(dreaming::claim(&w.state).await?.is_none(), "no run to send");

        let started = || async {
            sqlx::query_as::<_, (i64, i64)>("SELECT (SELECT count(*) FROM vocabulary_runs),(SELECT count(*) FROM agent_conversations)")
                .fetch_one(&pool).await
        };
        assert_eq!(started().await?, (0, 0));
        for (name, status) in [
            ("Brief", Status::Accepted),
            ("Task", Status::Accepted),
            ("Spec", Status::Retired),
            ("Plan", Status::Retired),
            ("Release", Status::Retired),
        ] {
            assert_eq!(w.term(name).await?.context(name)?.2, Some(status), "{name}");
        }
        let (reviewed, later): (Value, bool) = sqlx::query_as("SELECT reviewed,review_due_at>now()+interval '23 hours' FROM vocabulary_settings WHERE project_id=$1")
            .bind(w.project).fetch_one(&pool).await?;
        assert_eq!(reviewed.as_object().map(serde_json::Map::len), Some(5), "{reviewed}");
        assert!(later, "the next review is a day away");

        // The feed says why, and a person can undo it as after a run.
        let feed = feed::read(&w.state, w.project, 50).await?;
        let retired: Vec<&Value> = feed.iter().filter(|c| c["operation"] == "retire").collect();
        assert_eq!(retired.len(), 3);
        assert!(retired.iter().all(|c| c["retired"]["why"] == "unused_90_days" && c["runId"].is_null()), "{retired:?}");
        let change: Uuid = retired[0]["id"].as_str().context("a change")?.parse()?;
        let undone: Uuid = retired[0]["termId"].as_str().context("a term")?.parse()?;
        terms::undo(&w.state, w.org, w.project, w.bob, change).await?;
        let graph = knowledge_files::system_graph(&w.state, w.project).await?;
        assert_eq!(graph.nodes[&undone].concept.as_ref().and_then(|c| c.status), Some(Status::Accepted));

        // The next day changes nothing and starts nothing either.
        sqlx::query(due).execute(&pool).await?;
        let head = knowledge_files::head(&w.state, w.project).await?;
        assert!(dreaming::claim(&w.state).await?.is_none());
        assert_eq!(started().await?, (0, 0));
        assert_eq!(knowledge_files::head(&w.state, w.project).await?, head);
        Ok(())
    })
    .await
}

/// At most 100 runs in 24 hours read a project's code. The rest waits in its order and loses
/// nothing, people's words are still learned, and the next day goes on where the last stopped.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_code_runs_stop_at_the_daily_limit() -> anyhow::Result<()> {
    isolated("vocabulary_code_runs", |w| async move {
        let pool = w.state.pool.clone();
        let code = |reference: &'static str| {
            let w = &w;
            async move {
                evidence::record(&w.state, w.org, w.project, evidence::Source::Inventory, reference, None, "Identifiers: pitch, slice, crew").await
            }
        };
        let thread = w.conversation(w.alice, true).await?;
        code("inventory:acme/app@c0#read-before").await?;
        w.say(w.alice, thread, "A pitch is the agreed thing we build.").await?;
        sqlx::query("UPDATE vocabulary_evidence SET state='settled',excerpt=NULL").execute(&pool).await?;
        let read = |source: &'static str, hours: i32, count: i64| {
            let (w, pool) = (&w, pool.clone());
            async move {
                sqlx::query("INSERT INTO vocabulary_runs(id,org_id,project_id,mode,actor_id,state,lease_until,evidence_ids,created_at) SELECT gen_random_uuid(),$1,$2,'learn',$3,'no_change',now(),ARRAY[e.id],now()-make_interval(hours=>$5) FROM vocabulary_evidence e,generate_series(1,$6) WHERE e.project_id=$2 AND e.source=$4 AND e.state='settled'")
                    .bind(w.org).bind(w.project).bind(w.alice).bind(source).bind(hours).bind(count).execute(&pool).await
            }
        };
        // 99 count; one is too old and one read no code.
        read("inventory", 20, code_runs::CODE_RUNS_PER_DAY - 1).await?;
        read("inventory", 25, 1).await?;
        read("thread", 2, 1).await?;
        for reference in ["inventory:acme/app@c1#first", "inventory:acme/app@c1#second", "inventory:acme/app@c1#third", "inventory:acme/app@c2"] {
            code(reference).await?;
        }
        sqlx::query("UPDATE vocabulary_evidence SET expires_at=now()+interval '1 day' WHERE state='pending'").execute(&pool).await?;
        sqlx::query("UPDATE vocabulary_settings SET review_due_at=now()+interval '1 day'").execute(&pool).await?;
        // What a run reads; it then ends.
        let finish = |run: Uuid| {
            let pool = pool.clone();
            async move {
                let read: Vec<String> = sqlx::query_scalar("SELECT reference FROM vocabulary_evidence WHERE run_id=$1 ORDER BY captured_at,id").bind(run).fetch_all(&pool).await?;
                sqlx::query("UPDATE vocabulary_runs SET state='no_change' WHERE id=$1").bind(run).execute(&pool).await?;
                sqlx::query("UPDATE vocabulary_evidence SET state='settled',excerpt=NULL WHERE run_id=$1").bind(run).execute(&pool).await?;
                anyhow::Ok(read)
            }
        };
        let hours = || async {
            sqlx::query_scalar::<_, f64>("SELECT extract(epoch FROM next_due_at-now())::float8/3600 FROM vocabulary_settings")
                .fetch_one(&pool).await
        };

        // The hundredth run reads the next folder. The project is due when the oldest are a day old.
        let run = w.claim().await?.id;
        assert_eq!(finish(run).await?, ["inventory:acme/app@c1#first"]);
        let wait = hours().await?;
        assert!((3.9..=4.0).contains(&wait), "due again in {wait} hours");

        // However due the project is, no run reads code.
        settings::due_now(&w.state, w.org, w.project, "schedule").await?;
        assert!(dreaming::claim(&w.state).await?.is_none(), "no run beyond the limit");

        // However much code waits, people's words are kept and learned, and no code is dropped.
        sqlx::query("INSERT INTO vocabulary_evidence(id,org_id,project_id,source,reference,excerpt,digest,expires_at) SELECT gen_random_uuid(),org_id,project_id,source,'inventory:acme/more@c1#'||n,excerpt,digest,expires_at FROM vocabulary_evidence,generate_series(1,$1) n WHERE reference='inventory:acme/app@c2'")
            .bind(evidence::PENDING_LIMIT).execute(&pool).await?;
        w.say(w.alice, thread, "A slice is one step of a pitch.").await?;
        let run = w.claim().await?.id;
        let read_now = finish(run).await?;
        assert!(read_now.len() == 1 && read_now[0].starts_with("message:"), "{read_now:?}");
        let wait = hours().await?;
        assert!((3.9..=4.0).contains(&wait), "a run over other text does not delay the code: {wait}");
        let (waiting, kept): (i64, bool) = sqlx::query_as("SELECT count(*),min(expires_at)>now()+interval '29 days' FROM vocabulary_evidence WHERE state='pending' AND excerpt IS NOT NULL AND source='inventory'")
            .fetch_one(&pool).await?;
        assert_eq!((waiting, kept), (evidence::PENDING_LIMIT + 3, true), "nothing is lost while it waits");
        assert_eq!(dreaming::status(&w.state, w.project).await?["dropped"], 0);
        sqlx::query("DELETE FROM vocabulary_evidence WHERE reference LIKE 'inventory:acme/more@%'").execute(&pool).await?;

        // The next day it goes on in the same order, folders first.
        sqlx::query("UPDATE vocabulary_runs SET created_at=created_at-interval '5 hours'").execute(&pool).await?;
        sqlx::query("UPDATE vocabulary_evidence SET captured_at=captured_at-interval '1 day' WHERE state='pending'").execute(&pool).await?;
        for expected in ["inventory:acme/app@c1#second", "inventory:acme/app@c1#third", "inventory:acme/app@c2"] {
            let run = w.claim().await?.id;
            assert_eq!(finish(run).await?, [expected]);
        }
        Ok(())
    })
    .await
}

/// Commits wait and are read together: when the oldest has waited for a day, or when they fill a
/// run. People's words do not wait for them and do not take them along.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_commits_are_read_together_once_a_day() -> anyhow::Result<()> {
    isolated("vocabulary_commits", |w| async move {
        let pool = w.state.pool.clone();
        let commits = |from: i64, count: i64| {
            let w = &w;
            async move {
                for n in from..from + count {
                    evidence::record(&w.state, w.org, w.project, evidence::Source::Inventory, &format!("inventory:acme/app@c{n}"), None, "New identifiers: pitch, slice").await?;
                }
                anyhow::Ok(())
            }
        };
        let end = |run: Uuid| {
            let pool = pool.clone();
            async move {
                let read: Vec<String> = sqlx::query_scalar("SELECT source FROM vocabulary_evidence WHERE run_id=$1").bind(run).fetch_all(&pool).await?;
                sqlx::query("UPDATE vocabulary_runs SET state='no_change' WHERE id=$1").bind(run).execute(&pool).await?;
                sqlx::query("UPDATE vocabulary_evidence SET state='settled',excerpt=NULL WHERE run_id=$1").bind(run).execute(&pool).await?;
                anyhow::Ok((read.iter().filter(|s| *s == "inventory").count(), read.len()))
            }
        };
        let due = || async {
            sqlx::query("UPDATE vocabulary_settings SET next_due_at=now()-interval '1 minute',review_due_at=now()+interval '1 day'").execute(&pool).await
        };

        // Three commits in a day start no run, and a run over people's words leaves them waiting.
        commits(0, 3).await?;
        due().await?;
        assert!(dreaming::claim(&w.state).await?.is_none(), "commits wait");
        let thread = w.conversation(w.alice, true).await?;
        w.say(w.alice, thread, "A pitch is the agreed thing we build.").await?;
        assert_eq!(end(w.claim().await?.id).await?, (0, 1));

        // Once the oldest is a day old, one run reads them all, and a held name is looked at again.
        sqlx::query("UPDATE vocabulary_evidence SET captured_at=now()-interval '24 hours' WHERE reference='inventory:acme/app@c0'").execute(&pool).await?;
        sqlx::query("UPDATE vocabulary_evidence SET state='held',excerpt='A pitch is the agreed thing we build.' WHERE source='thread'").execute(&pool).await?;
        assert_eq!(end(w.claim().await?.id).await?, (3, 3));
        assert_eq!(end(w.claim().await?.id).await?, (0, 1), "the held name");

        // The next ones wait again, unless they fill a run; the rest then waits for its own day.
        commits(3, dreaming::BATCH - 1).await?;
        due().await?;
        assert!(dreaming::claim(&w.state).await?.is_none(), "one short of a full run");
        commits(3 + dreaming::BATCH - 1, 2).await?;
        assert_eq!(end(w.claim().await?.id).await?, (20, 20));
        due().await?;
        assert!(dreaming::claim(&w.state).await?.is_none(), "the last one waits");
        let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM vocabulary_evidence WHERE state='pending' AND excerpt IS NOT NULL").fetch_one(&pool).await?;
        assert_eq!(waiting, 1, "and is not lost");
        Ok(())
    })
    .await
}

/// Claims twice at the same moment; exactly one claim gets a run, and only that run exists.
async fn one_claim_of_two(w: &World) -> anyhow::Result<dreaming::Claimed> {
    let (first, second) = studio_db::test_util::released_together(
        &w.state.pool,
        "vocabulary-dream-claim",
        dreaming::claim(&w.state),
        dreaming::claim(&w.state),
    )
    .await?;
    let run = match (first?, second?) {
        (Some(run), None) | (None, Some(run)) => run,
        (Some(_), Some(_)) => anyhow::bail!("both claims started a run"),
        (None, None) => anyhow::bail!("neither claim started a run"),
    };
    let runs: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM vocabulary_runs")
        .fetch_all(&w.state.pool)
        .await?;
    anyhow::ensure!(runs == [run.id], "one run exists: {runs:?}");
    Ok(run)
}

/// A run keeps its good steps beside bad ones, and a text only bad steps cite is read again.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_run_keeps_the_good_steps_beside_bad_ones() -> anyhow::Result<()> {
    isolated("vocabulary_good_steps", |w| async move {
        let _ = Storage::configured()?;
        let thread = w.conversation(w.alice, true).await?;
        let said_pitch = w.say(w.alice, thread, "A pitch is the agreed thing we build.").await?;
        let said_lane = w.say(w.alice, thread, "A lane is where releases wait for one host.").await?;

        let run = w.claim().await?;
        let snapshot = w.snapshot(run.id).await?;
        let (pitch, lane) = (World::evidence_id(&snapshot, "pitch"), World::evidence_id(&snapshot, "lane"));
        // The place is on no list, and the second step names a term nobody has.
        let unknown = |cited: &Value| json!({"op":"reviseTerm","target":Uuid::new_v4(),"expectedSha":"none",
            "patch":{"definition":"Where releases wait for one host."},"evidence":[cited]});
        let applied = w.propose(json!({"runId":run.id,"operations":[
            {"op":"createTerm","term":{"preferred":"Pitch","definition":"The agreed thing we build.","represents":["table:pitches"]},"evidence":[pitch]},
            unknown(&lane)]})).await?;
        assert_eq!(applied["outcome"], "applied", "{applied}");
        let (_, spec, _) = w.term("Pitch").await?.context("the good step counts")?;
        assert!(spec.represents.is_empty());
        assert_eq!(applied["leftOutAnchors"], json!([{"at":"operations[0]","anchor":"table:pitches","code":"anchor_not_candidate"}]));
        assert_eq!(applied["summary"]["leftOutAnchors"], 1);
        assert_eq!(applied["dropped"][0]["code"], "unknown_target", "{applied}");
        assert_eq!(w.text(&said_pitch).await?, ("settled".into(), false, 0));
        assert_eq!(w.text(&said_lane).await?, ("pending".into(), true, 1), "not read yet");

        // With nothing sound the run is refused, and its text waits again.
        let run = w.claim().await?;
        let snapshot = w.snapshot(run.id).await?;
        assert_eq!(snapshot["lastRefusal"][0]["code"], "unknown_target");
        let lane = World::evidence_id(&snapshot, "lane");
        let refused = w.propose(json!({"runId":run.id,"operations":[unknown(&lane)]})).await?;
        assert_eq!(refused["outcome"], "rejected", "{refused}");
        assert_eq!(w.text(&said_lane).await?, ("pending".into(), true, 2));
        Ok(())
    })
    .await
}
