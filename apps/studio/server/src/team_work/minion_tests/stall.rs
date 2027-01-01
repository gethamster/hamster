//! A running thread that shows no sign of work is reported lost so its environment is
//! restarted, and is handed to a person once restarts did not help.
use super::*;
use crate::team_work::stall::{self, Silence};
use crate::team_work::stop_grace;

/// A running thread whose generation 1 became active `minutes` ago.
async fn running(
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
    minutes: i32,
) -> anyhow::Result<(Uuid, Uuid)> {
    let thread = bare_thread(pool, ids, "running").await?;
    let sandbox = format!("stall-{thread}");
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,updated_at) VALUES($1,'openshell','active',1,$2,$2,now()-make_interval(mins=>$3))")
        .bind(thread).bind(&sandbox).bind(minutes).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,created_at) VALUES($1,$2,1,$3,$3,'http://owner/thread/',now()-make_interval(mins=>$4))")
        .bind(Uuid::new_v4()).bind(thread).bind(&sandbox).bind(minutes).execute(pool).await?;
    let conversation =
        sqlx::query_scalar("SELECT conversation_id FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    Ok((thread, conversation))
}

async fn phase(pool: &PgPool, thread: Uuid) -> anyhow::Result<(String, Option<String>)> {
    Ok(sqlx::query_as(
        "SELECT phase,lost_reason FROM team_delivery_environments WHERE thread_id=$1",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_silent_thread_is_recovered_or_stopped() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let _environment = crate::integrations::conversations::fake_harness::Environment::capture();
    // SAFETY: this ignored contract test runs alone in its own process invocation.
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", SECRET);
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:1");
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        std::env::set_var("STUDIO_SANDBOX_ACCESS_URL", "http://127.0.0.1:1");
        // A re-commit of a stored checkpoint reads no part; storage is only configured.
        std::env::set_var("SYSTEM_KNOWLEDGE_S3_ENDPOINT", "http://127.0.0.1:1");
        std::env::set_var("SYSTEM_KNOWLEDGE_S3_BUCKET", "stall");
        std::env::set_var("SYSTEM_KNOWLEDGE_S3_ACCESS_KEY", "stall");
        std::env::set_var("SYSTEM_KNOWLEDGE_S3_SECRET_KEY", "stall");
    }
    let scratch = studio_db::test_util::TestSchema::create("team_stall", 4).await?;
    let pool = scratch.pool();
    let result = async {
        studio_db::migrate(&pool).await?;
        // Reading a thread's history presents the service identity.
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let state = workspace_test_state(&pool, url).await?;
        let (actor, project, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Stall contract')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        // SAFETY: as above.
        unsafe {
            std::env::set_var(
                "STUDIO_ORGANIZATION_EXECUTION_JSON",
                json!({org.to_string(): {"tenantId":"contract","projectId":"contract",
                    "runtimeUrl":"http://127.0.0.1:1","applicationId":"system-agent",
                    "revision":"contract-revision"}})
                .to_string(),
            );
        }
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Stall','stall')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
            .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        silent_turns(&state, &pool, (org, project, actor, grant)).await?;
        hung_turns(&state, &pool, (org, project, actor, grant)).await?;
        unchanged_reports(&state, &pool, (org, project, actor, grant)).await
    }
    .await;
    scratch.drop().await?;
    result
}

async fn silent_turns(
    state: &AppState,
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    // A generation that started inside the limit is left to work.
    let (thread, conversation) = running(pool, ids, 44).await?;
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Working
    );
    assert_eq!(phase(pool, thread).await?.0, "active");

    // An old generation with a recent event is working: a long turn is not a silent one.
    let (thread, conversation) = running(pool, ids, 300).await?;
    sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id) VALUES($1,1,'minion-session')")
        .bind(conversation).execute(pool).await?;
    sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event,recorded_at) VALUES($1,1,0,'{\"type\":\"turn.started\"}',now()-interval '10 minutes')")
        .bind(conversation).execute(pool).await?;
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Working
    );

    // The same thread with nothing for longer than the limit is reported lost with the
    // reason its recovery notice shows; its key is revoked so the owner restarts it.
    sqlx::query("UPDATE conversation_events SET recorded_at=now()-interval '46 minutes' WHERE conversation_id=$1")
        .bind(conversation).execute(pool).await?;
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Recovering
    );
    assert_eq!(
        phase(pool, thread).await?,
        ("lost".to_owned(), Some(stall::REASON.to_owned()))
    );
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM team_delivery_bindings WHERE thread_id=$1 AND state='active'",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?;
    assert_eq!(active, 0);
    assert_eq!(
        desired_of(state, thread).await?,
        wants("run", "lost"),
        "the owner brings up the next generation"
    );
    // A recovering thread is not reported again.
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Working
    );

    // A thread hung for long has been asked to suspend, and every quiescence look
    // rewrites its environment row. That row then says nothing about work: the thread
    // is silent by its other signs. It was asked to stop, so it is not restarted: the
    // stop goes on and keeps its disk (`stop_grace`).
    let (thread, conversation) = running(pool, ids, 300).await?;
    sqlx::query("UPDATE team_delivery_environments SET phase='suspend_requested',updated_at=now() WHERE thread_id=$1")
        .bind(thread).execute(pool).await?;
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Recovering
    );
    assert_eq!(phase(pool, thread).await?.0, "quiesced");

    // Silent again after every restart: a person is asked, and nothing is restarted.
    let (thread, conversation) = running(pool, ids, 46).await?;
    restarted(pool, thread, stall::REASON, 1).await?;
    let Silence::Exhausted(progress) = stall::check(state, thread, conversation).await? else {
        anyhow::bail!("a thread out of restarts is handed to a person");
    };
    assert!(progress.contains("Start a new thread"), "{progress}");
    assert_eq!(phase(pool, thread).await?.0, "active");

    // Restarts for another reason, or from before the window, do not count.
    let (thread, conversation) = running(pool, ids, 46).await?;
    restarted(pool, thread, "sandbox deleted", 1).await?;
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Recovering
    );
    let (thread, conversation) = running(pool, ids, 46).await?;
    restarted(pool, thread, stall::REASON, 7).await?;
    assert_eq!(
        stall::check(state, thread, conversation).await?,
        Silence::Recovering
    );
    Ok(())
}

