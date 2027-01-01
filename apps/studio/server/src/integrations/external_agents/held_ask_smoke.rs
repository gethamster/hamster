//! A held `create discovery` ask against a mock Adam over real PostgreSQL: the call reads the session
//! as it runs and answers when the turn settles, not on a poll; the deadline bounds a turn that
//! never settles; a session lost mid-ask fails the ask at once.
use super::*;
use crate::integrations::conversations::fake_harness::{Environment, Harness, LEASE};
use sqlx::Row;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

fn config() -> crate::config::Config {
    crate::config::Config {
        local_auth: Default::default(),
        federation: Default::default(),
        bind: "127.0.0.1:0".parse().unwrap(),
        database_url: "test-only".into(),
        public_origin: "http://localhost".into(),
        web_dir: "/nonexistent".into(),
        google_client_id: None,
        google_client_secret: None,
        bootstrap_subject: None,
        installation: "held-ask".into(),
        smoke_token: None,
        local_container: false,
        agent_oauth_clients: vec![],
        harness_service_secret: None,
    }
}

/// A member with a project and a live MCP connection to it.
async fn member(state: &AppState) -> anyhow::Result<Grant> {
    let actor = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Asker')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.personal_org_in_tx(&mut tx, actor).await?;
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Held','held','tenant','profile')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "other".into(),
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Held ask',$5,now()+interval '1 hour')")
        .bind(grant.id).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(grant)
}

