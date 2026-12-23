//! Real PostgreSQL admission, authorization and retry receipts, with a replay-safe harness.
use super::fake_harness::{Environment, Harness};
use super::*;
use crate::config::Config;
use std::sync::{Arc, atomic::Ordering};

async fn body(response: Response) -> Value {
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap(),
    )
    .unwrap()
}

async fn enqueue(
    state: &AppState,
    user: CurrentUser,
    id: Uuid,
    operation: &str,
    text: &str,
) -> AppResult<Response> {
    message(
        State(state.clone()),
        user,
        Path(id),
        HeaderMap::from_iter([(
            header::HeaderName::from_static("prefer"),
            header::HeaderValue::from_static("respond-async"),
        )]),
        Json(Message {
            operation_id: operation.into(),
            text: text.into(),
        }),
    )
    .await
}

// Pause after selection but before lease acquisition, allowing another worker's
// uncertain outcome to replace the selected pending state.
async fn admission_lease_preserves_concurrent_uncertainty(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
) -> anyhow::Result<()> {
    let pool = &state.pool;
    sqlx::query("CREATE FUNCTION pause_first_admission() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.operation_id='first' THEN PERFORM pg_advisory_xact_lock(71402913); END IF; RETURN NEW; END $$")
        .execute(pool).await?;
    sqlx::query("CREATE TRIGGER pause_first_admission BEFORE INSERT ON backend_operations FOR EACH ROW EXECUTE FUNCTION pause_first_admission()")
        .execute(pool).await?;
    let mut barrier = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(71402913)")
        .execute(&mut *barrier)
        .await?;
    let worker = state.clone();
    let dispatch = tokio::spawn(async move { admission::dispatch_one(&worker).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_locks WHERE locktype='advisory' AND classid=0 AND objid=71402913 AND NOT granted)")
                .fetch_one(pool).await?;
            if waiting {
                return Ok::<_, sqlx::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await??;
    sqlx::query("UPDATE backend_operations SET state='unknown',lease_until=NULL WHERE org_id=$1 AND actor_id=$2 AND operation_id='first'")
        .bind(org).bind(actor).execute(pool).await?;
    barrier.commit().await?;
    assert!(!dispatch.await??);
    sqlx::query("DROP TRIGGER pause_first_admission ON backend_operations")
        .execute(pool)
        .await?;
    sqlx::query("DROP FUNCTION pause_first_admission()")
        .execute(pool)
        .await?;
    let row = sqlx::query("SELECT state,result FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id='first'")
        .bind(org).bind(actor).fetch_one(pool).await?;
    assert_eq!(row.get::<String, _>("state"), "unknown");
    assert_eq!(
        row.get::<Value, _>("result")["code"],
        "workspace_start_failed"
    );
    // Restore the never-sent fixture for the remaining readiness assertions.
    sqlx::query("UPDATE backend_operations SET state='pending',result=NULL WHERE org_id=$1 AND actor_id=$2 AND operation_id='first'")
        .bind(org).bind(actor).execute(pool).await?;
    Ok(())
}

async fn operation_state(
    pool: &sqlx::PgPool,
    actor: Uuid,
    operation: &str,
) -> sqlx::Result<String> {
    sqlx::query_scalar("SELECT state FROM backend_operations WHERE actor_id=$1 AND operation_id=$2")
        .bind(actor)
        .bind(operation)
        .fetch_one(pool)
        .await
}

/// Makes a delivery old enough that its session has had time to receive it.
async fn age(pool: &sqlx::PgPool, actor: Uuid, operation: &str) -> sqlx::Result<()> {
    sqlx::query("UPDATE backend_operations SET updated_at=now()-interval '5 minutes' WHERE actor_id=$1 AND operation_id=$2")
        .bind(actor).bind(operation).execute(pool).await?;
    Ok(())
}

/// What an opened conversation shows for one of the person's undelivered messages.
async fn shown(state: &AppState, actor: Uuid, chief: Uuid, operation: &str) -> AppResult<Value> {
    let snapshot = history_with(state, actor, chief, Freshness::Required, None).await?;
    Ok(snapshot["pendingMessages"]
        .as_array()
        .and_then(|pending| pending.iter().find(|item| item["operationId"] == operation))
        .cloned()
        .unwrap_or(Value::Null))
}

// A session can accept a message and never run it (its run belongs to a build no worker
// claims, or its sandbox went away). Opening the conversation sends that message again,
// once, unless a later message of the person has arrived since.
async fn unreceived_messages_recover(
    state: &AppState,
    harness: &Harness,
    user: CurrentUser,
    chief: Uuid,
) -> anyhow::Result<()> {
    let (pool, actor) = (&state.pool, user.user_id);
    harness.swallow_next.store(true, Ordering::SeqCst);
    enqueue(state, user, chief, "lost", "Where is my answer?").await?;
    assert!(admission::dispatch_one(state).await?);
    let delivered = harness.messages.lock().unwrap().len();
    // A fresh delivery can still be on its way to the session.
    assert_eq!(
        shown(state, actor, chief, "lost").await?["state"],
        "complete"
    );
    age(pool, actor, "lost").await?;
    harness.end_sessions();
    assert_eq!(
        shown(state, actor, chief, "lost").await?["state"],
        "pending"
    );
    assert!(admission::dispatch_one(state).await?);
    let sent = harness.messages.lock().unwrap().clone();
    assert_eq!(
        sent.len(),
        delivered + 1,
        "the lost message reaches a new session"
    );
    assert_eq!(sent[delivered]["deliveryId"], format!("{actor}:lost"));
    assert_eq!(shown(state, actor, chief, "lost").await?, Value::Null);

    // Studio sends an unreceived message again once, not every time the conversation opens.
    harness.swallow_next.store(true, Ordering::SeqCst);
    enqueue(state, user, chief, "twice", "Lost two times").await?;
    assert!(admission::dispatch_one(state).await?);
    age(pool, actor, "twice").await?;
    assert_eq!(
        shown(state, actor, chief, "twice").await?["state"],
        "pending"
    );
    harness.swallow_next.store(true, Ordering::SeqCst);
    assert!(admission::dispatch_one(state).await?);
    age(pool, actor, "twice").await?;
    assert_eq!(
        shown(state, actor, chief, "twice").await?["state"],
        "complete"
    );
    assert!(!admission::dispatch_one(state).await?);

    // The person sent a later message that arrived: the lost one is not answered out of order.
    harness.swallow_next.store(true, Ordering::SeqCst);
    enqueue(state, user, chief, "gone", "Asked before").await?;
    assert!(admission::dispatch_one(state).await?);
    enqueue(state, user, chief, "after", "Asked again").await?;
    assert!(admission::dispatch_one(state).await?);
    age(pool, actor, "gone").await?;
    let gone = shown(state, actor, chief, "gone").await?;
    assert_eq!(gone["state"], "rejected");
    assert_eq!(
        gone["result"]["error"],
        "Chief did not receive this message. Send it again."
    );
    assert_eq!(operation_state(pool, actor, "after").await?, "complete");
    assert!(!admission::dispatch_one(state).await?);
    assert_eq!(harness.messages.lock().unwrap().len(), delivered + 2);
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL and local harness, no model calls"]
async fn postgres_browser_chief_admission_survives_readiness_restart_and_retries()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("chief_admission", exercise).await
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let _environment = Environment::capture();
    let state = AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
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
            installation: "chief-admission".into(),
            smoke_token: Some("synthetic-test".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };
    let actor = Uuid::new_v4();
    let project = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Chief member')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Team','team')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase) VALUES($1,$2,'starting')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,'admission-session','test','smoke',now()+interval '1 hour')").bind(user.session_id).bind(actor).execute(&pool).await?;
    let harness = Harness::default();
    let (runtime, server) = harness.serve().await?;
    // SAFETY: isolated database smokes run serially and Environment restores these.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    let chief = create_chief(
        &state,
        actor,
        &Create {
            org_id: org,
            thread_id: None,
            project_id: Some(project),
            operation_id: Uuid::new_v4().to_string(),
            scope: Some(ChiefScope::Personal),
        },
        ChiefScope::Personal,
    )
    .await?;
    // Retrying conversation creation must reach admission while its workspace starts.
    let creation_operation: String =
        sqlx::query_scalar("SELECT creation_operation FROM agent_conversations WHERE id=$1")
            .bind(chief)
            .fetch_one(&pool)
            .await?;
    assert_eq!(
        create_chief(
            &state,
            actor,
            &Create {
                org_id: org,
                thread_id: None,
                project_id: Some(project),
                operation_id: creation_operation,
                scope: Some(ChiefScope::Personal),
            },
            ChiefScope::Personal,
        )
        .await?,
        chief
    );
    // A runtime send holds the same shared organization guard during I/O.
    // It must not block independent browser admission.
    let mut in_flight = pool.begin().await?;
    sqlx::query("SELECT id FROM organizations WHERE id=$1 FOR SHARE")
        .bind(org)
        .fetch_one(&mut *in_flight)
        .await?;
    let started = std::time::Instant::now();
    let first = enqueue(&state, user, chief, "first", "Repeated text").await?;
    let admission_ms = started.elapsed().as_secs_f64() * 1000.0;
    in_flight.commit().await?;
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    assert_eq!(body(first).await["state"], "pending");
    println!("Chief starting-workspace admission {admission_ms:.2} ms");
    assert!(
        admission_ms < 100.0,
        "starting-workspace admission took {admission_ms:.2} ms"
    );
    let waiting_stream = stream(
        State(state.clone()),
        user,
        Path(chief),
        Query(StreamQuery::default()),
    )
    .await?;
    assert_eq!(waiting_stream.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body(waiting_stream).await["code"], "workspace_starting");
    enqueue(&state, user, chief, "second", "Repeated text").await?;
    // A retry of the first message must not put it behind the second.
    enqueue(&state, user, chief, "first", "Repeated text").await?;
    assert!(matches!(
        enqueue(&state, user, chief, "first", "Changed text").await,
        Err(AppError::Conflict(_))
    ));
    let snapshot = history_with(&state, actor, chief, Freshness::BestEffort, None).await?;
    assert_eq!(snapshot["pendingMessages"].as_array().unwrap().len(), 2);
    assert_eq!(snapshot["pendingMessages"][0]["operationId"], "first");
    assert_eq!(snapshot["pendingMessages"][1]["operationId"], "second");
    assert!(harness.created.lock().unwrap().is_empty());
    assert!(!admission::dispatch_one(&state).await?);
    let starting_state: String = sqlx::query_scalar("SELECT state FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id='first'")
        .bind(org).bind(actor).fetch_one(&pool).await?;
    assert_eq!(
        starting_state, "pending",
        "a route refusal did not send input"
    );
    assert!(
        harness.created.lock().unwrap().is_empty(),
        "starting workspace received no runtime I/O"
    );
    // A failed workspace start does not reject input Studio has already saved.
    sqlx::query("UPDATE team_workspaces SET phase='requested',start_failure_class='capacity',start_retry_at=NULL WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    admission_lease_preserves_concurrent_uncertainty(&state, org, actor).await?;
    assert!(!admission::dispatch_one(&state).await?);
    let failed = tokio::time::timeout(
        Duration::from_secs(2),
        admission::observe(
            State(state.clone()),
            user,
            Path((chief, "first".into())),
            Query(serde_json::from_value(json!({"wait":true}))?),
        ),
    )
    .await??
    .0;
    assert_eq!(failed["state"], "pending");
    assert_eq!(failed["result"]["code"], "workspace_start_failed");
    assert!(
        failed["result"]["error"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    );
    let snapshot = history_with(&state, actor, chief, Freshness::BestEffort, None).await?;
    assert_eq!(snapshot["pendingMessages"][0]["text"], "Repeated text");
    let second_failure = admission::observe(
        State(state.clone()),
        user,
        Path((chief, "second".into())),
        Query(admission::ObserveQuery::default()),
    )
    .await?
    .0;
    assert_eq!(second_failure["state"], "pending");
    assert_eq!(second_failure["result"], failed["result"]);
    // An earlier uncertain send must not become a claim that nothing was delivered.
    sqlx::query("UPDATE backend_operations SET state='unknown' WHERE org_id=$1 AND actor_id=$2 AND operation_id='first'")
        .bind(org).bind(actor).execute(&pool).await?;
    assert!(!admission::dispatch_one(&state).await?);
    let uncertain = admission::observe(
        State(state.clone()),
        user,
        Path((chief, "first".into())),
        Query(admission::ObserveQuery::default()),
    )
    .await?
    .0;
    assert_eq!(uncertain["state"], "unknown");
    assert_eq!(uncertain["result"]["code"], "workspace_start_failed");
    sqlx::query("UPDATE backend_operations SET state='pending' WHERE org_id=$1 AND actor_id=$2 AND operation_id='first'")
        .bind(org).bind(actor).execute(&pool).await?;
    assert_eq!(snapshot["pendingMessages"][0]["result"], failed["result"]);
    let replay = body(enqueue(&state, user, chief, "first", "Repeated text").await?).await;
    assert_eq!(replay["state"], "pending");
    assert_eq!(replay["result"], failed["result"]);
    assert!(harness.created.lock().unwrap().is_empty());
    assert!(harness.messages.lock().unwrap().is_empty());
    sqlx::query("UPDATE team_workspaces SET start_failure_class=NULL,start_retry_at=NULL WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    // A fresh AppState can resume the durable rows after the web request is gone.
    let restarted = AppState {
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        ..state.clone()
    };
    // The conversation predates the execution grant used by its replacement workspace.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"next-revision"}}).to_string());
    }
    *harness.required_revision.lock().unwrap() = Some("next-revision".into());
    let binding = Uuid::new_v4();
    sqlx::query("UPDATE team_workspaces SET phase='active',generation=1 WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'test','test',$3)").bind(binding).bind(project).bind(format!("{runtime}/sandboxes/test/")).execute(&pool).await?;
    // A direct sender can have read no prior reservation before async admission
    // commits. Its later atomic claim must still leave the queued row untouched.
    let stale_claim = operations::begin(
        &restarted,
        org,
        chief,
        actor,
        "second",
        "agent_message",
        &json!({"text":"Repeated text","sourceKind":"human"}),
    )
    .await;
    assert!(matches!(stale_claim, Err(AppError::Unavailable(_))));
    let queued_retry = message(
        State(restarted.clone()),
        user,
        Path(chief),
        HeaderMap::new(),
        Json(Message {
            operation_id: "second".into(),
            text: "Repeated text".into(),
        }),
    )
    .await;
    assert!(matches!(queued_retry, Err(AppError::Unavailable(_))));
    let second_state: String = sqlx::query_scalar("SELECT state FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id='second'")
        .bind(org).bind(actor).fetch_one(&pool).await?;
    assert_eq!(second_state, "pending");
    assert!(harness.messages.lock().unwrap().is_empty());
    let overtaking = message(
        State(restarted.clone()),
        user,
        Path(chief),
        HeaderMap::new(),
        Json(Message {
            operation_id: "later-sync".into(),
            text: "Must wait for accepted input".into(),
        }),
    )
    .await;
    assert!(matches!(overtaking, Err(AppError::Conflict(_))));
    assert!(harness.messages.lock().unwrap().is_empty());
    harness.lose_next_response.store(true, Ordering::SeqCst);
    assert!(
        !admission::dispatch_one(&restarted).await?,
        "response was lost after acceptance"
    );
    assert_eq!(harness.messages.lock().unwrap().len(), 1);
    // Recover the state left by a process that died before publishing its receipt.
    sqlx::query("UPDATE backend_operations SET state='dispatching',lease_until=now()-interval '1 second' WHERE org_id=$1 AND actor_id=$2 AND operation_id='first'")
            .bind(org).bind(actor).execute(&pool).await?;
    assert!(admission::dispatch_one(&restarted).await?);
    assert_eq!(
        harness.messages.lock().unwrap().len(),
        1,
        "the uncertain message replays its delivery identity"
    );
    let (a, b) = tokio::join!(
        admission::dispatch_one(&restarted),
        admission::dispatch_one(&restarted)
    );
    a?;
    b?;
    let sent = harness.messages.lock().unwrap().clone();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0]["deliveryId"], format!("{actor}:first"));
    assert_eq!(sent[1]["deliveryId"], format!("{actor}:second"));
    let observed = admission::observe(
        State(restarted.clone()),
        user,
        Path((chief, "second".into())),
        Query(admission::ObserveQuery::default()),
    )
    .await?
    .0;
    assert_eq!(observed["state"], "complete");
    assert!(observed["result"]["agentSessionId"].is_string());
    let replay = enqueue(&restarted, user, chief, "first", "Repeated text").await?;
    assert_eq!(replay.status(), StatusCode::OK);
    let replay = body(replay).await;
    assert_eq!(replay["operationId"], "first");
    assert_eq!(replay["state"], "complete");
    assert!(
        replay["deliveryId"]
            .as_str()
            .is_some_and(|id| id.starts_with("eve:browser:"))
    );
    let loaded = load(&restarted, actor, chief, "read").await?;
    transcripts::sync(&restarted, &loaded, actor).await?;
    assert_eq!(
        history_with(&restarted, actor, chief, Freshness::BestEffort, None).await?["pendingMessages"],
        json!([])
    );
    let lost_acceptance =
        body(enqueue(&restarted, user, chief, "first", "Repeated text").await?).await;
    assert_eq!(lost_acceptance["state"], "complete");
    assert_eq!(lost_acceptance["deliveryId"], replay["deliveryId"]);
    assert!(lost_acceptance["result"]["agentSessionId"].is_string());
    // A workspace can retain its session while its new route is still starting.
    // Keep the accepted input pending until the session can be checked, then
    // deliver exactly once to that same session with the original identity.
    let prior_session = loaded.session.clone().unwrap();
    let prior_generation = transcripts::active(&pool, chief).await?.unwrap().number;
    let retained_binding = Uuid::new_v4();
    sqlx::query("UPDATE team_workspace_bindings SET state='revoked' WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_workspaces SET generation=2 WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,2,'retained','test',$3)")
        .bind(retained_binding).bind(project).bind(format!("{runtime}/sandboxes/test/"))
        .execute(&pool).await?;
    enqueue(&restarted, user, chief, "retained", "Tell me more").await?;
    for status in [
        StatusCode::BAD_GATEWAY,
        StatusCode::SERVICE_UNAVAILABLE,
        StatusCode::GATEWAY_TIMEOUT,
    ] {
        *harness.stream_status.lock().unwrap() = Some(status);
        assert!(!admission::dispatch_one(&restarted).await?);
        let error = match load(&restarted, actor, chief, "read").await {
            Err(error) => error,
            Ok(_) => anyhow::bail!("unavailable retained session was routed"),
        };
        let response = error.into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let response = body(response).await;
        assert_eq!(response["code"], "agent_session_starting");
        assert_eq!(response["retryable"], true);
        let observed = admission::observe(
            State(restarted.clone()),
            user,
            Path((chief, "retained".into())),
            Query(admission::ObserveQuery::default()),
        )
        .await?
        .0;
        assert_eq!(
            observed["state"], "pending",
            "probe status {status}: {observed}"
        );
        let session = transcripts::active(&pool, chief).await?.unwrap();
        assert_eq!(session.session, prior_session);
        assert_eq!(session.number, prior_generation);
        assert_eq!(session.route_binding, Some(binding));
        assert_eq!(harness.messages.lock().unwrap().len(), 2);
    }
    *harness.stream_status.lock().unwrap() = None;
    assert!(admission::dispatch_one(&restarted).await?);
    let retained = transcripts::active(&pool, chief).await?.unwrap();
    assert_eq!(retained.session, prior_session);
    assert_eq!(retained.number, prior_generation);
    assert_eq!(retained.route_binding, Some(retained_binding));
    assert_eq!(harness.messages.lock().unwrap().len(), 3);
    assert_eq!(
        harness.messages.lock().unwrap().last().unwrap()["deliveryId"],
        format!("{actor}:retained")
    );

    // A changed execution grant retires the old session even when its files
    // survived the workspace restart. The real stream checks that grant before
    // looking up the session, so probing with the old revision would return 403.
    assert!(
        harness
            .sessions
            .lock()
            .unwrap()
            .contains_key(&prior_session)
    );
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"third-revision"}}).to_string());
    }
    *harness.required_revision.lock().unwrap() = Some("third-revision".into());
    sqlx::query("UPDATE team_workspace_bindings SET state='revoked' WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_workspaces SET generation=3 WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,3,'replacement','test',$3)").bind(Uuid::new_v4()).bind(project).bind(format!("{runtime}/sandboxes/test/")).execute(&pool).await?;
    let active_old = load(&restarted, actor, chief, "read").await?;
    assert_eq!(active_old.session.as_deref(), Some(prior_session.as_str()));
    // A history read may already have retired this generation after observing
    // the replacement. It must not revive that run with the obsolete grant.
    transcripts::end(&pool, chief, &prior_session, transcripts::SANDBOX_REPLACED).await?;
    assert!(
        load(&restarted, actor, chief, "read")
            .await?
            .session
            .is_none()
    );
    enqueue(
        &restarted,
        user,
        chief,
        "replacement",
        "Continue after replacement",
    )
    .await?;
    assert!(admission::dispatch_one(&restarted).await?);
    let refreshed = load(&restarted, actor, chief, "read").await?;
    assert_eq!(refreshed.id, chief);
    assert_ne!(refreshed.session, Some(prior_session));
    assert_eq!(
        refreshed.application_revision.as_deref(),
        Some("third-revision")
    );
    assert_eq!(
        harness.messages.lock().unwrap().last().unwrap()["deliveryId"],
        format!("{actor}:replacement")
    );
    assert!(
        harness.messages.lock().unwrap().last().unwrap()["context"]
            .as_array()
            .unwrap()
            .iter()
            .any(|part| part
                .as_str()
                .is_some_and(|text| text.contains("Repeated text"))),
        "the new session receives the stored prior conversation"
    );
    // Unnegotiated browser requests retain the synchronous receipt contract.
    let sync = message(
        State(restarted.clone()),
        user,
        Path(chief),
        HeaderMap::new(),
        Json(Message {
            operation_id: "sync".into(),
            text: "Synchronous".into(),
        }),
    )
    .await?;
    assert_eq!(sync.status(), StatusCode::OK);
    assert!(body(sync).await["agentSessionId"].is_string());
    let old_replay = enqueue(&restarted, user, chief, "sync", "Synchronous").await?;
    assert_eq!(old_replay.status(), StatusCode::OK);
    assert!(body(old_replay).await["agentSessionId"].is_string());
    // System messages still use their original synchronous send path.
    assert!(
        send_system(&restarted, actor, chief, "system", "System message").await?["agentSessionId"]
            .is_string()
    );
    // A browser retry from before async admission keeps its original hash.
    let old_payload = json!({"text":"Retry from an older browser"});
    let operations::Reservation::Held(old_lease) = operations::begin(
        &restarted,
        org,
        chief,
        actor,
        "old-pending",
        "agent_message",
        &old_payload,
    )
    .await?
    else {
        panic!("new operation must be reserved")
    };
    operations::finish(
        &restarted,
        org,
        actor,
        "old-pending",
        &old_lease,
        &Err(AppError::AgentSessionStarting),
    )
    .await?;
    assert_eq!(
        enqueue(
            &restarted,
            user,
            chief,
            "old-pending",
            "Retry from an older browser"
        )
        .await?
        .status(),
        StatusCode::ACCEPTED
    );
    assert!(admission::dispatch_one(&restarted).await?);
    unreceived_messages_recover(&restarted, &harness, user, chief).await?;
    // Conversely, accepting a duplicate cannot relabel an active direct lease.
    let direct_payload = json!({"text":"Direct dispatch in flight","sourceKind":"human"});
    let operations::Reservation::Held(direct_lease) = operations::begin(
        &restarted,
        org,
        chief,
        actor,
        "direct-inflight",
        "agent_message",
        &direct_payload,
    )
    .await?
    else {
        panic!("new direct operation must be leased")
    };
    assert!(matches!(
        enqueue(
            &restarted,
            user,
            chief,
            "direct-inflight",
            "Direct dispatch in flight"
        )
        .await,
        Err(AppError::Unavailable(_))
    ));
    let tagged:bool=sqlx::query_scalar("SELECT request ? 'browserAdmission' FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id='direct-inflight'").bind(org).bind(actor).fetch_one(&pool).await?;
    assert!(!tagged);
    operations::finish(
        &restarted,
        org,
        actor,
        "direct-inflight",
        &direct_lease,
        &Err(AppError::AgentSessionStarting),
    )
    .await?;
    let external = AppState {
        authz: Arc::new(restarted.authz.within_project(org, project, Uuid::new_v4())),
        ..restarted.clone()
    };
    assert!(
        enqueue(&external, user, chief, "external", "Not a browser")
            .await
            .is_err()
    );
    sqlx::query("UPDATE agent_conversations SET isolated=true WHERE id=$1")
        .bind(chief)
        .execute(&pool)
        .await?;
    assert!(matches!(
        enqueue(&restarted, user, chief, "isolated", "Private automation").await,
        Err(AppError::Forbidden)
    ));
    sqlx::query("UPDATE agent_conversations SET isolated=false WHERE id=$1")
        .bind(chief)
        .execute(&pool)
        .await?;
    enqueue(&restarted, user, chief, "revoked", "Do not deliver").await?;
    sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
        .bind(org)
        .bind(actor)
        .execute(&pool)
        .await?;
    assert!(!admission::dispatch_one(&restarted).await?);
    let row: String = sqlx::query_scalar("SELECT state FROM backend_operations WHERE org_id=$1 AND actor_id=$2 AND operation_id='revoked'").bind(org).bind(actor).fetch_one(&pool).await?;
    assert_eq!(row, "rejected");
    assert_eq!(harness.messages.lock().unwrap().len(), 9);
    assert!(matches!(
        admission::observe(
            State(restarted),
            user,
            Path((chief, "revoked".into())),
            Query(admission::ObserveQuery::default())
        )
        .await,
        Err(AppError::Forbidden)
    ));
    server.abort();
    Ok(())
}