/// As many recoveries of `thread` as the limit allows, each for `reason`, `hours` ago.
async fn restarted(pool: &PgPool, thread: Uuid, reason: &str, hours: i32) -> anyhow::Result<()> {
    for generation in 1..=stall::RECOVERIES {
        sqlx::query("INSERT INTO team_delivery_recoveries(thread_id,generation,lost_generation,sandbox_id,restarted,lost_reason,lost_at,capture_bound_seconds,within_bound) VALUES($1,$2,$2-1,'stall',true,$3,now()-make_interval(hours=>$4),120,false)")
            .bind(thread).bind(generation).bind(reason).bind(hours).execute(pool).await?;
    }
    Ok(())
}

/// A coding process that is alive but prints nothing and changes no file keeps
/// reporting `running` once a minute, and the runtime re-commits its unchanged
/// checkpoint, while the minion's `delivery_run` returns `running`. None of these is
/// progress: the thread is silent for the stall watchdog and idle for the backstop.
/// Output that grows, code that changes back to an earlier checkpoint, or a report
/// with no size (an older agent) is progress. History events count while the attempt is in a
/// writing state other than `running`.
async fn unchanged_reports(
    state: &AppState,
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    let (earlier, latest) = ("e".repeat(64), "f".repeat(64));
    let mut threads = Vec::new();
    for case in ["silent", "grown", "returned", "cursor", "launching"] {
        let (thread, conversation) = running(pool, ids, 300).await?;
        let (id, sandbox): (Uuid, String) =
            sqlx::query_as("SELECT id,sandbox_id FROM team_delivery_bindings WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(pool)
                .await?;
        let (org, _, actor, grant) = ids;
        let binding = Binding {
            id,
            thread,
            conversation,
            org,
            actor,
            grant,
            generation: 1,
            sandbox_id: sandbox.clone(),
            sandbox_name: sandbox.clone(),
        };
        // Two checkpoints of generation 1, both five hours old; `latest` is the newer.
        for (digest, minutes) in [(&earlier, 301), (&latest, 300)] {
            sqlx::query("INSERT INTO team_code_checkpoints(id,thread_id,digest,size,parts,generation,sandbox_id,repositories,created_at,progressed_at) VALUES($1,$2,$3,1,1,1,$4,'[]',now()-make_interval(mins=>$5),now()-make_interval(mins=>$5))")
                .bind(Uuid::new_v4()).bind(thread).bind(digest).bind(&sandbox).bind(minutes)
                .execute(pool).await?;
        }
        // What the agent's capture watcher sends for a live process (`coding_report`).
        let harness = if case == "cursor" { "cursor" } else { "codex" };
        let attempt_state = if case == "launching" {
            "uncertain_launch"
        } else {
            "running"
        };
        let report = |bytes: Value| {
            json!({"attemptId":"att-silent","harness":harness,"nativeSessionId":"s-silent",
                "turn":1,"state":attempt_state,"generation":1,"exitCode":null,"cancelled":false,
                "outputBytes":bytes})
        };
        let (first, next) = match case {
            "cursor" => (Value::Null, Value::Null),
            "grown" => (json!(120), json!(480)),
            _ => (json!(120), json!(120)),
        };
        let mut tx = pool.begin().await?;
        record_coding(&mut tx, &binding, &report(first)).await?;
        tx.commit().await?;
        // Five hours pass. The process stays alive.
        sqlx::query("UPDATE team_coding_attempts SET updated_at=now()-interval '5 hours',progressed_at=now()-interval '5 hours' WHERE thread_id=$1")
            .bind(thread).execute(pool).await?;
        // The next minute's reports: the same process, and a checkpoint commit.
        let mut tx = pool.begin().await?;
        record_coding(&mut tx, &binding, &report(next)).await?;
        tx.commit().await?;
        let digest = if case == "returned" {
            &earlier
        } else {
            &latest
        };
        crate::team_work::code_checkpoint::save(
            state,
            &binding,
            &json!({"action":"commit","generation":1,"digest":digest,"size":1,"count":1,"repositories":[]}),
        )
        .await?;
        // The minion's `delivery_run` call just returned `running` and was copied: an
        // event that waited on the session, not progress of it.
        sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id) VALUES($1,1,'minion-session')")
            .bind(conversation).execute(pool).await?;
        sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event,recorded_at) VALUES($1,1,0,'{\"type\":\"tool.result\"}',now()-interval '1 minute')")
            .bind(conversation).execute(pool).await?;
        threads.push((thread, conversation));
    }
    let [
        (silent, quiet),
        (grown, talking),
        (returned, restored),
        (cursor, reporting),
        (launching, history),
    ] = threads[..]
    else {
        unreachable!()
    };
    assert!(
        stall::silent(state, silent, quiet).await?,
        "unchanged reports are not signs of work"
    );
    assert!(
        !stall::silent(state, grown, talking).await?,
        "grown output is work"
    );
    assert!(
        !stall::silent(state, returned, restored).await?,
        "code changed back to an earlier checkpoint is work"
    );
    assert!(
        !stall::silent(state, cursor, reporting).await?,
        "a report with no size is work"
    );
    assert!(
        !stall::silent(state, launching, history).await?,
        "history events count while the attempt is not running"
    );
    while idle_one(state).await? {}
    assert_eq!(
        phase(pool, silent).await?.0,
        "suspend_requested",
        "the backstop releases a thread whose coding shows no progress"
    );
    assert_eq!(phase(pool, grown).await?.0, "active");
    assert_eq!(phase(pool, returned).await?.0, "active");
    assert_eq!(phase(pool, cursor).await?.0, "active");
    Ok(())
}

