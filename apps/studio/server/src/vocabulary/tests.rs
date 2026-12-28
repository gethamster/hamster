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
        dreaming::tick(&w.state).await?;
        assert_eq!(evidence().await?, kept, "after one failed send");
        let first = hours().await?;
        dreaming::tick(&w.state).await?;
        assert_eq!(runs().await?, 1, "a failing send does not repeat at once");
        due().await?;
        dreaming::tick(&w.state).await?;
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

/// Text set aside is kept and starts no run, also not after another run was answered. Only so
/// much of it is kept, and what goes over the limit is counted.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and SYSTEM_KNOWLEDGE_S3_*; creates and drops its own schema"]
async fn postgres_s3_vocabulary_set_aside_starts_no_run_and_is_bounded() -> anyhow::Result<()> {
    isolated("vocabulary_set_aside", |w| async move {
        let pool = w.state.pool.clone();
        let thread = w.conversation(w.alice, true).await?;
        w.say(w.alice, thread, "A pitch is the agreed thing we build.").await?;
        sqlx::query("UPDATE vocabulary_settings SET review_due_at=now()+interval '1 day'").execute(&pool).await?;
        sqlx::query("UPDATE vocabulary_evidence SET unanswered=3").execute(&pool).await?;
        let copies = |name: &'static str, author: Option<Uuid>, count: i64| {
            let pool = pool.clone();
            async move {
                sqlx::query("INSERT INTO vocabulary_evidence(id,org_id,project_id,source,reference,private,author_id,excerpt,digest,expires_at,unanswered) SELECT gen_random_uuid(),org_id,project_id,source,$1||n,private,$2,excerpt,digest,expires_at,3 FROM vocabulary_evidence,generate_series(1,$3) n WHERE excerpt LIKE 'A pitch%' AND reference LIKE 'message:%'")
                    .bind(name).bind(author).bind(count).execute(&pool).await
            }
        };
        // Texts kept: waiting for a run, and set aside.
        let texts = || async {
            sqlx::query_as::<_, (i64, i64)>("SELECT count(*) FILTER (WHERE attempts+unanswered<3),count(*) FILTER (WHERE attempts+unanswered>=3) FROM vocabulary_evidence WHERE state='pending' AND excerpt IS NOT NULL")
                .fetch_one(&pool).await
        };

        // An answered run reads only what waits and brings nothing back.
        w.say(w.alice, thread, "A crew ships a slice.").await?;
        let run = w.claim().await?;
        let snapshot = w.snapshot(run.id).await?;
        assert_eq!(snapshot["evidence"].as_array().map(Vec::len), Some(1), "only what is not set aside");
        let answered = w.propose(json!({"runId":run.id,"noChange":{"reason":"Nothing to learn."}})).await?;
        assert_eq!(answered["outcome"], "no_change", "{answered}");
        assert_eq!(texts().await?, (0, 1));
        sqlx::query("UPDATE vocabulary_settings SET next_due_at=now()-interval '1 minute'").execute(&pool).await?;
        assert!(dreaming::claim(&w.state).await?.is_none(), "text set aside starts no run");

        // A run that sets one more aside keeps the limit: agent-written text goes first, then the
        // oldest, and the status counts all of it.
        copies("aside:", Some(w.alice), evidence::PENDING_LIMIT).await?;
        copies("agent:", None, 1).await?;
        w.say(w.alice, thread, "A cooldown follows each cycle.").await?;
        assert_eq!(texts().await?, (1, evidence::PENDING_LIMIT + 2));
        sqlx::query("UPDATE vocabulary_evidence SET unanswered=2 WHERE excerpt LIKE 'A cooldown%'").execute(&pool).await?;
        w.claim().await?;
        sqlx::query("UPDATE vocabulary_runs SET lease_until=now()-interval '1 second' WHERE state='proposing'").execute(&pool).await?;
        assert_eq!(dreaming::expire_leases(&w.state).await?, 1);
        assert_eq!(texts().await?, (0, evidence::PENDING_LIMIT));
        let status = dreaming::status(&w.state, w.project).await?;
        assert_eq!((status["setAside"].as_i64(), status["dropped"].as_i64()), (Some(evidence::PENDING_LIMIT), Some(3)), "{status}");
        let kept: (bool, bool) = sqlx::query_as("SELECT bool_or(excerpt LIKE 'A cooldown%'),bool_or(author_id IS NULL) FROM vocabulary_evidence WHERE state='pending' AND excerpt IS NOT NULL")
            .fetch_one(&pool).await?;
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