/// A personal Chief on an installation with a provider registry and no model: no Vertex
/// default, no hosted transport and no instance choice.
async fn without_model(
    pool: &sqlx::PgPool,
) -> anyhow::Result<(AppState, CurrentUser, Uuid, Uuid, Environment)> {
    let environment = Environment::keys(&[
        "STUDIO_ORGANIZATION_EXECUTION_JSON",
        "STUDIO_HARNESS_SERVICE_SECRET",
        "STUDIO_HARNESS_URL",
        "STUDIO_BACKEND_CREDENTIALS_JSON",
        "STUDIO_SANDBOX_ACCESS_TENANT",
        "STUDIO_VERTEX_BINDING_JSON",
        "STUDIO_VERTEX_POLICY_JSON",
        "STUDIO_MODEL_TENANT_ID",
        "STUDIO_MODEL_BROKER_AUTHORITY",
        "STUDIO_MODEL_INTERACTIVE_POLICY_JSON",
    ]);
    let state = AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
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
            installation: "chief-no-model".into(),
            smoke_token: Some("synthetic-test".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };
    let actor = Uuid::new_v4();
    let project = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Chief member')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Team','team')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    tx.commit().await?;
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    // SAFETY: isolated database smokes run serially and Environment restores these.
    unsafe {
        for key in [
            "STUDIO_VERTEX_BINDING_JSON",
            "STUDIO_VERTEX_POLICY_JSON",
            "STUDIO_MODEL_TENANT_ID",
            "STUDIO_MODEL_BROKER_AUTHORITY",
            "STUDIO_MODEL_INTERACTIVE_POLICY_JSON",
        ] {
            std::env::remove_var(key);
        }
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "chief-no-model");
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":"http://127.0.0.1:9","applicationId":"system-agent","revision":"rev"}}).to_string());
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "s".repeat(48));
        std::env::set_var("STUDIO_HARNESS_URL", "http://127.0.0.1:9");
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
    }
    let chief = create_chief(
        &state,
        actor,
        &Create {
            org_id: org,
            thread_id: None,
            project_id: Some(project),
            operation_id: Uuid::new_v4().to_string(),
            scope: Some(ChiefScope::Personal),
        },
        ChiefScope::Personal,
    )
    .await?;
    Ok((state, user, org, chief, environment))
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, no model calls"]
async fn postgres_browser_ask_without_a_model_is_refused_before_it_is_queued() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("chief_no_model_browser", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let (state, user, _org, chief, _environment) = without_model(&pool).await?;
        let page = crate::provider_models::settings_for(&state, user.user_id, false).await?;
        assert_eq!(page["chiefHasModel"], false, "the Chief page reads the refusal's own answer");
        match enqueue(&state, user, chief, "no-model", "What can you do?").await {
            Err(AppError::Invalid(message)) => assert_eq!(message, admission::NO_MODEL),
            other => panic!("expected the no-model refusal, got {:?}", other.map(|r| r.status())),
        }
        let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM backend_operations WHERE action='agent_message'")
            .fetch_one(&pool).await?;
        assert_eq!(queued, 0, "a refused ask is not queued");
        // An instance Default on an active, selected connection is a model: the ask is queued.
        let connection = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,created_by,label,provider_name,profile_name,state,selected) VALUES($1,'chief-no-model','openrouter','oauth','openrouter','instance',$2,'Instance',$3,$4,'active',true)")
            .bind(connection).bind(user.user_id).bind(system_provider_library::connection_name(&connection.simple().to_string())).bind(system_provider_library::profile_name(&connection.simple().to_string())).execute(&pool).await?;
        sqlx::query("INSERT INTO provider_model_defaults(tenant_id,scope,role,connection_id,model_id,updated_by) VALUES('chief-no-model','instance','system',$1,'openai/test-model',$2)")
            .bind(connection).bind(user.user_id).execute(&pool).await?;
        let page = crate::provider_models::settings_for(&state, user.user_id, false).await?;
        assert_eq!(page["chiefHasModel"], true);
        let admitted = enqueue(&state, user, chief, "with-model", "What can you do?").await?;
        assert_eq!(admitted.status(), StatusCode::ACCEPTED);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL, no model calls"]