/// A thread asked to suspend whose harness history reads `running` for good: its turn
/// started and never ended. `work` is the state of its work.
async fn asked_to_stop(
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
    work: &str,
    port: u16,
) -> anyhow::Result<Uuid> {
    let thread = bare_thread(pool, ids, work).await?;
    sqlx::query("UPDATE agent_conversations SET execution_tenant='contract',execution_project='contract',runtime_url='http://127.0.0.1:1/',application_revision='contract-revision' WHERE thread_id=$1")
        .bind(thread).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','suspend_requested',1,$2,'tm-hung')")
        .bind(thread).bind(thread.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,$3,'tm-hung',$4)")
        .bind(Uuid::new_v4()).bind(thread).bind(thread.to_string())
        .bind(format!("http://127.0.0.1:{port}/sandboxes/tm-hung/")).execute(pool).await?;
    Ok(thread)
}

/// One quiescence look at `thread`, the only thread asked to suspend. With `silent`,
/// every stored sign of work is first made older than the limit.
async fn looked_at(
    state: &AppState,
    pool: &PgPool,
    thread: Uuid,
    silent: bool,
) -> anyhow::Result<String> {
    if silent {
        sqlx::query("UPDATE team_delivery_bindings SET created_at=now()-interval '2 hours' WHERE thread_id=$1")
            .bind(thread).execute(pool).await?;
        sqlx::query("UPDATE conversation_events e SET recorded_at=now()-interval '2 hours' FROM team_work w WHERE w.conversation_id=e.conversation_id AND w.thread_id=$1")
            .bind(thread).execute(pool).await?;
    }
    sqlx::query("UPDATE team_delivery_environments SET updated_at=now()-interval '1 minute' WHERE thread_id=$1")
        .bind(thread).execute(pool).await?;
    assert!(reconcile_one(state).await?, "the thread is observed");
    Ok(phase(pool, thread).await?.0)
}

