//! Actual isolated PostgreSQL and authenticated owner HTTP fixture; no SDK/provider/Run effects.
use super::*;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, Query, State},
    http::{HeaderMap, Request, StatusCode},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use tower::ServiceExt;

#[derive(Clone)]
struct Owner {
    state: AppState,
    grant: Arc<Mutex<Option<Uuid>>>,
    events: Arc<Mutex<Vec<Value>>>,
    finding: Arc<Mutex<Value>>,
    resolutions: Arc<Mutex<Vec<Value>>>,
    summary: Value,
    release: Value,
    revoke: Arc<AtomicBool>,
    finding_reads: Arc<AtomicUsize>,
    event_reads: Arc<AtomicUsize>,
}
fn authenticate(headers: &HeaderMap) {
    assert_eq!(headers["authorization"], "Bearer fixture-only");
}
async fn event_page(
    State(owner): State<Owner>,
    headers: HeaderMap,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Json<Value> {
    authenticate(&headers);
    owner.event_reads.fetch_add(1, Ordering::SeqCst);
    assert_eq!(headers["x-tenant-id"], "signal-ingress-fixture");
    if owner.revoke.swap(false, Ordering::SeqCst) {
        let grant = owner.grant.lock().unwrap().expect("fixture approved grant");
        sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=now() WHERE id=$1")
            .bind(grant)
            .execute(&owner.state.pool)
            .await
            .unwrap();
    }
    let items = owner.events.lock().unwrap().clone();
    let after = query.get("after");
    let start = after
        .map(|id| {
            items
                .iter()
                .position(|item| item["event_id"] == *id)
                .unwrap()
                + 1
        })
        .unwrap_or(0);
    let selected = items[start..].iter().take(200).cloned().collect::<Vec<_>>();
    let next = selected
        .last()
        .map(|v| v["event_id"].clone())
        .unwrap_or(json!(after));
    Json(json!({"items":selected,"next_cursor":next}))
}
async fn finding(
    State(owner): State<Owner>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Json<Value> {
    authenticate(&headers);
    owner.finding_reads.fetch_add(1, Ordering::SeqCst);
    let value = owner.finding.lock().unwrap().clone();
    assert_eq!(value["id"], id);
    Json(value)
}
async fn resolutions(
    State(owner): State<Owner>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Json<Value> {
    authenticate(&headers);
    assert_eq!(owner.finding.lock().unwrap()["id"], id);
    Json(json!({"items":owner.resolutions.lock().unwrap().clone()}))
}
async fn summary(
    State(owner): State<Owner>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Json<Value> {
    authenticate(&headers);
    assert_eq!(args["task"], owner.summary["run"]["run_id"]);
    Json(owner.summary)
}
async fn release(
    State(owner): State<Owner>,
    headers: HeaderMap,
    Path(key): Path<String>,
) -> Json<Value> {
    authenticate(&headers);
    assert_eq!(owner.release["idempotency_key"], key);
    Json(owner.release)
}
async fn request(state: &AppState, args: Value) -> anyhow::Result<(StatusCode, Value)> {
    let now = Utc::now().timestamp();
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::HS256),
        &json!({"iss":"system-agent","aud":"foundry-broker","sub":"system-agent-channel-broker","iat":now,"exp":now+60,"capability":"signals.ingest"}),
        &jsonwebtoken::EncodingKey::from_secret("f".repeat(32).as_bytes()),
    )?;
    let response = router()
        .with_state(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/internal/agent/broker")
                .header("content-type", "application/json")
                .header("x-system-broker-assertion", token)
                .body(Body::from(
                    json!({"capability":"signals.ingest","arguments":args}).to_string(),
                ))?,
        )
        .await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}
async fn ok(state: &AppState) -> anyhow::Result<Value> {
    let (status, value) = request(state, json!({"limit":20})).await?;
    anyhow::ensure!(status == StatusCode::OK, "fixture ingest: {status} {value}");
    Ok(value)
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_signals_ingress_exact_owner_replay() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("signal_ingress_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await?;
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect_with(PgConnectOptions::from_str(&url)?.options([("search_path", schema.as_str())]))
        .await?;
    let result = exercise(pool.clone(), url).await;
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&admin)
        .await?;
    result
}
async fn exercise(pool: PgPool, url: String) -> anyhow::Result<()> {
    sqlx::migrate!().run(&pool).await?;
    let actor = Uuid::new_v4();
    let project = Uuid::new_v4();
    let work = Uuid::new_v4();
    let document = Uuid::new_v4();
    let finding_id = Uuid::new_v4();
    let run = Uuid::new_v4();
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
            installation: "signal-ingress-fixture".into(),
            smoke_token: None,
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: Some("f".repeat(32)),
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool.clone()).await?),
    };
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Signal ingress fixture')")
        .bind(actor)
        .execute(&pool)
        .await?;
    let org = state.authz.bootstrap_org(actor).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Fixture','fixture','signal-ingress-fixture','fixture-project')").bind(project).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3),($4,$2,$1,$1,'thread',$3),($5,$2,$4,$1,'document',$3)")
        .bind(project).bind(org).bind(actor).bind(work).bind(document).execute(&pool).await?;
    let ctx = crate::intelligence::browser_context(&state, actor, org, Some(work)).await?;
    let versions = json!([{"documentId":document,"version":1,"checkpointId":Uuid::new_v4()}]);
    let cp = json!({"tenant_id":"signal-ingress-fixture","project_id":"fixture-project","thread_id":work,"brief_id":work,
        "run_id":run,"branch_ref":format!("refs/heads/horde/{run}"),"commit_sha":"a".repeat(40),"tree_sha":"b".repeat(40),
        "validation_id":"accepted-validation","passed_checks":[["fixture"]],"expected_main_head":"c".repeat(40)});
    let accepted = json!({"payload":cp,"payload_b64":STANDARD.encode(serde_json::to_vec(&cp)?),"signature_hex":"fixture-original-signature"});
    let preview = json!({"state":"ready","tenant_id":cp["tenant_id"],"project_id":cp["project_id"],"thread_id":work,"brief_id":work,
        "run_id":run,"branch_ref":cp["branch_ref"],"validation_id":cp["validation_id"],"preview_id":"fixture-preview",
        "commit_sha":cp["commit_sha"],"artifact_digest":format!("fixture@sha256:{}","d".repeat(64))});
    let key = format!(
        "foundry-{}",
        hex::encode(sha2::Sha256::digest(
            format!("{actor}:fixture-release").as_bytes()
        ))
    );
    let release_value = json!({"idempotency_key":key,"state":"succeeded","actor_id":actor,"tenant_id":cp["tenant_id"],
        "project_id":cp["project_id"],"thread_id":work,"brief_id":work,"run_id":run,"branch_ref":cp["branch_ref"],
        "commit_sha":cp["commit_sha"],"validation_id":cp["validation_id"],"preview_id":preview["preview_id"],
        "artifact_digest":preview["artifact_digest"],"validated_tree_sha":cp["tree_sha"],"expected_main_head":cp["expected_main_head"],
        "merge_commit_sha":"e".repeat(40)});
    let inputs =
        // Initial releases have no feedback checkpoint marker; canonical acceptance still binds validation.
        json!({"artifactVersions":versions});
    sqlx::query("INSERT INTO backend_runs(thread_id,org_id,project_id,run_id,submission_operation,evidence) VALUES($1,$2,$3,$4,'fixture-build',$5)")
        .bind(work).bind(org).bind(project).bind(run.to_string()).bind(&inputs).execute(&pool).await?;
    sqlx::query("INSERT INTO backend_acceptances(thread_id,operation_id,actor_id,checkpoint,preview,artifact_versions,policy_revision,proof) VALUES($1,'fixture-acceptance',$2,$3,$4,$5,$6,'{}')")
        .bind(work).bind(actor).bind(&accepted).bind(&preview).bind(&versions).bind(ctx.policy_revision).execute(&pool).await?;
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state,result) VALUES($1,$2,$3,'fixture-release','release','fixture','{}','complete',$4)")
        .bind(org).bind(work).bind(actor).bind(json!({"backend":{"release":release_value}})).execute(&pool).await?;
    let mut merged = cp.clone();
    merged["commit_sha"] = release_value["merge_commit_sha"].clone();
    merged["validation_id"] = json!("merge-validation");
    let mut summary_value = json!({"status":"succeeded","run":merged});
    summary_value["run"]["checkpoint"] = json!({"current":true,"commit_sha":merged["commit_sha"],"validation_id":merged["validation_id"],
        "attestation":{"algorithm":"hmac-sha256","payload_b64":STANDARD.encode(serde_json::to_vec(&merged)?),"signature_hex":"fixture-merge-signature"}});
    let finding_value = json!({"id":finding_id,"tenant_id":"signal-ingress-fixture","project_id":"fixture-project","thread_id":work,"brief_id":work,
        "run_id":run,"source_ref":format!("foundry:{work}:checkpoint:accepted-validation"),"kind":"bug","severity":"medium","risk":"unknown","summary":"Fixture HTTP defect"});
    let owner = Owner {
        state: state.clone(),
        grant: Arc::new(Mutex::new(None)),
        events: Arc::new(Mutex::new(vec![])),
        finding: Arc::new(Mutex::new(finding_value)),
        resolutions: Arc::new(Mutex::new(vec![])),
        summary: summary_value,
        release: release_value,
        revoke: Arc::new(AtomicBool::new(false)),
        finding_reads: Arc::new(AtomicUsize::new(0)),
        event_reads: Arc::new(AtomicUsize::new(0)),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/v1/events", get(event_page))
                .route("/v1/findings/{id}", get(finding))
                .route("/v1/findings/{id}/resolutions", get(resolutions))
                .route(
                    "/v1/projects/fixture-project/operations/summary",
                    post(summary),
                )
                .route("/v1/releases/{key}", get(release))
                .with_state(owner.clone()),
        )
        .into_future(),
    );
    let names = [
        "FOUNDRY_ADAM_SERVICE_SECRET",
        "FOUNDRY_ADAM_URL",
        "FOUNDRY_SIGNALS_URL",
        "FOUNDRY_RELEASES_URL",
        "FOUNDRY_HORDE_URL",
        "FOUNDRY_BACKEND_CREDENTIALS_JSON",
        "FOUNDRY_ORGANIZATION_EXECUTION_JSON",
        "FOUNDRY_RETAINED_ORGANIZATION_EXECUTION_JSON",
    ];
    let previous = names
        .iter()
        .map(|key| (*key, std::env::var(key).ok()))
        .collect::<Vec<_>>();
    // This ignored fixture runs alone; credentials and owning signatures are fixture-only.
    unsafe {
        std::env::set_var(names[0], "f".repeat(32));
        for key in &names[1..5] {
            std::env::set_var(key, &origin);
        }
        std::env::set_var(names[5],json!({"fixture-project":{"organizationId":org,"tenantId":"signal-ingress-fixture","signalsToken":"fixture-only","releasesToken":"fixture-only","hordeToken":"fixture-only"}}).to_string());
        // This synthetic listener owns both the new routine and legacy signed broker fixture.
        std::env::set_var(names[6],json!({org.to_string():{"tenantId":"signal-ingress-fixture","projectId":"fixture-project","runtimeUrl":origin,"applicationId":"system-agent","revision":"signals-fixture-revision"}}).to_string());
        std::env::set_var(names[7],json!({org.to_string():{"tenantId":"signal-ingress-fixture","projectId":"fixture-project","runtimeUrl":origin,"applicationId":"system-agent","applicationRevision":"signals-fixture-revision"}}).to_string());
    }
    let result=async {
        let proposal=json!({"operationId":"fixture-event-routine","targetId":work,"targetVersion":1,"action":"agent.invoke","intent":"routine",
            "trigger":{"kind":"signals.finding.created.v1"},"arguments":{"task":"Inspect the exact admitted fixture finding, repair only within the approved scope."},
            "expiresAt":Utc::now()+chrono::Duration::hours(1),"maxInvocations":3,"maxAttempts":1,"budgetKind":"bounded_calls",
            "maxModelCalls":3,"maxInputBytes":16384,"maxOutputBytes":16384});
        let proposed=crate::intelligence::execute(&state,&ctx,"automation.request",proposal).await?;
        assert_eq!(proposed["state"],"pending");
        assert!(proposed["proposal"]["trigger"]["binding"]["startCursor"].is_null());
        let approved=crate::intelligence::execute(&state,&ctx,"automation.authorize",json!({"id":proposed["id"],"decision":"authorize"})).await?;
        let grant=c::id(&approved,"grantId")?;
        let routine=c::id(&approved["workRef"],"id")?;
        *owner.grant.lock().unwrap()=Some(grant);
        assert_eq!(request(&state,json!({"limit":20,"event":{}})).await?.0,StatusCode::BAD_REQUEST);
        let event=json!({"event_id":Uuid::new_v4(),"schema_version":1,"tenant_id":"signal-ingress-fixture","project_id":"fixture-project",
            "thread_id":work,"brief_id":work,"run_id":run,"event_type":"signal.finding.created.v1","payload":{"finding_id":finding_id},
            "idempotency_key":"fixture-event","occurred_at":Utc::now()});
        owner.events.lock().unwrap().push(event.clone());
        sqlx::query("UPDATE backend_runs SET evidence=evidence || '{\"pendingInputs\":{\"fixture\":true}}'::jsonb WHERE thread_id=$1").bind(work).execute(&pool).await?;
        let queued=ok(&state).await?;assert_eq!(queued["queued"],1);assert_eq!(queued["deferred"],1);
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM intelligence_invocations").fetch_one(&pool).await?,0);
        assert_eq!(sqlx::query_scalar::<_,String>("SELECT source_cursor FROM intelligence_routines WHERE id=$1").bind(routine).fetch_one(&pool).await?,event["event_id"].as_str().unwrap());
        sqlx::query("UPDATE backend_runs SET evidence=evidence-'pendingInputs' WHERE thread_id=$1").bind(work).execute(&pool).await?;
        // A present stale feedback checkpoint must still reject this canonically released baseline.
        let queued_inbox:Uuid=sqlx::query_scalar("SELECT id FROM intelligence_events WHERE producer='foundry:signals' AND direction='inbox' AND state='queued' AND resource_id=$1").bind(work).fetch_one(&pool).await?;
        let initial_reference=delivery::signal_event_ref(&state,&ctx,&proposed["proposal"]["trigger"]["binding"],&event).await?.unwrap();
        let initial_context=ExecutionContext {automation_grant_id:Some(grant),..ctx.clone()};
        let initial_hash=c::digest(&event)?;
        let mut stale_tx=pool.begin().await?;
        sqlx::query("UPDATE backend_runs SET evidence=evidence || '{\"inputCheckpointValidationId\":\"stale-validation\"}'::jsonb WHERE thread_id=$1").bind(work).execute(&mut *stale_tx).await?;
        assert!(matches!(routines::admit_signal_event_in_tx(&state,&mut stale_tx,&initial_context,routine,queued_inbox,event["event_id"].as_str().unwrap(),&initial_hash,&initial_reference).await,Err(AppError::Conflict(_))));
        stale_tx.rollback().await?;
        ok(&state).await?;
        let admitted=sqlx::query("SELECT source_event_id,invocation_id FROM intelligence_routine_occurrences WHERE routine_id=$1").bind(routine).fetch_one(&pool).await?;
        let inbox:Uuid=admitted.get("source_event_id");let invocation:Uuid=admitted.get("invocation_id");
        // A lost broker response/restart keeps the committed admission. Active work is not polled or paused.
        let owner_reads=owner.finding_reads.load(Ordering::SeqCst);
        sqlx::query("UPDATE resources SET version=version+1 WHERE id=$1").bind(work).execute(&pool).await?;
        ok(&state).await?;
        assert_eq!(owner.finding_reads.load(Ordering::SeqCst),owner_reads);
        assert!(!sqlx::query_scalar::<_,bool>("SELECT paused FROM intelligence_routines WHERE id=$1").bind(routine).fetch_one(&pool).await?);
        sqlx::query("UPDATE resources SET version=version-1 WHERE id=$1").bind(work).execute(&pool).await?;
        let reference:Value=sqlx::query_scalar("SELECT source_ref FROM intelligence_routine_occurrences WHERE routine_id=$1").bind(routine).fetch_one(&pool).await?;
        let admitted_context=ExecutionContext {automation_grant_id:Some(grant),..ctx.clone()};
        let hash=c::digest(&event)?;
        let mut tx=pool.begin().await?;
        let replay=routines::admit_signal_event_in_tx(&state,&mut tx,&admitted_context,routine,inbox,event["event_id"].as_str().unwrap(),&hash,&reference).await?;
        assert_eq!(replay["state"],"replay");assert_eq!(replay["invocationId"],invocation.to_string());tx.commit().await?;
        let mut wrong_reference=reference.clone();wrong_reference["findingId"]=json!(Uuid::new_v4());
        let mut tx=pool.begin().await?;
        assert!(routines::admit_signal_event_in_tx(&state,&mut tx,&admitted_context,routine,inbox,event["event_id"].as_str().unwrap(),&hash,&wrong_reference).await.is_err());tx.rollback().await?;
        assert_eq!(sqlx::query_scalar::<_,i32>("SELECT invocations_reserved FROM intelligence_automation_grants WHERE id=$1").bind(grant).fetch_one(&pool).await?,1);
        assert!(owner.finding_reads.load(Ordering::SeqCst)>=2); // Exact GET; no collection endpoint exists.
        // Fixture settles its seeded invocation; no native completion is claimed.
        sqlx::query("UPDATE intelligence_invocations SET state='complete' WHERE id=$1").bind(invocation).execute(&pool).await?;
        // A second owner event is known but already resolved: suppress, no new invocation.
        let mut second=event.clone();second["event_id"]=json!(Uuid::new_v4());second["idempotency_key"]=json!("fixture-resolved");
        owner.events.lock().unwrap().push(second);
        owner.resolutions.lock().unwrap().push(json!({"finding_id":finding_id,"tenant_id":"signal-ingress-fixture","project_id":"fixture-project","thread_id":work}));
        assert_eq!(ok(&state).await?["suppressed"],1);
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM intelligence_invocations").fetch_one(&pool).await?,1);
        // Fresh owner I/O revocation cannot move the durable cursor or create work.
        let before:Option<String>=sqlx::query_scalar("SELECT source_cursor FROM intelligence_routines WHERE id=$1").bind(routine).fetch_one(&pool).await?;
        owner.revoke.store(true,Ordering::SeqCst);ok(&state).await?;
        assert_eq!(sqlx::query_scalar::<_,Option<String>>("SELECT source_cursor FROM intelligence_routines WHERE id=$1").bind(routine).fetch_one(&pool).await?,before);
        assert_eq!(sqlx::query_scalar::<_,i32>("SELECT invocations_reserved FROM intelligence_automation_grants WHERE id=$1").bind(grant).fetch_one(&pool).await?,1);
        let previous_owner_reads=owner.event_reads.load(Ordering::SeqCst);
        assert_eq!(ok(&state).await?["deferred"],1);
        assert_eq!(owner.event_reads.load(Ordering::SeqCst),previous_owner_reads);
        assert!(sqlx::query_scalar::<_,bool>("SELECT paused FROM intelligence_routines WHERE id=$1").bind(routine).fetch_one(&pool).await?);
        let reason:Value=sqlx::query_scalar("SELECT payload FROM intelligence_events WHERE producer='foundry' AND kind='routine.authority_changed' AND resource_id=$1").bind(work).fetch_one(&pool).await?;
        assert_eq!(reason["state"],"paused");
        assert_eq!(sqlx::query_scalar::<_,Option<String>>("SELECT source_cursor FROM intelligence_routines WHERE id=$1").bind(routine).fetch_one(&pool).await?,before);
        // Restore this fixture's proof for independent exact-effect closure assertions; no budget reset.
        sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=NULL WHERE id=$1").bind(grant).execute(&pool).await?;
        sqlx::query("UPDATE intelligence_routines SET paused=false WHERE id=$1").bind(routine).execute(&pool).await?;
        routines::signals_smoke::run(&state,&admitted_context,routine,inbox,&event,&reference).await?;
        anyhow::Ok(())
    }.await;
    for (key, value) in previous {
        unsafe {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
    server.abort();
    result
}
