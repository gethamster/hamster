//! Real isolated PostgreSQL and owner HTTP boundary; no SDK/provider or live service calls.
use super::*;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    routing::get,
};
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

#[derive(Clone)]
struct Owner {
    state: AppState,
    actor: Uuid,
    finding: Arc<Mutex<Value>>,
    receipts: Arc<Mutex<Value>>,
    reads: Arc<AtomicUsize>,
    native_reads: Arc<AtomicUsize>,
    forbid: Arc<AtomicBool>,
    revoke: Arc<AtomicBool>,
    revoke_grant: Arc<Mutex<Option<Uuid>>>,
}
async fn list(State(owner): State<Owner>, headers: HeaderMap) -> (StatusCode, Json<Value>) {
    assert_eq!(headers["x-tenant-id"], "signals-smoke");
    owner.reads.fetch_add(1, Ordering::SeqCst);
    if owner.forbid.load(Ordering::SeqCst) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"error":"fixture denial"})),
        );
    }
    let finding = owner.finding.lock().unwrap().clone();
    let mut foreign = finding.clone();
    foreign["thread_id"] = json!(Uuid::new_v4());
    (StatusCode::OK, Json(json!({"items":[finding,foreign]})))
}
async fn native_history(State(owner): State<Owner>, Path(session): Path<String>) -> String {
    assert_eq!(session, "component-native-session");
    owner.native_reads.fetch_add(1, Ordering::SeqCst);
    format!(
        "{}\n",
        json!({"type":"message.completed","meta":{"id":"component-reply"},"data":{"turnId":"component-turn","stepIndex":0,"message":"COMPONENT-NATIVE-REPLY"}})
    )
}
async fn resolutions(State(owner): State<Owner>, Path(id): Path<String>) -> Json<Value> {
    assert_eq!(owner.finding.lock().unwrap()["id"], id);
    owner.reads.fetch_add(1, Ordering::SeqCst);
    let grant = *owner.revoke_grant.lock().unwrap();
    if let Some(grant) = grant {
        sqlx::query("UPDATE intelligence_automation_grants SET revoked_at=now() WHERE id=$1")
            .bind(grant)
            .execute(&owner.state.pool)
            .await
            .unwrap();
    }
    if owner.revoke.load(Ordering::SeqCst) {
        sqlx::query("UPDATE users SET active=false WHERE id=$1")
            .bind(owner.actor)
            .execute(&owner.state.pool)
            .await
            .unwrap();
    }
    Json(json!({"items":owner.receipts.lock().unwrap().clone()}))
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_signals_discovery_feedback_smoke() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let schema = format!("signals_read_{}", Uuid::new_v4().simple());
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

async fn component_projection(
    state: &AppState,
    owner: &Owner,
    org: Uuid,
    actor: Uuid,
    project: Uuid,
    thread: Uuid,
    origin: &str,
) -> anyhow::Result<()> {
    let conversation = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).execute(&state.pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,adam_session_id,application_id,runtime_url,application_revision,execution_tenant,execution_project) VALUES($1,$2,$3,$4,$5,'component-projection','component-native-session','system-agent',$6,'component-native-revision','signals-smoke','signals-project')")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(origin).execute(&state.pool).await?;
    let horde_only = json!({"signals-project":{"organizationId":org,"tenantId":"signals-smoke","hordeToken":"fixture-horde-only","repo":"/workspace/component"}}).to_string();
    unsafe {
        std::env::set_var("FOUNDRY_BACKEND_CREDENTIALS_JSON", &horde_only);
    }
    let before = owner.reads.load(Ordering::SeqCst);
    let readable = conversations::load(state, actor, conversation, "read").await?;
    assert_eq!(readable.id, conversation);
    let component_scope = scope(state, actor, thread, "read").await?;
    assert_eq!(component_scope.org, org);
    assert_eq!(component_scope.backend_project, "signals-project");
    assert_eq!(component_scope.tenant, "signals-smoke");
    let clients = Clients::configured(org)?;
    let grant = clients.grant(&component_scope.backend_project, &component_scope.tenant)?;
    assert_eq!(grant.horde_token.as_deref(), Some("fixture-horde-only"));
    assert!(grant.signals_token.is_none());
    eprintln!(
        "component projection calibration passed: readable conversation and exact Horde-only scope"
    );
    let view = project_thread(state, actor, thread).await?;
    assert_eq!(
        view["conversationId"],
        conversation.to_string(),
        "optional Signals enrichment must not hide an authorized native conversation"
    );
    assert_eq!(
        owner.reads.load(Ordering::SeqCst),
        before,
        "a Horde-only component has no Signals read entitlement"
    );
    assert_eq!(
        std::env::var("FOUNDRY_BACKEND_CREDENTIALS_JSON")?,
        horde_only,
        "projection must not enroll or broaden service credentials"
    );
    let history = conversations::history_as(state, actor, conversation).await?;
    assert_eq!(
        history["events"][0]["data"]["message"],
        "COMPONENT-NATIVE-REPLY"
    );
    assert_eq!(owner.native_reads.load(Ordering::SeqCst), 1);
    assert_eq!(owner.reads.load(Ordering::SeqCst), before);
    // Missing entitlement is optional only after validating the exact owning scope.
    for invalid in [
        json!({"signals-project":{"organizationId":Uuid::new_v4(),"tenantId":"signals-smoke","hordeToken":"fixture-horde-only"}}).to_string(),
        json!({"signals-project":{"organizationId":org,"tenantId":"wrong-tenant","hordeToken":"fixture-horde-only"}}).to_string(),
        "{}".into(),
        json!({"signals-project":{"organizationId":org,"tenantId":7,"hordeToken":"fixture-horde-only"}}).to_string(),
        json!({"signals-project":{"organizationId":org,"tenantId":"signals-smoke","signalsToken":7}}).to_string(),
    ] {
        unsafe { std::env::set_var("FOUNDRY_BACKEND_CREDENTIALS_JSON", invalid); }
        assert!(project_thread(state, actor, thread).await.is_err(), "an invalid component binding must not become an optional Signals skip");
        assert_eq!(owner.reads.load(Ordering::SeqCst), before);
    }
    unsafe {
        std::env::set_var("FOUNDRY_BACKEND_CREDENTIALS_JSON", &horde_only);
    }
    sqlx::query("UPDATE users SET active=false WHERE id=$1")
        .bind(actor)
        .execute(&state.pool)
        .await?;
    assert!(
        project_thread(state, actor, thread).await.is_err(),
        "revoked native conversation access must remain denied"
    );
    assert_eq!(owner.reads.load(Ordering::SeqCst), before);
    sqlx::query("UPDATE users SET active=true WHERE id=$1")
        .bind(actor)
        .execute(&state.pool)
        .await?;
    unsafe {
        std::env::set_var("FOUNDRY_BACKEND_CREDENTIALS_JSON", json!({"signals-project":{"organizationId":org,"tenantId":"signals-smoke","signalsToken":"fixture-only"}}).to_string());
    }
    owner.forbid.store(true, Ordering::SeqCst);
    assert!(
        matches!(
            project_thread(state, actor, thread).await,
            Err(AppError::Forbidden)
        ),
        "an entitled service's actual Forbidden response must propagate"
    );
    assert_eq!(owner.reads.load(Ordering::SeqCst), before + 1);
    owner.forbid.store(false, Ordering::SeqCst);
    Ok(())
}