/// A stop waits for a working turn, and for the turn of running work, but not for a
/// silent turn of work that is not running.
async fn hung_turns(
    state: &AppState,
    pool: &PgPool,
    ids: (Uuid, Uuid, Uuid, Uuid),
) -> anyhow::Result<()> {
    // Each thread's session has one event, `turn.started`, and then nothing more: a read
    // from the start returns it, a read from a later index returns no new event.
    let started = json!({"type":"turn.started","meta":{"id":"hung-1"}});
    let harness = axum::Router::new().route(
        "/sandboxes/tm-hung/eve/v1/session/minion-session/stream",
        axum::routing::get(
            move |axum::extract::RawQuery(query): axum::extract::RawQuery| {
                let from_start = query.is_none_or(|query| {
                    !query.split('&').any(|pair| {
                        pair.strip_prefix("startIndex=")
                            .is_some_and(|index| index.parse::<u64>().is_ok_and(|i| i > 0))
                    })
                });
                std::future::ready(if from_start {
                    format!("{started}\n")
                } else {
                    String::new()
                })
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, harness).await;
    });
    let result = async {
        // Work handed to a person. Its turn reads running and its event was just
        // copied: the turn may be working, so the stop waits.
        let blocked = asked_to_stop(pool, ids, "blocked", port).await?;
        assert_eq!(
            looked_at(state, pool, blocked, false).await?,
            "suspend_requested"
        );
        // The same turn with no sign of work for longer than the limit is hung.
        assert_eq!(looked_at(state, pool, blocked, true).await?, "quiesced");
        let work: String = sqlx::query_scalar("SELECT state FROM team_work WHERE thread_id=$1")
            .bind(blocked)
            .fetch_one(pool)
            .await?;
        assert_eq!(work, "blocked", "the stop does not change the work");
        let told: i64 = sqlx::query_scalar("SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND data ? 'stopCutOff'")
            .bind(blocked).fetch_one(pool).await?;
        assert_eq!(told, 1, "the thread says its hung turn was cut off");

        // Running work is not stopped however silent: it is restarted to continue.
        let running = asked_to_stop(pool, ids, "running", port).await?;
        assert_eq!(
            looked_at(state, pool, running, false).await?,
            "suspend_requested"
        );
        assert_eq!(
            looked_at(state, pool, running, true).await?,
            "suspend_requested"
        );
        // ...but only within the stop's grace period. Its turn never finishes: just
        // inside the grace period the stop still waits, then it cuts the turn off.
        asked_minutes_ago(pool, running, stop_grace::GRACE_MINUTES - 1).await?;
        assert_eq!(
            looked_at(state, pool, running, false).await?,
            "suspend_requested"
        );
        sqlx::query("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,turn,state,generation,member_id) SELECT $1,'cut-writing','claude',1,'running',1,actor_id FROM team_work WHERE thread_id=$1")
            .bind(running).execute(pool).await?;
        let ack = json!({"action":"acknowledge","threadId":running,"generation":1});
        asked_minutes_ago(pool, running, stop_grace::GRACE_MINUTES).await?;
        assert_eq!(looked_at(state, pool, running, false).await?, "quiesced");
        cut_off_told(pool, running, "ready").await?;
        // A coding session that still writes no longer holds the cut-off stop.
        crate::team_work::minion::lifecycle_action(state, &ack).await?;
        assert_eq!(phase(pool, running).await?.0, "suspending");
        let revoked: String = sqlx::query_scalar("SELECT state FROM team_delivery_bindings WHERE thread_id=$1")
            .bind(running).fetch_one(pool).await?;
        assert_eq!(revoked, "revoked", "the allocation closes with the acknowledged stop");

        // A stop asked long ago that still waits is swept, without waiting for a look.
        let swept = asked_to_stop(pool, ids, "running", port).await?;
        asked_minutes_ago(pool, swept, stop_grace::SWEEP_MINUTES + 1).await?;
        assert_eq!(stop_grace::sweep_now(state).await?, 1);
        assert_eq!(phase(pool, swept).await?.0, "quiesced");
        cut_off_told(pool, swept, "ready").await?;
        assert_eq!(stop_grace::sweep_now(state).await?, 0, "nothing is cut off twice");

        // A sandbox stopped from outside while it was asked to stop (an operator's stop, an
        // out-of-memory kill) is reported lost by the owner's recovery pass. It is not
        // restarted: it stays stopped, keeping its disk, until a message wakes it.
        let outside = asked_to_stop(pool, ids, "running", port).await?;
        let lost = json!({"action":"lost","threadId":outside,"generation":1,"reason":"the sandbox stopped serving"});
        let answer = crate::team_work::minion::lifecycle_action(state, &lost).await?;
        assert_eq!(answer["stopping"], true);
        assert_eq!(phase(pool, outside).await?.0, "quiesced");
        assert_eq!(wanted(state, outside).await?, "stop");
        let told: String = sqlx::query_scalar("SELECT body FROM thread_activity WHERE thread_id=$1 AND data ? 'stopCutOff'")
            .bind(outside).fetch_one(pool).await?;
        assert_eq!(told, stop_grace::ENDED_BY_LOSS);
        let ack = json!({"action":"acknowledge","threadId":outside,"generation":1});
        crate::team_work::minion::lifecycle_action(state, &ack).await?;
        let stopped = json!({"action":"stopped","threadId":outside,"generation":1,"sandboxId":outside.to_string()});
        crate::team_work::minion::lifecycle_action(state, &stopped).await?;
        assert_eq!(phase(pool, outside).await?.0, "suspended");
        // The next recovery pass finds it stopped as wanted, and a late loss report is refused.
        assert_eq!(wanted(state, outside).await?, "stop");
        assert!(matches!(
            crate::team_work::minion::lifecycle_action(state, &lost).await,
            Err(AppError::Conflict(_))
        ));
        assert_eq!(phase(pool, outside).await?.0, "suspended");
        Ok(())
    }
    .await;
    server.abort();
    result
}

