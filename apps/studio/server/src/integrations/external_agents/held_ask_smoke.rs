//! A held `create discovery` ask against a mock Adam over real PostgreSQL: the call reads the session
//! as it runs and answers when the turn settles, not on a poll; the deadline bounds a turn that
//! never settles; a session lost mid-ask fails the ask at once.
use super::*;
use crate::integrations::conversations::fake_harness::{Environment, Harness, LEASE};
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
        design_index_organizations: vec![],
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
    let reports = Arc::new(Mutex::new(Vec::new()));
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

    // The agent runs a tool, then answers after the first live read's lease has ended.
    let agent = harness.clone();
    let turn = tokio::spawn(async move {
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
    let (result, elapsed, reports) =
        ask(&state, &grant, "held-answer", Duration::from_secs(10)).await?;
    turn.await?;
    assert_eq!(result["status"], "completed", "{result}");
    assert_eq!(result["result"], json!({"text":"Ship on Friday."}));
    assert!(
        elapsed < Duration::from_secs(3),
        "answered as the turn settled: {elapsed:?}"
    );
    assert!(
        reports.contains(&Some("The Discovery agent is running orient.".into())),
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
    // The send's status read catches up twice (transcript, then native input requests); a
    // quiet turn adds nothing to that, where one re-read per second would have added more.
    assert_eq!(
        harness
            .bounded_reads
            .load(std::sync::atomic::Ordering::SeqCst)
            - bounded_before,
        2,
        "a quiet turn is not polled"
    );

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