async fn exercise(pool: PgPool, url: String) -> anyhow::Result<()> {
    sqlx::migrate!().run(&pool).await?;
    let actor = Uuid::new_v4();
    let outsider = Uuid::new_v4();
    let project = Uuid::new_v4();
    let thread = Uuid::new_v4();
    let secret = Uuid::new_v4().to_string();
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
            installation: "signals-smoke".into(),
            smoke_token: None,
            local_container: false,
            agent_mcp_url: None,
            agent_oauth_clients: vec![],
            adam_service_secret: Some(secret.clone()),
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        documents: Arc::new(crate::documents::DocumentHub::new(pool.clone()).await?),
    };
    sqlx::query(
        "INSERT INTO users(id,name) VALUES($1,'Signals fixture owner'),($2,'Other fixture user')",
    )
    .bind(actor)
    .bind(outsider)
    .execute(&pool)
    .await?;
    let org = state.authz.bootstrap_org(actor).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Signals fixture','signals-fixture','signals-smoke','signals-project')")
        .bind(project).bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id,data) VALUES($1,$2,$2,$1,'project',$3,'{}'),($4,$2,$1,$1,'thread',$3,$5)")
        .bind(project).bind(org).bind(actor).bind(thread)
        .bind(json!({"backendVersions":[{"id":"validation","artifactVersions":[]}]})).execute(&pool).await?;
    let finding = json!({"id":Uuid::new_v4(),"tenant_id":"signals-smoke","project_id":"signals-project",
        "thread_id":thread,"run_id":"original-run","source_ref":format!("foundry:{thread}:checkpoint:validation"),
        "summary":"Fixture regression","kind":"test_failure","severity":"high"});
    let owner = Owner {
        state: state.clone(),
        actor,
        finding: Arc::new(Mutex::new(finding.clone())),
        receipts: Arc::new(Mutex::new(json!([]))),
        reads: Arc::new(AtomicUsize::new(0)),
        native_reads: Arc::new(AtomicUsize::new(0)),
        forbid: Arc::new(AtomicBool::new(false)),
        revoke: Arc::new(AtomicBool::new(false)),
        revoke_grant: Arc::new(Mutex::new(None)),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(
        axum::serve(
            listener,
            Router::new()
                .route("/eve/v1/session/{id}/stream", get(native_history))
                .route("/v1/findings", get(list))
                .route("/v1/findings/{id}/resolutions", get(resolutions))
                .with_state(owner.clone()),
        )
        .into_future(),
    );
    // Ignored test is intentionally isolated: fixture credentials only, never owner credentials.
    let previous: Vec<_> = [
        "FOUNDRY_ADAM_SERVICE_SECRET",
        "FOUNDRY_ADAM_URL",
        "FOUNDRY_SIGNALS_URL",
        "FOUNDRY_BACKEND_CREDENTIALS_JSON",
    ]
    .iter()
    .map(|key| (*key, std::env::var(key).ok()))
    .collect();
    unsafe {
        std::env::set_var("FOUNDRY_ADAM_SERVICE_SECRET", &secret);
        std::env::set_var("FOUNDRY_ADAM_URL", &origin);
        std::env::set_var("FOUNDRY_SIGNALS_URL", &origin);
        std::env::set_var("FOUNDRY_BACKEND_CREDENTIALS_JSON",json!({"signals-project":{"organizationId":org,"tenantId":"signals-smoke","signalsToken":"fixture-only"}}).to_string());
    }
    let result=async {
        component_projection(&state, &owner, org, actor, project, thread, &origin).await?;
        let context=crate::intelligence::browser_context(&state,actor,org,Some(thread)).await?;
        // No local finding operation and no Run is required to discover an owner's external finding.
        let inspected=crate::intelligence::execute(&state,&context,"signals.inspect",json!({"threadId":thread})).await?;
        assert_eq!(inspected["backend"]["findings"].as_array().unwrap().len(),1);
        assert_eq!(inspected["backend"]["findings"][0]["status"],"open");
        assert_eq!(project_thread(&state,actor,thread).await?["backend"]["findings"][0]["id"],finding["id"]);
        let before=owner.reads.load(Ordering::SeqCst);
        let bad=crate::intelligence::ExecutionContext {audience:vec![actor,outsider],..context.clone()};
        assert!(inspect_signals(&state,&bad,thread).await.is_err());
        assert_eq!(owner.reads.load(Ordering::SeqCst),before);
        let scope=scope(&state,actor,thread,"read").await?;
        let clients=Clients::configured(org)?;
        let payload=json!({"commit":"current","text":"Repair this finding","findingIds":[finding["id"]]});
        let refs=feedback_refs(&state,actor,&scope,&clients,&payload,"original-run","validation").await?;
        assert!(feedback_refs(&state,actor,&scope,&clients,&payload,"original-run","stale-validation").await.is_err());
        let foreign=json!({"findingIds":[Uuid::new_v4()]});
        assert!(feedback_refs(&state,actor,&scope,&clients,&foreign,"original-run","validation").await.is_err());
        operations::begin(&state,org,thread,actor,"repair-fixture","feedback",&payload).await?;
        let saved=json!({"horde":{"task":"original-run","id":"exact-operation","refs":{"run_id":"original-run","findings":refs}}});
        assert_eq!(operations::frozen_request(&state,org,actor,"repair-fixture",Some(&saved)).await?,Some(saved.clone()));
        assert_eq!(operations::frozen_request(&state,org,actor,"repair-fixture",Some(&json!({"horde":{"task":"replacement"}}))).await?,Some(saved.clone()));
        revalidate_feedback_refs(&state,actor,&scope,&clients,"original-run",&saved["horde"]).await?;
        sqlx::query("UPDATE resources SET data='{}' WHERE id=$1").bind(thread).execute(&pool).await?;
        // Advancing/pruning a projection cannot retarget or lose the original frozen provenance.
        revalidate_feedback_refs(&state,actor,&scope,&clients,"original-run",&saved["horde"]).await?;
        sqlx::query("UPDATE resources SET data=$2 WHERE id=$1").bind(thread)
            .bind(json!({"backendVersions":[{"id":"validation","artifactVersions":[]}]})).execute(&pool).await?;
        assert!(revalidate_feedback_refs(&state,actor,&scope,&clients,"different-run",&saved["horde"]).await.is_err());
        owner.finding.lock().unwrap()["source_ref"]=json!(format!("foundry:{thread}:checkpoint:replacement"));
        assert!(revalidate_feedback_refs(&state,actor,&scope,&clients,"original-run",&saved["horde"]).await.is_err());
        *owner.finding.lock().unwrap()=finding.clone();
        let resolution=json!({"id":Uuid::new_v4(),"tenant_id":"signals-smoke","project_id":"signals-project",
            "thread_id":thread,"finding_id":finding["id"],"release_id":"owning-release","run_id":"original-run",
            "commit_sha":"verified-commit","artifact_digest":"sha256:verified","verified_at":"2026-01-01T00:00:00Z"});
        *owner.receipts.lock().unwrap()=json!([resolution]);
        assert_eq!(inspect_signals(&state,&context,thread).await?["backend"]["findings"][0]["status"],"resolved");
        // Resolution does not rewrite an already frozen feedback operation.
        revalidate_feedback_refs(&state,actor,&scope,&clients,"original-run",&saved["horde"]).await?;
        owner.receipts.lock().unwrap()[0]["finding_id"]=json!(Uuid::new_v4());
        assert_eq!(inspect_signals(&state,&context,thread).await?["backend"]["findings"][0]["status"],"unknown");
        let grant=Uuid::new_v4();
        sqlx::query("INSERT INTO intelligence_automation_grants(id,org_id,issuer_id,executor_id,target_id,action,audience,policy_revision,expires_at,max_invocations,token_budget,max_attempts,operation_id,request_hash) VALUES($1,$2,$3,$3,$4,'signals.inspect',$5,$6,now()+interval '1 hour',1,1,1,'inspect-fixture','fixture')")
            .bind(grant).bind(org).bind(actor).bind(thread).bind(&context.audience)
            .bind(context.policy_revision).execute(&pool).await?;
        let automated=crate::intelligence::ExecutionContext {automation_grant_id:Some(grant),..context.clone()};
        inspect_signals(&state,&automated,thread).await?;
        *owner.revoke_grant.lock().unwrap()=Some(grant);
        assert!(inspect_signals(&state,&automated,thread).await.is_err());
        *owner.revoke_grant.lock().unwrap()=None;
        let substituted=crate::intelligence::ExecutionContext {automation_grant_id:Some(Uuid::new_v4()),..automated};
        let before=owner.reads.load(Ordering::SeqCst);
        assert!(inspect_signals(&state,&substituted,thread).await.is_err());
        assert_eq!(owner.reads.load(Ordering::SeqCst),before);
        owner.revoke.store(true,Ordering::SeqCst);
        assert!(inspect_signals(&state,&context,thread).await.is_err());
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM backend_operations").fetch_one(&pool).await?,1);
        anyhow::Ok(())
    }.await;
    unsafe {
        for (key, value) in previous {
            if let Some(value) = value {
                std::env::set_var(key, value)
            } else {
                std::env::remove_var(key)
            }
        }
    }
    server.abort();
    result
}