/// What the lifecycle owner is told to do with `thread`'s environment.
async fn wanted(state: &AppState, thread: Uuid) -> anyhow::Result<String> {
    Ok(sqlx::query_scalar(&format!("SELECT {} FROM team_delivery_environments e JOIN team_work w ON w.thread_id=e.thread_id JOIN projects p ON p.id=w.project_id WHERE e.thread_id=$1", want()))
        .bind(thread)
        .fetch_one(&state.pool)
        .await?)
}

/// Records that Studio asked `thread`'s environment to stop `minutes` ago.
async fn asked_minutes_ago(pool: &PgPool, thread: Uuid, minutes: i64) -> anyhow::Result<()> {
    sqlx::query("UPDATE team_delivery_environments SET stop_requested_at=now()-make_interval(mins=>$2::int) WHERE thread_id=$1")
        .bind(thread)
        .bind(i32::try_from(minutes)?)
        .execute(pool)
        .await?;
    Ok(())
}

/// `thread`'s work is `work`, its progress and its conversation say once that the stop cut
/// its turn off.
async fn cut_off_told(pool: &PgPool, thread: Uuid, work: &str) -> anyhow::Result<()> {
    let (state, progress): (String, String) =
        sqlx::query_as("SELECT state,progress FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    assert_eq!(state, work);
    assert!(progress.starts_with(stop_grace::CUT_OFF), "{progress}");
    let told: Vec<(String, Value)> = sqlx::query_as(
        "SELECT body,data FROM thread_activity WHERE thread_id=$1 AND kind='comment'",
    )
    .bind(thread)
    .fetch_all(pool)
    .await?;
    assert_eq!(told.len(), 1, "{told:?}");
    assert_eq!(told[0].0, stop_grace::CUT_OFF);
    assert_eq!(told[0].1["agent"], "delivery-sandbox");
    assert_eq!(
        told[0].1["stopCutOff"]["graceMinutes"],
        stop_grace::GRACE_MINUTES
    );
    Ok(())
}