/// The same member's live MCP connection to a second project in their organization.
async fn second_project(state: &AppState, first: &Grant) -> anyhow::Result<Grant> {
    let project = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Elsewhere','elsewhere','tenant','profile')")
        .bind(project)
        .bind(first.org_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(first.org_id).bind(first.actor_id).execute(&mut *tx).await?;
    let grant = Grant {
        id: Uuid::new_v4(),
        project_id: project,
        client_id: "other".into(),
        ..*first
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Held ask elsewhere',$5,now()+interval '1 hour')")
        .bind(grant.id).bind(grant.actor_id).bind(grant.org_id).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(grant)
}

/// One held ask; returns the result, how long it took and the progress messages sent.
async fn ask(
    state: &AppState,
    grant: &Grant,
    key: &str,
    wait: Duration,
) -> anyhow::Result<(Value, Duration, Vec<Option<String>>)> {
    ask_reporting(state, grant, key, wait, Arc::default()).await
}

/// `ask`, with its progress reports visible to the caller while the ask runs.
async fn ask_reporting(
    state: &AppState,
    grant: &Grant,
    key: &str,
    wait: Duration,
    reports: Arc<Mutex<Vec<Option<String>>>>,
) -> anyhow::Result<(Value, Duration, Vec<Option<String>>)> {
    let guard = agent_access::operation_guard(state, grant.id).await?;
    let started = Instant::now();
    let seen = reports.clone();
    let result = call(
        state,
        guard,
        grant,
        "chief.start",
        &json!({"message":"When do we ship?","idempotencyKey":key}),
        wait,
        move |_, activity| {
            seen.lock().unwrap().push(activity);
            async {}
        },
    )
    .await?;
    let elapsed = started.elapsed();
    let reports = reports.lock().unwrap().clone();
    Ok((result, elapsed, reports))
}

/// One `read discovery/<invocationId>` as MCP runs it; returns the result and how long it took.
async fn read_held(
    state: &AppState,
    grant: &Grant,
    invocation: &Value,
    wait: Duration,
) -> anyhow::Result<(Value, Duration)> {
    let guard = agent_access::operation_guard(state, grant.id).await?;
    let started = Instant::now();
    let result = call(
        state,
        guard,
        grant,
        "chief.get",
        invocation,
        wait,
        |_, _| async {},
    )
    .await?;
    Ok((result, started.elapsed()))
}

/// The `nth` session the harness created, once the ask's message reached it.
async fn received(harness: &Harness, nth: usize) -> String {
    let session = format!("session-{nth}");
    loop {
        if harness
            .events(&session)
            .iter()
            .any(|e| e["type"] == "message.received")
        {
            return session;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant, ask and Pg, mocked harness; no model calls"]
async fn postgres_held_ask_reads_the_turn_as_it_runs() -> anyhow::Result<()> {
    studio_db::test_util::isolated("held_ask", exercise).await
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let state = AppState {
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        pool: pool.clone(),
        config: Arc::new(config()),
    };
    let grant = member(&state).await?;
    let harness = Harness::default();
    harness
        .scripted
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let (runtime, server) = harness.serve().await?;
    // SAFETY: database smokes run one at a time; Environment restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({grant.org_id.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    sqlx::query("INSERT INTO team_workspaces(project_id,org_id) VALUES($1,$2)")
        .bind(grant.project_id)
        .bind(grant.org_id)
        .execute(&pool)
        .await?;

    // A cold workspace becomes ready inside the same call, then the agent answers.
    let agent = harness.clone();
    let ready_pool = pool.clone();
    let route = format!("{runtime}/sandboxes/test/");
    let progress: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let starting = progress.clone();
    let turn = tokio::spawn(async move {
        // Ready only after the ask saw the cold workspace, however slow its first try was.
        while !starting
            .lock()
            .unwrap()
            .contains(&Some("Chief is starting.".into()))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        sqlx::query("UPDATE team_workspaces SET phase='active',generation=1 WHERE project_id=$1")
            .bind(grant.project_id)
            .execute(&ready_pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'test','test',$3)")
            .bind(Uuid::new_v4()).bind(grant.project_id).bind(route)
            .execute(&ready_pool).await.unwrap();
        let session = received(&agent, 1).await;
        // Mid-turn work happens while the ask is reading the session live.
        while agent.live_reads.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        agent.emit(&session, json!({"type":"step.started"}));
        agent.emit(
            &session,
            json!({"type":"action.input.appended","data":{"toolName":"orient"}}),
        );
        agent.emit(&session, json!({"type":"step.completed"}));
        tokio::time::sleep(LEASE + Duration::from_millis(200)).await;
        agent.emit(
            &session,
            json!({"type":"message.completed","data":{"message":"Ship on Friday."}}),
        );
        agent.emit(
            &session,
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        );
    });
    let bounded_before = harness
        .bounded_reads
        .load(std::sync::atomic::Ordering::SeqCst);
    let (result, elapsed, reports) = ask_reporting(
        &state,
        &grant,
        "held-answer",
        Duration::from_secs(10),
        progress,
    )
    .await?;
    turn.await?;
    assert_eq!(result["status"], "completed", "{result}");
    assert_eq!(result["result"], json!({"text":"Ship on Friday."}));
    assert!(
        reports.contains(&Some("Chief is starting.".into())),
        "{reports:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "answered as the turn settled: {elapsed:?}"
    );
    assert!(
        reports.contains(&Some("Chief is running orient.".into())),
        "{reports:?}"
    );
    let catch_up = harness
        .bounded_reads
        .load(std::sync::atomic::Ordering::SeqCst)
        - bounded_before;
    assert!(
        catch_up <= 6,
        "the send's status read and one per batch that can settle the ask: {catch_up}"
    );
    let invocation: Uuid = result["invocationId"].as_str().unwrap().parse()?;
    let stored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM conversation_events WHERE conversation_id=$1")
            .bind(invocation)
            .fetch_one(&pool)
            .await?;
    assert_eq!(stored, 6, "every event was stored as it arrived");

    // A turn that does not settle returns `working` at the deadline, across several live
    // leases, without re-reading the harness while nothing changes.
    let bounded_before = harness
        .bounded_reads
        .load(std::sync::atomic::Ordering::SeqCst);
    let (result, elapsed, reports) =
        ask(&state, &grant, "held-silent", Duration::from_millis(2500)).await?;
    assert_eq!(result["status"], "working", "{result}");
    assert!(elapsed < Duration::from_millis(3200), "{elapsed:?}");
    assert!(!reports.is_empty(), "heartbeats keep progress flowing");
    // The send's status read catches up twice (transcript, then native input requests), and
    // the progress the call returns is read once more at the end; a quiet turn adds nothing
    // to that, where one re-read per second would have added more.
    assert_eq!(
        harness
            .bounded_reads
            .load(std::sync::atomic::Ordering::SeqCst)
            - bounded_before,
        4,
        "a quiet turn is not polled"
    );
    assert_eq!(
        result["follow"]["read"],
        json!(format!(
            "discovery/{}",
            result["invocationId"].as_str().unwrap()
        )),
        "an ask still working names how to follow it: {result}"
    );
    assert!(
        result["follow"]["progress"]
            .as_str()
            .is_some_and(|line| line.starts_with("Chief ") && line.contains("It has worked for")),
        "a plain progress line with how long it ran: {result}"
    );
    assert!(
        result["follow"]["updates"]
            .as_str()
            .is_some_and(|line| line.contains("read help")),
        "a connection with no receiver is told how to set one up: {result}"
    );

    // Following that ask waits for it: a read that finds it still working at the deadline
    // returns `working` again, and one whose turn settles meanwhile answers at once.
    let silent = json!({"invocationId": result["invocationId"]});
    let (followed, elapsed) =
        read_held(&state, &grant, &silent, Duration::from_millis(700)).await?;
    assert_eq!(followed["status"], "working", "{followed}");
    assert!(
        elapsed >= Duration::from_millis(600),
        "the read held: {elapsed:?}"
    );
    assert!(followed["follow"].is_object(), "{followed}");
    // Once this connection receives discovery.updated, the nudge gives way to "it arrives there".
    sqlx::query("INSERT INTO mcp_event_subscriptions(id,grant_id,event,arguments,url,secret,origin) VALUES($1,$2,'discovery.updated','{}','https://example.com/hook','whsec_fixture','studio')")
        .bind(format!("sub_{}", Uuid::new_v4().simple()))
        .bind(grant.id)
        .execute(&pool)
        .await?;
    let (followed, _) = read_held(&state, &grant, &silent, Duration::from_millis(300)).await?;
    let updates = followed["follow"]["updates"].as_str().unwrap_or_default();
    assert!(
        updates.contains("also arrives") && !updates.contains("read help"),
        "{followed}"
    );
    let agent = harness.clone();
    let settle = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        agent.emit(
            "session-2",
            json!({"type":"message.completed","data":{"message":"Still Friday."}}),
        );
        agent.emit(
            "session-2",
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        );
    });
    let (followed, elapsed) = read_held(&state, &grant, &silent, Duration::from_secs(10)).await?;
    settle.await?;
    assert_eq!(followed["status"], "completed", "{followed}");
    assert_eq!(followed["result"], json!({"text":"Still Friday."}));
    assert!(followed.get("follow").is_none(), "{followed}");
    assert!(
        elapsed < Duration::from_secs(3),
        "answered as the turn settled: {elapsed:?}"
    );
    // A settled ask reads at once.
    let (again, elapsed) = read_held(&state, &grant, &silent, Duration::from_secs(10)).await?;
    assert_eq!(again["status"], "completed", "{again}");
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");

    // The sandbox is replaced mid-ask: the ask fails as soon as the loss is seen.
    let agent = harness.clone();
    let lose = tokio::spawn(async move {
        received(&agent, 3).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        agent.replace_sandbox();
    });
    let (result, elapsed, _) = ask(&state, &grant, "held-lost", Duration::from_secs(10)).await?;
    lose.await?;
    assert_eq!(result["status"], "failed", "{result}");
    assert_eq!(result["error"]["reason"], "session_ended");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");

    // A key belongs to its connection, and a connection reaches one project: the same key
    // from the member's connection to another project starts that project's own ask.
    let elsewhere = second_project(&state, &grant).await?;
    let (result, _, _) = ask(
        &state,
        &elsewhere,
        "held-answer",
        Duration::from_millis(300),
    )
    .await?;
    assert_eq!(result["status"], "working", "{result}");
    assert_ne!(result["invocationId"], json!(invocation.to_string()));
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL and local harness, no model calls"]
async fn postgres_discovery_completed_cancel_noop_and_foreign_refusals() -> anyhow::Result<()> {
    studio_db::test_util::isolated("discovery_permissions", ownership_boundaries).await
}

async fn ownership_boundaries(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let state = AppState {
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        pool: pool.clone(),
        config: Arc::new(config()),
    };
    let owner = member(&state).await?;
    let mut connections = Vec::new();
    for role in [Some("Read only"), Some("Read only"), None] {
        let actor = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Discovery member')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
            .bind(owner.org_id)
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        if let Some(role) = role {
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name=$5")
                .bind(Uuid::new_v4()).bind(owner.org_id).bind(owner.project_id)
                .bind(actor).bind(role).execute(&mut *tx).await?;
        }
        let grant = Grant {
            id: Uuid::new_v4(),
            actor_id: actor,
            ..owner.clone()
        };
        sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Discovery member',$5,now()+interval '1 hour')")
            .bind(grant.id).bind(actor).bind(grant.org_id).bind(grant.project_id)
            .bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        connections.push(grant);
    }
    let viewer = &connections[0];
    let stranger = &connections[1];
    let unreadable = &connections[2];
    let harness = Harness::default();
    let (runtime, server) = harness.serve().await?;
    // SAFETY: database smokes run one at a time; Environment restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({owner.org_id.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    let invoke = |grant: &Grant, operation: &'static str, args: Value| {
        let (state, grant) = (state.clone(), grant.clone());
        async move {
            let guard = agent_access::operation_guard(&state, grant.id).await?;
            perform(&state, guard, &grant, operation, &args).await
        }
    };
    let first = invoke(
        viewer,
        "chief.start",
        json!({"idempotencyKey":"viewer-create","message":"Plan the launch.","codingAgent":"codex"}),
    )
    .await?;
    harness.emit(
        "session-1",
        json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
    );
    let first = invoke(
        viewer,
        "chief.get",
        json!({"invocationId":first["invocationId"]}),
    )
    .await?;
    assert_eq!(first["status"], "completed", "{first}");
    assert_eq!(first["result"]["text"], "Echo: Plan the launch.");
    let invocation: Uuid = first["invocationId"].as_str().unwrap().parse()?;
    let stored: (Uuid, bool) = sqlx::query_as("SELECT c.creator_id,r.private FROM agent_conversations c JOIN resources r ON r.id=c.id WHERE c.id=$1")
        .bind(invocation).fetch_one(&pool).await?;
    assert_eq!(stored, (viewer.actor_id, true));
    // The ask's coding agent is bound to its conversation: a follow-up without one keeps it,
    // an unknown name is refused, and a new ask without one starts clean.
    let coding = || {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT coding_agent FROM agent_conversations WHERE id=$1",
        )
        .bind(invocation)
        .fetch_one(&pool)
    };
    assert_eq!(coding().await?.as_deref(), Some("codex"));
    let continued = invoke(viewer, "chief.start", json!({"idempotencyKey":"viewer-continue","message":"Continue the launch.","continueInvocationId":invocation})).await?;
    assert_eq!(continued["invocationId"], first["invocationId"]);
    assert_eq!(coding().await?.as_deref(), Some("codex"));
    // Cursor is refused for a new ask. A retry of one that was accepted with it returns it.
    let refused = invoke(
        viewer,
        "chief.start",
        json!({"idempotencyKey":"viewer-cursor","message":"Plan the launch.","codingAgent":"cursor"}),
    )
    .await;
    assert!(matches!(refused, Err(AppError::Invalid(_))), "{refused:?}");
    let retried = invoke(
        viewer,
        "chief.start",
        json!({"idempotencyKey":"viewer-create","message":"Plan the launch.","codingAgent":"cursor"}),
    )
    .await?;
    assert_eq!(retried["invocationId"], first["invocationId"]);
    let unknown = invoke(
        viewer,
        "chief.start",
        json!({"idempotencyKey":"viewer-unknown","message":"Plan.","codingAgent":"native"}),
    )
    .await;
    assert!(matches!(unknown, Err(AppError::Invalid(_))), "{unknown:?}");
    harness.emit(
        "session-1",
        json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
    );
    let continued = invoke(viewer, "chief.get", json!({"invocationId":invocation})).await?;
    assert_eq!(continued["status"], "completed", "{continued}");
    assert_eq!(continued["result"]["text"], "Echo: Continue the launch.");
    assert_eq!(harness.created.lock().unwrap().len(), 1);
    assert_eq!(harness.messages.lock().unwrap().len(), 2);
    let sent: Vec<String> = sqlx::query_scalar("SELECT request->>'text' FROM backend_operations WHERE resource_id=$1 AND actor_id=$2 AND action='agent_message' AND state='complete' ORDER BY request->>'text'")
        .bind(invocation).bind(viewer.actor_id).fetch_all(&pool).await?;
    assert_eq!(sent, vec!["Continue the launch.", "Plan the launch."]);

    harness
        .scripted
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let running = invoke(
        viewer,
        "chief.start",
        json!({"idempotencyKey":"viewer-running","message":"Wait for my answer."}),
    )
    .await?;
    assert_eq!(running["status"], "working", "{running}");
    let running_id: Uuid = running["invocationId"].as_str().unwrap().parse()?;
    let new_ask: Option<String> =
        sqlx::query_scalar("SELECT coding_agent FROM agent_conversations WHERE id=$1")
            .bind(running_id)
            .fetch_one(&pool)
            .await?;
    assert_eq!(new_ask, None);
    let delivery = harness.events("session-2")[0]["meta"]["deliveryIds"].clone();
    harness.emit("session-2", json!({"type":"input.requested","meta":{"id":"viewer-question","deliveryIds":delivery},"data":{"requests":[{"requestId":"launch-date","kind":"question","prompt":"When should we launch?","allowFreeform":true,"action":{"kind":"tool-call","toolName":"ask_question","callId":"launch-date","input":{}}}]}}));
    let waiting = invoke(viewer, "chief.get", json!({"invocationId":running_id})).await?;
    assert_eq!(waiting["status"], "input_required", "{waiting}");
    assert_eq!(
        waiting["inputRequests"]["launch-date"]["prompt"],
        "When should we launch?"
    );
    let active = invoke(
        viewer,
        "chief.start",
        json!({"idempotencyKey":"viewer-active","message":"Keep working."}),
    )
    .await?;
    assert_eq!(active["status"], "working", "{active}");
    let snapshot = "SELECT jsonb_build_object('conversations',(SELECT jsonb_agg(to_jsonb(c) ORDER BY c.id) FROM agent_conversations c),'operations',(SELECT jsonb_agg(to_jsonb(o) ORDER BY o.org_id,o.actor_id,o.operation_id) FROM backend_operations o),'inputs',(SELECT jsonb_agg(to_jsonb(i) ORDER BY i.id) FROM intelligence_native_inputs i),'events',(SELECT jsonb_agg(to_jsonb(e) ORDER BY e.conversation_id,e.generation,e.harness_index) FROM conversation_events e),'resources',(SELECT jsonb_agg(to_jsonb(r) ORDER BY r.id) FROM resources r))";

    for (label, grant, operation, args, expected) in [
        (
            "owner read",
            viewer,
            "chief.get",
            json!({"invocationId":invocation}),
            None,
        ),
        (
            "owner completed cancellation noop",
            viewer,
            "chief.cancel",
            json!({"invocationId":invocation}),
            None,
        ),
        (
            "unreadable create",
            unreadable,
            "chief.start",
            json!({"idempotencyKey":"unreadable-create","message":"Plan the launch."}),
            Some("forbidden"),
        ),
        (
            "foreign continuation",
            stranger,
            "chief.start",
            json!({"idempotencyKey":"foreign-continue","message":"Continue the launch.","continueInvocationId":invocation}),
            Some("not_found"),
        ),
        (
            "foreign requests",
            stranger,
            "chief.get",
            json!({"invocationId":running_id}),
            Some("not_found"),
        ),
        (
            "foreign request",
            stranger,
            "chief.get",
            json!({"invocationId":running_id,"requestId":"launch-date"}),
            Some("not_found"),
        ),
        (
            "foreign response",
            stranger,
            "chief.update",
            json!({"invocationId":running_id,"responses":[{"requestId":"launch-date","text":"Friday"}]}),
            Some("not_found"),
        ),
        (
            "foreign cancel",
            stranger,
            "chief.cancel",
            json!({"invocationId":invocation}),
            Some("not_found"),
        ),
    ] {
        let before: Value = sqlx::query_scalar(snapshot).fetch_one(&pool).await?;
        let messages = harness.messages.lock().unwrap().len();
        let result = invoke(grant, operation, args).await;
        match expected {
            None => {
                let result = result?;
                assert_eq!(result["invocationId"], json!(invocation), "{label}");
                assert_eq!(result["status"], "completed", "{label}");
                assert_eq!(
                    result, continued,
                    "{label} changed the completed invocation"
                );
            }
            Some(expected) => {
                assert!(
                    matches!(
                        (&result, expected),
                        (Err(AppError::Forbidden), "forbidden")
                            | (Err(AppError::NotFound), "not_found")
                            | (
                                Err(AppError::Conflict(_) | AppError::ConflictWithRecovery { .. }),
                                "conflict"
                            )
                    ),
                    "{label}: {result:?}"
                );
            }
        }
        let after: Value = sqlx::query_scalar(snapshot).fetch_one(&pool).await?;
        assert_eq!(after, before, "{label} changed stored state");
        assert_eq!(harness.messages.lock().unwrap().len(), messages, "{label}");
    }
    // After the sessions end, the recovery for an answer they never received holds: a new ask
    // with the question and the answer in its body opens a new session.
    harness.end_sessions();
    let created = harness.created.lock().unwrap().len();
    let fresh = invoke(
        viewer,
        "chief.start",
        json!({"idempotencyKey":"viewer-after-ended","message":"When should we launch? Friday."}),
    )
    .await?;
    assert_eq!(
        harness.created.lock().unwrap().len(),
        created + 1,
        "{fresh}"
    );
    server.abort();
    Ok(())
}

/// The words of every start-up ask below.
const STARTUP_ASK: &str = "Say hello and tell me what you can see.";

/// A member whose project's team workspace is starting, and the harness its route reaches
/// once it is up.
struct Startup {
    state: AppState,
    grant: Grant,
    harness: Harness,
    route: String,
    server: tokio::task::JoinHandle<()>,
}

async fn startup(pool: &sqlx::PgPool) -> anyhow::Result<Startup> {
    let state = AppState {
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        pool: pool.clone(),
        config: Arc::new(config()),
    };
    let grant = member(&state).await?;
    let harness = Harness::default();
    let (runtime, server) = harness.serve().await?;
    // SAFETY: database smokes run one at a time; Environment restores these on drop.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({grant.org_id.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase) VALUES($1,$2,'starting')")
        .bind(grant.project_id)
        .bind(grant.org_id)
        .execute(pool)
        .await?;
    Ok(Startup {
        state,
        grant,
        harness,
        route: format!("{runtime}/sandboxes/test/"),
        server,
    })
}

impl Startup {
    async fn cancel(&self, invocation: &Value, key: &str) -> AppResult<Value> {
        let guard = agent_access::operation_guard(&self.state, self.grant.id).await?;
        perform(
            &self.state,
            guard,
            &self.grant,
            "chief.cancel",
            &json!({"invocationId": invocation, "operationId": key}),
        )
        .await
    }

    /// `create discovery?key=<key>` with a short hold, as a bot sends it.
    async fn create(&self, key: &str) -> AppResult<Value> {
        let guard = agent_access::operation_guard(&self.state, self.grant.id).await?;
        call(
            &self.state,
            guard,
            &self.grant,
            "chief.start",
            &json!({"message":STARTUP_ASK,"idempotencyKey":key}),
            Duration::from_millis(1500),
            |_, _| async {},
        )
        .await
    }

    /// `read discovery/<invocationId>` through the live connection.
    async fn read(&self, invocation: &Value) -> AppResult<Value> {
        let guard = agent_access::operation_guard(&self.state, self.grant.id).await?;
        perform(
            &self.state,
            guard,
            &self.grant,
            "chief.get",
            &json!({ "invocationId": invocation }),
        )
        .await
    }

    /// The workspace's first generation comes up with an active route.
    async fn up(&self) -> anyhow::Result<()> {
        sqlx::query("UPDATE team_workspaces SET phase='active',generation=1,start_failure_class=NULL,start_retry_at=NULL WHERE project_id=$1")
            .bind(self.grant.project_id)
            .execute(&self.state.pool)
            .await?;
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'test','test',$3)")
            .bind(Uuid::new_v4()).bind(self.grant.project_id).bind(&self.route)
            .execute(&self.state.pool).await?;
        Ok(())
    }

    /// Messages carrying the ask that reached the agent.
    fn sent(&self) -> Vec<Value> {
        self.harness
            .messages
            .lock()
            .unwrap()
            .iter()
            .filter(|m| m.to_string().contains(STARTUP_ASK))
            .cloned()
            .collect()
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_cancel_withdraw_wins_between_dispatch_pick_and_claim() -> anyhow::Result<()> {
    studio_db::test_util::isolated("cancel_pick_claim", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let setup = startup(&pool).await?;
        let asked = accepted(setup.create("withdraw-race").await);
        let id = asked["invocationId"].as_str().unwrap().parse::<Uuid>()?;

        // Hold the selection lock as dispatch_one does, then let withdrawal commit in
        // the gap before begin_admission claims it. This interleaving is deterministic.
        let mut pick = pool.begin().await?;
        let row = sqlx::query("SELECT operation_id,request FROM backend_operations WHERE resource_id=$1 AND action='agent_message' AND state='pending' AND request->>'browserAdmission'='true' FOR UPDATE")
            .bind(id).fetch_one(&mut *pick).await?;
        let operation: String = row.get("operation_id");
        let mut payload: Value = row.get("request");
        for field in ["queuedAt", "browserAdmission", "eventDeliveryId", "unreceivedAt", "grantId"] {
            payload.as_object_mut().unwrap().remove(field);
        }
        let cancel = setup.cancel(&asked["invocationId"], "stop-race");
        let release = async {
            pick.commit().await?;
            Ok::<_, anyhow::Error>(())
        };
        let (cancelled, released) = tokio::join!(cancel, release);
        released?;
        assert_eq!(cancelled?["status"], "cancelled");
        let claim = crate::integrations::operations::begin_admission(
            &setup.state, setup.grant.org_id, id, setup.grant.actor_id, &operation, &payload,
        ).await;
        assert!(matches!(claim, Err(AppError::Unavailable(_))), "withdrawn ask was reclaimed: {claim:?}");
        setup.up().await?;
        assert!(!crate::integrations::conversations::admission::dispatch_one(&setup.state).await?);
        assert!(setup.sent().is_empty(), "a withdrawn ask reached Chief");
        let state: String = sqlx::query_scalar("SELECT state FROM backend_operations WHERE resource_id=$1 AND operation_id=$2")
            .bind(id).bind(operation).fetch_one(&pool).await?;
        assert_eq!(state, "rejected");
        setup.server.abort();
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_cancel_key_can_be_reused_for_a_follow_up_ask() -> anyhow::Result<()> {
    studio_db::test_util::isolated("cancel_follow_up", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let setup = startup(&pool).await?;
        let first = accepted(setup.create("first-ask").await);
        assert_eq!(setup.cancel(&first["invocationId"], "stop").await?["status"], "cancelled");
        setup.up().await?;
        setup.harness.scripted.store(true, std::sync::atomic::Ordering::SeqCst);
        let guard = agent_access::operation_guard(&setup.state, setup.grant.id).await?;
        let second = call(
            &setup.state, guard, &setup.grant, "chief.start",
            &json!({"message":STARTUP_ASK,"idempotencyKey":"second-ask","continueInvocationId":first["invocationId"]}),
            Duration::from_millis(1500), |_, _| async {},
        ).await?;
        assert_eq!(second["status"], "working", "{second}");
        assert_eq!(second["invocationId"], first["invocationId"]);
        let cancelled = setup.cancel(&second["invocationId"], "stop").await?;
        assert_eq!(cancelled["status"], "cancelled", "same key must cancel the later ask: {cancelled}");
        assert_eq!(setup.cancel(&second["invocationId"], "stop").await?["cancellation"], cancelled["cancellation"]);
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM conversation_ask_cancellations WHERE conversation_id=$1")
            .bind(first["invocationId"].as_str().unwrap().parse::<Uuid>()?).fetch_one(&pool).await?;
        assert_eq!(count, 2, "one cancellation per ask, including a retried cancel");
        setup.server.abort();
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real cancel through HTTP aborts a running fake agent task"]
async fn postgres_cancel_stops_a_running_turn_and_no_steps_follow() -> anyhow::Result<()> {
    studio_db::test_util::isolated("cancel_running_turn", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let setup = startup(&pool).await?;
        setup.up().await?;
        setup
            .harness
            .scripted
            .store(true, std::sync::atomic::Ordering::SeqCst);
        setup
            .harness
            .run_until_cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let asked = accepted(setup.create("running-turn").await);
        let session =
            tokio::time::timeout(Duration::from_secs(5), received(&setup.harness, 1)).await?;
        let steps = |session: &str| {
            setup
                .harness
                .events(session)
                .iter()
                .filter(|e| e["type"] == "step.completed")
                .count()
        };
        assert!(
            steps(&session) > 0,
            "the turn must actually run before cancellation"
        );
        let result = setup.cancel(&asked["invocationId"], "stop-running").await?;
        assert_eq!(result["status"], "cancelled", "{result}");
        assert!(
            setup.harness.running_turns.lock().unwrap().is_empty(),
            "cancel must abort the task, not just change the ask's status"
        );
        assert!(
            setup
                .harness
                .events(&session)
                .iter()
                .any(|e| e["type"] == "turn.cancelled"),
            "the runtime must confirm the stop"
        );
        let stopped_at = steps(&session);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            steps(&session),
            stopped_at,
            "no further steps after cancel returned"
        );
        assert_eq!(
            setup.read(&asked["invocationId"]).await?["cancellation"]["stopped"],
            true
        );
        setup.server.abort();
        Ok(())
    })
    .await
}

/// A turn stopped outside Studio, or ended with nothing said, fails the ask with its reason. A
/// cancel holds the send lock until it is recorded, so the ask never reads failed meanwhile.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real ask and Pg, mocked harness; no model calls"]
async fn postgres_an_ask_whose_turn_ended_without_an_answer_fails() -> anyhow::Result<()> {
    studio_db::test_util::isolated("ask_without_answer", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let setup = startup(&pool).await?;
        setup.up().await?;
        setup
            .harness
            .scripted
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let waiting = json!({"type":"session.waiting","data":{"wait":"next-user-message"}});
        let line = "I found two limits. Let me check the third.";
        for (nth, wrote, end, code) in [
            (1, None, "turn.completed", "model_reply_empty"),
            (2, None, "turn.cancelled", "turn_stopped"),
            (3, Some(line), "turn.cancelled", "turn_stopped"),
        ] {
            let asked = accepted(setup.create(&format!("{end}-{nth}")).await);
            let id = &asked["invocationId"];
            let session =
                tokio::time::timeout(Duration::from_secs(5), received(&setup.harness, nth)).await?;
            let mut cancelling = pool.begin().await?;
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
                .bind(format!("agent-send:{}", id.as_str().unwrap()))
                .execute(&mut *cancelling)
                .await?;
            if let Some(text) = wrote {
                setup.harness.emit(&session, json!({"type":"message.completed","data":{"message":text,"finishReason":"tool-calls"}}));
            }
            setup.harness.emit(&session, json!({"type":end}));
            setup.harness.emit(&session, waiting.clone());
            assert_eq!(setup.read(id).await?["status"], "working");
            cancelling.commit().await?;
            let failed = setup.read(id).await?;
            assert_eq!(failed["status"], "failed", "{failed}");
            assert_eq!(failed["error"]["failure"]["code"], code, "{failed}");
            assert!(failed["error"]["recovery"].is_string(), "{failed}");
            // What it wrote before the stop is shown with the reason.
            assert_eq!(failed["result"]["text"].as_str(), wrote, "{failed}");
        }
        setup.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real Studio Stop route and browser authentication"]
async fn postgres_cancel_studio_stop_hides_another_members_ask() -> anyhow::Result<()> {
    studio_db::test_util::isolated("cancel_studio_permission", |pool| async move {
        use sha2::{Digest, Sha256};
        use tower::ServiceExt;
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let mut setup = startup(&pool).await?;
        Arc::make_mut(&mut setup.state.config).smoke_token = Some("synthetic-isolated-token".into());
        let asked = accepted(setup.create("private-ask").await);
        let teammate = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Teammate')").bind(teammate).execute(&pool).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')")
            .bind(setup.grant.org_id).bind(teammate).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','explicit' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
            .bind(Uuid::new_v4()).bind(setup.grant.org_id).bind(setup.grant.project_id).bind(teammate).execute(&pool).await?;
        let token = "c".repeat(43);
        sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'synthetic-csrf','smoke',now()+interval '1 hour')")
            .bind(Uuid::new_v4()).bind(teammate).bind(hex::encode(Sha256::digest(token.as_bytes()))).execute(&pool).await?;
        let origin_hash = hex::encode(Sha256::digest("http://localhost"));
        let request = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/api/v1/conversations/{}/cancellation", asked["invocationId"].as_str().unwrap()))
            .header("Content-Type", "application/json")
            .header("Origin", "http://localhost")
            .header("X-Studio-CSRF", "synthetic-csrf")
            .header("Cookie", format!("studio-session-{}={token}", &origin_hash[..12]))
            .body(axum::body::Body::from(r#"{"operationId":"stop-foreign"}"#))?;
        let response = crate::router(setup.state.clone()).oneshot(request).await?;
        assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);
        assert_eq!(setup.read(&asked["invocationId"]).await?["status"], "working");
        setup.server.abort();
        Ok(())
    }).await
}

/// The create a bot sends right after the instance is Ready must be accepted, not refused.
fn accepted(asked: AppResult<Value>) -> Value {
    match asked {
        Ok(value) => {
            assert_eq!(value["status"], "working", "{value}");
            value
        }
        Err(error) => panic!("a create while Chief's workspace starts must be accepted: {error}"),
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_an_ask_during_startup_is_sent_once_the_workspace_is_up() -> anyhow::Result<()> {
    studio_db::test_util::isolated("startup_ask_sent", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        let asked = accepted(s.create("startup-sent").await);
        // Read during start-up answers from Studio's records, never a 503.
        let read = s.read(&asked["invocationId"]).await?;
        assert_eq!(read["status"], "working", "{read}");
        assert!(
            read["progress"]["summary"]
                .as_str()
                .is_some_and(|line| line.starts_with("Chief's workspace is starting.")),
            "{read}"
        );
        assert!(s.sent().is_empty(), "nothing reaches a starting workspace");
        s.up().await?;
        assert!(crate::integrations::dispatch_chief_message(&s.state).await?);
        assert_eq!(s.sent().len(), 1, "sent once the route is active");
        assert!(!crate::integrations::dispatch_chief_message(&s.state).await?);
        assert_eq!(s.sent().len(), 1);
        let read = s.read(&asked["invocationId"]).await?;
        assert_ne!(read["status"], "failed", "{read}");
        s.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_the_same_key_during_startup_is_one_ask_sent_once() -> anyhow::Result<()> {
    studio_db::test_util::isolated("startup_ask_once", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        let first = accepted(s.create("startup-once").await);
        let again = accepted(s.create("startup-once").await);
        assert_eq!(again["invocationId"], first["invocationId"]);
        s.up().await?;
        // A repeat create races the dispatcher's send.
        let (repeat, dispatched) = tokio::join!(
            s.create("startup-once"),
            crate::integrations::dispatch_chief_message(&s.state)
        );
        dispatched?;
        assert_eq!(repeat?["invocationId"], first["invocationId"]);
        crate::integrations::dispatch_chief_message(&s.state).await?;
        let after = s.create("startup-once").await?;
        assert_eq!(after["invocationId"], first["invocationId"]);
        assert_eq!(s.sent().len(), 1, "one key is delivered at most once");
        s.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_an_ask_whose_workspace_never_starts_fails_and_is_never_sent() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("startup_ask_never_up", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        let asked = accepted(s.create("startup-never").await);
        sqlx::query("UPDATE team_workspaces SET phase='requested',start_failure_class='capacity',start_retry_at=NULL WHERE project_id=$1")
            .bind(s.grant.project_id)
            .execute(&pool)
            .await?;
        assert!(!crate::integrations::dispatch_chief_message(&s.state).await?);
        let read = s.read(&asked["invocationId"]).await?;
        assert_eq!(read["status"], "failed", "{read}");
        assert_eq!(read["error"]["reason"], "workspace_start_failed", "{read}");
        assert!(
            read["error"]["message"]
                .as_str()
                .is_some_and(|m| m.starts_with("Chief's workspace could not start.")),
            "{read}"
        );
        // A failed ask stays failed: not sent when the workspace recovers, not queued again.
        s.up().await?;
        assert!(!crate::integrations::dispatch_chief_message(&s.state).await?);
        let repeat = s.create("startup-never").await?;
        assert_eq!(repeat["invocationId"], asked["invocationId"]);
        assert_eq!(repeat["status"], "failed", "{repeat}");
        assert!(!crate::integrations::dispatch_chief_message(&s.state).await?);
        assert!(s.sent().is_empty());
        s.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_a_revoked_connection_ask_during_startup_is_not_sent() -> anyhow::Result<()> {
    studio_db::test_util::isolated("startup_ask_revoked", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        let asked = accepted(s.create("startup-revoked").await);
        sqlx::query("UPDATE agent_connections SET revoked_at=now() WHERE id=$1")
            .bind(s.grant.id)
            .execute(&pool)
            .await?;
        s.up().await?;
        assert!(!crate::integrations::dispatch_chief_message(&s.state).await?);
        assert!(s.sent().is_empty(), "a revoked connection's ask is not sent");
        // What the ask records, as the member's own read in Studio would show it.
        let read = execute(
            &s.state,
            &s.grant,
            "chief.get",
            &json!({ "invocationId": asked["invocationId"] }),
        )
        .await?;
        assert_eq!(read["status"], "failed", "{read}");
        assert_eq!(read["error"]["reason"], "not_delivered", "{read}");
        assert_eq!(
            read["error"]["message"],
            "Studio could not deliver this ask to Chief."
        );
        assert_eq!(
            read["error"]["recovery"],
            "This connector's sign-in does not allow this in its project. If your access just changed, reconnect the System connector; otherwise ask a project administrator."
        );
        s.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_an_ask_queued_for_an_hour_fails_and_is_never_sent() -> anyhow::Result<()> {
    studio_db::test_util::isolated("startup_ask_hour", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        let asked = accepted(s.create("startup-hour").await);
        sqlx::query("UPDATE backend_operations SET request=jsonb_set(request,'{queuedAt}',to_jsonb(now()-interval '61 minutes')) WHERE actor_id=$1 AND action='agent_message'")
            .bind(s.grant.actor_id)
            .execute(&pool)
            .await?;
        s.up().await?;
        assert!(!crate::integrations::dispatch_chief_message(&s.state).await?);
        assert!(s.sent().is_empty(), "an ask past its hour is not sent");
        let read = s.read(&asked["invocationId"]).await?;
        assert_eq!(read["status"], "failed", "{read}");
        assert_eq!(
            read["error"]["message"],
            "Chief's workspace did not start within an hour, so this ask was not sent."
        );
        s.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_a_queued_ask_reaches_chief_as_the_bots_words() -> anyhow::Result<()> {
    studio_db::test_util::isolated("startup_ask_source", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        accepted(s.create("startup-source").await);
        s.up().await?;
        assert!(crate::integrations::dispatch_chief_message(&s.state).await?);
        let sent = s.sent();
        assert_eq!(sent.len(), 1);
        assert!(
            sent[0]["context"]
                .to_string()
                .contains("an external agent acting for the member"),
            "{}",
            sent[0]
        );
        let captured: i64 =
            sqlx::query_scalar("SELECT count(*) FROM memory_dream_owners WHERE owner_id=$1")
                .bind(s.grant.actor_id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(captured, 0, "a bot's ask is not the member's own words");
        s.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_an_ask_whose_delivery_is_uncertain_is_not_queued_as_unsent() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("startup_ask_uncertain", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        accepted(s.create("startup-uncertain").await);
        // Another attempt with the same key sent it and never learned whether it arrived.
        sqlx::query("UPDATE backend_operations SET state='unknown',request=request-'browserAdmission'-'queuedAt'-'grantId' WHERE actor_id=$1 AND action='agent_message'")
            .bind(s.grant.actor_id)
            .execute(&pool)
            .await?;
        let args = json!({"message":STARTUP_ASK,"idempotencyKey":"startup-uncertain"});
        let refused = AppError::Unavailable(crate::team_work::workspace::STARTING.into());
        let scoped = super::scoped_state(&s.state, &s.grant);
        let queued = super::chief::queue(&scoped, &s.grant, &args, &refused).await?;
        assert!(queued.is_none(), "nothing was queued, so the ask does not read working: {queued:?}");
        let row: (String, bool) = sqlx::query_as("SELECT state,request ? 'browserAdmission' FROM backend_operations WHERE actor_id=$1 AND action='agent_message'")
            .bind(s.grant.actor_id)
            .fetch_one(&pool)
            .await?;
        assert_eq!(row, ("unknown".to_owned(), false), "an uncertain delivery stays uncertain");
        s.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_a_queued_ask_says_why_the_workspace_waits_and_is_sent_once_it_starts()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("startup_ask_waits", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        sqlx::query("UPDATE team_workspaces SET phase='lost',start_failure_class='capacity',start_retry_at=now()+interval '1 minute' WHERE project_id=$1")
            .bind(s.grant.project_id)
            .execute(&pool)
            .await?;
        let why = "Chief's workspace is waiting for space to start. It starts by itself when space is free. This can take some minutes. Hamster sends the ask when it is up.";
        let asked = accepted(s.create("startup-waits").await);
        assert_eq!(asked["progress"]["summary"], why, "the first answer: {asked}");
        // A send that finds it still waiting keeps the reason.
        assert!(!crate::integrations::dispatch_chief_message(&s.state).await?);
        let read = s.read(&asked["invocationId"]).await?;
        assert_eq!(read["status"], "working", "{read}");
        assert_eq!(read["progress"]["summary"], why, "{read}");
        assert_eq!(read["progress"]["stalled"]["reason"], why, "{read}");
        assert!(s.sent().is_empty());
        s.up().await?;
        assert!(crate::integrations::dispatch_chief_message(&s.state).await?);
        assert_eq!(s.sent().len(), 1, "sent once the workspace serves");
        s.server.abort();
        Ok(())
    })
    .await
}

/// What a bot reads while Studio still owns its queued ask: the start-up answer, never an
/// offer to deliver it now.
fn reads_as_starting(read: &Value) {
    assert_eq!(read["status"], "working", "{read}");
    assert_eq!(
        read["progress"]["summary"],
        "Chief's workspace is starting. This takes about 10 seconds, or a few minutes if it was stopped. Hamster sends the ask when it is up.",
        "{read}"
    );
    assert_eq!(
        read["progress"]["stalled"],
        json!({
            "reason": "Chief's workspace is starting. This takes about 10 seconds, or a few minutes if it was stopped. Hamster sends the ask when it is up.",
            "recovery": "Keep reading discovery/<invocationId>; do not ask again.",
        }),
        "{read}"
    );
    assert!(!read.to_string().contains("deliver it now"), "{read}");
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_a_queued_ask_reads_as_starting_while_studio_sends_it() -> anyhow::Result<()> {
    studio_db::test_util::isolated("startup_ask_sending", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        let asked = accepted(s.create("startup-sending").await);
        // The dispatcher's attempt holds the row while the workspace still refuses it.
        sqlx::query("UPDATE backend_operations SET state='dispatching',lease_until=now()+interval '80 seconds' WHERE actor_id=$1 AND action='agent_message'")
            .bind(s.grant.actor_id)
            .execute(&pool)
            .await?;
        reads_as_starting(&s.read(&asked["invocationId"]).await?);
        // An attempt that never learned whether the ask arrived; the dispatcher sends it again.
        sqlx::query("UPDATE backend_operations SET state='unknown',lease_until=NULL WHERE actor_id=$1 AND action='agent_message'")
            .bind(s.grant.actor_id)
            .execute(&pool)
            .await?;
        reads_as_starting(&s.read(&asked["invocationId"]).await?);
        assert!(s.sent().is_empty());
        s.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_an_unconfirmed_ask_studio_never_queued_is_redelivered_by_the_same_key()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("startup_ask_redeliver", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        let asked = accepted(s.create("startup-redeliver").await);
        // A direct attempt with this key sent it and never learned whether it arrived.
        sqlx::query("UPDATE backend_operations SET state='unknown',lease_until=NULL,request=request-'browserAdmission'-'queuedAt'-'grantId' WHERE actor_id=$1 AND action='agent_message'")
            .bind(s.grant.actor_id)
            .execute(&pool)
            .await?;
        let read = s.read(&asked["invocationId"]).await?;
        assert_eq!(read["status"], "working", "{read}");
        assert_eq!(
            read["progress"]["stalled"]["reason"],
            "Delivery to Chief is not confirmed yet, for example after a restart.",
            "{read}"
        );
        assert!(
            read["progress"]["stalled"]["recovery"]
                .as_str()
                .is_some_and(|r| r.contains("same path, key and body to deliver it now")),
            "{read}"
        );
        // What that recovery promises: the same key delivers it, once.
        s.up().await?;
        let again = s.create("startup-redeliver").await?;
        assert_eq!(again["invocationId"], asked["invocationId"]);
        assert_eq!(s.sent().len(), 1, "{again}");
        assert!(!crate::integrations::dispatch_chief_message(&s.state).await?);
        assert_eq!(s.sent().len(), 1);
        s.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_a_stranded_ask_is_queued_by_the_same_key() -> anyhow::Result<()> {
    studio_db::test_util::isolated("startup_ask_stranded", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        let asked = accepted(s.create("startup-stranded").await);
        // An earlier create's row stayed `pending` and was never queued.
        sqlx::query("UPDATE backend_operations SET request=request-'browserAdmission'-'queuedAt'-'grantId' WHERE actor_id=$1 AND action='agent_message'")
            .bind(s.grant.actor_id)
            .execute(&pool)
            .await?;
        let again = accepted(s.create("startup-stranded").await);
        assert_eq!(again["invocationId"], asked["invocationId"]);
        s.up().await?;
        assert!(crate::integrations::dispatch_chief_message(&s.state).await?);
        assert_eq!(s.sent().len(), 1, "sent once the route is active");
        s.server.abort();
        Ok(())
    })
    .await
}

/// A direct send that Chief's starting workspace refused stays `pending` for another
/// attempt with its key, and nothing retries it: the conversation is idle, so it still
/// moves to the organization's current owner.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_a_refused_direct_send_leaves_the_conversation_free_to_move() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("startup_direct_refused", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        accepted(s.create("startup-direct").await);
        s.up().await?;
        assert!(crate::integrations::dispatch_chief_message(&s.state).await?);
        let conversation: Uuid = sqlx::query_scalar("SELECT resource_id FROM backend_operations WHERE actor_id=$1 AND action='agent_message'")
            .bind(s.grant.actor_id)
            .fetch_one(&pool)
            .await?;
        // The workspace starts again, and a direct send reaches it meanwhile.
        sqlx::query("UPDATE team_workspaces SET phase='starting' WHERE project_id=$1")
            .bind(s.grant.project_id)
            .execute(&pool)
            .await?;
        let scoped = super::scoped_state(&s.state, &s.grant);
        let refused = crate::integrations::conversations::send_system(
            &scoped,
            s.grant.actor_id,
            conversation,
            "direct-while-starting",
            "Check the build.",
        )
        .await;
        assert!(
            refused
                .as_ref()
                .is_err_and(crate::team_work::workspace::is_starting),
            "{refused:?}"
        );
        let left: String = sqlx::query_scalar("SELECT state FROM backend_operations WHERE operation_id='direct-while-starting'")
            .fetch_one(&pool)
            .await?;
        assert_eq!(left, "pending");
        // Idle, on an owner the organization no longer runs.
        sqlx::query("UPDATE agent_conversations SET runtime_url='http://127.0.0.1:17316/',application_revision='source:retained' WHERE id=$1")
            .bind(conversation)
            .execute(&pool)
            .await?;
        sqlx::query("UPDATE conversation_sessions SET last_activity_at=now()-interval '1 hour' WHERE conversation_id=$1")
            .bind(conversation)
            .execute(&pool)
            .await?;
        assert_eq!(
            crate::integrations::current_owner::move_idle(&s.state).await?,
            1
        );
        s.server.abort();
        Ok(())
    })
    .await
}

/// Foundry, 2 December 2026: an ask ran 42 steps and answered, but its turn's events passed
/// the 2 MiB of one history page with the answer itself. The page then began after the turn's
/// start, so every read reported "starting, 0 steps" until the ask was called lost an hour
/// later. A read must reach back to the ask's own turn, however long it is.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_an_answer_past_one_history_page_still_reads_as_completed() -> anyhow::Result<()> {
    studio_db::test_util::isolated("long_turn_answer", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        s.harness
            .scripted
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let asked = accepted(s.create("long-turn").await);
        s.up().await?;
        assert!(crate::integrations::dispatch_chief_message(&s.state).await?);
        let session = received(&s.harness, 1).await;
        // About 2.4 MiB of reasoning over 40 steps: more than one history page.
        let thought = "x".repeat(1024);
        for _ in 0..40 {
            s.harness.emit(&session, json!({"type":"step.started"}));
            s.harness.emit(
                &session,
                json!({"type":"action.input.appended","data":{"toolName":"orient"}}),
            );
            for _ in 0..60 {
                s.harness.emit(
                    &session,
                    json!({"type":"reasoning.appended","data":{"text":thought}}),
                );
            }
            s.harness.emit(&session, json!({"type":"step.completed"}));
        }
        let working = s.read(&asked["invocationId"]).await?;
        assert_eq!(working["status"], "working", "{working}");
        assert_eq!(working["progress"]["stepsCompleted"], 40, "{working}");
        s.harness.emit(
            &session,
            json!({"type":"message.completed","data":{"message":"Ship on Friday."}}),
        );
        s.harness.emit(
            &session,
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        );
        let read = s.read(&asked["invocationId"]).await?;
        assert_eq!(read["status"], "completed", "{read}");
        assert_eq!(read["result"], json!({"text":"Ship on Friday."}));
        s.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_chief_start_confirms_delivery_past_short_settle_wait() -> anyhow::Result<()> {
    studio_db::test_util::isolated("chief_start_confirm_min", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        s.up().await?;
        s.harness
            .scripted
            .store(true, std::sync::atomic::Ordering::SeqCst);

        // Initial ask: delivery takes ~250ms while settle hold `wait` is only 50ms.
        // Confirmation must use `CHIEF_START_CONFIRM_MIN` (>=30s) rather than failing at 50ms.
        s.harness
            .hold_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let held = s.harness.held.clone();
        let release = s.harness.release.clone();
        let releaser = tokio::spawn(async move {
            held.notified().await;
            tokio::time::sleep(Duration::from_millis(250)).await;
            release.notify_one();
        });
        let guard = agent_access::operation_guard(&s.state, s.grant.id).await?;
        let initial = call(
            &s.state,
            guard,
            &s.grant,
            "chief.start",
            &json!({"message": STARTUP_ASK, "idempotencyKey": "slow-confirm-initial"}),
            Duration::from_millis(50),
            |_, _| async {},
        )
        .await?;
        releaser.await?;
        assert_eq!(initial["status"], "working", "{initial}");
        let invocation_id = initial["invocationId"].clone();
        assert!(invocation_id.is_string(), "{initial}");

        // Finish the initial turn so a follow-up can be sent cleanly.
        let session = received(&s.harness, 1).await;
        s.harness.emit(
            &session,
            json!({"type":"message.completed","data":{"message":"Initial answer."}}),
        );
        s.harness.emit(
            &session,
            json!({"type":"session.waiting","data":{"wait":"next-user-message"}}),
        );

        // Follow-up ask (`continueInvocationId`) with `Duration::ZERO` settle wait and a ~250ms
        // delivery delay: must still confirm delivery and return `Ok(...)`.
        s.harness
            .hold_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let held = s.harness.held.clone();
        let release = s.harness.release.clone();
        let releaser = tokio::spawn(async move {
            held.notified().await;
            tokio::time::sleep(Duration::from_millis(250)).await;
            release.notify_one();
        });
        let guard = agent_access::operation_guard(&s.state, s.grant.id).await?;
        let followup = call(
            &s.state,
            guard,
            &s.grant,
            "chief.start",
            &json!({
                "message": "Follow-up question",
                "idempotencyKey": "slow-confirm-followup",
                "continueInvocationId": invocation_id,
            }),
            Duration::ZERO,
            |_, _| async {},
        )
        .await?;
        releaser.await?;
        assert_eq!(followup["status"], "working", "{followup}");
        assert_eq!(followup["invocationId"], invocation_id);

        s.server.abort();
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real grant and Pg, mocked workspace route; no model calls"]
async fn postgres_starting_workspace_with_short_wait_queues_at_settle_deadline()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("starting_short_settle_wait", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let _environment = Environment::capture();
        let s = startup(&pool).await?;
        // Workspace is still starting; with a short settle wait (300ms), `call` must stop
        // retrying at `settle_deadline` and queue promptly instead of blocking for 30s.
        let started = Instant::now();
        let guard = agent_access::operation_guard(&s.state, s.grant.id).await?;
        let result = call(
            &s.state,
            guard,
            &s.grant,
            "chief.start",
            &json!({"message": STARTUP_ASK, "idempotencyKey": "starting-short-wait"}),
            Duration::from_millis(300),
            |_, _| async {},
        )
        .await?;
        let elapsed = started.elapsed();
        assert_eq!(result["status"], "working", "{result}");
        assert!(
            elapsed < Duration::from_secs(5),
            "starting workspace with 300ms wait must queue promptly at settle_deadline, took {elapsed:?}"
        );
        s.server.abort();
        Ok(())
    })
    .await
}
