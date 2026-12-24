//! Installation retirement and configured workspace idle behavior.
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
async fn postgres_installation_does_not_create_operations_project() -> anyhow::Result<()> {
    let _environment = crate::integrations::conversations::fake_harness::Environment::capture();
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    studio_db::test_util::isolated("no_operations_project", |pool| async move {
        let state = workspace_test_state(&pool, String::new()).await?;
        let actor = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Installation owner')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        tx.commit().await?;
        // SAFETY: this ignored test runs alone and Environment restores configuration.
        unsafe {
            std::env::set_var("STUDIO_BOOTSTRAP_ORGANIZATION_ID", org.to_string());
            std::env::set_var(
                "STUDIO_BACKEND_CREDENTIALS_JSON",
                json!({"system-operations":{
                    "organizationId":org,"tenantId":"installation","signalsToken":"isolated-only"
                }})
                .to_string(),
            );
        }
        assert_eq!(
            crate::telemetry::retire_installation_projects(&state).await?,
            0
        );
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM projects WHERE backend_project_id='system-operations'",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(count, 0, "startup must not create a diagnostic project");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; run alone; real identity management, no model calls"]
async fn postgres_ordinary_silent_running_turn_stays_active() -> anyhow::Result<()> {
    idle_workspace_case("ordinary_running").await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; run alone; real identity management, no model calls"]
async fn postgres_quiet_sweep_skips_protected_running_chief() -> anyhow::Result<()> {
    idle_workspace_case("quiet_sweep").await
}

/// Under a budget with no configured period, a quiet workspace sleeps and the one used
/// most recently stays on. A configured period sleeps that one too.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; run alone"]
async fn postgres_the_workspace_used_most_recently_stays_on() -> anyhow::Result<()> {
    let _harness = crate::integrations::conversations::fake_harness::Environment::capture();
    let _environment = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_WORKSPACE_IDLE_SECONDS",
        "STUDIO_THREAD_SANDBOX_CONCURRENCY",
        "STUDIO_THREAD_SANDBOX_LIMIT",
    ]);
    studio_db::test_util::isolated("workspace_keep_latest", |pool| async move {
        // SAFETY: this ignored test runs alone; Environment restores configuration.
        unsafe {
            std::env::set_var("STUDIO_THREAD_SANDBOX_CONCURRENCY", "3");
            std::env::set_var("STUDIO_THREAD_SANDBOX_LIMIT", "8");
            std::env::remove_var("STUDIO_WORKSPACE_IDLE_SECONDS");
        }
        let state = workspace_test_state(&pool, String::new()).await?;
        let actor = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Workspace contract')")
            .bind(actor).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        let (quiet, recent) = (Uuid::new_v4(), Uuid::new_v4());
        for (project, hours) in [(quiet, 3), (recent, 2)] {
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Workspace',$1::text)")
                .bind(project).bind(org).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,last_activity_at) VALUES($1,$2,'active',now()-make_interval(hours=>$3))")
                .bind(project).bind(org).bind(hours).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        // SAFETY: as above. A Chief conversation needs the organization's execution settings.
        unsafe {
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", SECRET);
            std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:9");
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{
                "tenantId":"workspace-contract","projectId":"contract","runtimeUrl":"http://127.0.0.1:9",
                "applicationId":"system-agent","revision":"contract"
            }}).to_string());
        }
        let phase = |project: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, String>("SELECT phase FROM team_workspaces WHERE project_id=$1")
                    .bind(project).fetch_one(&pool).await
            }
        };
        assert!(workspace::idle_one(&state).await?);
        assert_eq!(phase(quiet).await?, "idle");
        // A background copy or an open browser tab leaves it asleep; a message wakes it.
        let chief = crate::integrations::conversations::ensure(
            &state, actor, org, None, Some(quiet), &Uuid::new_v4().to_string(),
        ).await?;
        for sleeping in ["idle", "stopping", "suspended"] {
            sqlx::query("UPDATE team_workspaces SET phase=$2 WHERE project_id=$1")
                .bind(quiet).bind(sleeping).execute(&pool).await?;
            let refused = workspace::route_without_activity(&state, chief).await.unwrap_err();
            assert!(workspace::is_starting(&refused), "{sleeping}: {refused}");
            assert_eq!(phase(quiet).await?, sleeping);
        }
        let waking = || sqlx::query_scalar::<_, bool>("SELECT wake_requested_at IS NOT NULL FROM team_workspaces WHERE project_id=$1")
            .bind(quiet).fetch_one(&pool);
        assert!(!waking().await?, "no wake request from a background read");
        assert!(workspace::route(&state, chief).await.is_err());
        assert!(waking().await?, "a message asks for the wake");
        sqlx::query("UPDATE team_workspaces SET phase='idle',wake_requested_at=NULL WHERE project_id=$1")
            .bind(quiet).execute(&pool).await?;
        assert!(!workspace::idle_one(&state).await?, "the last one used stays on");
        assert_eq!(phase(recent).await?, "active");
        unsafe { std::env::set_var("STUDIO_WORKSPACE_IDLE_SECONDS", "900") };
        assert!(workspace::idle_one(&state).await?, "a configured period sleeps every quiet one");
        assert_eq!(phase(recent).await?, "idle");
        Ok(())
    })
    .await
}

