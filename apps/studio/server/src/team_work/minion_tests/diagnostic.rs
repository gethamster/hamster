//! Real installation reconciliation and workspace demand, without a model or sandbox.
use super::*;
use crate::team_work::workspace;

async fn snapshot(pool: &PgPool, project: Uuid) -> sqlx::Result<Option<Value>> {
    sqlx::query_scalar("SELECT to_jsonb(w) FROM team_workspaces w WHERE project_id=$1")
        .bind(project)
        .fetch_optional(pool)
        .await
}

async fn owner(state: &AppState, project: Uuid, action: &str, generation: i64) -> AppResult<Value> {
    lifecycle_action(
        state,
        &json!({"action":action,"projectId":project,"generation":generation}),
    )
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; run alone; real identity management, no model calls"]
async fn postgres_diagnostic_workspace_demand_and_retained_sleep() -> anyhow::Result<()> {
    diagnostic_workspace_case("existing").await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; run alone; real identity management, no model calls"]
async fn postgres_diagnostic_explicit_ensure_missing() -> anyhow::Result<()> {
    diagnostic_workspace_case("ensure_missing").await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; run alone; real identity management, no model calls"]
async fn postgres_diagnostic_explicit_ensure_retained_unallocated() -> anyhow::Result<()> {
    diagnostic_workspace_case("ensure_retained").await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; run alone; real identity management, no model calls"]
async fn postgres_diagnostic_silent_running_turn_stays_active() -> anyhow::Result<()> {
    diagnostic_workspace_case("running").await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; run alone; real identity management, no model calls"]
async fn postgres_diagnostic_completed_turn_sleeps() -> anyhow::Result<()> {
    diagnostic_workspace_case("completed").await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; run alone; real identity management, no model calls"]
async fn postgres_diagnostic_running_turn_ceiling_sleeps() -> anyhow::Result<()> {
    diagnostic_workspace_case("ceiling").await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; run alone; real identity management, no model calls"]
async fn postgres_ordinary_silent_running_turn_stays_active() -> anyhow::Result<()> {
    diagnostic_workspace_case("ordinary_running").await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; run alone; real identity management, no model calls"]
async fn postgres_quiet_sweep_skips_protected_running_chief() -> anyhow::Result<()> {
    diagnostic_workspace_case("quiet_sweep").await
}

async fn diagnostic_workspace_case(case: &'static str) -> anyhow::Result<()> {
    let _environment = crate::integrations::conversations::fake_harness::Environment::capture();
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    let harness = crate::integrations::conversations::fake_harness::Harness::default();
    let (runtime, server) = harness.serve().await?;
    let result = studio_db::test_util::isolated("diagnostic_workspace", |pool| async move {
        let state = workspace_test_state(&pool, String::new()).await?;
        let actor = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Diagnostic contract')")
            .bind(actor).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        let ordinary = Uuid::new_v4();
        // The display name must not turn an ordinary project into diagnostics.
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System Operations','ordinary')")
            .bind(ordinary).bind(org).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(ordinary).bind(org).bind(actor).execute(&mut *tx).await?;
        tx.commit().await?;
        // SAFETY: this ignored regression runs alone; Environment restores configuration.
        unsafe {
            std::env::remove_var("STUDIO_WORKSPACE_IDLE_SECONDS");
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", SECRET);
            std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:9");
            std::env::set_var("STUDIO_BOOTSTRAP_ORGANIZATION_ID", org.to_string());
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", json!({"system-operations":{
                "organizationId":org,"tenantId":"diagnostic-contract","signalsToken":"isolated-only"
            }}).to_string());
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{
                "tenantId":"diagnostic-contract","projectId":"contract","runtimeUrl":"http://127.0.0.1:9",
                "applicationId":"system-agent","revision":"contract"
            }}).to_string());
        }
        let mut reconciliation = crate::telemetry::start_installation_project(state.clone())
            .expect("installation credentials must enable real project reconciliation");
        match tokio::time::timeout(std::time::Duration::from_secs(10), &mut reconciliation).await {
            Ok(result) => result?,
            Err(_) => {
                reconciliation.abort();
                anyhow::bail!("installation project reconciliation did not complete");
            }
        }
        let diagnostic: Uuid = sqlx::query_scalar("SELECT id FROM projects WHERE org_id=$1 AND backend_project_id='system-operations'")
            .bind(org).fetch_one(&pool).await?;
        if case == "quiet_sweep" {
            unsafe { std::env::set_var("STUDIO_WORKSPACE_IDLE_SECONDS", "900") };
            let started = chrono::Utc::now() - chrono::Duration::minutes(17);
            for (project, session, completed) in [
                (ordinary, "quiet-running", false),
                (diagnostic, "quiet-completed", true),
            ] {
                owner(&state, project, "workspace_ensure", 0).await?;
                let conversation = crate::integrations::conversations::ensure(
                    &state, actor, org, None, Some(project), &Uuid::new_v4().to_string(),
                ).await?;
                lifecycle_action(&state, &json!({"action":"workspace_activate","projectId":project,"generation":1,
                    "sandboxId":session,"sandboxName":"test",
                    "routeUrl":format!("{runtime}/sandboxes/test/")})).await?;
                owner(&state, project, "workspace_ready", 1).await?;
                sqlx::query("UPDATE agent_conversations SET harness_session_id=$2 WHERE id=$1")
                    .bind(conversation).bind(session).execute(&pool).await?;
                let route = workspace::route_without_activity(&state, conversation).await?.unwrap();
                crate::integrations::conversations::transcripts::bind(&pool, conversation, session, Some(route.binding)).await?;
                let mut events = vec![
                    json!({"type":"message.received","meta":{"id":format!("{session}-input"),"at":started.to_rfc3339()},
                        "data":{"message":"Perform the requested work."}}),
                    json!({"type":"turn.started","meta":{"id":format!("{session}-start"),"at":started.to_rfc3339()},
                        "data":{"sequence":1,"turnId":session}}),
                ];
                if completed {
                    events.push(json!({"type":"turn.completed","meta":{"id":format!("{session}-complete"),"at":started.to_rfc3339()},
                        "data":{"sequence":1,"turnId":session}}));
                    events.push(json!({"type":"session.waiting","meta":{"id":format!("{session}-waiting"),"at":started.to_rfc3339()},"data":{}}));
                }
                harness.sessions.lock().unwrap().insert(session.into(), events.clone());
                crate::integrations::conversations::transcripts::sync_project(&state, project).await?;
                let stored: Vec<Value> = sqlx::query_scalar("SELECT event FROM conversation_events WHERE conversation_id=$1 ORDER BY generation,harness_index")
                    .bind(conversation).fetch_all(&pool).await?;
                assert_eq!(stored, events, "copy {session} through the real bounded HTTP stream");
            }
            sqlx::query("UPDATE team_workspaces SET last_activity_at=now()-CASE WHEN project_id=$1 THEN interval '17 minutes' ELSE interval '16 minutes' END WHERE project_id IN ($1,$2)")
                .bind(ordinary).bind(diagnostic).execute(&pool).await?;
            let before = snapshot(&pool, ordinary).await?.unwrap();
            assert_eq!(before["phase"], "active");
            assert_eq!(snapshot(&pool, diagnostic).await?.unwrap()["phase"], "active");
            assert!(workspace::idle_one(&state).await?, "one sweep must pass the older protected Chief and idle the next eligible workspace");
            let after = snapshot(&pool, ordinary).await?.unwrap();
            assert_eq!(after["phase"], "active", "the older running Chief stays protected");
            assert_eq!(after["last_activity_at"], before["last_activity_at"], "skipping protected compute must not advance its activity clock");
            assert_eq!(snapshot(&pool, diagnostic).await?.unwrap()["phase"], "idle", "the newer completed Chief must not be blocked");
            assert_eq!(harness.bounded_reads.load(std::sync::atomic::Ordering::SeqCst), 4);
            return Ok(());
        }
        if case == "ordinary_running" {
            owner(&state, ordinary, "workspace_ensure", 0).await?;
            let conversation = crate::integrations::conversations::ensure(
                &state, actor, org, None, Some(ordinary), &Uuid::new_v4().to_string(),
            ).await?;
            lifecycle_action(&state, &json!({"action":"workspace_activate","projectId":ordinary,"generation":1,
                "sandboxId":"ordinary-running","sandboxName":"test",
                "routeUrl":format!("{runtime}/sandboxes/test/")})).await?;
            owner(&state, ordinary, "workspace_ready", 1).await?;
            sqlx::query("UPDATE agent_conversations SET harness_session_id='ordinary-running' WHERE id=$1")
                .bind(conversation).execute(&pool).await?;
            let route = workspace::route_without_activity(&state, conversation).await?.unwrap();
            crate::integrations::conversations::transcripts::bind(&pool, conversation, "ordinary-running", Some(route.binding)).await?;
            unsafe { std::env::set_var("STUDIO_WORKSPACE_IDLE_SECONDS", "900") };
            let output = json!({"type":"message.completed","meta":{"id":"ordinary-output"},
                "data":{"message":"Genuine ordinary Chief output."}});
            harness.sessions.lock().unwrap().insert("ordinary-running".into(), vec![output.clone()]);
            sqlx::query("UPDATE team_workspaces SET last_activity_at=now()-interval '16 minutes' WHERE project_id=$1")
                .bind(ordinary).execute(&pool).await?;
            assert!(!workspace::idle_one(&state).await?, "new ordinary output defeats the atomic idle recheck");
            sqlx::query("UPDATE team_workspaces SET last_activity_at=now()-interval '16 minutes' WHERE project_id=$1")
                .bind(ordinary).execute(&pool).await?;
            let quiet = snapshot(&pool, ordinary).await?.unwrap()["last_activity_at"].clone();
            assert!(workspace::idle_one(&state).await?, "ordinary catch-up without output must allow sleep");
            assert_eq!(snapshot(&pool, ordinary).await?.unwrap()["last_activity_at"], quiet);
            workspace::route(&state, conversation).await?;
            let started = chrono::Utc::now() - chrono::Duration::minutes(16);
            let events = vec![output, json!({"type":"turn.started",
                "meta":{"id":"ordinary-start","at":started.to_rfc3339()},
                "data":{"sequence":1,"turnId":"ordinary-turn"}})];
            harness.sessions.lock().unwrap().insert("ordinary-running".into(), events.clone());
            crate::integrations::conversations::transcripts::sync_project(&state, ordinary).await?;
            let stored: Vec<Value> = sqlx::query_scalar("SELECT event FROM conversation_events WHERE conversation_id=$1 ORDER BY generation,harness_index")
                .bind(conversation).fetch_all(&pool).await?;
            assert_eq!(stored, events);
            sqlx::query("UPDATE team_workspaces SET last_activity_at=now()-interval '16 minutes' WHERE project_id=$1")
                .bind(ordinary).execute(&pool).await?;
            let before = snapshot(&pool, ordinary).await?.unwrap();
            assert!(!workspace::idle_one(&state).await?, "a current ordinary silent turn protects execution");
            let after = snapshot(&pool, ordinary).await?.unwrap();
            assert_eq!(after["phase"], "active");
            assert_eq!(after["last_activity_at"], before["last_activity_at"], "passive reads cannot renew ordinary activity");
            assert_eq!(harness.bounded_reads.load(std::sync::atomic::Ordering::SeqCst), 4);
            return Ok(());
        }
        println!("before ensure_all: ordinary={:?}, System Operations={:?}", snapshot(&pool, ordinary).await?, snapshot(&pool, diagnostic).await?);
        let ensured = workspace::ensure_all(&state).await?;
        println!("after ensure_all: ordinary={:?}, System Operations={:?}", snapshot(&pool, ordinary).await?, snapshot(&pool, diagnostic).await?);
        assert_eq!(ensured, 1, "only the ordinary project receives startup compute");
        assert_eq!(workspace::ensure_all(&state).await?, 0);
        assert_eq!(desired_of(&state, ordinary).await?, wants("run", "requested"));
        assert_eq!(snapshot(&pool, diagnostic).await?, None);
        if matches!(case, "ensure_missing" | "ensure_retained") {
            if case == "ensure_retained" {
                owner(&state, diagnostic, "workspace_ensure", 0).await?;
                sqlx::query("UPDATE team_workspaces SET wake_requested_at=NULL WHERE project_id=$1")
                    .bind(diagnostic).execute(&pool).await?;
                assert_eq!(desired_of(&state, diagnostic).await?, wants("stop", "suspended"));
            }
            owner(&state, diagnostic, "workspace_ensure", 0).await?;
            assert_eq!(desired_of(&state, diagnostic).await?, wants("run", "requested"),
                "explicit ensure must survive unused-diagnostic reconciliation and request allocation");
            assert!(!snapshot(&pool, diagnostic).await?.unwrap()["wake_requested_at"].is_null());
            return Ok(());
        }
        sqlx::query("UPDATE projects SET name='Renamed diagnostic' WHERE id=$1")
            .bind(diagnostic).execute(&pool).await?;
        let conversation = crate::integrations::conversations::ensure(
            &state, actor, org, None, Some(diagnostic), &Uuid::new_v4().to_string(),
        ).await?;
        assert!(workspace::placed(&state, conversation).await?, "host callbacks are forbidden even before allocation");
        let now = chrono::Utc::now().timestamp() as u64;
        let token = crate::identity_fixture::proof_as(&json!({
            "iss":"adam","aud":"studio-tools","sub":format!("studio:{org}:{conversation}"),
            "iat":now,"exp":now+60,"organization_id":org,"conversation_id":conversation,
            "actor_id":actor,"session_id":"host-session"
        }), SECRET.as_bytes(), "runtime")?;
        assert!(matches!(crate::intelligence::verify_native(&state, &headers(&token, None, &identity.token("runtime")), conversation).await,
            Err(AppError::Forbidden)), "a service-signed host callback cannot bypass diagnostic placement");
        assert!(crate::integrations::conversations::load(&state, actor, conversation, "read").await.is_err());
        assert!(matches!(crate::integrations::conversations::load(&state, Uuid::new_v4(), conversation, "comment").await, Err(AppError::Forbidden)));
        assert_eq!(snapshot(&pool, diagnostic).await?, None, "reads and unauthorized demand cannot allocate");
        assert!(crate::integrations::conversations::load(&state, actor, conversation, "comment").await.is_err());
        assert_eq!(desired_of(&state, diagnostic).await?, wants("run", "requested"));
        let demand = snapshot(&pool, diagnostic).await?.unwrap();
        assert!(!demand["wake_requested_at"].is_null(), "requested demand survives reconciliation before a session exists");
        assert!(crate::integrations::conversations::load(&state, actor, conversation, "read").await.is_err());
        assert_eq!(snapshot(&pool, diagnostic).await?.unwrap(), demand, "requested reads do not touch or wake");
        lifecycle_action(&state, &json!({"action":"workspace_activate","projectId":diagnostic,"generation":1,
            "sandboxId":"diagnostic-retained","sandboxName":"diagnostic-retained",
            "routeUrl":"http://127.0.0.1:9/sandboxes/diagnostic-retained/"})).await?;
        owner(&state, diagnostic, "workspace_ready", 1).await?;
        assert_eq!(desired_of(&state, diagnostic).await?, wants("run", "active"));
        assert_eq!(snapshot(&pool, diagnostic).await?.unwrap()["wake_requested_at"], demand["wake_requested_at"]);

        // Old eager allocations stop in place, not by deleting or replacing their sandbox.
        let mut generation = 1;
        for phase in ["active", "starting", "lost"] {
            if phase != "active" {
                generation += 1;
                lifecycle_action(&state, &json!({"action":"workspace_activate","projectId":diagnostic,"generation":generation,
                    "sandboxId":"diagnostic-retained","sandboxName":"diagnostic-retained",
                    "routeUrl":"http://127.0.0.1:9/sandboxes/diagnostic-retained/"})).await?;
            }
            if phase == "lost" {
                owner(&state, diagnostic, "workspace_ready", generation).await?;
                lifecycle_action(&state, &json!({"action":"workspace_lost","projectId":diagnostic,
                    "generation":generation,"reason":"contract provider loss"})).await?;
            }
            sqlx::query("UPDATE team_workspaces SET wake_requested_at=NULL WHERE project_id=$1")
                .bind(diagnostic).execute(&pool).await?;
            let before = snapshot(&pool, diagnostic).await?.unwrap();
            assert_eq!(desired_of(&state, diagnostic).await?, wants("stop", "idle"), "unused {phase}");
            let retained = snapshot(&pool, diagnostic).await?.unwrap();
            for field in ["generation", "sandbox_id", "sandbox_name", "agent_principal_id"] {
                assert_eq!(retained[field], before[field], "retain {field} for {phase}");
            }
            let active_bindings: i64 = sqlx::query_scalar("SELECT count(*) FROM team_workspace_bindings WHERE project_id=$1 AND state='active'")
                .bind(diagnostic).fetch_one(&pool).await?;
            assert_eq!(active_bindings, 0, "retired {phase} cannot masquerade as ready");
            assert!(crate::integrations::conversations::load(&state, actor, conversation, "comment").await.is_err());
            assert_eq!(desired_of(&state, diagnostic).await?, wants("stop", "idle"), "demand before acknowledgement must finish retiring {phase}");
            assert!(!snapshot(&pool, diagnostic).await?.unwrap()["wake_requested_at"].is_null());
            assert!(owner(&state, diagnostic, "workspace_stopped", generation).await.is_err(), "owner must acknowledge before stop");
            owner(&state, diagnostic, "workspace_acknowledge", generation).await?;
            assert_eq!(desired_of(&state, diagnostic).await?, wants("stop", "stopping"));
            owner(&state, diagnostic, "workspace_acknowledge", generation).await?;
            owner(&state, diagnostic, "workspace_stopped", generation).await?;
            assert_eq!(desired_of(&state, diagnostic).await?, wants("run", "suspended"), "retiring {phase} retains concurrent demand");
            sqlx::query("UPDATE team_workspaces SET wake_requested_at=NULL WHERE project_id=$1")
                .bind(diagnostic).execute(&pool).await?;
            assert_eq!(desired_of(&state, diagnostic).await?, wants("stop", "suspended"));
        }
        for phase in ["requested", "starting", "active", "lost"] {
            sqlx::query("UPDATE team_workspaces SET phase=$2,sandbox_id=NULL WHERE project_id=$1")
                .bind(diagnostic).bind(phase).execute(&pool).await?;
            assert_eq!(desired_of(&state, diagnostic).await?, wants("stop", "suspended"), "unused unallocated {phase}");
            assert!(snapshot(&pool, diagnostic).await?.is_some(), "retain the workspace row");
        }
        // Without a retained sandbox, fresh demand needs allocation, not an owner wake.
        let error = crate::integrations::conversations::load(&state, actor, conversation, "comment")
            .await
            .err()
            .expect("unallocated diagnostics must wait for a workspace");
        assert!(workspace::is_starting(&error), "comment must report startup: {error}");
        let demand = snapshot(&pool, diagnostic).await?.unwrap();
        assert_eq!(demand["phase"], "requested", "authorized demand requests allocation");
        assert!(!demand["wake_requested_at"].is_null(), "authorized demand must persist");
        assert_eq!(desired_of(&state, diagnostic).await?, wants("run", "requested"));
        sqlx::query("UPDATE team_workspaces SET wake_requested_at=NULL WHERE project_id=$1")
            .bind(diagnostic).execute(&pool).await?;

        // Each durable evidence of prior execution independently prevents retirement.
        for history in ["session", "archived_session", "operation"] {
            match history {
                "session" => { sqlx::query("UPDATE agent_conversations SET harness_session_id='used' WHERE id=$1").bind(conversation).execute(&pool).await?; }
                "archived_session" => { sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state) VALUES($1,1,'used','active')").bind(conversation).execute(&pool).await?; }
                _ => { sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,'prior','agent_message','fixture','{}','complete')").bind(org).bind(conversation).bind(actor).execute(&pool).await?; }
            }
            sqlx::query("UPDATE team_workspaces SET phase='lost',sandbox_id='diagnostic-retained' WHERE project_id=$1")
                .bind(diagnostic).execute(&pool).await?;
            assert_eq!(desired_of(&state, diagnostic).await?, wants("run", "lost"), "retain prior {history}");
            sqlx::query("UPDATE agent_conversations SET harness_session_id=NULL WHERE id=$1").bind(conversation).execute(&pool).await?;
            sqlx::query("DELETE FROM conversation_sessions WHERE conversation_id=$1").bind(conversation).execute(&pool).await?;
            sqlx::query("DELETE FROM backend_operations WHERE resource_id=$1").bind(conversation).execute(&pool).await?;
        }

        // Reads cannot turn idle into active, wake sleepers, or refresh a quiet clock.
        for phase in ["active", "idle", "stopping", "suspended", "lost"] {
            sqlx::query("UPDATE team_workspaces SET phase=$2,last_activity_at=now()-interval '1 day',wake_requested_at=NULL WHERE project_id=$1")
                .bind(diagnostic).bind(phase).execute(&pool).await?;
            let before = snapshot(&pool, diagnostic).await?;
            let _ = crate::integrations::conversations::load(&state, actor, conversation, "read").await;
            assert_eq!(snapshot(&pool, diagnostic).await?, before, "read must leave {phase} unchanged");
        }
        // Prior execution makes this quiet sleep, not retirement of unused compute.
        sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state,ended_reason) VALUES($1,1,'prior-ended','ended','workspace_replaced')")
            .bind(conversation).execute(&pool).await?;
        sqlx::query("UPDATE team_workspaces SET phase='active',last_activity_at=now()-interval '1 day' WHERE project_id IN ($1,$2)")
            .bind(diagnostic).bind(ordinary).execute(&pool).await?;
        sqlx::query("UPDATE team_workspaces SET last_activity_at=now()-interval '14 minutes' WHERE project_id=$1")
            .bind(diagnostic).execute(&pool).await?;
        assert!(!workspace::idle_one(&state).await?, "default 900-second grace has not elapsed");
        // Sleep catch-up must count genuinely new output, not merely a history read.
        sqlx::query("UPDATE team_workspaces SET phase='lost' WHERE project_id=$1")
            .bind(diagnostic).execute(&pool).await?;
        generation += 1;
        lifecycle_action(&state, &json!({"action":"workspace_activate","projectId":diagnostic,"generation":generation,
            "sandboxId":"diagnostic-retained","sandboxName":"test",
            "routeUrl":format!("{runtime}/sandboxes/test/")})).await?;
        owner(&state, diagnostic, "workspace_ready", generation).await?;
        sqlx::query("UPDATE agent_conversations SET harness_session_id='producing-chief' WHERE id=$1")
            .bind(conversation).execute(&pool).await?;
        let output = json!({"type":"message.completed","meta":{"id":"fresh-chief-output"},
            "data":{"message":"Still producing genuine assistant output."}});
        harness.sessions.lock().unwrap().insert("producing-chief".into(), vec![output.clone()]);
        let route: Uuid = sqlx::query_scalar("SELECT id FROM team_workspace_bindings WHERE project_id=$1 AND generation=$2 AND state='active'")
            .bind(diagnostic).bind(generation).fetch_one(&pool).await?;
        crate::integrations::conversations::transcripts::bind(&pool, conversation, "producing-chief", Some(route)).await?;
        if matches!(case, "running" | "completed" | "ceiling") {
            let started = chrono::Utc::now() - chrono::Duration::minutes(if case == "ceiling" { 31 } else { 16 });
            let mut events = vec![
                json!({"type":"message.received","meta":{"id":"silent-input","at":started.to_rfc3339()},
                    "data":{"message":"Perform the requested work."}}),
                json!({"type":"turn.started","meta":{"id":"silent-start","at":started.to_rfc3339()},
                    "data":{"sequence":1,"turnId":"silent-turn"}}),
            ];
            if case == "completed" {
                events.push(json!({"type":"turn.completed","meta":{"id":"silent-complete","at":started.to_rfc3339()},
                    "data":{"sequence":1,"turnId":"silent-turn"}}));
                events.push(json!({"type":"session.waiting","meta":{"id":"silent-waiting","at":started.to_rfc3339()},"data":{}}));
            }
            harness.sessions.lock().unwrap().insert("producing-chief".into(), events.clone());
            // Copy through the genuine bounded HTTP stream before aging the activity clock.
            crate::integrations::conversations::transcripts::sync_project(&state, diagnostic).await?;
            let stored: Vec<Value> = sqlx::query_scalar("SELECT event FROM conversation_events WHERE conversation_id=$1 ORDER BY generation,harness_index")
                .bind(conversation).fetch_all(&pool).await?;
            assert_eq!(stored, events, "stored history retains canonical event meta.at and turn state");
            // An ended generation's recent unfinished turn must not protect the current one.
            sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) SELECT conversation_id,generation,0,$2 FROM conversation_sessions WHERE conversation_id=$1 AND harness_session_id='prior-ended'")
                .bind(conversation).bind(json!({"type":"turn.started","meta":{"id":"stale-start","at":chrono::Utc::now().to_rfc3339()},
                    "data":{"sequence":1,"turnId":"stale-turn"}})).execute(&pool).await?;
            sqlx::query("UPDATE team_workspaces SET last_activity_at=now() WHERE project_id=$1")
                .bind(ordinary).execute(&pool).await?;
            sqlx::query("UPDATE team_workspaces SET last_activity_at=now()-interval '16 minutes' WHERE project_id=$1")
                .bind(diagnostic).execute(&pool).await?;
            let before = snapshot(&pool, diagnostic).await?.unwrap();
            let should_sleep = matches!(case, "completed" | "ceiling");
            assert_eq!(workspace::idle_one(&state).await?, should_sleep,
                "silent {case}: only a current unfinished turn within its fixed ceiling protects compute");
            let after = snapshot(&pool, diagnostic).await?.unwrap();
            assert_eq!(after["phase"], if should_sleep { "idle" } else { "active" });
            assert_eq!(after["last_activity_at"], before["last_activity_at"], "observing a turn cannot renew activity or its ceiling");
            assert_eq!(harness.bounded_reads.load(std::sync::atomic::Ordering::SeqCst), 2);
            return Ok(());
        }
        sqlx::query("UPDATE team_workspaces SET last_activity_at=now()-interval '16 minutes' WHERE project_id=$1")
            .bind(diagnostic).execute(&pool).await?;
        let quiet_clock = snapshot(&pool, diagnostic).await?.unwrap()["last_activity_at"].clone();
        assert!(!workspace::idle_one(&state).await?, "new output copied during catch-up must defeat the atomic idle recheck");
        let producing = snapshot(&pool, diagnostic).await?.unwrap();
        assert_eq!(producing["phase"], "active");
        assert_ne!(producing["last_activity_at"], quiet_clock, "new copied output refreshes its owning workspace");
        let stored: Vec<Value> = sqlx::query_scalar("SELECT event FROM conversation_events WHERE conversation_id=$1")
            .bind(conversation).fetch_all(&pool).await?;
        assert_eq!(stored, vec![output], "the HTTP transcript was durably copied");
        sqlx::query("UPDATE team_workspaces SET last_activity_at=now()-interval '16 minutes' WHERE project_id=$1")
            .bind(diagnostic).execute(&pool).await?;
        let quiet_clock = snapshot(&pool, diagnostic).await?.unwrap()["last_activity_at"].clone();
        assert!(workspace::idle_one(&state).await?, "catch-up with no new output must still allow quiet sleep");
        assert_eq!(snapshot(&pool, diagnostic).await?.unwrap()["last_activity_at"], quiet_clock, "polling is not activity");
        let copied: i64 = sqlx::query_scalar("SELECT count(*) FROM conversation_events WHERE conversation_id=$1")
            .bind(conversation).fetch_one(&pool).await?;
        assert_eq!(copied, 1, "a second read must not copy duplicate output");
        assert_eq!(harness.bounded_reads.load(std::sync::atomic::Ordering::SeqCst), 2, "both sleep decisions read the real HTTP fixture");
        assert_eq!(desired_of(&state, diagnostic).await?, wants("stop", "idle"));
        assert_eq!(desired_of(&state, ordinary).await?, wants("run", "active"));
        assert!(!workspace::idle_one(&state).await?, "ordinary projects stay always on");
        owner(&state, diagnostic, "workspace_acknowledge", generation).await?;
        let before = snapshot(&pool, diagnostic).await?;
        let _ = crate::integrations::conversations::load(&state, actor, conversation, "read").await;
        assert_eq!(snapshot(&pool, diagnostic).await?, before);
        assert!(crate::integrations::conversations::load(&state, actor, conversation, "comment").await.is_err());
        let wake = snapshot(&pool, diagnostic).await?.unwrap()["wake_requested_at"].clone();
        assert!(!wake.is_null());
        owner(&state, diagnostic, "workspace_stopped", generation).await?;
        assert_eq!(desired_of(&state, diagnostic).await?, wants("run", "suspended"));
        assert_eq!(snapshot(&pool, diagnostic).await?.unwrap()["wake_requested_at"], wake, "stop must preserve concurrent demand");

        // A configured installation threshold overrides diagnostics as well as ordinary projects.
        unsafe { std::env::set_var("STUDIO_WORKSPACE_IDLE_SECONDS", "172800") };
        sqlx::query("UPDATE team_workspaces SET phase='active',last_activity_at=now()-interval '1 day' WHERE project_id=$1")
            .bind(diagnostic).execute(&pool).await?;
        assert!(!workspace::idle_one(&state).await?, "global override supersedes diagnostic 900 seconds");
        unsafe { std::env::set_var("STUDIO_WORKSPACE_IDLE_SECONDS", "5") };
        assert!(workspace::idle_one(&state).await?);
        assert!(workspace::idle_one(&state).await?);
        assert!(!workspace::idle_one(&state).await?);
        assert_eq!(desired_of(&state, ordinary).await?, wants("stop", "idle"));
        assert_eq!(desired_of(&state, diagnostic).await?, wants("stop", "idle"));
        Ok(())
    }).await;
    server.abort();
    result
}
