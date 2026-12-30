use super::*;
use sqlx::PgPool;

fn slot(phase: &str, want: &str, sandbox: bool, minutes_ago: i64) -> Slot {
    Slot {
        thread: Uuid::new_v4(),
        phase: phase.into(),
        want: want.into(),
        sandbox,
        since: chrono::Utc::now() - chrono::Duration::minutes(minutes_ago),
    }
}

const BUDGET: Budget = Budget {
    running: 2,
    retained: 3,
};

/// The quota has room for one project workspace; each further one takes a thread's slot.
#[test]
fn each_project_workspace_after_the_first_takes_a_thread_slot() {
    let left = |workspaces| {
        let budget = BUDGET.beside(workspaces);
        (budget.running, budget.retained)
    };
    assert_eq!(left((0, 0)), (2, 3));
    assert_eq!(left((1, 1)), (2, 3));
    assert_eq!(
        left((2, 3)),
        (1, 1),
        "one stopped workspace still keeps its sandbox"
    );
    assert_eq!(left((3, 3)), (0, 1));
    assert_eq!(left((9, 9)), (0, 0));
    // With no slot left, a start is queued, not sent to a quota that would refuse it.
    let slots = [slot("requested", "run", false, 5)];
    let admission = admit_slots(BUDGET.beside((3, 3)), &slots, false);
    assert_eq!(admission.queued, HashSet::from([slots[0].thread]));
    assert!(!admission.evict);
}

#[test]
fn a_full_running_budget_queues_every_start_without_evicting() {
    let slots = [
        slot("active", "run", true, 50),
        slot("quiesced", "stop", true, 40),
        slot("requested", "run", false, 30),
        slot("suspended", "run", true, 20),
    ];
    let admission = admit_slots(BUDGET, &slots, false);
    assert_eq!(
        admission.queued,
        HashSet::from([slots[2].thread, slots[3].thread])
    );
    assert!(!admission.evict, "a retained slot frees no running one");
}

#[test]
fn starts_take_free_running_slots_earliest_first() {
    let slots = [
        slot("active", "run", true, 50),
        slot("requested", "run", false, 10),
        slot("suspended", "run", true, 20),
    ];
    let admission = admit_slots(BUDGET, &slots, false);
    assert_eq!(admission.queued, HashSet::from([slots[1].thread]));
    assert!(!admission.evict);
}

#[test]
fn a_new_environment_waits_for_a_retained_slot_while_a_wake_runs() {
    let slots = [
        slot("suspended", "stop", true, 90),
        slot("suspended", "stop", true, 80),
        slot("requested", "run", false, 30),
        slot("suspended", "run", true, 20),
    ];
    let admission = admit_slots(BUDGET, &slots, false);
    assert_eq!(admission.queued, HashSet::from([slots[2].thread]));
    assert!(admission.evict, "only a retirement frees its slot");

    // A retirement already under way frees it; nothing more is retired.
    let slots = [
        slot("suspended", "retire", true, 90),
        slot("suspended", "stop", true, 80),
        slot("suspended", "stop", true, 70),
        slot("requested", "run", false, 30),
    ];
    let admission = admit_slots(BUDGET, &slots, false);
    assert_eq!(admission.queued, HashSet::from([slots[3].thread]));
    assert!(!admission.evict);
}