async fn idle_workspace_case(case: &'static str) -> anyhow::Result<()> {
    let _environment = crate::integrations::conversations::fake_harness::Environment::capture();
    // The idle pause these cases turn on must not outlive them: later tests expect it off.
    let _idle = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_WORKSPACE_IDLE_SECONDS",
    ]);
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    let harness = crate::integrations::conversations::fake_harness::Harness::default();
    let (runtime, server) = harness.serve().await?;
    let result = studio_db::test_util::isolated("workspace_idle", |pool| async move {
        let state = workspace_test_state(&pool, String::new()).await?;
        let actor = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Workspace contract')")
            .bind(actor).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        let ordinary = Uuid::new_v4();
        let diagnostic = Uuid::new_v4();
        for project in [ordinary, diagnostic] {
            sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Workspace',$1::text)")
                .bind(project).bind(org).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
                .bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        // SAFETY: this ignored regression runs alone; Environment restores configuration.
        unsafe {
            std::env::set_var("STUDIO_WORKSPACE_IDLE_SECONDS", "900");
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", SECRET);
            std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:9");
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
            std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{
                "tenantId":"workspace-contract","projectId":"contract","runtimeUrl":"http://127.0.0.1:9",
                "applicationId":"system-agent","revision":"contract"
            }}).to_string());
        }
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
        Ok(())
    }).await;
    server.abort();
    result
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; run alone; real identity management, no model calls"]
async fn postgres_automatic_operations_project_retires_with_its_history() -> anyhow::Result<()> {
    let _environment = crate::integrations::conversations::fake_harness::Environment::capture();
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    studio_db::test_util::isolated("retire_operations", |pool| async move {
        let state = workspace_test_state(&pool, String::new()).await?;
        let actor = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Installation owner')")
            .bind(actor).execute(&mut *tx).await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        let retired = Uuid::new_v4();
        let kept = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
        for (project, tenant, backend, private) in [
            (retired, "installation", "system-operations", true),
            (kept[0], "another-installation", "system-operations", true),
            (kept[1], "installation", "customer-app", true),
            (kept[2], "installation", "system-operations", false),
        ] {
            sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'System Operations',$1::text,$3,$4)")
                .bind(project).bind(org).bind(tenant).bind(backend).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,private) VALUES($1,$2,$1,$2,'project',$3,$4)")
                .bind(project).bind(org).bind(actor).bind(private).execute(&mut *tx).await?;
        }
        let conversation = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
            .bind(conversation).bind(org).bind(retired).bind(actor).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,application_id,harness_session_id) VALUES($1,$2,$3,$4,'retained','system-agent','retained')")
            .bind(conversation).bind(org).bind(retired).bind(actor).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state) VALUES($1,1,'retained','active')")
            .bind(conversation).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO conversation_events(conversation_id,generation,harness_index,event) VALUES($1,1,0,'{\"type\":\"message.completed\",\"data\":{\"message\":\"Retained investigation\"}}')")
            .bind(conversation).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation,sandbox_id,sandbox_name,wake_requested_at) VALUES($1,$2,'active',1,'retained-sandbox','retained-sandbox',now())")
            .bind(retired).bind(org).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'retained-sandbox','retained-sandbox','http://127.0.0.1:9/')")
            .bind(Uuid::new_v4()).bind(retired).execute(&mut *tx).await?;
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'test','Diagnostic agent','retired-token',now()+interval '1 day')")
            .bind(grant).bind(actor).bind(org).bind(retired).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO signals_discovery_jobs(id,org_id,project_id,source_key,kind,title,reference,grant_id) VALUES($1,$2,$3,'retained','incident','Retained investigation','{}',$4)")
            .bind(Uuid::new_v4()).bind(org).bind(retired).bind(grant).execute(&mut *tx).await?;
        tx.commit().await?;
        // SAFETY: this ignored test runs alone; Environment restores configuration.
        unsafe {
            std::env::set_var("STUDIO_BOOTSTRAP_ORGANIZATION_ID", org.to_string());
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", json!({"system-operations":{
                "organizationId":org,"tenantId":"installation","signalsToken":"isolated-only"
            }}).to_string());
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", SECRET);
        }
        assert_eq!(crate::telemetry::retire_installation_projects(&state).await?, 1);
        assert_eq!(crate::telemetry::retire_installation_projects(&state).await?, 0);
        let archived: bool = sqlx::query_scalar("SELECT archived_at IS NOT NULL FROM projects WHERE id=$1")
            .bind(retired).fetch_one(&pool).await?;
        assert!(archived);
        let untouched: i64 = sqlx::query_scalar("SELECT count(*) FROM projects WHERE id=ANY($1) AND archived_at IS NULL")
            .bind(&kept[..]).fetch_one(&pool).await?;
        assert_eq!(untouched, kept.len() as i64);
        assert_eq!(desired_of(&state, retired).await?, wants("stop", "stopping"));
        let retained = snapshot(&pool, retired).await?.unwrap();
        assert_eq!(retained["sandbox_id"], "retained-sandbox");
        assert_eq!(retained["generation"], 1);
        assert!(retained["wake_requested_at"].is_null());
        let (revoked, token): (bool, Option<String>) = sqlx::query_as("SELECT revoked_at IS NOT NULL,token_hash FROM agent_connections WHERE id=$1")
            .bind(grant).fetch_one(&pool).await?;
        assert!(revoked);
        assert!(token.is_none());
        let job: String = sqlx::query_scalar("SELECT state FROM signals_discovery_jobs WHERE project_id=$1")
            .bind(retired).fetch_one(&pool).await?;
        assert_eq!(job, "failed");
        let events: i64 = sqlx::query_scalar("SELECT count(*) FROM conversation_events WHERE conversation_id=$1")
            .bind(conversation).fetch_one(&pool).await?;
        assert_eq!(events, 1);
        assert!(workspace::active(&state, sqlx::query_scalar("SELECT id FROM team_workspace_bindings WHERE project_id=$1").bind(retired).fetch_one(&pool).await?).await.is_err());
        assert!(owner(&state, retired, "workspace_ensure", 0).await.is_err());
        assert!(workspace::route(&state, conversation).await.is_err());
        owner(&state, retired, "workspace_acknowledge", 1).await?;
        owner(&state, retired, "workspace_stopped", 1).await?;
        // The owner must still keep a retained sandbox stopped after suspension.
        assert_eq!(desired_of(&state, retired).await?, wants("stop", "suspended"));
        Ok(())
    }).await
}

