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
            design_index_organizations: vec![],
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
    assert!(
        harness.created.lock().unwrap().is_empty(),
        "starting workspace received no runtime I/O"
    );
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
    let prior_session = loaded.session.clone().unwrap();
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"tenant","projectId":"profile","runtimeUrl":runtime,"applicationId":"system-agent","revision":"third-revision"}}).to_string());
    }
    *harness.required_revision.lock().unwrap() = Some("third-revision".into());
    sqlx::query("UPDATE team_workspace_bindings SET state='revoked' WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE team_workspaces SET generation=2 WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,2,'replacement','test',$3)").bind(Uuid::new_v4()).bind(project).bind(format!("{runtime}/sandboxes/test/")).execute(&pool).await?;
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
    assert_eq!(harness.messages.lock().unwrap().len(), 6);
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