#[test]
fn full_workspace_counts_paused_predecessors_and_admits_wakes() {
    let budget = Budget {
        running: 3,
        retained: 8,
    };
    let mut usage = Usage {
        running: 1,
        kept: 4,
        allocated: 4,
        paused: 3,
        ..Default::default()
    };
    let mut slots: Vec<_> = (0..5)
        .map(|_| slot("suspended", "stop", true, 90))
        .collect();
    slots.extend((0..47).map(|age| slot("requested", "run", false, age)));
    let queue = waiting(budget, &usage, &slots);
    assert_eq!(queue.threads.len(), 47);
    for slot in &slots[5..] {
        let message = queue.message(slot.thread, true).unwrap();
        assert!(message.contains("All 9 sandbox places are taken. 8 are paused."));
        assert!(message.contains("Close a paused thread"));
        assert!(!message.contains("minutes"));
    }
    slots[0].want = "run".into();
    let queue = waiting(budget, &usage, &slots);
    assert!(!queue.threads.contains(&slots[0].thread));
    assert_eq!(queue.threads.len(), 47);

    // One fewer predecessor only frees a retained place. Oldest request first.
    usage.kept -= 1;
    usage.allocated -= 1;
    usage.paused -= 1;
    let queue = waiting(budget, &usage, &slots);
    assert_eq!(queue.threads.len(), 46);
    assert!(!queue.threads.contains(&slots.last().unwrap().thread));
    // More disk room never raises the running limit.
    let more = waiting(
        Budget {
            retained: 80,
            ..budget
        },
        &usage,
        &slots,
    );
    assert_eq!(more.threads.len(), 45);
}

#[test]
fn disk_refusal_holds_only_creates_even_when_studio_sees_free_places() {
    let usage = Usage {
        refused: true,
        cooling: true,
        ..Default::default()
    };
    let slots = [
        slot("requested", "run", false, 30),
        slot("requested", "run", false, 40),
        slot("suspended", "run", true, 10),
    ];
    let admission = admit_slots(BUDGET, &slots, usage.cooling);
    assert_eq!(
        admission.queued,
        HashSet::from([slots[0].thread, slots[1].thread])
    );
    assert!(!admission.evict);
    let message = waiting(BUDGET, &usage, &slots)
        .message(slots[0].thread, true)
        .unwrap();
    assert!(message.contains("No sandbox space is free"));
    assert!(!message.contains("2 minutes"));
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_thread_capacity_admission() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("capacity", |pool| exercise(pool, url)).await
}

/// A thread with work in `state` and an environment in `phase`, its sandbox stopped or
/// running; a retained one declared a preview port and was used `used` minutes ago.
async fn thread(
    pool: &PgPool,
    (org, project, actor, grant): (Uuid, Uuid, Uuid, Uuid),
    state: &str,
    phase: &str,
    used: Option<i32>,
) -> anyhow::Result<Uuid> {
    let (thread, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Capacity','Contract')")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture',$7)")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).bind(state).execute(pool).await?;
    if phase == "requested" {
        sqlx::query(
            "INSERT INTO team_delivery_environments(thread_id,provider) VALUES($1,'openshell')",
        )
        .bind(thread)
        .execute(pool)
        .await?;
        return Ok(thread);
    }
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,last_preview_at) VALUES($1,'openshell',$2,1,$3,'tm-capacity',now()-make_interval(mins=>$4))")
        .bind(thread).bind(phase).bind(thread.to_string()).bind(used.unwrap_or(0)).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,preview_ports,state) VALUES($1,$2,1,$3,'tm-capacity','http://127.0.0.1:1/',CASE WHEN $4 THEN '{3000}'::bigint[] ELSE '{}'::bigint[] END,CASE WHEN $5='active' THEN 'active' ELSE 'revoked' END)")
        .bind(Uuid::new_v4()).bind(thread).bind(thread.to_string()).bind(used.is_some()).bind(phase).execute(pool).await?;
    Ok(thread)
}