/// Workspace transcript sync only copies active `system-agent` Chief conversations placed in the
/// team workspace; stopped `team_work` delivery threads (whose `conversation_sessions.state` may
/// still be `'active'` with no active delivery binding) and non-`system-agent` conversations must
/// not block workspace image upgrades or idle sleep.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; run alone; real Pg, mocked harness; no model calls"]
async fn postgres_workspace_transcript_sync_excludes_team_work_conversations() -> anyhow::Result<()>
{
    let _environment = crate::integrations::conversations::fake_harness::Environment::capture();
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    let harness = crate::integrations::conversations::fake_harness::Harness::default();
    let (runtime, server) = harness.serve().await?;
    let result = studio_db::test_util::isolated("workspace_sync_filter", |pool| async move {
        let state = workspace_test_state(&pool, String::new()).await?;
        let actor = Uuid::new_v4();
        let project = Uuid::new_v4();
        let grant = Uuid::new_v4();
        let delivery_thread = Uuid::new_v4();
        let delivery_conversation = Uuid::new_v4();
        let other_app_conversation = Uuid::new_v4();

        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Workspace sync filter')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Workspace','workspace')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project)
            .bind(org)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Delivery',$5,now()+interval '1 hour')")
            .bind(grant)
            .bind(actor)
            .bind(org)
            .bind(project)
            .bind(Uuid::new_v4().to_string())
            .execute(&mut *tx)
            .await?;

        // Stopped team_work delivery thread with active conversation_sessions and NO active
        // team_delivery_bindings row (the exact production failure condition).
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
            .bind(delivery_thread)
            .bind(org)
            .bind(project)
            .bind(actor)
            .bind(delivery_conversation)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Stopped delivery','Completed work')")
            .bind(delivery_thread)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,$5,$6,'stopped-delivery-session','system-agent')")
            .bind(delivery_conversation)
            .bind(org)
            .bind(delivery_thread)
            .bind(project)
            .bind(actor)
            .bind(delivery_thread.to_string())
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture','completed')")
            .bind(delivery_thread)
            .bind(org)
            .bind(project)
            .bind(delivery_conversation)
            .bind(actor)
            .bind(grant)
            .execute(&mut *tx)
            .await?;

        // Non-system-agent conversation in the same project with an active session.
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
            .bind(other_app_conversation)
            .bind(org)
            .bind(project)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,NULL,$3,$4,$5,'other-app-session','other-agent')")
            .bind(other_app_conversation)
            .bind(org)
            .bind(project)
            .bind(actor)
            .bind(other_app_conversation.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        // SAFETY: this ignored regression runs alone; Environment restores configuration.
        unsafe {
            std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", SECRET);
            std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:9");
            std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
            std::env::set_var(
                "STUDIO_ORGANIZATION_EXECUTION_JSON",
                json!({org.to_string():{
                    "tenantId":"workspace-sync-filter","projectId":"contract","runtimeUrl":"http://127.0.0.1:9",
                    "applicationId":"system-agent","revision":"contract"
                }})
                .to_string(),
            );
        }

        // Active Chief conversation placed in team-workspace.
        owner(&state, project, "workspace_ensure", 0).await?;
        let chief_conversation = crate::integrations::conversations::ensure(
            &state,
            actor,
            org,
            None,
            Some(project),
            &Uuid::new_v4().to_string(),
        )
        .await?;
        lifecycle_action(
            &state,
            &json!({
                "action": "workspace_activate",
                "projectId": project,
                "generation": 1,
                "sandboxId": "chief-workspace",
                "sandboxName": "test",
                "routeUrl": format!("{runtime}/sandboxes/test/")
            }),
        )
        .await?;
        owner(&state, project, "workspace_ready", 1).await?;
        sqlx::query("UPDATE agent_conversations SET harness_session_id='chief-session' WHERE id=$1")
            .bind(chief_conversation)
            .execute(&pool)
            .await?;
        let route = workspace::route_without_activity(&state, chief_conversation)
            .await?
            .unwrap();
        crate::integrations::conversations::transcripts::bind(
            &pool,
            chief_conversation,
            "chief-session",
            Some(route.binding),
        )
        .await?;
        crate::integrations::conversations::transcripts::bind(
            &pool,
            delivery_conversation,
            "stopped-delivery-session",
            None,
        )
        .await?;
        crate::integrations::conversations::transcripts::bind(
            &pool,
            other_app_conversation,
            "other-app-session",
            None,
        )
        .await?;

        let chief_events = vec![json!({
            "type": "message.completed",
            "meta": {"id": "chief-event-1"},
            "data": {"message": "Chief workspace transcript copied cleanly."}
        })];
        harness
            .sessions
            .lock()
            .unwrap()
            .insert("chief-session".into(), chief_events.clone());

        // Only the active Chief conversation is selected for workspace transcript sync.
        let selected = crate::integrations::conversations::transcripts::active_workspace_conversations(
            &pool,
            project,
        )
        .await?;
        assert_eq!(selected, vec![chief_conversation]);

        // Both sync_project_each and the workspace_transcripts_sync lifecycle action succeed.
        let unsynced =
            crate::integrations::conversations::transcripts::sync_project_each(&state, project)
                .await?;
        assert!(unsynced.is_empty(), "expected no unsynced conversations, got {unsynced:?}");

        let lifecycle_result = lifecycle_action(
            &state,
            &json!({"action": "workspace_transcripts_sync", "projectId": project}),
        )
        .await?;
        assert_eq!(lifecycle_result["synced"], true, "{lifecycle_result}");
        assert_eq!(lifecycle_result["unsynced"], json!([]), "{lifecycle_result}");

        // sync_project (used before workspace idle sleep) also succeeds.
        crate::integrations::conversations::transcripts::sync_project(&state, project).await?;

        let stored: Vec<Value> = sqlx::query_scalar(
            "SELECT event FROM conversation_events WHERE conversation_id=$1 ORDER BY generation,harness_index",
        )
        .bind(chief_conversation)
        .fetch_all(&pool)
        .await?;
        assert_eq!(stored, chief_events);

        Ok(())
    })
    .await;
    server.abort();
    result
}