async fn postgres_bot_ask_without_a_model_is_refused_before_it_is_queued() -> anyhow::Result<()> {
    studio_db::test_util::isolated("chief_no_model_bot", |pool| async move {
        let _identity = crate::identity_fixture::Fixture::start().await?;
        let (state, user, org, chief, _environment) = without_model(&pool).await?;
        // The bot's ask as its first delivery attempt left it: reserved, pending, never sent.
        let mut tx = pool.begin().await?;
        operations::reserve_in_tx(&mut tx, org, chief, user.user_id, "bot-ask", "agent_message", &json!({"text":"What can you do?","sourceKind":"agent"})).await?;
        tx.commit().await?;
        let refused = AppError::Unavailable(crate::team_work::workspace::STARTING.into());
        match admission::queue_ask(&state, org, chief, user.user_id, "bot-ask", Uuid::new_v4(), &refused).await {
            Err(AppError::Invalid(message)) => assert_eq!(message, admission::NO_MODEL),
            other => panic!("expected the no-model refusal, got {other:?}"),
        }
        let queued: bool = sqlx::query_scalar("SELECT request ? 'browserAdmission' FROM backend_operations WHERE operation_id='bot-ask'")
            .fetch_one(&pool).await?;
        assert!(!queued, "a refused ask is not queued");
        Ok(())
    })
    .await
}