async fn want(state: &AppState, thread: Uuid) -> anyhow::Result<String> {
    let all =
        crate::team_work::minion::lifecycle_action(state, &json!({"action":"desired"})).await?;
    Ok(all["environments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["threadId"] == json!(thread))
        .map(|e| e["want"].as_str().unwrap().to_owned())
        .unwrap_or_else(|| "absent".into()))
}

async fn exercise(pool: PgPool, url: String) -> anyhow::Result<()> {
    // SAFETY: this database test runs alone in its own process (`database_tests.py`).
    unsafe {
        std::env::set_var(RUNNING_VAR, "2");
        std::env::set_var(RETAINED_VAR, "3");
    }
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: url,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "capacity-contract".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let actor = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Capacity contract')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Capacity','capacity')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    sqlx::query(crate::providers::TEST_LEGACY_CLAUDE)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let scope = (org, project, actor, grant);

    // One running thread and two stopped ones fill the three retained slots: unfinished
    // work stopped longest ago, and a completed thread whose preview was used a day ago.
    let running = thread(&pool, scope, "running", "active", None).await?;
    let unfinished = thread(&pool, scope, "waiting", "suspended", Some(3 * 24 * 60)).await?;
    let completed = thread(&pool, scope, "completed", "suspended", Some(24 * 60)).await?;
    let first = thread(&pool, scope, "queued", "requested", None).await?;
    assert_eq!(want(&state, running).await?, "run");
    assert_eq!(
        want(&state, first).await?,
        "stop",
        "a new thread is not created while its sandbox would exceed the retained limit"
    );
    // The owner logs how long a start waited, counted from the time the queue orders by.
    let since: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(&format!(
        "SELECT {SINCE} FROM team_delivery_environments e WHERE e.thread_id=$1"
    ))
    .bind(first)
    .fetch_one(&pool)
    .await?;
    let desired =
        crate::team_work::minion::lifecycle_action(&state, &json!({"action":"desired"})).await?;
    let entry = desired["environments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["threadId"] == json!(first))
        .unwrap();
    assert_eq!(entry["requestedAt"], json!(since.to_rfc3339()));
    assert_eq!(
        want(&state, completed).await?,
        "retire",
        "the completed thread kept longest is retired for it"
    );
    assert_eq!(
        want(&state, unfinished).await?,
        "stop",
        "unfinished work is never retired for room"
    );
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT retire_reason FROM team_delivery_environments WHERE thread_id=$1",
    )
    .bind(completed)
    .fetch_one(&pool)
    .await?;
    assert_eq!(reason.as_deref(), Some("capacity"));
    let waiting = crate::team_work::attention::projections_in_tx(
        &mut *pool.acquire().await?,
        &[first],
        actor,
    )
    .await?
    .0
    .remove(&first)
    .expect("team work");
    assert_eq!(waiting["state"], "Working", "{waiting}");
    assert_eq!(waiting["waitingFor"]["kind"], "environment");
    assert!(
        waiting["waitingFor"]["message"]
            .as_str()
            .unwrap()
            .contains("in line"),
        "{waiting}"
    );

    // Once the owner has deleted its sandbox, the new thread starts.
    crate::team_work::minion::lifecycle_action(
        &state,
        &json!({"action":"retired","threadId":completed,"sandboxId":completed.to_string()}),
    )
    .await?;
    assert_eq!(want(&state, first).await?, "run");
    assert_eq!(want(&state, unfinished).await?, "stop");
    let waiting = crate::team_work::attention::projections_in_tx(
        &mut *pool.acquire().await?,
        &[first],
        actor,
    )
    .await?
    .0
    .remove(&first)
    .expect("team work");
    assert_eq!(waiting["waitingFor"]["phase"], "requested");
    assert!(
        !waiting["waitingFor"]["message"]
            .as_str()
            .unwrap()
            .contains("in line"),
        "{waiting}"
    );

    // Both running slots are taken: the next one waits, and nothing is retired for it.
    let second = thread(&pool, scope, "queued", "requested", None).await?;
    assert_eq!(
        want(&state, first).await?,
        "run",
        "an admitted start stays admitted"
    );
    assert_eq!(want(&state, second).await?, "stop");
    assert_eq!(want(&state, unfinished).await?, "stop");

    // A finished thread whose wake waits for a running slot keeps its sandbox for as long as
    // that takes: stopped, never retired. It wakes once there is room.
    let finished = thread(&pool, scope, "completed", "suspended", Some(24 * 60)).await?;
    sqlx::query("UPDATE team_delivery_environments SET wake_requested_at=now()-interval '3 hours' WHERE thread_id=$1")
        .bind(finished)
        .execute(&pool)
        .await?;
    unsafe {
        std::env::set_var(RUNNING_VAR, "1");
        std::env::set_var(RETAINED_VAR, "9");
    }
    assert_eq!(
        want(&state, finished).await?,
        "stop",
        "a wake queued for hours keeps its sandbox"
    );
    let waits = queued(&mut *pool.acquire().await?).await?;
    assert!(waits.threads.contains(&finished));
    // The owner was already deleting the sandbox of another one when its wake was queued. The
    // report frees that place, and the thread's next message asks for a new sandbox.
    let deleted = thread(&pool, scope, "completed", "suspended", Some(24 * 60)).await?;
    sqlx::query("UPDATE team_delivery_environments SET wake_requested_at=now() WHERE thread_id=$1")
        .bind(deleted)
        .execute(&pool)
        .await?;
    assert_eq!(want(&state, deleted).await?, "stop");
    crate::team_work::minion::lifecycle_action(
        &state,
        &json!({"action":"retired","threadId":deleted,"sandboxId":deleted.to_string()}),
    )
    .await?;
    assert_eq!(want(&state, deleted).await?, "absent");
    let mut tx = pool.begin().await?;
    assert!(!crate::team_work::minion::admission_ready(&mut tx, deleted).await?);
    tx.commit().await?;
    let asked: (String, Option<String>) = sqlx::query_as(
        "SELECT phase,sandbox_id FROM team_delivery_environments WHERE thread_id=$1",
    )
    .bind(deleted)
    .fetch_one(&pool)
    .await?;
    assert_eq!(asked, ("requested".into(), None));
    crate::team_work::minion::lifecycle_action(
        &state,
        &json!({"action":"retired","threadId":deleted,"sandboxId":null}),
    )
    .await?;
    unsafe {
        std::env::set_var(RUNNING_VAR, "2");
    }
    assert_eq!(
        want(&state, finished).await?,
        "run",
        "and it is the first to wake"
    );
    // Its sandbox turns out to be gone, and it cannot get a new one. It is lost, which holds
    // its place, until the owner reports it retired.
    crate::team_work::minion::lifecycle_action(
        &state,
        &json!({"action":"lost","threadId":finished,"generation":1,
            "reason":"restarts stopped after 1 failed tries; last cause: sandbox access denied"}),
    )
    .await?;
    assert_eq!(want(&state, finished).await?, "retire");
    assert_eq!(
        want(&state, first).await?,
        "stop",
        "a lost thread holds its place until it is retired"
    );
    crate::team_work::minion::lifecycle_action(
        &state,
        &json!({"action":"retired","threadId":finished,"sandboxId":finished.to_string()}),
    )
    .await?;
    assert_eq!(want(&state, finished).await?, "absent");
    assert_eq!(want(&state, first).await?, "run", "the place is free again");

    // Leave storage room for both queued starts; isolate the running-slot boundary.
    unsafe {
        std::env::set_var(RETAINED_VAR, "4");
    }
    // A failed thread lost its terminal coding callback and has no draft. A recent
    // code checkpoint protects it independently of the expired coding observation.
    sqlx::query("UPDATE team_work SET state='failed',updated_at=now()-interval '2 hours' WHERE thread_id=$1")
        .bind(running)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_delivery_environments SET updated_at=now()-interval '2 hours',last_preview_at=NULL WHERE thread_id=$1")
        .bind(running).execute(&pool).await?;
    sqlx::query("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,turn,state,generation,member_id,updated_at,progressed_at) VALUES($1,'lost-terminal-callback','claude',1,'running',1,$2,now()-interval '2 hours',now()-interval '2 hours')")
        .bind(running).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO team_code_checkpoints(id,thread_id,digest,size,parts,generation,sandbox_id,repositories) VALUES($1,$2,$3,1,1,1,$4,'[]')")
        .bind(Uuid::new_v4()).bind(running).bind("c".repeat(64)).bind(running.to_string()).execute(&pool).await?;
    assert!(
        !crate::team_work::minion::idle_one(&state).await?,
        "a recent checkpoint protects coding even after its observation expires"
    );
    sqlx::query(
        "UPDATE team_code_checkpoints SET created_at=now()-interval '2 hours',progressed_at=now()-interval '2 hours' WHERE thread_id=$1",
    )
    .bind(running)
    .execute(&pool)
    .await?;
    // Once both signs of life expire, the same stop handshake must free capacity.
    // The unresolved running ledger must not veto this first idle decision forever.
    assert!(crate::team_work::minion::idle_one(&state).await?);
    assert_eq!(want(&state, second).await?, "stop");
    let phase: String =
        sqlx::query_scalar("SELECT phase FROM team_delivery_environments WHERE thread_id=$1")
            .bind(running)
            .fetch_one(&pool)
            .await?;
    assert_eq!(phase, "suspend_requested");
    let coding: String =
        sqlx::query_scalar("SELECT state FROM team_coding_attempts WHERE thread_id=$1")
            .bind(running)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        coding, "running",
        "lease expiration does not rewrite history"
    );
    // History quiescence is exercised by the minion lifecycle contract.
    sqlx::query("UPDATE team_delivery_environments SET phase='quiesced' WHERE thread_id=$1")
        .bind(running)
        .execute(&pool)
        .await?;
    assert_eq!(want(&state, second).await?, "stop");
    crate::team_work::minion::lifecycle_action(
        &state,
        &json!({"action":"acknowledge","threadId":running,"generation":1}),
    )
    .await?;
    assert_eq!(
        want(&state, second).await?,
        "stop",
        "acknowledgement is not physical stop"
    );
    let coding: String =
        sqlx::query_scalar("SELECT state FROM team_coding_attempts WHERE thread_id=$1")
            .bind(running)
            .fetch_one(&pool)
            .await?;
    assert_eq!(coding, "running", "acknowledgement is not physical stop");
    crate::team_work::minion::lifecycle_action(
        &state,
        &json!({"action":"stopped","threadId":running,"generation":1,"sandboxId":running.to_string()}),
    ).await?;
    assert_eq!(want(&state, second).await?, "run");
    let coding: String =
        sqlx::query_scalar("SELECT state FROM team_coding_attempts WHERE thread_id=$1")
            .bind(running)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        coding, "interrupted",
        "physical stop closes unresolved coding"
    );
    let retained: (String, Option<String>, String) = sqlx::query_as("SELECT e.phase,e.retire_reason,w.state FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id WHERE e.thread_id=$1 AND e.sandbox_id=$2")
        .bind(running).bind(running.to_string()).fetch_one(&pool).await?;
    assert_eq!(retained, ("suspended".into(), None, "failed".into()));
    assert_eq!(
        want(&state, running).await?,
        "stop",
        "no wake means no restart loop"
    );

    // Each project has a workspace the size of a thread sandbox, and the quota has room for
    // one. Three running workspaces take both running slots, so the start waits. With one
    // workspace left, the threads have their whole budget again.
    for name in ["one", "two", "three"] {
        sqlx::query("WITH p AS (INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3) RETURNING id,org_id) INSERT INTO team_workspaces(project_id,org_id,phase,sandbox_id) SELECT id,org_id,'active',$3 FROM p")
            .bind(Uuid::new_v4()).bind(org).bind(name).execute(&pool).await?;
    }
    assert_eq!(want(&state, second).await?, "stop");
    assert!(
        queued(&mut *pool.acquire().await?)
            .await?
            .threads
            .contains(&second)
    );
    // A sleeping workspace keeps its sandbox, so the budget keeps room for those two as well.
    unsafe { std::env::set_var(RETAINED_VAR, "6") };
    sqlx::query("UPDATE team_workspaces SET phase='suspended' WHERE sandbox_id IN ('two','three')")
        .execute(&pool)
        .await?;
    assert_eq!(want(&state, second).await?, "run");
    // A sleeping workspace that was asked to wake holds its slot again.
    sqlx::query("UPDATE team_workspaces SET wake_requested_at=now() WHERE phase='suspended'")
        .execute(&pool)
        .await?;
    assert_eq!(want(&state, second).await?, "stop");
    // The budget runs three threads and one workspace. With one workspace on, the two
    // that wait to wake have room while at most one thread sandbox runs. With no room,
    // the owner is not asked to wake them.
    let waking = || async {
        anyhow::Ok(
            crate::team_work::workspace::desired(&state)
                .await?
                .iter()
                .filter(|e| e["phase"] == "suspended" && e["want"] == "run")
                .count(),
        )
    };
    let free = room(&pool).await?.expect("budgeted");
    assert_eq!(
        waking().await?,
        free.min(2),
        "wakes fill the free slots only"
    );
    // A free slot goes to the workspace asked first, however often a later one asks again
    // (each retried message sets `updated_at`).
    unsafe { std::env::set_var(RUNNING_VAR, "1") };
    let free = room(&pool).await?.expect("budgeted");
    assert_eq!(free, 1, "this case needs exactly one free slot");
    let named = |name: &'static str| {
        sqlx::query_scalar::<_, Uuid>("SELECT id FROM projects WHERE name=$1")
            .bind(name)
            .fetch_one(&pool)
    };
    let (two, three) = (named("two").await?, named("three").await?);
    sqlx::query("UPDATE team_workspaces SET wake_requested_at=now()-CASE WHEN project_id=$1 THEN interval '2 minutes' ELSE interval '1 minute' END,updated_at=CASE WHEN project_id=$2 THEN now()+interval '1 minute' ELSE now()+interval '2 minutes' END WHERE project_id IN ($1,$2)")
        .bind(two).bind(three).execute(&pool).await?;
    let admitted: Vec<String> = crate::team_work::workspace::desired(&state)
        .await?
        .iter()
        .filter(|e| e["phase"] == "suspended" && e["want"] == "run")
        .map(|e| e["projectId"].as_str().unwrap().to_owned())
        .collect();
    let expected: Vec<String> = [two, three]
        .iter()
        .take(free)
        .map(Uuid::to_string)
        .collect();
    assert_eq!(
        admitted.iter().collect::<HashSet<_>>(),
        expected.iter().collect::<HashSet<_>>(),
        "earliest asked first"
    );
    unsafe { std::env::set_var(RUNNING_VAR, "2") };
    let stopped: Vec<(Uuid, String)> = sqlx::query_as("SELECT thread_id,phase FROM team_delivery_environments WHERE phase IN ('requested','suspended')")
        .fetch_all(&pool)
        .await?;
    sqlx::query("UPDATE team_delivery_environments SET phase='active' WHERE phase IN ('requested','suspended')")
        .execute(&pool)
        .await?;
    assert_eq!(room(&pool).await?, Some(0));
    assert_eq!(waking().await?, 0, "no room: every wake is held");
    for (thread, phase) in stopped {
        sqlx::query("UPDATE team_delivery_environments SET phase=$2 WHERE thread_id=$1")
            .bind(thread)
            .bind(phase)
            .execute(&pool)
            .await?;
    }
    sqlx::query("UPDATE team_workspaces SET wake_requested_at=NULL WHERE phase='suspended'")
        .execute(&pool)
        .await?;
    assert_eq!(want(&state, second).await?, "run");

    // A current workspace also appears in the report while a handover settles.
    // Count it once, and never count historical IDs that were not confirmed.
    let report = json!({"paused":["one","old","old"],"full":true,"cooling":true});
    let desired = minion::lifecycle_action(
        &state,
        &json!({"action":"desired","sizes":["standard"],"sandboxCapacity":report}),
    )
    .await?;
    assert_eq!(desired["sandboxBudget"], true);
    let usage = workspaces(&pool).await?;
    assert_eq!((usage.running, usage.kept, usage.paused), (1, 4, 3));
    assert!(usage.cooling && usage.refused);
    assert_eq!(want(&state, second).await?, "stop");
    sqlx::query("UPDATE delivery_sandbox_offer SET reported_at=now()-interval '3 minutes'")
        .execute(&pool)
        .await?;
    assert_eq!(want(&state, second).await?, "run");

    // A deployment that declares no budget admits every start.
    unsafe {
        std::env::remove_var(RUNNING_VAR);
        std::env::remove_var(RETAINED_VAR);
    }
    assert_eq!(want(&state, second).await?, "run");
    Ok(())
}
