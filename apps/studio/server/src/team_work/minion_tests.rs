//! PostgreSQL contract probe for thread-minion placement. It drives the owning
//! lifecycle and callback verification code, not a model, client or sandbox.
use super::*;
use axum::response::IntoResponse;
use sqlx::PgPool;

#[path = "minion_tests/archived.rs"]
mod archived;
#[path = "minion_tests/blocked_recovery.rs"]
mod blocked_recovery;
#[path = "minion_tests/coding_ended.rs"]
mod coding_ended;
#[path = "minion_tests/coding_turns.rs"]
mod coding_turns;
#[path = "minion_tests/diagnostic.rs"]
mod diagnostic;
#[path = "minion_tests/docker_move.rs"]
mod docker_move;
#[path = "minion_tests/failed_recovery.rs"]
mod failed_recovery;
#[path = "minion_tests/idle_disk.rs"]
mod idle_disk;
#[path = "minion_tests/model.rs"]
mod model;
#[path = "minion_tests/moved_files.rs"]
mod moved_files;
#[path = "minion_tests/parked.rs"]
mod parked;
#[path = "minion_tests/preview.rs"]
mod preview;
#[path = "minion_tests/proof_rotation.rs"]
mod proof_rotation;
#[path = "minion_tests/restarted.rs"]
mod restarted;
#[path = "minion_tests/restored.rs"]
mod restored;
#[path = "minion_tests/resumed.rs"]
mod resumed;
#[path = "minion_tests/screenshot.rs"]
mod screenshot;
#[path = "minion_tests/stall.rs"]
mod stall;

const SECRET: &str = "contract-service-secret-only-for-this-isolated-schema-0123456789";

/// One environment's desired state, by thread ID or a workspace's project ID.
async fn environment(state: &AppState, id: Uuid) -> AppResult<Option<Value>> {
    let all = lifecycle_action(state, &json!({"action":"desired"})).await?;
    let mut matching = all["environments"]
        .as_array()
        .unwrap()
        .iter()
        // Thread entries also carry their projectId; a project ID names its workspace.
        .filter(|e| {
            e["threadId"] == json!(id) || (e["kind"] == "workspace" && e["projectId"] == json!(id))
        });
    let found = matching.next().cloned();
    assert!(matching.next().is_none(), "one entry per environment");
    Ok(found)
}

async fn desired_of(state: &AppState, id: Uuid) -> AppResult<Option<(String, String)>> {
    Ok(environment(state, id).await?.map(|e| {
        (
            e["want"].as_str().unwrap().to_owned(),
            e["phase"].as_str().unwrap().to_owned(),
        )
    }))
}

fn wants(want: &str, phase: &str) -> Option<(String, String)> {
    Some((want.to_owned(), phase.to_owned()))
}

#[test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
fn postgres_thread_minion_generations_suspension_and_code_checkpoints() -> anyhow::Result<()> {
    // In a debug build this test's futures overflow the 2 MB test thread stack.
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(generations_suspension_and_code_checkpoints())
        })?
        .join()
        .map_err(|_| anyhow::anyhow!("the minion contract test panicked"))?
}

async fn generations_suspension_and_code_checkpoints() -> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let _environment = crate::integrations::conversations::fake_harness::Environment::capture();
    // The idle pause this test turns on must not outlive it.
    let _idle = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_WORKSPACE_IDLE_SECONDS",
    ]);
    let (runtime, server) = crate::integrations::conversations::fake_harness::Harness::default()
        .serve()
        .await?;
    // SAFETY: this ignored contract test runs alone in its own process invocation.
    unsafe {
        std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", SECRET);
        std::env::set_var("STUDIO_HARNESS_URL", &runtime);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", "{}");
        std::env::set_var("STUDIO_SANDBOX_ACCESS_URL", "http://127.0.0.1:1");
        // The installation offers previews, so a minion may declare one (`team.preview`).
        std::env::set_var(
            "STUDIO_SANDBOX_PREVIEW_URL",
            "http://sandbox-preview.contract",
        );
    }
    let scratch = studio_db::test_util::TestSchema::create("team_minion", 8).await?;
    let pool = scratch.pool();
    let result = exercise(&pool, url, &runtime).await;
    server.abort();
    scratch.drop().await?;
    result
}

fn assertion(key: &str, org: Uuid, conversation: Uuid, actor: Uuid, grant: Uuid) -> String {
    signed(key, org, conversation, actor, grant, "minion-session")
}

/// [`assertion`] for an explicit session, as the runtime signs with its boot session.
fn signed(
    key: &str,
    org: Uuid,
    conversation: Uuid,
    actor: Uuid,
    grant: Uuid,
    session: &str,
) -> String {
    let now = chrono::Utc::now().timestamp() as u64;
    crate::identity_fixture::proof_as(
        &json!({"iss":"adam","aud":"studio-tools","sub":format!("studio:{org}:{conversation}"),
            "iat":now,"exp":now+60,"organization_id":org,"conversation_id":conversation,
            "actor_id":actor,"session_id":session,"external_grant_id":grant}),
        key.as_bytes(),
        if key == SECRET { "runtime" } else { "delivery" },
    )
    .unwrap()
}

fn headers(token: &str, binding: Option<Uuid>, principal: &str) -> axum::http::HeaderMap {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("x-adam-tool-assertion", token.parse().unwrap());
    headers.insert(
        "authorization",
        format!("Bearer {principal}").parse().unwrap(),
    );
    if let Some(binding) = binding {
        headers.insert(BINDING_HEADER, binding.to_string().parse().unwrap());
    }
    headers
}

async fn workspace_test_state(pool: &PgPool, url: String) -> anyhow::Result<AppState> {
    Ok(AppState {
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
            installation: "minion-contract".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: Some(SECRET.into()),
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    })
}

async fn exercise(pool: &PgPool, url: String, runtime: &str) -> anyhow::Result<()> {
    studio_db::migrate(pool).await?;
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    let delivery_bearer = identity.token("delivery");
    let service_bearer = identity.token("runtime");
    let state = workspace_test_state(pool, url).await?;
    let actor = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Minion contract')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    // Activation stamps the conversation with the organization's execution grant.
    // SAFETY: this ignored contract test runs alone in its own process invocation.
    unsafe {
        std::env::set_var(
            "STUDIO_ORGANIZATION_EXECUTION_JSON",
            json!({org.to_string(): {"tenantId":"contract","projectId":"contract",
                "runtimeUrl":runtime,"applicationId":"system-agent",
                "revision":"contract-revision"}})
            .to_string(),
        );
    }
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Minion','minion')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    let grant = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    let (thread, conversation, unplaced, unplaced_conversation) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
    for (thread, conversation) in [(thread, conversation), (unplaced, unplaced_conversation)] {
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
            .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Minion','Contract')")
            .bind(thread)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,$5,$6,'minion-session','system-agent')")
            .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
            .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(&mut *tx).await?;
    }
    let principal_id = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_principals(id,org_id,project_id,resource_id,kind,issuer,subject,state) VALUES($1,$2,$3,$4,'delivery',$5,'delivery','active')")
        .bind(principal_id).bind(org).bind(project).bind(thread).bind(identity.issuer()).execute(&mut *tx).await?;
    sqlx::query("UPDATE team_work SET agent_principal_id=$2 WHERE thread_id=$1")
        .bind(thread)
        .bind(principal_id)
        .execute(&mut *tx)
        .await?;
    place_in_tx(&mut tx, thread).await?;
    place_in_tx(&mut tx, thread).await?; // Placement is idempotent.
    tx.commit().await?;

    // Unprovisioned work waits without spending retry budget; ordinary work proceeds.
    let mut tx = pool.begin().await?;
    assert!(!admission_ready(&mut tx, thread).await?);
    assert!(admission_ready(&mut tx, unplaced).await?);
    tx.commit().await?;
    assert_eq!(desired_of(&state, thread).await?, wants("run", "requested"));
    // The owner retains the project identity during placement.
    assert_eq!(
        environment(&state, thread).await?.unwrap()["projectId"],
        json!(project)
    );
    assert!(
        environment(&state, thread).await?.unwrap()["modelProviders"].is_array(),
        "the owner places with the organization's selected model providers"
    );
    assert!(
        route(&state, conversation).await.is_err(),
        "no fallback route"
    );
    assert!(route(&state, unplaced_conversation).await?.is_none());

    let activate = |generation: i64, sandbox: &str, port: u16| {
        json!({"action":"activate","threadId":thread,"generation":generation,"sandboxId":sandbox,"disk":{"origin":"empty"},
            "sandboxName":"tm-contract","routeUrl":format!("http://127.0.0.1:{port}/sandboxes/tm-contract/")})
    };
    for invalid in [
        json!({"action":"activate","threadId":thread,"generation":1,"sandboxId":"sb","sandboxName":"tm","routeUrl":"http://example.com/"}),
        json!({"action":"activate","threadId":thread,"generation":0,"sandboxId":"sb","sandboxName":"tm","routeUrl":"http://127.0.0.1:1/"}),
    ] {
        assert!(lifecycle_action(&state, &invalid).await.is_err());
    }
    sqlx::query("INSERT INTO project_variables(project_id,name,kind,value,consumers) VALUES($1,'DELIVERY_REGION','variable','first',ARRAY['delivery'])")
        .bind(project).execute(pool).await?;
    // A first start can wait for a free machine; its activation ends that.
    let waits = json!({"action":"machine_wait","threadId":thread,"generation":0,
        "phase":"requested","waits":"new"});
    assert_eq!(lifecycle_action(&state, &waits).await?["recorded"], true);
    let first = lifecycle_action(&state, &activate(1, "sandbox-a", 18810)).await?;
    let waits: bool = sqlx::query_scalar("SELECT machine_wait_at IS NOT NULL OR machine_wait_kind IS NOT NULL FROM team_delivery_environments WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(pool)
        .await?;
    assert!(!waits, "a sandbox that starts waits for no machine");
    let source_binding: Uuid = serde_json::from_value(first["bindingId"].clone())?;
    crate::identity_fixture::bind_token(pool, &delivery_bearer, source_binding).await?;
    let source_key = first["key"].as_str().unwrap();
    let authorize_remote = |path: &str| {
        use tower::ServiceExt;
        let app = crate::intelligence::router().with_state(state.clone());
        let token = signed(
            source_key,
            org,
            conversation,
            actor,
            grant,
            &source_binding.to_string(),
        );
        let request = axum::http::Request::post(format!(
            "/internal/agent/conversations/{conversation}/operations"
        ))
        .header("content-type", "application/json")
        .header("x-adam-tool-assertion", token)
        .header("authorization", format!("Bearer {delivery_bearer}"))
        .header(BINDING_HEADER, source_binding.to_string())
        .body(axum::body::Body::from(
            json!({"capability":"team.source.authorize_remote","arguments":{"path":path}})
                .to_string(),
        ))
        .unwrap();
        async move {
            tokio::spawn(async move { app.oneshot(request).await.unwrap().status() })
                .await
                .unwrap()
        }
    };
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')")
        .bind(org).execute(pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,1,2,'fixture/repo','main')")
        .bind(project).bind(org).execute(pool).await?;
    assert_eq!(
        authorize_remote("fixture/repo.git").await,
        axum::http::StatusCode::FORBIDDEN
    );
    sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories,checkout_paths) VALUES($1,$2,$3,$4)")
        .bind(thread).bind(project)
        .bind(json!([{"provider":"github","repositoryId":"2","fullName":"fixture/repo","defaultBranch":"main"}]))
        .bind(json!({"2":"repo"})).execute(pool).await?;
    assert_eq!(
        authorize_remote("Fixture/Repo.git").await,
        axum::http::StatusCode::OK
    );
    sqlx::query("DELETE FROM github_installations WHERE org_id=$1 AND installation_id=1")
        .bind(org)
        .execute(pool)
        .await?;
    assert_eq!(
        authorize_remote("fixture/repo.git").await,
        axum::http::StatusCode::FORBIDDEN
    );
    sqlx::query("DELETE FROM thread_source_bindings WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    assert_eq!(
        first["projectVariables"]["values"]["DELIVERY_REGION"],
        "first"
    );
    // Standard image provenance is recorded once per sandbox.
    let standard_image = format!("registry.example/thread@sha256:{}", "1".repeat(64));
    let reported = |report: Value| {
        let mut replay = activate(1, "sandbox-a", 18810);
        replay["startImage"] = json!({"report": report, "promoted": false});
        replay
    };
    let foreign = format!(
        "registry.example/snapshots/contract/{}@sha256:{}",
        Uuid::new_v4(),
        "1".repeat(64)
    );
    for ignored in [
        json!({"source": "snapshot", "image": foreign}),
        json!({"source": "thread-image", "image": "x", "reason": "a-guess"}),
    ] {
        lifecycle_action(&state, &reported(ignored)).await?;
    }
    let starts = super::super::start_image::list(&state, org, thread).await?;
    assert!(starts.is_empty(), "{starts:?}");
    for _ in 0..2 {
        lifecycle_action(
            &state,
            &reported(json!({"source": "thread-image", "image": standard_image, "reason":"standard-image"})),
        )
        .await?;
    }
    let starts = super::super::start_image::list(&state, org, thread).await?;
    assert_eq!(starts.len(), 1, "one line per sandbox: {starts:?}");
    assert_eq!(
        (
            &starts[0]["source"],
            &starts[0]["sandboxId"],
            &starts[0]["reason"],
            &starts[0]["projectName"]
        ),
        (
            &json!("thread-image"),
            &json!("sandbox-a"),
            &json!("standard-image"),
            &json!("Minion")
        )
    );
    assert!(starts[0]["at"].is_string());
    sqlx::query("UPDATE project_variables SET value='second',revision=revision+1 WHERE project_id=$1 AND name='DELIVERY_REGION'")
        .bind(project).execute(pool).await?;
    sqlx::query("INSERT INTO project_variables(project_id,environment,name,kind,value,consumers) VALUES($1,'preview','DELIVERY_REGION','variable','preview-second',ARRAY['delivery'])")
        .bind(project).execute(pool).await?;
    sqlx::query("UPDATE projects SET delivery_variable_environment='preview',delivery_variable_revision=2 WHERE id=$1")
        .bind(project).execute(pool).await?;
    assert_eq!(first["projectVariables"]["environment"], "");
    let replay = lifecycle_action(&state, &activate(1, "sandbox-a", 18810)).await?;
    assert_eq!(first["bindingId"], replay["bindingId"], "activation replay");
    assert_eq!(
        first["projectVariables"], replay["projectVariables"],
        "activation keeps its original variable snapshot"
    );
    assert!(matches!(
        lifecycle_action(&state, &activate(1, "sandbox-b", 18811)).await,
        Err(AppError::Conflict(_))
    ));
    let b1 = source_binding;
    let k1 = first["key"].as_str().unwrap().to_owned();
    assert_eq!(k1, binding_key(SECRET, b1)?);
    let mut tx = pool.begin().await?;
    assert!(
        !admission_ready(&mut tx, thread).await?,
        "starting holds deliveries"
    );
    tx.commit().await?;
    lifecycle_action(
        &state,
        &json!({"action":"ready","threadId":thread,"generation":1}),
    )
    .await?;
    let mut tx = pool.begin().await?;
    assert!(admission_ready(&mut tx, thread).await?);
    tx.commit().await?;
    let routed = route(&state, conversation).await?.unwrap();
    assert_eq!((routed.binding, routed.key.as_str()), (b1, k1.as_str()));
    assert_eq!(routed.url, "http://127.0.0.1:18810/sandboxes/tm-contract/");

    // Walkthrough: the current generation's agent sends captioned PNGs by index; Studio
    // stores each and serves it only to thread readers, and a retake replaces its index.
    let (gen1, _) = active(&state, b1)
        .await
        .map_err(|error| anyhow::anyhow!("active binding: {error:?}"))?;
    let delivery = crate::intelligence::ExecutionContext {
        organization_id: org,
        actor_id: actor,
        initiating_actor_id: actor,
        conversation_id: Some(conversation),
        audience: vec![actor],
        project_id: Some(project),
        resource_id: Some(thread),
        policy_revision: 0,
        external_grant_id: Some(grant),
        capabilities: vec![],
    };
    let owner = crate::auth::CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let outsider = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Outsider')")
        .bind(outsider)
        .execute(pool)
        .await?;
    let outsider = crate::auth::CurrentUser {
        user_id: outsider,
        session_id: Uuid::new_v4(),
    };
    // A real PNG, padded after its end to `len` bytes, so each fill is another file.
    let png = |fill: u8, len: usize| {
        let mut bytes = crate::media::tests::png(64, 48);
        bytes.resize(len, fill);
        bytes
    };
    let shoot = |index: u64, operation: &str, bytes: &[u8]| {
        use base64::Engine;
        json!({"operationId":operation,"index":index,"kind":"image","caption":format!("Item {index}"),
            "data":base64::engine::general_purpose::STANDARD.encode(bytes)})
    };
    let before = png(1, 4096);
    let mut paired = shoot(0, "s-1", &before);
    paired["side"] = json!("before");
    let saved = super::super::screenshot::save(&state, &delivery, &gen1, &paired)
        .await
        .map_err(|error| anyhow::anyhow!("the agent sends a walkthrough item: {error:?}"))?;
    let id: Uuid = saved["screenshot"]["id"].as_str().unwrap().parse()?;
    assert_eq!(
        saved["screenshot"]["path"],
        format!("/api/v1/threads/{thread}/screenshots/{id}")
    );
    assert_eq!(
        (
            &saved["screenshot"]["side"],
            &saved["screenshot"]["caption"]
        ),
        (&json!("before"), &json!("Item 0"))
    );
    assert!(saved["screenshot"].get("object").is_none());
    let replay =
        super::super::screenshot::save(&state, &delivery, &gen1, &shoot(0, "s-1", &png(2, 4096)))
            .await?;
    assert_eq!(
        replay["screenshot"]["id"], saved["screenshot"]["id"],
        "a retry returns the stored item"
    );
    assert!(
        matches!(
            super::super::screenshot::save(&state, &delivery, &gen1, &shoot(1, "s-1", &before))
                .await,
            Err(AppError::Conflict(_))
        ),
        "one operation is one item"
    );
    for refused in [
        shoot(1, "s-3", &png(3, super::super::screenshot::MAX_BYTES + 1)),
        shoot(1, "s-3", b"GIF89a not a png"),
        shoot(8, "s-3", &before),
    ] {
        assert!(matches!(
            super::super::screenshot::save(&state, &delivery, &gen1, &refused).await,
            Err(AppError::Invalid(_))
        ));
    }
    let after = png(4, super::super::screenshot::MAX_BYTES);
    // On a pool of one connection: recording a retake never asks for a second one.
    let single = AppState {
        pool: crate::db_watch::pool_options(1)
            .connect_with(pool.connect_options().as_ref().clone())
            .await?,
        ..state.clone()
    };
    let single = AppState {
        authz: std::sync::Arc::new(state.authz.on_pool(single.pool.clone())),
        ..single
    };
    for (index, operation) in [(2, "s-4"), (1, "s-5"), (2, "s-6")] {
        super::super::screenshot::save(&single, &delivery, &gen1, &shoot(index, operation, &after))
            .await?;
    }
    let shown = status(&state, actor, org, thread).await?;
    let items: Vec<(u64, &str)> = shown["screenshots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|shot| {
            (
                shot["index"].as_u64().unwrap(),
                shot["operationId"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        items,
        [(0, "s-1"), (1, "s-5"), (2, "s-6")],
        "in index order, the retake in place of the first item at 2"
    );
    // Each item is a media item on the thread; the retake detached the item it replaced.
    let placed: Vec<(i64, String)> = sqlx::query_as(
        "SELECT a.walkthrough_index,m.state FROM media_attachments a JOIN media m ON m.id=a.media_id WHERE a.target_kind='thread' AND a.target_id=$1 AND a.source='walkthrough' AND a.generation=$2 ORDER BY a.walkthrough_index,a.attached_at",
    )
    .bind(thread.to_string())
    .bind(gen1.generation)
    .fetch_all(pool)
    .await?;
    assert_eq!(
        placed,
        [
            (0, "ready".into()),
            (1, "ready".into()),
            (2, "deleted".into()),
            (2, "ready".into())
        ],
        "the first item at 2 is deleted, the rest are ready"
    );
    let ids: Vec<Uuid> = shown["screenshots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|shot| shot["id"].as_str().unwrap().parse().unwrap())
        .collect();
    for id in &ids {
        crate::media::readable(&state, actor, *id).await?;
    }
    let events = crate::workspace::events(
        axum::extract::State(state.clone()),
        owner,
        axum::extract::Path(thread),
        axum::extract::Query(serde_json::from_value(json!({}))?),
    )
    .await?
    .0;
    let shots: Vec<&Value> = events
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["action"] == "thread.screenshot")
        .collect();
    assert_eq!(shots.len(), 4, "the history keeps a replaced item too");
    assert!(
        shots
            .iter()
            .all(|event| event["data"].get("object").is_none()),
        "the thread's events never carry the storage reference"
    );
    let fetch = |user: crate::auth::CurrentUser, shot: Uuid| {
        let state = state.clone();
        async move {
            super::super::screenshot::download(
                axum::extract::State(state),
                user,
                axum::extract::Path((thread, shot)),
            )
            .await
        }
    };
    let response = fetch(owner, id)
        .await
        .map_err(|error| anyhow::anyhow!("a thread reader fetches a screenshot: {error:?}"))?;
    assert_eq!(response.headers()["content-type"], "image/png");
    let served = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
    assert_eq!(
        served.as_ref(),
        before.as_slice(),
        "the stored bytes, exactly"
    );
    for (user, shot) in [(outsider, id), (owner, Uuid::new_v4())] {
        assert!(
            matches!(fetch(user, shot).await, Err(AppError::NotFound)),
            "a non-reader or an unknown screenshot learns nothing"
        );
    }
    // Callback verification: only the binding's derived key, for its own conversation.
    let verify = |token: String, binding: Option<Uuid>, id: Uuid| {
        let state = state.clone();
        let principal = if binding.is_some() {
            delivery_bearer.clone()
        } else {
            service_bearer.clone()
        };
        async move {
            crate::intelligence::verify_native(&state, &headers(&token, binding, &principal), id)
                .await
        }
    };
    assert_eq!(
        verify(
            assertion(&k1, org, conversation, actor, grant),
            Some(b1),
            conversation
        )
        .await?,
        Some(b1)
    );
    for other in [identity.token("runtime"), identity.token("another-agent")] {
        let request = headers(
            &assertion(&k1, org, conversation, actor, grant),
            Some(b1),
            &other,
        );
        assert!(
            crate::intelligence::verify_native(&state, &request, conversation)
                .await
                .is_err(),
            "a valid token for another principal cannot use this binding"
        );
    }
    for (token, binding, id) in [
        (
            assertion(SECRET, org, conversation, actor, grant),
            Some(b1),
            conversation,
        ),
        (
            assertion(SECRET, org, conversation, actor, grant),
            None,
            conversation,
        ),
        (
            assertion(&k1, org, conversation, Uuid::new_v4(), grant),
            Some(b1),
            conversation,
        ),
        (
            assertion(&k1, org, unplaced_conversation, actor, grant),
            Some(b1),
            unplaced_conversation,
        ),
        (
            assertion(&k1, org, conversation, actor, grant),
            Some(Uuid::new_v4()),
            conversation,
        ),
    ] {
        assert!(verify(token, binding, id).await.is_err());
    }
    assert_eq!(
        verify(
            assertion(SECRET, org, unplaced_conversation, actor, grant),
            None,
            unplaced_conversation
        )
        .await?,
        None,
        "host-placed work keeps the service path"
    );

    let previewed = preview::Thread {
        org,
        actor,
        project,
        thread,
        conversation,
        grant,
        binding: b1,
    };
    // Each part runs as its own task: polled inside this long test, the stack runs out.
    let runner = tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { preview::declared(&state, &pool, &previewed).await }
    })
    .await??;

    // Suspension: the minion requests; System observes quiescence; the owner acknowledges.
    let (binding, _) = active(&state, b1).await?;
    let checkpoint = "a".repeat(64);
    let request =
        json!({"operationId":"minion-suspend-1","generation":1,"draftCheckpoint":checkpoint});
    let mut tx = pool.begin().await?;
    assert!(matches!(
        request_suspension(
            &mut tx,
            &binding,
            &json!({"operationId":"minion-suspend-1","generation":2,"draftCheckpoint":checkpoint})
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    request_suspension(&mut tx, &binding, &request).await?;
    request_suspension(&mut tx, &binding, &request).await?;
    let asked: String =
        sqlx::query_scalar("SELECT phase FROM team_delivery_environments WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(&mut *tx)
            .await?;
    assert_eq!(
        asked, "suspend_requested",
        "no preview in use: promoted at once"
    );
    assert!(matches!(
        request_suspension(&mut tx, &binding, &json!({"operationId":"minion-suspend-1","generation":1,"draftCheckpoint":"b".repeat(64)})).await,
        Err(AppError::Conflict(_))
    ));
    tx.commit().await?;
    let ack = json!({"action":"acknowledge","threadId":thread,"generation":1});
    assert!(matches!(
        lifecycle_action(&state, &ack).await,
        Err(AppError::Conflict(_))
    ));
    // Quiescence is observed from harness history by reconcile_one in the live path.
    sqlx::query("UPDATE team_delivery_environments SET phase='quiesced' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    assert_eq!(desired_of(&state, thread).await?, wants("stop", "quiesced"));
    lifecycle_action(&state, &ack).await?;
    assert!(
        active(&state, b1).await.is_err(),
        "acknowledged key is revoked"
    );
    assert!(route(&state, conversation).await.is_err());
    sqlx::query("UPDATE team_work SET workspace_observation=$2 WHERE thread_id=$1")
        .bind(thread)
        .bind(json!({"sessionId":"minion-session","provider":"openshell","sandboxId":"sandbox-a","generation":1,"phase":"suspending","draftCheckpoint":null}))
        .execute(pool)
        .await?;
    let stopped =
        json!({"action":"stopped","threadId":thread,"generation":1,"sandboxId":"sandbox-a"});
    assert!(
        lifecycle_action(
            &state,
            &json!({"action":"stopped","threadId":thread,"generation":1,"sandboxId":"sandbox-b"})
        )
        .await
        .is_err()
    );
    lifecycle_action(&state, &stopped).await?;
    let observed: Value =
        sqlx::query_scalar("SELECT workspace_observation FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    assert_eq!(observed["phase"], "suspended");
    assert_eq!(observed["draftCheckpoint"], checkpoint);

    // Stored status leaves it asleep until a delivery records one wake request.
    status(&state, actor, org, thread).await?;
    assert_eq!(
        desired_of(&state, thread).await?,
        wants("stop", "suspended"),
        "a planned suspension stays stopped"
    );
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { preview::woken(&state, &pool, &previewed, runner).await }
    })
    .await??;
    for _ in 0..2 {
        let mut tx = pool.begin().await?;
        assert!(!admission_ready(&mut tx, thread).await?);
        tx.commit().await?;
    }
    assert_eq!(desired_of(&state, thread).await?, wants("run", "suspended"));

    // Concurrent owners: one advances the generation; stale and racing owners conflict.
    let (second, third) = (
        activate(2, "sandbox-a", 18812),
        activate(3, "sandbox-a", 18813),
    );
    let (a, b) = tokio::join!(
        lifecycle_action(&state, &second),
        lifecycle_action(&state, &third),
    );
    assert!(a.is_ok() != b.is_ok(), "exactly one wake owner");
    let winner = a.or(b)?;
    let generation = winner["generation"].as_i64().unwrap();
    assert!(
        lifecycle_action(&state, &activate(1, "sandbox-a", 18814))
            .await
            .is_err()
    );
    assert!(matches!(
        lifecycle_action(
            &state,
            &activate(generation + 1, "sandbox-replacement", 18815)
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let b2: Uuid = serde_json::from_value(winner["bindingId"].clone())?;
    assert_eq!(
        winner["projectVariables"]["values"]["DELIVERY_REGION"],
        "preview-second"
    );
    assert_eq!(winner["projectVariables"]["environment"], "preview");
    crate::identity_fixture::bind_token(pool, &delivery_bearer, b2).await?;
    assert_ne!(b1, b2);
    tokio::spawn({
        let (state, winner) = (state.clone(), winner.clone());
        async move { preview::restored(&state, &previewed, runner, &winner).await }
    })
    .await??;
    assert!(
        verify(
            assertion(&k1, org, conversation, actor, grant),
            Some(b1),
            conversation
        )
        .await
        .is_err(),
        "old generation fenced"
    );
    let k2 = winner["key"].as_str().unwrap().to_owned();
    assert_eq!(
        verify(
            assertion(&k2, org, conversation, actor, grant),
            Some(b2),
            conversation
        )
        .await?,
        Some(b2)
    );
    // Through the real router: an active minion key keeps delivery reads and
    // cannot perform Chief operations (ADR 0006).
    let app = crate::router(state.clone());
    for (capability, expected) in [
        ("team.get", axum::http::StatusCode::OK),
        ("knowledge.publish", axum::http::StatusCode::FORBIDDEN),
        ("workspace.create_thread", axum::http::StatusCode::FORBIDDEN),
        ("workspace.edit_document", axum::http::StatusCode::FORBIDDEN),
    ] {
        use tower::ServiceExt;
        let request = axum::http::Request::post(format!(
            "/internal/agent/conversations/{conversation}/operations"
        ))
        .header("content-type", "application/json")
        .header(
            "x-adam-tool-assertion",
            assertion(&k2, org, conversation, actor, grant),
        )
        .header("authorization", format!("Bearer {delivery_bearer}"))
        .header(BINDING_HEADER, b2.to_string())
        .body(axum::body::Body::from(
            json!({"capability":capability,"arguments":{}}).to_string(),
        ))?;
        let response = tokio::spawn({
            let app = app.clone();
            async move { app.oneshot(request).await }
        })
        .await??;
        assert_eq!(response.status(), expected, "{capability}");
    }
    tokio::spawn({
        let (state, generation, key, bearer) = (
            state.clone(),
            winner["generation"].clone(),
            k2.clone(),
            delivery_bearer.clone(),
        );
        let outsider = outsider.user_id;
        async move {
            screenshot::without_a_pull_request(
                &state,
                org,
                thread,
                conversation,
                actor,
                grant,
                outsider,
                b2,
                &generation,
                (&key, &bearer),
            )
            .await
        }
    })
    .await??;
    tokio::spawn({
        let (state, pool, k1, winner, bearer) = (
            state.clone(),
            pool.clone(),
            k1.clone(),
            winner.clone(),
            delivery_bearer.clone(),
        );
        async move {
            preview::runtime_after_wake(&state, &pool, &previewed, &k1, &winner, &bearer).await?;
            resumed::context_after_replacement(&state, &pool, &previewed, &k1, &winner, &bearer)
                .await
        }
    })
    .await??;
    // A self-hosted install (no hosted transport) offers the built-in coding session on the
    // thread's model (the Discovery choice).
    let desired = Box::pin(environment(&state, thread))
        .await?
        .expect("thread environment");
    assert_eq!(desired["hostedCoding"], json!(true));
    let revision = desired["providerRevision"].as_i64().unwrap();
    tokio::spawn({
        let (state, key, bearer) = (state.clone(), k2.clone(), delivery_bearer.clone());
        async move {
            model::exercise(&state, org, conversation, actor, grant, b2, (&key, &bearer)).await
        }
    })
    .await??;
    // `model::exercise` configured brokered Vertex: the hosted transport with a binding, which
    // offers it too, so the flag stays and raises no needless provider refresh.
    let desired = Box::pin(environment(&state, thread))
        .await?
        .expect("thread environment");
    assert_eq!(desired["hostedCoding"], json!(true));
    assert_eq!(desired["providerRevision"], json!(revision));
    // The off-switch flips at a restart: off, then on again, each one refresh. The owner
    // applies the flag to a running sandbox only on a provider refresh.
    unsafe { std::env::set_var("STUDIO_HOSTED_CODING", "0") };
    for _ in 0..2 {
        let off = Box::pin(environment(&state, thread))
            .await?
            .expect("thread environment");
        assert_eq!(off["hostedCoding"], json!(false));
        assert_eq!(off["providerRevision"], json!(revision + 1));
    }
    unsafe { std::env::set_var("STUDIO_HOSTED_CODING", "1") };
    let on = Box::pin(environment(&state, thread))
        .await?
        .expect("thread environment");
    assert_eq!(on["hostedCoding"], json!(true));
    assert_eq!(on["providerRevision"], json!(revision + 2));
    let generation2 = winner["generation"].as_i64().unwrap();
    let coding = |args: Value| {
        use tower::ServiceExt;
        let app = app.clone();
        let token = assertion(&k2, org, conversation, actor, grant);
        let delivery_bearer = delivery_bearer.clone();
        async move {
            tokio::spawn(async move {
                app.oneshot(
                    axum::http::Request::post(format!(
                        "/internal/agent/conversations/{conversation}/operations"
                    ))
                    .header("content-type", "application/json")
                    .header("x-adam-tool-assertion", token)
                    .header("authorization", format!("Bearer {delivery_bearer}"))
                    .header(BINDING_HEADER, b2.to_string())
                    .body(axum::body::Body::from(
                        json!({"capability":"team.coding","arguments":args}).to_string(),
                    ))
                    .unwrap(),
                )
                .await
                .unwrap()
                .status()
            })
            .await
            .unwrap()
        }
    };
    let base = json!({"operationId":"code-start-1","attemptId":"att-1","harness":"claude",
        "nativeSessionId":"s-1","turn":1,"state":"running","generation":generation2});
    assert_eq!(coding(base.clone()).await, axum::http::StatusCode::OK);
    assert_eq!(
        coding(base.clone()).await,
        axum::http::StatusCode::OK,
        "replay"
    );
    let mut changed = base.clone();
    changed["nativeSessionId"] = json!("s-other");
    assert_eq!(coding(changed).await, axum::http::StatusCode::CONFLICT);
    let mut other = base.clone();
    other["attemptId"] = json!("att-2");
    assert_eq!(
        coding(other).await,
        axum::http::StatusCode::CONFLICT,
        "operation names one attempt"
    );
    let mut stale = base.clone();
    stale["generation"] = json!(1);
    assert_eq!(coding(stale).await, axum::http::StatusCode::CONFLICT);
    // The built-in coding session reports as harness `native`; an unknown harness is refused
    // here and by the table's check.
    let mut native = base.clone();
    native["operationId"] = json!("code-start-native");
    native["attemptId"] = json!("att-native");
    native["harness"] = json!("native");
    native["nativeSessionId"] = json!("s-native");
    native["state"] = json!("idle");
    assert_eq!(coding(native).await, axum::http::StatusCode::OK);
    let mut unknown = base.clone();
    unknown["operationId"] = json!("code-start-unknown");
    unknown["attemptId"] = json!("att-unknown");
    unknown["harness"] = json!("gemini");
    assert_eq!(coding(unknown).await, axum::http::StatusCode::BAD_REQUEST);
    let row = |harness: &'static str| {
        sqlx::query("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,turn,state,generation,member_id) VALUES($1,'sql-'||$4,$4,1,'idle',$2,$3)")
            .bind(thread).bind(generation2).bind(actor).bind(harness).execute(pool)
    };
    row("native").await?;
    assert!(
        row("gemini").await.is_err(),
        "the harness check refuses an unknown harness"
    );
    let shown = status(&state, actor, org, thread).await?;
    assert_eq!(shown["codingAttempts"][0]["nativeSessionId"], "s-1");
    assert_eq!(shown["codingAttempts"][1]["harness"], "native");
    // Code checkpoints: the current generation uploads parts and commits them.
    let checkpoint = |args: Value| {
        use tower::ServiceExt;
        let app = app.clone();
        let token = assertion(&k2, org, conversation, actor, grant);
        let delivery_bearer = delivery_bearer.clone();
        async move {
            tokio::spawn(async move {
                let response = app
                    .oneshot(
                        axum::http::Request::post(format!(
                            "/internal/agent/conversations/{conversation}/operations"
                        ))
                        .header("content-type", "application/json")
                        .header("x-adam-tool-assertion", token)
                        .header("authorization", format!("Bearer {delivery_bearer}"))
                        .header(BINDING_HEADER, b2.to_string())
                        .body(axum::body::Body::from(
                            json!({"capability":"team.code_checkpoint","arguments":args})
                                .to_string(),
                        ))
                        .unwrap(),
                    )
                    .await
                    .unwrap();
                let code = response.status();
                let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                    .await
                    .unwrap();
                (
                    code,
                    serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null),
                )
            })
            .await
            .unwrap()
        }
    };
    let archive: Vec<u8> = (0..1024 * 1024 + 4096)
        .map(|i: u32| (i % 251) as u8)
        .collect();
    let digest = hex::encode(Sha256::digest(&archive));
    let chunks: Vec<&[u8]> = archive.chunks(1024 * 1024).collect();
    let part = |index: usize, data: &[u8]| {
        use base64::Engine;
        json!({"action":"part","generation":generation2,"digest":digest,"index":index,
            "count":chunks.len(),"sha256":hex::encode(Sha256::digest(data)),
            "data":base64::engine::general_purpose::STANDARD.encode(data)})
    };
    let commit = json!({"action":"commit","generation":generation2,"digest":digest,
        "size":archive.len(),"count":chunks.len(),
        "repositories":[{"dir":"repos/web","head":{"branch":"system/t-fix","commit":null}}]});
    let (early, _) = checkpoint(commit.clone()).await;
    assert_eq!(
        early,
        axum::http::StatusCode::CONFLICT,
        "parts must precede the commit"
    );
    let mut tampered = part(0, chunks[0]);
    tampered["sha256"] = json!("0".repeat(64));
    assert_eq!(
        checkpoint(tampered).await.0,
        axum::http::StatusCode::BAD_REQUEST
    );
    let mut stale = part(0, chunks[0]);
    stale["generation"] = json!(1);
    assert_eq!(checkpoint(stale).await.0, axum::http::StatusCode::CONFLICT);
    for (index, data) in chunks.iter().enumerate() {
        let (code, body) = checkpoint(part(index, data)).await;
        assert_eq!(code, axum::http::StatusCode::OK, "{body}");
    }
    let (code, replay) = checkpoint(part(0, chunks[0])).await;
    assert_eq!(
        (code, replay["replayed"].clone()),
        (axum::http::StatusCode::OK, json!(true))
    );
    let mut wrong_size = commit.clone();
    wrong_size["size"] = json!(archive.len() - 1);
    assert_eq!(
        checkpoint(wrong_size).await.0,
        axum::http::StatusCode::CONFLICT
    );
    let (code, saved) = checkpoint(commit.clone()).await;
    assert_eq!(code, axum::http::StatusCode::OK, "{saved}");
    // Cross-thread reads require source visibility and matching project scope.
    // This transport fixture uses an app-only manifest; archive restoration is
    // exercised by the agent's real Git-bundle tests.
    let mut app_commit = commit.clone();
    app_commit["repositories"] = json!([{"dir":"app"}]);
    assert_eq!(checkpoint(app_commit).await.0, axum::http::StatusCode::OK);
    let mut restore_context =
        crate::intelligence::browser_context(&state, actor, org, Some(unplaced)).await?;
    restore_context.conversation_id = Some(unplaced_conversation);
    restore_context.project_id = Some(project);
    let request = json!({"checkpointId":saved["checkpointId"]});
    let metadata =
        super::code_checkpoint::read_for_restore(&state, &restore_context, unplaced, &request)
            .await?;
    assert_eq!(metadata["sourceThreadId"], json!(thread));
    let bytes = super::code_checkpoint::read_for_restore(
        &state,
        &restore_context,
        unplaced,
        &json!({"checkpointId":saved["checkpointId"],"part":0}),
    )
    .await?;
    assert_eq!(bytes["sha256"], part(0, chunks[0])["sha256"]);
    restore_context.project_id = Some(Uuid::new_v4());
    assert!(
        super::code_checkpoint::read_for_restore(&state, &restore_context, unplaced, &request)
            .await
            .is_err()
    );
    restore_context.project_id = Some(project);
    restore_context.audience.push(Uuid::new_v4());
    assert!(
        super::code_checkpoint::read_for_restore(&state, &restore_context, unplaced, &request)
            .await
            .is_err()
    );
    restore_context.audience.pop();
    assert_eq!(
        checkpoint(commit.clone()).await.0,
        axum::http::StatusCode::OK
    );
    assert!(
        super::code_checkpoint::read_for_restore(&state, &restore_context, unplaced, &request)
            .await
            .is_err(),
        "unmapped repository directories cannot be downloaded"
    );
    // A re-commit of a committed digest only records the capture time: it does not
    // list or read the parts again (a corrupted part receipt would refuse a first commit).
    sqlx::query("UPDATE team_code_checkpoints SET created_at=now()-interval '1 hour' WHERE thread_id=$1 AND digest=$2")
        .bind(thread).bind(&digest).execute(pool).await?;
    sqlx::query("UPDATE team_code_checkpoint_parts SET size=size-1 WHERE thread_id=$1 AND digest=$2 AND part=0")
        .bind(thread).bind(&digest).execute(pool).await?;
    let (code, again) = checkpoint(commit.clone()).await;
    assert_eq!(code, axum::http::StatusCode::OK, "{again}");
    sqlx::query("UPDATE team_code_checkpoint_parts SET size=size+1 WHERE thread_id=$1 AND digest=$2 AND part=0")
        .bind(thread).bind(&digest).execute(pool).await?;
    assert_eq!(
        again["checkpointId"], saved["checkpointId"],
        "one checkpoint per digest"
    );
    let recaptured: bool = sqlx::query_scalar("SELECT created_at>now()-interval '1 minute' FROM team_code_checkpoints WHERE thread_id=$1 AND digest=$2")
        .bind(thread).bind(&digest).fetch_one(pool).await?;
    assert!(recaptured, "a re-commit advances the capture time");
    // The same sandbox, booting again, keeps its newer files: nothing to restore.
    let mut tx = pool.begin().await?;
    assert!(
        super::code_checkpoint::for_sandbox(&mut tx, thread, "sandbox-a")
            .await?
            .is_null()
    );
    tx.commit().await?;
    // Provider loss: key revoked, delivery held, no fallback route.
    lifecycle_action(&state, &json!({"action":"lost","threadId":thread,"generation":generation2,"reason":"sandbox deleted outside System"})).await?;
    assert!(active(&state, b2).await.is_err());
    assert!(route(&state, conversation).await.is_err());
    let mut tx = pool.begin().await?;
    assert!(!admission_ready(&mut tx, thread).await?);
    tx.commit().await?;
    assert_ne!(
        status(&state, actor, org, thread).await?["state"],
        "blocked",
        "a loss never holds the work for manual repair"
    );
    assert_eq!(
        desired_of(&state, thread).await?,
        wants("run", "lost"),
        "a lost environment wants its next generation"
    );
    assert!(
        matches!(
            lifecycle_action(&state, &json!({"action":"lost","threadId":thread,"generation":generation2,"reason":"again"})).await,
            Err(AppError::Conflict(_))
        ),
        "loss recorded once"
    );

    // ADR 0010: a provider-confirmed loss requests exactly one replacement
    // generation with a new sandbox, fences the old one and queues a continuation.
    let mut tx = pool.begin().await?;
    place_in_tx(&mut tx, unplaced).await?;
    tx.commit().await?;
    let replace_activate = |generation: i64, sandbox: &str, port: u16| {
        json!({"action":"activate","threadId":unplaced,"generation":generation,"sandboxId":sandbox,"disk":{"origin":"empty"},
            "sandboxName":"tm-replaced","routeUrl":format!("http://127.0.0.1:{port}/sandboxes/tm-replaced/")})
    };
    let original = lifecycle_action(&state, &replace_activate(1, "sandbox-r1", 18830)).await?;
    lifecycle_action(
        &state,
        &json!({"action":"ready","threadId":unplaced,"generation":1}),
    )
    .await?;
    let original_binding: Uuid = serde_json::from_value(original["bindingId"].clone())?;
    // The lost generation was running and had asked an unanswered question.
    sqlx::query("UPDATE team_work SET state='running' WHERE thread_id=$1")
        .bind(unplaced)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'q-lost','Which region ships first?',$3)")
        .bind(Uuid::new_v4())
        .bind(unplaced)
        .bind(actor)
        .execute(pool)
        .await?;
    // A coding session was writing; its code was last checkpointed 30 s before the
    // loss, and validation ran in the lost generation.
    let (before, _) = active(&state, original_binding).await?;
    let lost_checkpoint = Uuid::new_v4();
    sqlx::query("INSERT INTO team_code_checkpoints(id,thread_id,digest,size,parts,generation,sandbox_id,repositories,created_at) VALUES($1,$2,$3,1,1,1,'sandbox-r1','[]',now()-interval '30 seconds')")
        .bind(lost_checkpoint).bind(unplaced).bind("c".repeat(64)).execute(pool).await?;
    sqlx::query("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,turn,state,generation,member_id) VALUES($1,'att-r1','claude',1,'running',1,$2)")
        .bind(unplaced).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO team_validation_runs(thread_id,operation_id,generation,member_id,command,exit_code,revisions,environment,started_at,finished_at) VALUES($1,'check-before-loss',1,$2,'[\"pytest\"]',0,'{\"/sandbox/app\":{}}','{}',now(),now())")
        .bind(unplaced).bind(actor).execute(pool).await?;
    let lost = lifecycle_action(
        &state,
        &json!({"action":"lost","threadId":unplaced,"generation":1,
        "reason":"provider confirmed the sandbox is missing"}),
    )
    .await?;
    assert_eq!(lost["lost"], json!(true));
    assert!(
        active(&state, original_binding).await.is_err(),
        "lost key revoked"
    );
    let duplicate = lifecycle_action(
        &state,
        &json!({"action":"lost","threadId":unplaced,"generation":1,
        "reason":"again"}),
    )
    .await;
    assert!(
        matches!(duplicate, Err(AppError::Conflict(_))),
        "loss recorded once"
    );
    assert_ne!(
        status(&state, actor, org, unplaced).await?["state"],
        "blocked"
    );
    let work = environment(&state, unplaced)
        .await?
        .expect("replacement requested");
    assert_eq!(
        (work["want"].as_str(), work["phase"].as_str()),
        (Some("run"), Some("lost"))
    );
    assert_eq!(work["sandboxId"], "sandbox-r1");
    assert_eq!(work["generation"], 1);
    assert!(
        lifecycle_action(&state, &replace_activate(1, "sandbox-r2", 18831))
            .await
            .is_err(),
        "stale generation refused"
    );
    let replaced = lifecycle_action(&state, &replace_activate(2, "sandbox-r2", 18831)).await?;
    assert_eq!(
        replaced["conversationId"],
        json!(unplaced_conversation),
        "same conversation"
    );
    let lost_attempt: String = sqlx::query_scalar(
        "SELECT state FROM team_coding_attempts WHERE thread_id=$1 AND attempt_id='att-r1'",
    )
    .bind(unplaced)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        lost_attempt, "interrupted",
        "the lost generation's coding session no longer blocks completion"
    );
    let replay = lifecycle_action(&state, &replace_activate(2, "sandbox-r2", 18831)).await?;
    assert_eq!(
        replay["bindingId"], replaced["bindingId"],
        "replacement replay"
    );
    assert!(
        matches!(
            lifecycle_action(&state, &replace_activate(3, "sandbox-r3", 18832)).await,
            Err(AppError::Conflict(_))
        ),
        "one replacement owner"
    );
    let continuation: Vec<String> = sqlx::query_scalar(
        "SELECT text FROM team_deliveries WHERE thread_id=$1 AND recovery_generation IS NOT NULL",
    )
    .bind(unplaced)
    .fetch_all(pool)
    .await?;
    assert_eq!(continuation.len(), 1, "one continuation per replacement");
    assert!(
        continuation[0].contains("sandbox-r1")
            && continuation[0].contains("restored from the code checkpoint")
            && continuation[0].contains("within the agreed 120s bound")
            && continuation[0].contains("Which region ships first?"),
        "{}",
        continuation[0]
    );
    // RECOVER-01: the capture window is measured against the bound and reported.
    let shown = status(&state, actor, org, unplaced).await?;
    let recovery = &shown["recovery"];
    assert_eq!(
        (
            &recovery["generation"],
            &recovery["lostGeneration"],
            &recovery["restarted"],
            &recovery["checkpointId"],
            &recovery["captureBoundSeconds"],
            &recovery["withinBound"],
            &recovery["reconciledAt"],
        ),
        (
            &json!(2),
            &json!(1),
            &json!(false),
            &json!(lost_checkpoint),
            &json!(120),
            &json!(true),
            &Value::Null
        ),
        "{recovery}"
    );
    let window = recovery["captureWindowSeconds"].as_i64().unwrap();
    assert!((30..=40).contains(&window), "{recovery}");
    assert_eq!(
        shown["validationRuns"][0]["operationId"], "check-before-loss",
        "the lost generation's validation stays readable evidence"
    );
    // The same principal continues with a fresh binding and the same grant; the
    // lost binding's key stays refused.
    let replaced_binding: Uuid = serde_json::from_value(replaced["bindingId"].clone())?;
    assert_ne!(replaced_binding, original_binding);
    assert_eq!(replaced["agentPrincipal"], original["agentPrincipal"]);
    let (after, key) = active(&state, replaced_binding).await?;
    assert_eq!(
        (after.actor, after.grant, after.org, after.conversation),
        (before.actor, before.grant, before.org, before.conversation)
    );
    assert_ne!(key, binding_key(SECRET, original_binding)?);
    assert!(active(&state, original_binding).await.is_err());
    assert_eq!(
        status(&state, actor, org, unplaced).await?["state"],
        "queued",
        "replaced work is queued for its continuation"
    );
    assert_eq!(
        desired_of(&state, unplaced).await?,
        wants("run", "starting"),
        "the replacement is starting, no longer lost"
    );
    lifecycle_action(
        &state,
        &json!({"action":"ready","threadId":unplaced,"generation":2}),
    )
    .await?;
    let mut tx = pool.begin().await?;
    assert!(
        admission_ready(&mut tx, unplaced).await?,
        "deliveries resume on the replacement"
    );
    tx.commit().await?;
    assert!(
        status(&state, actor, org, unplaced).await?["progress"]
            .as_str()
            .unwrap()
            .contains("restored from the code checkpoint saved at"),
        "progress reports the checkpoint that restored the files"
    );
    // A sandbox stopped outside System: a report for a planned suspension is
    // refused; an unexpected one restarts the same sandbox as the next
    // generation with its files kept.
    let stopped = json!({"action":"lost","threadId":unplaced,"generation":2,
        "reason":"sandbox stopped outside System"});
    sqlx::query("UPDATE team_delivery_environments SET phase='suspended' WHERE thread_id=$1")
        .bind(unplaced)
        .execute(pool)
        .await?;
    assert!(
        matches!(
            lifecycle_action(&state, &stopped).await,
            Err(AppError::Conflict(_))
        ),
        "System does not want a suspended environment serving"
    );
    sqlx::query("UPDATE team_delivery_environments SET phase='active' WHERE thread_id=$1")
        .bind(unplaced)
        .execute(pool)
        .await?;
    assert_eq!(
        lifecycle_action(&state, &stopped).await?["lost"],
        json!(true)
    );
    // A delivery that spent its budget on the stopped generation is retried anew.
    let spent = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state,attempts,failure_code) VALUES($1,$2,'Ship the EU region first.','exhausted',5,'transport_unavailable')")
        .bind(spent)
        .bind(unplaced)
        .execute(pool)
        .await?;
    lifecycle_action(&state, &replace_activate(3, "sandbox-r2", 18831)).await?;
    let retried: (String, i32) =
        sqlx::query_as("SELECT state,retry_after_attempt FROM team_deliveries WHERE id=$1")
            .bind(spent)
            .fetch_one(pool)
            .await?;
    assert_eq!(retried, ("queued".to_owned(), 5), "fresh retry budget");
    // The replacement's continuation was never sent: the restart's continuation
    // supersedes it and still carries its restore instruction.
    let superseded: (String, Option<String>) = sqlx::query_as(
        "SELECT state,failure_code FROM team_deliveries WHERE thread_id=$1 AND recovery_generation=2",
    )
    .bind(unplaced)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        superseded,
        ("withdrawn".to_owned(), Some("superseded".to_owned())),
        "one unsent continuation at a time"
    );
    let restart: String = sqlx::query_scalar(
        "SELECT text FROM team_deliveries WHERE thread_id=$1 AND recovery_generation=3",
    )
    .bind(unplaced)
    .fetch_one(pool)
    .await?;
    assert!(
        restart.contains("restarted in place")
            && restart.contains("files are kept")
            && restart.contains("restored from the code checkpoint")
            && restart.contains("restore.json")
            && restart.contains("also covers the earlier loss of generation 1.")
            && restart.contains("within the agreed 120s bound")
            && !restart.contains("Capture window: 0s"),
        "{restart}"
    );
    assert!(
        status(&state, actor, org, unplaced).await?["progress"]
            .as_str()
            .unwrap()
            .contains("files were kept")
    );
    // The restart kept its files, but the replacement before it was never told: the
    // recovery reports that replacement's restore and window too, as the notice does.
    let restarted = &status(&state, actor, org, unplaced).await?["recovery"];
    assert_eq!(
        (
            &restarted["generation"],
            &restarted["restarted"],
            &restarted["replaces"],
            &restarted["filesLost"],
            &restarted["withinBound"],
            &restarted["checkpointId"]
        ),
        (
            &json!(3),
            &json!(true),
            &json!([1]),
            &json!(false),
            &json!(true),
            &json!(lost_checkpoint)
        ),
        "{restarted}"
    );
    assert!(
        restarted["captureWindowSeconds"]
            .as_i64()
            .is_some_and(|w| w > 0),
        "the replacement's window, not the restart's 0s: {restarted}"
    );
    // Coding wrote for ten minutes after the last checkpoint: over the bound.
    sqlx::query(
        "UPDATE team_code_checkpoints SET created_at=now()-interval '10 minutes' WHERE id=$1",
    )
    .bind(lost_checkpoint)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,turn,state,generation,member_id) VALUES($1,'att-r3','claude',1,'running',3,$2)")
        .bind(unplaced).bind(actor).execute(pool).await?;
    // A wake whose sandbox is gone continues on a new one, with a continuation
    // instead of a dead end.
    sqlx::query("UPDATE team_delivery_environments SET phase='suspended',wake_requested_at=now() WHERE thread_id=$1")
        .bind(unplaced)
        .execute(pool)
        .await?;
    assert_eq!(
        desired_of(&state, unplaced).await?,
        wants("run", "suspended")
    );
    lifecycle_action(&state, &replace_activate(4, "sandbox-r4", 18831)).await?;
    let woke: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM team_deliveries WHERE thread_id=$1 AND recovery_generation=4",
    )
    .bind(unplaced)
    .fetch_one(pool)
    .await?;
    assert_eq!(woke, 1, "one continuation for the new sandbox");
    let over = &status(&state, actor, org, unplaced).await?["recovery"];
    assert!(
        over["generation"] == 4
            && over["withinBound"] == false
            && over["captureWindowSeconds"].as_i64() >= Some(600),
        "an exceeded window is reported, not hidden: {over}"
    );
    let text: String = sqlx::query_scalar(
        "SELECT text FROM team_deliveries WHERE thread_id=$1 AND recovery_generation=4",
    )
    .bind(unplaced)
    .fetch_one(pool)
    .await?;
    assert!(text.contains("over the agreed 120s bound"), "{text}");
    // Team workspace (ADR 0006): one binding serves the project's Chief conversations.
    let chief = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'conversation',$4)")
        .bind(chief).bind(org).bind(project).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,'chief','chief-session','system-agent')")
        .bind(chief).bind(org).bind(project).bind(actor).execute(pool).await?;
    let chief_token = |key: &str, subject: &str| {
        let now = chrono::Utc::now().timestamp() as u64;
        crate::identity_fixture::proof_as(&json!({"iss":"adam","aud":"studio-tools","sub":format!("studio:{org}:{chief}"),"iat":now,"exp":now+60,
                "organization_id":org,"conversation_id":chief,"actor_id":actor,"session_id":"chief-session"}), key.as_bytes(), subject,
        )
        .unwrap()
    };
    assert!(
        crate::intelligence::verify_native(
            &state,
            &headers(&chief_token(SECRET, "runtime"), None, &service_bearer),
            chief
        )
        .await
        .is_ok(),
        "unplaced Chief keeps the host path"
    );
    // Studio's sweep requests every project's workspace once; nothing else calls it.
    assert_eq!(crate::team_work::workspace::ensure_all(&state).await?, 1);
    assert_eq!(crate::team_work::workspace::ensure_all(&state).await?, 0);
    lifecycle_action(
        &state,
        &json!({"action":"workspace_ensure","projectId":project}),
    )
    .await?; // The owner action stays idempotent.
    let chief_subject: String = sqlx::query_scalar("SELECT p.subject FROM agent_principals p JOIN team_workspaces w ON w.agent_principal_id=p.id WHERE w.project_id=$1").bind(project).fetch_one(pool).await?;
    let chief_bearer = identity.token(&chief_subject);
    assert_eq!(
        desired_of(&state, project).await?,
        wants("run", "requested")
    );
    assert!(
        route(&state, chief).await.is_ok()
            && crate::team_work::workspace::route(&state, chief)
                .await
                .is_err(),
        "no host fallback while starting"
    );
    let failure = json!({"action":"workspace_start_status","projectId":project,"generation":0,
        "phase":"requested","status":"failed","failureClass":"capacity","nextAttemptAt":"2099-01-01T00:00:00Z"});
    lifecycle_action(&state, &failure).await?;
    let refused = crate::team_work::workspace::route(&state, chief)
        .await
        .err()
        .unwrap();
    assert!(
        crate::team_work::workspace::is_starting(&refused),
        "{refused}"
    );
    assert_eq!(refused.to_string(), crate::team_work::workspace::NO_SPACE);
    assert_eq!(
        refused.into_response().status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        desired_of(&state, project).await?,
        wants("run", "requested")
    );
    for stale in [
        json!({"generation":1,"phase":"requested"}),
        json!({"generation":0,"phase":"lost"}),
    ] {
        let mut report = failure.clone();
        report["generation"] = stale["generation"].clone();
        report["phase"] = stale["phase"].clone();
        assert!(matches!(
            lifecycle_action(&state, &report).await,
            Err(AppError::Conflict(_))
        ));
    }
    let mut unsafe_report = failure.clone();
    unsafe_report["failureClass"] = json!("raw provider diagnostic");
    assert!(matches!(
        lifecycle_action(&state, &unsafe_report).await,
        Err(AppError::Invalid(_))
    ));
    lifecycle_action(
        &state,
        &json!({"action":"workspace_start_status","projectId":project,
        "generation":0,"phase":"requested","status":"starting"}),
    )
    .await?;
    let cleared = crate::team_work::workspace::route(&state, chief)
        .await
        .err()
        .unwrap();
    assert_eq!(
        cleared.into_response().status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    let mut parked = failure.clone();
    parked["nextAttemptAt"] = Value::Null;
    lifecycle_action(&state, &parked).await?;
    let parked_error = crate::team_work::workspace::route(&state, chief)
        .await
        .err()
        .unwrap();
    assert!(
        parked_error.to_string().contains("admin of this instance"),
        "{parked_error}"
    );
    let ws = lifecycle_action(&state, &json!({"action":"workspace_activate","projectId":project,"generation":1,"sandboxId":"ws-a","sandboxName":"tw-a","routeUrl":"http://127.0.0.1:18820/sandboxes/tw-a/"})).await?;
    lifecycle_action(
        &state,
        &json!({"action":"workspace_ready","projectId":project,"generation":1}),
    )
    .await?;
    let start_failure: (Option<String>, Option<chrono::DateTime<chrono::Utc>>) = sqlx::query_as(
        "SELECT start_failure_class,start_retry_at FROM team_workspaces WHERE project_id=$1",
    )
    .bind(project)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        start_failure,
        (None, None),
        "activation and readiness clear the failure"
    );
    assert!(matches!(
        lifecycle_action(&state, &parked).await,
        Err(AppError::Conflict(_))
    ));
    let wb: Uuid = serde_json::from_value(ws["bindingId"].clone())?;
    crate::identity_fixture::bind_token(pool, &chief_bearer, wb).await?;
    let wk = ws["key"].as_str().unwrap().to_owned();
    assert_eq!(
        crate::team_work::workspace::route(&state, chief)
            .await?
            .unwrap()
            .binding,
        wb
    );
    assert!(
        crate::team_work::workspace::route(&state, conversation)
            .await?
            .is_none(),
        "thread work never routes to Chief's workspace"
    );
    assert!(
        crate::intelligence::verify_native(
            &state,
            &headers(&chief_token(&wk, &chief_subject), Some(wb), &chief_bearer),
            chief
        )
        .await
        .is_ok()
    );
    assert!(
        crate::intelligence::verify_native(
            &state,
            &headers(&chief_token(SECRET, "runtime"), None, &service_bearer),
            chief
        )
        .await
        .is_err(),
        "placed Chief rejects the service secret"
    );
    assert!(
        crate::intelligence::verify_native(
            &state,
            &headers(
                &assertion(&wk, org, conversation, actor, grant),
                Some(wb),
                &chief_bearer
            ),
            conversation
        )
        .await
        .is_err(),
        "workspace key cannot act for thread work"
    );
    assert!(
        crate::intelligence::verify_native(
            &state,
            &headers(&chief_token(&k2, &chief_subject), Some(wb), &chief_bearer),
            chief
        )
        .await
        .is_err()
    );
    lifecycle_action(
        &state,
        &json!({"action":"workspace_lost","projectId":project,"generation":1,"reason":"test"}),
    )
    .await?;
    let ended: String = sqlx::query_scalar(
        "SELECT revoke_reason FROM team_workspace_bindings WHERE project_id=$1 AND generation=1",
    )
    .bind(project)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        ended, "provider_lost",
        "a real loss of Chief's workspace is unchanged"
    );
    let lost = crate::team_work::workspace::route(&state, chief)
        .await
        .err()
        .unwrap();
    assert!(lost.to_string().contains("recovering"), "{lost}");
    assert!(!lost.to_string().contains("is starting"), "{lost}");
    assert!(!lost.to_string().contains("operator"), "{lost}");
    assert!(
        crate::team_work::workspace::is_starting(&lost),
        "a lost workspace with no recorded failure is recovered automatically: {lost}"
    );
    assert_eq!(
        lost.into_response().status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    lifecycle_action(
        &state,
        &json!({"action":"workspace_start_status","projectId":project,
        "generation":1,"phase":"lost","status":"starting"}),
    )
    .await?;
    let recovering = crate::team_work::workspace::route(&state, chief)
        .await
        .err()
        .unwrap();
    assert!(
        recovering.to_string().contains("attempt is in progress"),
        "{recovering}"
    );
    assert!(!recovering.to_string().contains("operator"), "{recovering}");
    assert_eq!(
        recovering.into_response().status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    lifecycle_action(
        &state,
        &json!({"action":"workspace_start_status","projectId":project,
        "generation":1,"phase":"lost","status":"failed","failureClass":"access_denied"}),
    )
    .await?;
    let parked_lost = crate::team_work::workspace::route(&state, chief)
        .await
        .err()
        .unwrap();
    assert!(
        parked_lost.to_string().contains("admin of this instance"),
        "{parked_lost}"
    );
    assert_eq!(
        parked_lost.into_response().status(),
        axum::http::StatusCode::FAILED_DEPENDENCY
    );
    assert!(
        crate::team_work::workspace::route(&state, chief)
            .await
            .is_err()
    );
    assert!(
        crate::intelligence::verify_native(
            &state,
            &headers(&chief_token(&wk, &chief_subject), Some(wb), &chief_bearer),
            chief
        )
        .await
        .is_err(),
        "lost key revoked"
    );
    lifecycle_action(&state, &json!({"action":"workspace_activate","projectId":project,"generation":2,"sandboxId":"ws-b","sandboxName":"tw-a","routeUrl":"http://127.0.0.1:18821/sandboxes/tw-a/"})).await?;
    let replaced: Vec<String> =
        sqlx::query_scalar("SELECT replaced_sandbox_ids FROM team_workspaces WHERE project_id=$1")
            .bind(project)
            .fetch_one(pool)
            .await?;
    assert_eq!(
        replaced,
        vec!["ws-a".to_string()],
        "replacement recorded explicitly"
    );
    // Idle and wake (ADR 0007): a quiet workspace is stopped by its owner, and the
    // next Chief message records exactly one wake for the same sandbox.
    lifecycle_action(
        &state,
        &json!({"action":"workspace_ready","projectId":project,"generation":2}),
    )
    .await?;
    let phase = |pool: PgPool| async move {
        sqlx::query_scalar::<_, String>("SELECT phase FROM team_workspaces WHERE project_id=$1")
            .bind(project)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let quiet = || {
        sqlx::query("UPDATE team_workspaces SET last_activity_at=now()-interval '1 day' WHERE project_id=$1").bind(project)
    };
    quiet().execute(pool).await?;
    assert!(
        !crate::team_work::workspace::idle_one(&state).await?,
        "always on: a quiet workspace keeps running unless idle pausing is configured"
    );
    // Idle pausing is opt-in (the team workspace is always on by default).
    // SAFETY: this contract test runs alone against its own schema.
    unsafe { std::env::set_var("STUDIO_WORKSPACE_IDLE_SECONDS", "900") };
    quiet().execute(pool).await?;
    assert!(crate::team_work::workspace::idle_one(&state).await?);
    assert_eq!(phase(pool.clone()).await, "idle");
    let gen2 = crate::team_work::workspace::route(&state, chief)
        .await?
        .unwrap();
    assert_eq!(
        phase(pool.clone()).await,
        "active",
        "traffic before stopping keeps it active"
    );
    quiet().execute(pool).await?;
    assert!(crate::team_work::workspace::idle_one(&state).await?);
    let stop = environment(&state, project).await?.expect("stop requested");
    assert_eq!(
        (stop["want"].as_str(), stop["phase"].as_str()),
        (Some("stop"), Some("idle"))
    );
    assert_eq!(stop["sandboxId"], "ws-b");
    assert_eq!(stop["generation"], 2);
    lifecycle_action(
        &state,
        &json!({"action":"workspace_acknowledge","projectId":project,"generation":2}),
    )
    .await?;
    // An owner that crashed after acknowledging is asked to stop again, and may.
    assert_eq!(
        desired_of(&state, project).await?,
        wants("stop", "stopping")
    );
    lifecycle_action(
        &state,
        &json!({"action":"workspace_acknowledge","projectId":project,"generation":2}),
    )
    .await?;
    let gen2_key = crate::team_work::workspace::binding_key(SECRET, gen2.binding)?;
    assert!(
        crate::intelligence::verify_native(
            &state,
            &headers(
                &chief_token(&gen2_key, &chief_subject),
                Some(gen2.binding),
                &chief_bearer
            ),
            chief
        )
        .await
        .is_err(),
        "a stopping generation's key is revoked"
    );
    assert!(matches!(
        crate::team_work::workspace::route(&state, chief).await,
        Err(AppError::Unavailable(_))
    ));
    let first_wake: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT wake_requested_at FROM team_workspaces WHERE project_id=$1")
            .bind(project)
            .fetch_one(pool)
            .await?;
    lifecycle_action(
        &state,
        &json!({"action":"workspace_stopped","projectId":project,"generation":2}),
    )
    .await?;
    assert_eq!(phase(pool.clone()).await, "suspended");
    assert!(
        lifecycle_action(
            &state,
            &json!({"action":"workspace_lost","projectId":project,"generation":2,"reason":"owner restart"})
        )
        .await
        .is_err(),
        "a sleeping workspace is not recorded lost on owner restart (JOURNEY-01)"
    );
    assert!(
        crate::team_work::workspace::route(&state, chief)
            .await
            .is_err()
    );
    let again: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT wake_requested_at FROM team_workspaces WHERE project_id=$1")
            .bind(project)
            .fetch_one(pool)
            .await?;
    assert_eq!(first_wake, again, "repeated messages keep one wake request");
    let wake = environment(&state, project).await?.expect("wake requested");
    assert_eq!(
        (wake["want"].as_str(), wake["phase"].as_str()),
        (Some("run"), Some("suspended"))
    );
    assert_eq!(wake["sandboxId"], "ws-b");
    assert!(gen2.revision.is_none(), "an owner that reports no revision");
    // The owner reports the revision this generation boots with; Studio records it,
    // signs for it while the binding is active and tells the owner so in `desired`.
    lifecycle_action(&state, &json!({"action":"workspace_activate","projectId":project,"generation":3,"sandboxId":"ws-b","sandboxName":"tw-a","routeUrl":"http://127.0.0.1:18821/sandboxes/tw-a/","applicationRevision":"source:booted"})).await?;
    assert!(
        lifecycle_action(&state, &json!({"action":"workspace_activate","projectId":project,"generation":3,"sandboxId":"ws-b","sandboxName":"tw-a","routeUrl":"http://127.0.0.1:18821/sandboxes/tw-a/"})).await.is_err(),
        "concurrent wake has one owner"
    );
    lifecycle_action(
        &state,
        &json!({"action":"workspace_ready","projectId":project,"generation":3}),
    )
    .await?;
    let gen3 = crate::team_work::workspace::route(&state, chief)
        .await?
        .unwrap();
    assert_ne!(gen3.binding, gen2.binding);
    assert_eq!(gen3.revision.as_deref(), Some("source:booted"));
    // Boxed: this function's future is already large.
    Box::pin(only_traffic_counts_as_workspace_activity(
        &state, pool, project, chief, actor,
    ))
    .await?;
    Box::pin(workspace_conversations_follow_the_current_owner(
        pool, org, project, chief, runtime,
    ))
    .await?;
    let gen3_key = crate::team_work::workspace::binding_key(SECRET, gen3.binding)?;
    crate::identity_fixture::bind_token(pool, &chief_bearer, gen3.binding).await?;
    Box::pin(workspace_admits_a_native_root_under_its_booted_revision(
        &state,
        pool,
        headers(
            &chief_token(&gen3_key, &chief_subject),
            Some(gen3.binding),
            &chief_bearer,
        ),
        grant,
    ))
    .await?;
    assert_eq!(
        environment(&state, project).await?.expect("serving")["applicationRevision"],
        "source:booted"
    );
    let woken: (Option<chrono::DateTime<chrono::Utc>>, Vec<String>) = sqlx::query_as(
        "SELECT wake_requested_at,replaced_sandbox_ids FROM team_workspaces WHERE project_id=$1",
    )
    .bind(project)
    .fetch_one(pool)
    .await?;
    assert!(woken.0.is_none());
    assert_eq!(
        woken.1,
        vec!["ws-a".to_string()],
        "waking in place is not a replacement"
    );
    // A sleeping workspace whose sandbox is gone is replaced, and recorded so.
    quiet().execute(pool).await?;
    assert!(crate::team_work::workspace::idle_one(&state).await?);
    lifecycle_action(
        &state,
        &json!({"action":"workspace_acknowledge","projectId":project,"generation":3}),
    )
    .await?;
    lifecycle_action(
        &state,
        &json!({"action":"workspace_stopped","projectId":project,"generation":3}),
    )
    .await?;
    // A revision Studio cannot sign does not stop the workspace: it is stored as none.
    lifecycle_action(&state, &json!({"action":"workspace_activate","projectId":project,"generation":4,"sandboxId":"ws-c","sandboxName":"tw-a-2","routeUrl":"http://127.0.0.1:18822/sandboxes/tw-a-2/","applicationRevision":"source:\u{0007}"})).await?;
    let unsigned: Option<String> = sqlx::query_scalar("SELECT application_revision FROM team_workspace_bindings WHERE project_id=$1 AND generation=4")
        .bind(project)
        .fetch_one(pool)
        .await?;
    assert_eq!(unsigned, None);
    let replaced: Vec<String> =
        sqlx::query_scalar("SELECT replaced_sandbox_ids FROM team_workspaces WHERE project_id=$1")
            .bind(project)
            .fetch_one(pool)
            .await?;
    assert_eq!(replaced, vec!["ws-a".to_string(), "ws-b".to_string()]);
    let suspensions: i64 = sqlx::query_scalar("SELECT count(*) FROM team_delivery_suspensions WHERE thread_id=$1 AND acknowledged_at IS NOT NULL AND stopped_at IS NOT NULL")
        .bind(thread).fetch_one(pool).await?;
    assert_eq!(suspensions, 1);

    // A suspension reads the transcript, which ends the old sandbox's harness session;
    // a later wake with no turn in between still hands its runtime a session.
    sqlx::query("UPDATE agent_conversations SET harness_session_id=NULL WHERE id=$1")
        .bind(conversation)
        .execute(pool)
        .await?;
    // The lost thread's replacement sandbox is handed its code checkpoint, which
    // the owner reads back part by part, and the continuation says so.
    let replacement =
        lifecycle_action(&state, &activate(generation2 + 1, "sandbox-c", 18840)).await?;
    assert_eq!(
        replacement["session"]["sessionId"], replacement["bindingId"],
        "a wake after the harness session ended still names the runtime's session"
    );
    sqlx::query("UPDATE agent_conversations SET harness_session_id='minion-session' WHERE id=$1")
        .bind(conversation)
        .execute(pool)
        .await?;
    let handed = &replacement["codeCheckpoint"];
    assert_eq!(handed["id"], saved["checkpointId"], "{replacement}");
    assert_eq!(
        (handed["parts"].clone(), handed["generation"].clone()),
        (json!(2), json!(generation2))
    );
    let mut reassembled = Vec::new();
    for index in 0..2 {
        use base64::Engine;
        let part = lifecycle_action(
            &state,
            &json!({"action":"thread_code_checkpoint",
            "threadId":thread,"checkpointId":handed["id"],"part":index}),
        )
        .await?;
        reassembled.extend(
            base64::engine::general_purpose::STANDARD.decode(part["data"].as_str().unwrap())?,
        );
    }
    assert_eq!(reassembled, archive);
    assert!(
        matches!(
            lifecycle_action(
                &state,
                &json!({"action":"thread_code_checkpoint",
            "threadId":unplaced,"checkpointId":handed["id"],"part":0})
            )
            .await,
            Err(AppError::NotFound)
        ),
        "a checkpoint is readable only for its own thread"
    );
    let continued: String = sqlx::query_scalar("SELECT d.text FROM team_deliveries d JOIN team_delivery_recoveries r ON r.thread_id=d.thread_id AND r.generation=d.recovery_generation WHERE d.thread_id=$1 AND r.sandbox_id='sandbox-c'")
        .bind(thread).fetch_one(pool).await?;
    assert!(
        continued.contains("restored from the code checkpoint")
            && continued.contains("restore.json")
            && continued.contains("within the agreed 120s bound"),
        "{continued}"
    );
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { unstalled(&state, &pool, org, project, actor, grant).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { backstopped(&state, &pool, org, project, actor, grant).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { unasked(&state, &pool, org, project, actor, grant).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { parked::parked(&state, &pool, org, project, actor, grant).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { coding_session(&state, &pool, org, project, actor, grant).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move {
            coding_turns::kept_per_generation(&state, &pool, (org, project, actor, grant)).await
        }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { idle_disk::retained(&state, &pool, org, project, actor, grant).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { idle_disk::retry_restarts(&state, &pool, (org, project, actor, grant)).await }
    })
    .await??;
    // A person's request meeting a sending dispatch. Each runs even when one before it
    // failed, so one run reports every path.
    let scope = (org, project, actor, grant);
    let busy = [
        (
            "retry_meets_a_sending_dispatch",
            tokio::spawn({
                let (state, pool) = (state.clone(), pool.clone());
                async move { idle_disk::retry_meets_a_sending_dispatch(&state, &pool, scope).await }
            })
            .await,
        ),
        (
            "retry_of_a_delivery_a_dispatch_holds",
            tokio::spawn({
                let (state, pool) = (state.clone(), pool.clone());
                async move {
                    idle_disk::retry_of_a_delivery_a_dispatch_holds(&state, &pool, scope).await
                }
            })
            .await,
        ),
        (
            "follow_up_meets_a_sending_dispatch",
            tokio::spawn({
                let (state, pool) = (state.clone(), pool.clone());
                async move { idle_disk::follow_up_meets_a_sending_dispatch(&state, &pool, scope).await }
            })
            .await,
        ),
        (
            "retry_and_dispatch_meet_on_the_work_row",
            tokio::spawn({
                let (state, pool) = (state.clone(), pool.clone());
                async move {
                    idle_disk::retry_and_dispatch_meet_on_the_work_row(&state, &pool, scope).await
                }
            })
            .await,
        ),
        (
            "preview_meets_a_sending_dispatch",
            tokio::spawn({
                let (state, pool) = (state.clone(), pool.clone());
                async move { idle_disk::preview_meets_a_sending_dispatch(&state, &pool, scope).await }
            })
            .await,
        ),
        (
            "source_meets_a_sending_dispatch",
            tokio::spawn({
                let (state, pool) = (state.clone(), pool.clone());
                async move { idle_disk::source_meets_a_sending_dispatch(&state, &pool, scope).await }
            })
            .await,
        ),
        (
            "chief_message_and_dispatch_meet_on_the_work_row",
            tokio::spawn({
                let (state, pool) = (state.clone(), pool.clone());
                async move {
                    idle_disk::chief_message_and_dispatch_meet_on_the_work_row(&state, &pool, scope)
                        .await
                }
            })
            .await,
        ),
    ];
    let failed: Vec<String> = busy
        .iter()
        .filter_map(|(name, outcome)| match outcome {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(format!("{name}: {error:#}")),
            Err(error) => Some(format!("{name}: {error}")),
        })
        .collect();
    anyhow::ensure!(failed.is_empty(), "busy paths:\n{}", failed.join("\n"));
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { idle_disk::coding_safety(&state, &pool, (org, project, actor, grant)).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move {
            idle_disk::checkpoint_during_pending(&state, &pool, (org, project, actor, grant)).await
        }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { idle_disk::message_during_stop(&state, &pool, (org, project, actor, grant)).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { turnless(&state, &pool, org, project, actor, grant).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { nul_history(&state, &pool, org, project, actor, grant).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { superseded_chain(&state, &pool, org, project, actor, grant).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { retried_continuation(&state, &pool, org, project, actor, grant).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move {
            failed_recovery::held_until_retry(&state, &pool, (org, project, actor, grant)).await
        }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { docker_move::moved_not_lost(&state, &pool, (org, project, actor, grant)).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { moved_files::told(&state, &pool, (org, project, actor, grant)).await }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move {
            blocked_recovery::stays_blocked(&state, &pool, (org, project, actor, grant)).await
        }
    })
    .await??;
    tokio::spawn({
        let (state, pool) = (state.clone(), pool.clone());
        async move { stopped_thread(&state, &pool, org, project, actor, grant).await }
    })
    .await??;
    archived::archived_threads(&state, pool, org, actor, grant).await?;
    archived_workspace(&state, pool, org, project, chief, actor).await?;
    Ok(())
}

/// Archived work stops through the same owner handshake and cannot wake again.
async fn archived_workspace(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    chief: Uuid,
    actor: Uuid,
) -> anyhow::Result<()> {
    let before: (i64, Option<String>) =
        sqlx::query_as("SELECT generation,sandbox_id FROM team_workspaces WHERE project_id=$1")
            .bind(project)
            .fetch_one(pool)
            .await?;
    lifecycle_action(
        state,
        &json!({"action":"workspace_ready","projectId":project,"generation":before.0}),
    )
    .await?;
    sqlx::query("UPDATE projects SET archived_at=now() WHERE id=$1")
        .bind(project)
        .execute(pool)
        .await?;
    assert_eq!(desired_of(state, project).await?, wants("stop", "stopping"));
    let retained: (i64, Option<String>) =
        sqlx::query_as("SELECT generation,sandbox_id FROM team_workspaces WHERE project_id=$1")
            .bind(project)
            .fetch_one(pool)
            .await?;
    assert_eq!(retained, before, "archiving retains the physical workspace");
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM team_workspace_bindings WHERE project_id=$1 AND state='active'",
    )
    .bind(project)
    .fetch_one(pool)
    .await?;
    assert_eq!(active, 0);
    assert!(matches!(
        crate::team_work::workspace::route(state, chief).await,
        Err(AppError::Forbidden)
    ));
    assert!(
        lifecycle_action(
            state,
            &json!({"action":"workspace_activate","projectId":project,"generation":before.0+1,
            "sandboxId":"replacement","sandboxName":"tw-replacement",
            "routeUrl":"http://127.0.0.1:18820/sandboxes/tw-replacement/"})
        )
        .await
        .is_err()
    );
    lifecycle_action(
        state,
        &json!({"action":"workspace_acknowledge","projectId":project,"generation":before.0}),
    )
    .await?;
    assert_eq!(desired_of(state, project).await?, wants("stop", "stopping"));
    lifecycle_action(
        state,
        &json!({"action":"workspace_stopped","projectId":project,"generation":before.0}),
    )
    .await?;
    // Still listed, stopped, so its owner keeps retiring the sandboxes it replaced.
    assert_eq!(
        desired_of(state, project).await?,
        wants("stop", "suspended")
    );
    assert!(
        lifecycle_action(
            state,
            &json!({"action":"workspace_ensure","projectId":project})
        )
        .await
        .is_err()
    );
    // A pre-existing archive with no placement never allocates a new sandbox.
    let empty = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,archived_at) VALUES($1,$2,'Archived','archived',now())")
        .bind(empty).bind(org).execute(pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(empty).bind(org).bind(actor).execute(pool).await?;
    crate::team_work::workspace::ensure_all(state).await?;
    let absent: bool =
        sqlx::query_scalar("SELECT NOT EXISTS(SELECT 1 FROM team_workspaces WHERE project_id=$1)")
            .bind(empty)
            .fetch_one(pool)
            .await?;
    assert!(absent);
    sqlx::query("INSERT INTO team_workspaces(project_id,org_id) VALUES($1,$2)")
        .bind(empty)
        .bind(org)
        .execute(pool)
        .await?;
    assert_eq!(desired_of(state, empty).await?, None);
    let phase: String = sqlx::query_scalar("SELECT phase FROM team_workspaces WHERE project_id=$1")
        .bind(empty)
        .fetch_one(pool)
        .await?;
    assert_eq!(phase, "suspended");
    Ok(())
}

/// A thread with its conversation and work in `state`, without an environment.
async fn bare_thread(
    pool: &PgPool,
    (org, project, actor, grant): (Uuid, Uuid, Uuid, Uuid),
    state: &str,
) -> anyhow::Result<Uuid> {
    let (thread, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,'Bare','Contract')")
        .bind(thread)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation,harness_session_id,application_id) VALUES($1,$2,$3,$4,$5,$6,'minion-session','system-agent')")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$6,'start','fixture',$7)")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).bind(state).execute(pool).await?;
    Ok(thread)
}

/// Three losses before any continuation is sent leave one continuation, and it
/// still carries the first loss: generation 1 had no checkpoint while coding,
/// so its files are gone and the capture window stays unknown. One the agent
/// was told is not reported again. A member's own message whose operation ID
/// happens to share the prefix is neither withdrawn nor counted as told.
async fn superseded_chain(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    grant: Uuid,
) -> anyhow::Result<()> {
    let thread = bare_thread(pool, (org, project, actor, grant), "running").await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,'chain-1','tm-chain')")
        .bind(thread).execute(pool).await?;
    let writing = |attempt: &'static str, generation: i64| {
        sqlx::query("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,turn,state,generation,member_id) VALUES($1,$2,'claude',1,'running',$3,$4)")
            .bind(thread).bind(attempt).bind(generation).bind(actor).execute(pool)
    };
    let replace = |lost: i64, sandbox: &'static str| async move {
        lifecycle_action(state, &json!({"action":"lost","threadId":thread,"generation":lost,"reason":"sandbox deleted"})).await?;
        lifecycle_action(
            state,
            &json!({"action":"activate","threadId":thread,"generation":lost+1,"sandboxId":sandbox,"disk":{"origin":"empty"},
            "sandboxName":"tm-chain","routeUrl":"http://127.0.0.1:18850/sandboxes/tm-chain/"}),
        )
        .await
    };
    let continuation = |generation: i64| {
        sqlx::query_scalar::<_, String>(
            "SELECT text FROM team_deliveries WHERE thread_id=$1 AND recovery_generation=$2",
        )
        .bind(thread)
        .bind(generation)
        .fetch_one(pool)
    };
    let member = |operation: &'static str, state: &'static str| {
        sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,origin_actor_id,operation_id,state) VALUES($1,$2,'steer',$3,$4,$5)")
            .bind(Uuid::new_v4()).bind(thread).bind(actor).bind(operation).bind(state).execute(pool)
    };
    member("replacement:queued", "queued").await?;
    // Generation 1 codes without ever saving a checkpoint, then is lost.
    writing("chain-a1", 1).await?;
    replace(1, "chain-2").await?;
    member("replacement:told", "delivered").await?;
    // Generation 2 saves one and keeps coding for 30s, then is lost.
    sqlx::query("INSERT INTO team_code_checkpoints(id,thread_id,digest,size,parts,generation,sandbox_id,repositories,created_at) VALUES($1,$2,$3,1,1,2,'chain-2','[]',now()-interval '30 seconds')")
        .bind(Uuid::new_v4()).bind(thread).bind("d".repeat(64)).execute(pool).await?;
    writing("chain-a2", 2).await?;
    replace(2, "chain-3").await?;
    // Generation 3 restarts in place.
    replace(3, "chain-3").await?;
    let pending: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT COALESCE(operation_id,'recovery '||recovery_generation),state,failure_code FROM team_deliveries WHERE thread_id=$1 ORDER BY sequence",
    )
    .bind(thread)
    .fetch_all(pool)
    .await?;
    let superseded = Some("superseded".to_owned());
    assert_eq!(
        pending,
        [
            ("replacement:queued", "queued", None),
            ("recovery 2", "withdrawn", superseded.clone()),
            ("replacement:told", "delivered", None),
            ("recovery 3", "withdrawn", superseded),
            ("recovery 4", "queued", None),
        ]
        .map(|(operation, state, code)| (operation.to_owned(), state.to_owned(), code))
    );
    let last = continuation(4).await?;
    assert!(
        last.contains("also covers the earlier losses of generations 1, 2.")
            && last.contains("No code checkpoint was saved from the lost sandbox")
            && last.contains("restored from the code checkpoint")
            && last.contains("restarted in place")
            && last.contains("Capture window: unknown"),
        "the notice covers every earlier loss in the fold: {last}"
    );
    let progress: String = sqlx::query_scalar("SELECT progress FROM team_work WHERE thread_id=$1")
        .bind(thread)
        .fetch_one(pool)
        .await?;
    assert!(
        progress.contains("files were not recovered")
            && progress.contains("restored from the code checkpoint")
            && progress.contains("files were kept")
            && progress.contains("Capture window: unknown"),
        "progress agrees with the continuation: {progress}"
    );
    // team.get reports the same fold: both earlier losses, the lost files, the
    // latest restore and the worst window, not only the in-place restart.
    let recovery = &Box::pin(status(state, actor, org, thread)).await?["recovery"];
    assert_eq!(
        (
            &recovery["generation"],
            &recovery["restarted"],
            &recovery["replaces"],
            &recovery["filesLost"],
            &recovery["captureWindowSeconds"],
            &recovery["withinBound"],
        ),
        (
            &json!(4),
            &json!(true),
            &json!([1, 2]),
            &json!(true),
            &Value::Null,
            &json!(false)
        ),
        "{recovery}"
    );
    assert!(recovery["checkpointSavedAt"].is_string(), "{recovery}");
    // The restore recovered from generation 2's loss, before the in-place restart.
    assert!(
        recovery["restoreLostAt"].is_string() && recovery["restoreLostAt"] != recovery["lostAt"],
        "{recovery}"
    );
    // Once sent, those recoveries are not reported again.
    sqlx::query(
        "UPDATE team_deliveries SET state='delivered' WHERE thread_id=$1 AND recovery_generation=4",
    )
    .bind(thread)
    .execute(pool)
    .await?;
    replace(4, "chain-5").await?;
    let next = continuation(5).await?;
    let recovery = &Box::pin(status(state, actor, org, thread)).await?["recovery"];
    assert_eq!(
        (&recovery["replaces"], &recovery["filesLost"]),
        (&json!([]), &json!(false)),
        "{recovery}"
    );
    assert!(
        !next.contains("This notice also covers")
            && !next.contains("No code checkpoint")
            && next.contains("restored from the code checkpoint")
            && next.contains("within the agreed 120s bound"),
        "{next}"
    );
    Ok(())
}

/// Failed work whose latest delivery is a continuation the agent was told: the retry's
/// copy keeps the continuation's identity, so the next replacement supersedes it
/// instead of sending a stale notice first. A replacement that races a retry waits
/// for the retry's lock on the work row, then supersedes what the retry requeued.
async fn retried_continuation(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    grant: Uuid,
) -> anyhow::Result<()> {
    let thread = bare_thread(pool, (org, project, actor, grant), "running").await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,'retry-1','tm-retry')")
        .bind(thread).execute(pool).await?;
    let activate = move |generation: i64, sandbox: &'static str| {
        json!({"action":"activate","threadId":thread,"generation":generation,"sandboxId":sandbox,"disk":{"origin":"empty"},
            "sandboxName":"tm-retry","routeUrl":"http://127.0.0.1:18851/sandboxes/tm-retry/"})
    };
    let lost = |generation: i64| async move {
        lifecycle_action(
            state,
            &json!({"action":"lost","threadId":thread,"generation":generation,"reason":"sandbox deleted"}),
        )
        .await
    };
    let continuations = |generation: i64| {
        sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT state,failure_code FROM team_deliveries WHERE thread_id=$1 AND recovery_generation=$2 ORDER BY sequence",
        )
        .bind(thread)
        .bind(generation)
        .fetch_all(pool)
    };
    let row = |state: &str, code: Option<&str>| (state.to_owned(), code.map(str::to_owned));
    lost(1).await?;
    lifecycle_action(state, &activate(2, "retry-2")).await?;
    let told: Uuid = sqlx::query_scalar("UPDATE team_deliveries SET state='delivered' WHERE thread_id=$1 AND recovery_generation=2 RETURNING id")
        .bind(thread).fetch_one(pool).await?;
    sqlx::query("UPDATE team_work SET state='failed' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    let owner = Grant {
        id: grant,
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "other".into(),
    };
    external(
        state,
        &owner,
        "team.retry",
        &json!({"threadId":thread,"deliveryId":told,"operationId":"retry-told"}),
    )
    .await?;
    assert_eq!(
        continuations(2).await?,
        [row("delivered", None), row("queued", None)],
        "the retry's copy is still that continuation"
    );
    // Lost again before the copy is sent: the replacement supersedes the copy.
    lost(2).await?;
    lifecycle_action(state, &activate(3, "retry-3")).await?;
    assert_eq!(
        continuations(2).await?,
        [row("delivered", None), row("withdrawn", Some("superseded"))]
    );
    let notice: String = sqlx::query_scalar(
        "SELECT text FROM team_deliveries WHERE thread_id=$1 AND recovery_generation=3",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?;
    assert!(
        notice.contains("also covers the earlier loss of generation 1."),
        "{notice}"
    );
    // A retry requeuing that notice holds the work row and the notice's row while a
    // replacement is activated: the replacement waits, then supersedes it.
    sqlx::query("UPDATE team_deliveries SET state='exhausted',attempts=5 WHERE thread_id=$1 AND recovery_generation=3")
        .bind(thread).execute(pool).await?;
    let mut retry = pool.begin().await?;
    sqlx::query("SELECT 1 FROM team_work WHERE thread_id=$1 FOR UPDATE")
        .bind(thread)
        .execute(&mut *retry)
        .await?;
    sqlx::query("UPDATE team_deliveries SET state='queued',retry_after_attempt=attempts WHERE thread_id=$1 AND recovery_generation=3")
        .bind(thread).execute(&mut *retry).await?;
    lost(3).await?;
    let replacement = tokio::spawn({
        let state = state.clone();
        let input = activate(4, "retry-4");
        async move { lifecycle_action(&state, &input).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(
        !replacement.is_finished(),
        "the replacement waits for the retry's work row"
    );
    retry.commit().await?;
    replacement.await??;
    assert_eq!(
        continuations(3).await?,
        [row("withdrawn", Some("superseded"))],
        "the requeued notice is superseded, not sent beside the new one"
    );
    Ok(())
}

/// A member stops a thread its agent never completes: unsent deliveries are withdrawn
/// and delivered ones kept, the runtime's binding and coding sessions end, and the
/// owner retires the environment instead of serving it again. Nothing moves stopped
/// work again, a second stop replays, and completed work cannot be stopped.
async fn stopped_thread(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    grant: Uuid,
) -> anyhow::Result<()> {
    let thread = bare_thread(pool, (org, project, actor, grant), "running").await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',1,'stop-1','tm-stop')")
        .bind(thread).execute(pool).await?;
    let activate = move |generation: i64, sandbox: &'static str| {
        json!({"action":"activate","threadId":thread,"generation":generation,"sandboxId":sandbox,
            "sandboxName":"tm-stop","routeUrl":"http://127.0.0.1:18852/sandboxes/tm-stop/"})
    };
    let lost = |generation: i64| async move {
        lifecycle_action(
            state,
            &json!({"action":"lost","threadId":thread,"generation":generation,"reason":"sandbox deleted"}),
        )
        .await
    };
    // The live shape: lost and recovered again and again, never completed.
    lost(1).await?;
    lifecycle_action(state, &activate(2, "stop-2")).await?;
    let told = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,origin_actor_id,operation_id,state) VALUES($1,$2,'steer',$3,'told','delivered')")
        .bind(told).bind(thread).bind(actor).execute(pool).await?;
    let later = Uuid::new_v4();
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,origin_actor_id,operation_id) VALUES($1,$2,'later',$3,'queued')")
        .bind(later).bind(thread).bind(actor).execute(pool).await?;
    sqlx::query("INSERT INTO team_coding_attempts(thread_id,attempt_id,harness,turn,state,generation,member_id) VALUES($1,'stop-a2','claude',1,'running',2,$2)")
        .bind(thread).bind(actor).execute(pool).await?;
    assert_eq!(desired_of(state, thread).await?, wants("run", "starting"));
    let owner = Grant {
        id: grant,
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "other".into(),
    };
    let question = Uuid::new_v4();
    sqlx::query("INSERT INTO team_questions(id,thread_id,operation_id,question,respondent_id) VALUES($1,$2,'stop-question','Which format?',$3)")
        .bind(question).bind(thread).bind(actor).execute(pool).await?;
    let stop = json!({"threadId":thread,"operationId":"stop-1"});
    // A dispatch holds the queued message while the member stops: the stop skips it,
    // and the dispatch withdraws it before it commits, however its attempt ended.
    let mut dispatch = pool.begin().await?;
    sqlx::query("SELECT 1 FROM team_deliveries WHERE id=$1 FOR UPDATE")
        .bind(later)
        .execute(&mut *dispatch)
        .await?;
    let stopped = external(state, &owner, "team.stop", &stop).await?;
    let held: String = sqlx::query_scalar("SELECT state FROM team_deliveries WHERE id=$1")
        .bind(later)
        .fetch_one(pool)
        .await?;
    assert_eq!(held, "queued", "the stop skipped the dispatch's delivery");
    super::super::withdraw_if_stopped(&mut dispatch, later, thread).await?;
    dispatch.commit().await?;
    assert_eq!(stopped["state"], "stopped");
    assert_eq!(stopped["attention"]["stage"], "Execution stopped");
    assert_eq!(stopped["questions"][0]["state"], "withdrawn");
    assert!(stopped["questions"][0]["answer"].is_null());
    assert_eq!(
        super::super::read_pending_questions(state, thread).await?["questions"],
        json!([])
    );
    assert_eq!(
        crate::system_mcp::events::observe::thread_payload("stopped", &stopped)["questions"],
        json!([])
    );

    // The progress names the member, never their id.
    assert!(
        stopped["progress"]
            .as_str()
            .unwrap()
            .starts_with("Stopped by Minion contract. Last progress: ")
            && !stopped["progress"]
                .as_str()
                .unwrap()
                .contains(&actor.to_string()),
        "{stopped}"
    );
    let deliveries: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT COALESCE(operation_id,'recovery '||recovery_generation),state,failure_code FROM team_deliveries WHERE thread_id=$1 ORDER BY sequence",
    )
    .bind(thread)
    .fetch_all(pool)
    .await?;
    let stopped_code = Some("stopped".to_owned());
    assert_eq!(
        deliveries,
        [
            ("recovery 2", "withdrawn", stopped_code.clone()),
            ("told", "delivered", None),
            ("queued", "withdrawn", stopped_code),
        ]
        .map(|(operation, state, code)| (operation.to_owned(), state.to_owned(), code))
    );
    let (bindings, coding): (i64, String) = sqlx::query_as("SELECT (SELECT count(*) FROM team_delivery_bindings WHERE thread_id=$1 AND state='active'),(SELECT state FROM team_coding_attempts WHERE thread_id=$1 AND attempt_id='stop-a2')")
        .bind(thread).fetch_one(pool).await?;
    assert_eq!((bindings, coding.as_str()), (0, "interrupted"));
    assert_eq!(
        desired_of(state, thread).await?,
        wants("retire", "starting"),
        "the owner retires a stopped thread's environment in any phase"
    );
    // An owner that read `run` before the stop cannot start another generation.
    lost(2).await?;
    assert!(matches!(
        lifecycle_action(state, &activate(3, "stop-3")).await,
        Err(AppError::Conflict(_))
    ));
    // Nothing moves stopped work again; a second stop replays.
    let retry = json!({"threadId":thread,"deliveryId":told,"operationId":"retry-stopped"});
    assert!(matches!(
        external(state, &owner, "team.retry", &retry).await,
        Err(AppError::Conflict(_))
    ));
    // A message is refused as finished work, with the call that starts new work.
    let message = json!({"threadId":thread,"operationId":"message-stopped","message":"go on"});
    match external(state, &owner, "team.message", &message).await {
        Err(AppError::ConflictWithRecovery { message, recovery }) => assert_eq!(
            (message.as_str(), recovery.as_str()),
            (
                "This thread has finished, so it takes no new messages.",
                "Start new work: create discovery?key=<key> with the request in body.",
            )
        ),
        other => panic!("team.message: {other:?}"),
    }
    assert_eq!(
        external(state, &owner, "team.stop", &stop).await?["progress"],
        stopped["progress"]
    );
    super::super::member_stop(state, actor, org, thread, None).await?;
    lifecycle_action(
        state,
        &json!({"action":"retired","threadId":thread,"sandboxId":"stop-2"}),
    )
    .await?;
    assert_eq!(desired_of(state, thread).await?, None);
    let completed = bare_thread(pool, (org, project, actor, grant), "completed").await?;
    assert!(matches!(
        external(
            state,
            &owner,
            "team.stop",
            &json!({"threadId":completed,"operationId":"stop-completed"}),
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    // A name reads as one line; a member with no readable name is named only as a member.
    // The stopper is always a member with a row: the stop is recorded on the thread as theirs.
    let blank = Uuid::new_v4();
    let spaced = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,E'\\n'),($2,E' Ada\\n\\tLovelace ')")
        .bind(blank)
        .bind(spaced)
        .execute(pool)
        .await?;
    for (stopper, expected) in [
        (blank, "Stopped by a member."),
        (spaced, "Stopped by Ada Lovelace."),
    ] {
        let thread = bare_thread(pool, (org, project, actor, grant), "running").await?;
        let mut tx = pool.begin().await?;
        super::super::stop_in_tx(&mut tx, stopper, thread, None).await?;
        tx.commit().await?;
        let progress: String =
            sqlx::query_scalar("SELECT progress FROM team_work WHERE thread_id=$1")
                .bind(thread)
                .fetch_one(pool)
                .await?;
        assert!(progress.starts_with(expected), "{progress}");
    }
    Ok(())
}

/// Studio suspends completed and failed threads past the preview hold, retaining
/// their disk even without a draft checkpoint. A held thread stays up, and the
/// runtime's later checkpoint-bearing request is the same suspension.
async fn backstopped(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    grant: Uuid,
) -> anyhow::Result<()> {
    let checkpoint = "c".repeat(64);
    // Oldest first: idle with an observation, idle without one, used a minute ago
    // within its hold, used a minute ago past the hold ceiling (an open tab whose
    // runtime died), and used a minute ago with no hold started (that runtime never
    // asked to suspend). Each tuple is (days since update, minutes since use,
    // observed, minutes since the hold started or 0 for none).
    let mut threads = Vec::new();
    for (age, used, observed, hold) in [
        (3, 120, true, 0),
        (2, 120, false, 0),
        (1, 1, true, 5),
        (5, 1, true, 61),
        (6, 1, true, 0),
    ] {
        let thread = bare_thread(pool, (org, project, actor, grant), "completed").await?;
        let sandbox = thread.to_string();
        if observed {
            sqlx::query("UPDATE team_work SET workspace_observation=$2 WHERE thread_id=$1")
                .bind(thread)
                .bind(json!({"sessionId":"minion-session","provider":"openshell","sandboxId":sandbox,"sandboxName":"tm-idle","generation":1,"phase":"active","draftCheckpoint":checkpoint}))
                .execute(pool)
                .await?;
        }
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,last_preview_at,preview_hold_started_at,updated_at) VALUES($1,'openshell','active',1,$2,'tm-idle',now()-make_interval(mins=>$3),CASE WHEN $5>0 THEN now()-make_interval(mins=>$5) END,now()-make_interval(days=>$4))")
            .bind(thread).bind(&sandbox).bind(used).bind(age).bind(hold).execute(pool).await?;
        sqlx::query(
            "UPDATE team_work SET updated_at=now()-make_interval(days=>$2) WHERE thread_id=$1",
        )
        .bind(thread)
        .bind(age)
        .execute(pool)
        .await?;
        sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,preview_ports) VALUES($1,$2,1,$3,'tm-idle','http://127.0.0.1:1/','{3000}')")
            .bind(Uuid::new_v4()).bind(thread).bind(&sandbox).execute(pool).await?;
        threads.push(thread);
    }
    // Woken by a member: generation 2 ran no turn, so it observed nothing; its draft
    // is the one generation 1 stopped with.
    let woken = bare_thread(pool, (org, project, actor, grant), "completed").await?;
    let restored = "e".repeat(64);
    let (b1, b2) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("UPDATE team_work SET workspace_observation=$2 WHERE thread_id=$1")
        .bind(woken)
        .bind(json!({"sessionId":"minion-session","provider":"openshell","sandboxId":woken.to_string(),"sandboxName":"tm-idle","generation":1,"phase":"suspended","draftCheckpoint":restored}))
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,last_preview_at,updated_at) VALUES($1,'openshell','active',2,$2,'tm-idle',now()-interval '2 hours',now()-interval '4 days')")
        .bind(woken).bind(woken.to_string()).execute(pool).await?;
    sqlx::query("UPDATE team_work SET updated_at=now()-interval '4 days' WHERE thread_id=$1")
        .bind(woken)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,preview_ports,state) VALUES($1,$3,1,$4,'tm-idle','http://127.0.0.1:1/','{3000}','revoked'),($2,$3,2,$4,'tm-idle','http://127.0.0.1:1/','{3000}','active')")
        .bind(b1).bind(b2).bind(woken).bind(woken.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_suspensions(thread_id,generation,binding_id,operation_id,draft_checkpoint,acknowledged_at,stopped_at) VALUES($1,1,$2,'minion-suspend',$3,now(),now())")
        .bind(woken).bind(b1).bind(&restored).execute(pool).await?;
    let skipped = |thread: Uuid| {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM audit_events WHERE resource_id=$1 AND action='thread.idle_backstop_skipped' AND (data->>'generation')::bigint=1")
            .bind(thread)
            .fetch_one(pool)
    };
    let phase = |thread: Uuid| {
        sqlx::query_scalar::<_, String>(
            "SELECT phase FROM team_delivery_environments WHERE thread_id=$1",
        )
        .bind(thread)
        .fetch_one(pool)
    };
    for _ in 0..4 {
        assert!(idle_one(state).await?);
    }
    assert!(
        !idle_one(state).await?,
        "pending suspensions are not requested again"
    );
    let [idle, unobserved, held, capped, unheld] = threads[..] else {
        unreachable!()
    };
    assert_eq!(phase(idle).await?, "suspend_requested");
    let requested: (String, String) = sqlx::query_as(
        "SELECT operation_id,draft_checkpoint FROM team_delivery_suspensions WHERE thread_id=$1 AND generation=1",
    )
    .bind(idle)
    .fetch_one(pool)
    .await?;
    assert_eq!(requested, ("backstop:1".into(), checkpoint.clone()));
    let resumed: (String, String) = sqlx::query_as(
        "SELECT operation_id,draft_checkpoint FROM team_delivery_suspensions WHERE thread_id=$1 AND generation=2",
    )
    .bind(woken)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        resumed,
        ("backstop:2".into(), restored),
        "a woken generation that observed nothing keeps the draft it was stopped with"
    );
    assert_eq!(
        (phase(unobserved).await?, skipped(unobserved).await?),
        ("suspend_requested".into(), 0),
        "no observed checkpoint: retain the disk without inventing a receipt"
    );
    assert_eq!(phase(held).await?, "active", "a held thread is left alone");
    assert_eq!(
        phase(capped).await?,
        "suspend_requested",
        "use past the hold ceiling no longer keeps the sandbox up"
    );
    let unheld_hold: Option<chrono::DateTime<chrono::Utc>> = sqlx::query_scalar(
        "SELECT preview_hold_started_at FROM team_delivery_environments WHERE thread_id=$1",
    )
    .bind(unheld)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        (phase(unheld).await?, unheld_hold.is_some()),
        ("active".into(), true),
        "use with no hold starts one, so the ceiling applies to it too"
    );
    // The runtime's own suspension, with its own checkpoint, ends cleanly every time.
    let binding: Uuid =
        sqlx::query_scalar("SELECT id FROM team_delivery_bindings WHERE thread_id=$1")
            .bind(idle)
            .fetch_one(pool)
            .await?;
    let (live, _) = active(state, binding).await?;
    // A runtime can't claim the backstop's operation ID prefix, so a conflicting request
    // is never read as the backstop's suspension.
    let mut tx = pool.begin().await?;
    assert!(matches!(
        request_suspension(
            &mut tx,
            &live,
            &json!({"operationId":"backstop:1","generation":1,"draftCheckpoint":"e".repeat(64)})
        )
        .await,
        Err(AppError::Invalid(_))
    ));
    tx.rollback().await?;
    for _ in 0..2 {
        let mut tx = pool.begin().await?;
        // The backstop's suspension is the runtime's.
        request_suspension(
            &mut tx,
            &live,
            &json!({"operationId":"minion-idle-suspend","generation":1,"draftCheckpoint":"d".repeat(64)}),
        )
        .await?;
        tx.commit().await?;
    }
    // Then it stops like any suspension and stays retained.
    sqlx::query("UPDATE team_delivery_environments SET phase='quiesced' WHERE thread_id=$1")
        .bind(idle)
        .execute(pool)
        .await?;
    lifecycle_action(
        state,
        &json!({"action":"acknowledge","threadId":idle,"generation":1}),
    )
    .await?;
    let stopped = lifecycle_action(
        state,
        &json!({"action":"stopped","threadId":idle,"generation":1,"sandboxId":idle.to_string()}),
    )
    .await?;
    assert_eq!(
        stopped["draftCheckpoint"],
        json!("d".repeat(64)),
        "the runtime's later ask names the draft it stops with"
    );
    assert_eq!(
        desired_of(state, idle).await?,
        wants("stop", "suspended"),
        "a backstopped delivered thread is retained"
    );
    // A woken generation's runtime saved no draft, so it names none: Studio records
    // the one its thread last stopped with (also when this generation observed no
    // draft file), and refuses where there is none.
    let quiet = bare_thread(pool, (org, project, actor, grant), "completed").await?;
    sqlx::query("UPDATE team_work SET workspace_observation=$2 WHERE thread_id=$1")
        .bind(quiet)
        .bind(json!({"sessionId":"minion-session","provider":"openshell","sandboxId":quiet.to_string(),"sandboxName":"tm-idle","generation":2,"phase":"active","draftCheckpoint":null}))
        .execute(pool)
        .await?;
    let stopped_with = "f".repeat(64);
    let (q1, q2) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,last_preview_at,updated_at) VALUES($1,'openshell','active',2,$2,'tm-idle',now()-interval '30 minutes',now())")
        .bind(quiet).bind(quiet.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,preview_ports,state) VALUES($1,$3,1,$4,'tm-idle','http://127.0.0.1:1/','{3000}','revoked'),($2,$3,2,$4,'tm-idle','http://127.0.0.1:1/','{3000}','active')")
        .bind(q1).bind(q2).bind(quiet).bind(quiet.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_suspensions(thread_id,generation,binding_id,operation_id,draft_checkpoint,acknowledged_at,stopped_at) VALUES($1,1,$2,'minion-suspend',$3,now(),now())")
        .bind(quiet).bind(q1).bind(&stopped_with).execute(pool).await?;
    let (live, _) = active(state, q2).await?;
    let mut tx = pool.begin().await?;
    request_suspension(
        &mut tx,
        &live,
        &json!({"operationId":format!("minion-suspend:{q2}"),"generation":2}),
    )
    .await?;
    tx.commit().await?;
    let recorded: String = sqlx::query_scalar(
        "SELECT draft_checkpoint FROM team_delivery_suspensions WHERE thread_id=$1 AND generation=2",
    )
    .bind(quiet)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        recorded, stopped_with,
        "no draft saved: the one it stopped with"
    );
    let unsaved: Uuid =
        sqlx::query_scalar("SELECT id FROM team_delivery_bindings WHERE thread_id=$1")
            .bind(unobserved)
            .fetch_one(pool)
            .await?;
    let (live, _) = active(state, unsaved).await?;
    let mut tx = pool.begin().await?;
    assert!(
        request_suspension(
            &mut tx,
            &live,
            &json!({"operationId":format!("minion-suspend:{unsaved}"),"generation":1})
        )
        .await
        .is_err(),
        "nothing observed or recorded: refused, never invented"
    );
    tx.rollback().await?;
    // No checkpoint was invented, but the same owner handshake retains the disk.
    let opens = |thread: Uuid| async move {
        Ok::<_, anyhow::Error>(
            crate::team_work::preview::list(state, actor, org, thread)
                .await?
                .iter()
                .any(|p| p["active"] == true),
        )
    };
    let mut tx = pool.begin().await?;
    crate::team_work::preview::record(
        &mut tx,
        &live,
        &json!({"operationId":"p-1","port":3000,"name":"web","start":"cd /sandbox/app && npm run dev"}),
    )
    .await?;
    tx.commit().await?;
    assert!(opens(unobserved).await?, "its running preview opens");
    assert_eq!(phase(unobserved).await?, "suspend_requested");
    sqlx::query("UPDATE team_delivery_environments SET phase='quiesced' WHERE thread_id=$1")
        .bind(unobserved)
        .execute(pool)
        .await?;
    lifecycle_action(
        state,
        &json!({"action":"acknowledge","threadId":unobserved,"generation":1}),
    )
    .await?;
    let stopped = lifecycle_action(
        state,
        &json!({"action":"stopped","threadId":unobserved,"generation":1,"sandboxId":unobserved.to_string()}),
    )
    .await?;
    assert!(stopped["draftCheckpoint"].is_null());
    assert_eq!(
        desired_of(state, unobserved).await?,
        wants("stop", "suspended"),
        "a completed thread with no checkpoint retains its disk"
    );
    assert!(
        opens(unobserved).await?,
        "a retained preview link can wake its suspended disk"
    );
    // Failed threads retain the same retryable disk, with or without a checkpoint.
    // Each tuple is (minutes since use, observed).
    let mut failed = Vec::new();
    for (used, observed) in [(120, true), (120, false), (1, true), (1, false)] {
        let thread = bare_thread(pool, (org, project, actor, grant), "failed").await?;
        sqlx::query("UPDATE team_work SET updated_at=now()-interval '3 days' WHERE thread_id=$1")
            .bind(thread)
            .execute(pool)
            .await?;
        let sandbox = thread.to_string();
        if observed {
            sqlx::query("UPDATE team_work SET workspace_observation=$2 WHERE thread_id=$1")
                .bind(thread)
                .bind(json!({"sessionId":"minion-session","provider":"openshell","sandboxId":sandbox,"sandboxName":"tm-idle","generation":1,"phase":"active","draftCheckpoint":checkpoint}))
                .execute(pool)
                .await?;
        }
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,last_preview_at,updated_at) VALUES($1,'openshell','active',1,$2,'tm-idle',now()-make_interval(mins=>$3),now()-interval '3 days')")
            .bind(thread).bind(&sandbox).bind(used).execute(pool).await?;
        sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,preview_ports) VALUES($1,$2,1,$3,'tm-idle','http://127.0.0.1:1/','{3000}')")
            .bind(Uuid::new_v4()).bind(thread).bind(&sandbox).execute(pool).await?;
        failed.push(thread);
    }
    let [idle, unobserved, used, in_use] = failed[..] else {
        unreachable!()
    };
    assert!(idle_one(state).await?);
    assert!(
        idle_one(state).await?,
        "a failed thread with no checkpoint also requests suspension"
    );
    assert!(!idle_one(state).await?, "pending suspensions do not loop");
    assert_eq!(phase(idle).await?, "suspend_requested");
    let retained: (String, Option<String>) = sqlx::query_as(
        "SELECT phase,retire_reason FROM team_delivery_environments WHERE thread_id=$1",
    )
    .bind(unobserved)
    .fetch_one(pool)
    .await?;
    assert_eq!(
        (retained, skipped(unobserved).await?),
        (("suspend_requested".into(), None), 0)
    );
    let hold = |thread: Uuid| {
        sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
            "SELECT preview_hold_started_at FROM team_delivery_environments WHERE thread_id=$1",
        )
        .bind(thread)
        .fetch_one(pool)
    };
    assert_eq!(
        (phase(used).await?, hold(used).await?.is_some()),
        ("active".into(), true),
        "a failed thread's preview use holds its suspension"
    );
    assert!(
        hold(in_use).await?.is_some(),
        "preview use also holds a no-checkpoint suspension"
    );
    sqlx::query("UPDATE team_delivery_environments SET phase='quiesced' WHERE thread_id=$1")
        .bind(idle)
        .execute(pool)
        .await?;
    lifecycle_action(
        state,
        &json!({"action":"acknowledge","threadId":idle,"generation":1}),
    )
    .await?;
    lifecycle_action(
        state,
        &json!({"action":"stopped","threadId":idle,"generation":1,"sandboxId":idle.to_string()}),
    )
    .await?;
    assert_eq!(
        desired_of(state, idle).await?,
        wants("stop", "suspended"),
        "a backstopped failed thread stays suspended for a retry, not retired"
    );
    Ok(())
}

/// Running and blocked threads whose runtimes never ask suspend past the same hold,
/// from their last delivery and preview use, without requiring a draft checkpoint.
async fn unasked(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    grant: Uuid,
) -> anyhow::Result<()> {
    let checkpoint = "c".repeat(64);
    // Each tuple is (work state, observed, minutes since preview use or 0 for none).
    let mut threads = Vec::new();
    for (work, observed, used) in [
        ("running", true, 0),
        ("blocked", true, 0),
        ("running", false, 0),
        ("running", true, 120),
    ] {
        let thread = bare_thread(pool, (org, project, actor, grant), work).await?;
        let sandbox = thread.to_string();
        if observed {
            sqlx::query("UPDATE team_work SET workspace_observation=$2 WHERE thread_id=$1")
                .bind(thread)
                .bind(json!({"sessionId":"minion-session","provider":"openshell","sandboxId":sandbox,"sandboxName":"tm-unasked","generation":1,"phase":"active","draftCheckpoint":checkpoint}))
                .execute(pool)
                .await?;
        }
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,last_preview_at,updated_at) VALUES($1,'openshell','active',1,$2,'tm-unasked',CASE WHEN $3>0 THEN now()-make_interval(mins=>$3) END,now()-interval '3 days')")
            .bind(thread).bind(&sandbox).bind(used).execute(pool).await?;
        sqlx::query("UPDATE team_work SET updated_at=now()-interval '3 days' WHERE thread_id=$1")
            .bind(thread)
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,preview_ports) VALUES($1,$2,1,$3,'tm-unasked','http://127.0.0.1:1/','{3000}')")
            .bind(Uuid::new_v4()).bind(thread).bind(&sandbox).execute(pool).await?;
        threads.push(thread);
    }
    let [running, blocked, unobserved, delivering] = threads[..] else {
        unreachable!()
    };
    // A delivery just ran a turn: its last preview use is old, but the thread is in use.
    let mut tx = pool.begin().await?;
    delivered(&mut tx, delivering).await?;
    tx.commit().await?;
    while idle_one(state).await? {}
    let row = |thread: Uuid| {
        sqlx::query_as::<_, (String, Option<String>, Option<String>)>("SELECT e.phase,e.retire_reason,s.operation_id FROM team_delivery_environments e LEFT JOIN team_delivery_suspensions s ON s.thread_id=e.thread_id AND s.generation=e.generation WHERE e.thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
    };
    for thread in [running, blocked] {
        assert_eq!(
            row(thread).await?,
            ("suspend_requested".into(), None, Some("backstop:1".into())),
            "a thread whose runtime never asked is suspended past the hold"
        );
    }
    assert_eq!(
        row(unobserved).await?,
        ("suspend_requested".into(), None, None),
        "with no checkpoint its disk is retained without a suspension receipt"
    );
    let skipped: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE resource_id=$1 AND action='thread.idle_backstop_skipped'")
        .bind(unobserved)
        .fetch_one(pool)
        .await?;
    assert_eq!(skipped, 0, "and no skip is recorded for it");
    assert_eq!(
        row(delivering).await?,
        ("active".into(), None, None),
        "a delivery restarts the hold"
    );
    Ok(())
}

/// A coding session outlives the turn that started it, and the runtime refuses its own
/// suspension while one runs. A checkpoint of changed code within the hold leaves the
/// thread up for the backstop, past a preview hold's ceiling too. An old change, or one
/// of an earlier generation, holds nothing.
async fn coding_session(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    grant: Uuid,
) -> anyhow::Result<()> {
    let draft = "c".repeat(64);
    // Each tuple is (generation, minutes since its checkpoint, the checkpoint's
    // generation, preview hold past its ceiling).
    let mut threads = Vec::new();
    for (generation, checkpointed, of, held) in [
        (1_i64, 1, 1_i64, false),
        (1, 1, 1, true),
        (1, 120, 1, false),
        (2, 1, 1, false),
    ] {
        let thread = bare_thread(pool, (org, project, actor, grant), "running").await?;
        let sandbox = thread.to_string();
        sqlx::query("UPDATE team_work SET workspace_observation=$2 WHERE thread_id=$1")
            .bind(thread)
            .bind(json!({"sessionId":"minion-session","provider":"openshell","sandboxId":sandbox,"sandboxName":"tm-coding","generation":generation,"phase":"active","draftCheckpoint":draft}))
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,last_preview_at,preview_hold_started_at,updated_at) VALUES($1,'openshell','active',$2,$3,'tm-coding',CASE WHEN $4 THEN now()-interval '5 minutes' END,CASE WHEN $4 THEN now()-interval '2 hours' END,now()-interval '3 days')")
            .bind(thread).bind(generation).bind(&sandbox).bind(held).execute(pool).await?;
        sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,preview_ports) VALUES($1,$2,$3,$4,'tm-coding','http://127.0.0.1:1/','{3000}')")
            .bind(Uuid::new_v4()).bind(thread).bind(generation).bind(&sandbox).execute(pool).await?;
        sqlx::query("INSERT INTO team_code_checkpoints(id,thread_id,digest,size,parts,generation,sandbox_id,repositories,created_at,progressed_at) VALUES($1,$2,$3,1,1,$4,$5,'[]',now()-make_interval(mins=>$6),now()-make_interval(mins=>$6))")
            .bind(Uuid::new_v4()).bind(thread).bind("d".repeat(64)).bind(of).bind(&sandbox).bind(checkpointed)
            .execute(pool).await?;
        threads.push(thread);
    }
    let [writing, writing_held, finished, earlier] = threads[..] else {
        unreachable!()
    };
    while idle_one(state).await? {}
    let phase = |thread: Uuid| {
        sqlx::query_scalar::<_, String>(
            "SELECT phase FROM team_delivery_environments WHERE thread_id=$1",
        )
        .bind(thread)
        .fetch_one(pool)
    };
    assert_eq!(
        phase(writing).await?,
        "active",
        "a running coding session is not stopped"
    );
    assert_eq!(
        phase(writing_held).await?,
        "active",
        "nor once a preview's hold reaches its ceiling"
    );
    assert_eq!(
        phase(finished).await?,
        "suspend_requested",
        "a session that stopped checkpointing a hold ago holds nothing"
    );
    assert_eq!(
        phase(earlier).await?,
        "suspend_requested",
        "an earlier generation's session ended with its sandbox"
    );
    Ok(())
}

/// A generation a member's preview woke has no message to run, so no turn asks to
/// suspend it: Studio asks at `ready`, with the draft the thread stopped with, and the
/// preview defers that ask like a runtime's. A generation woken for a message is not
/// asked for.
async fn turnless(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    grant: Uuid,
) -> anyhow::Result<()> {
    let stopped_with = "b".repeat(64);
    let mut threads = Vec::new();
    for message in [false, true] {
        let thread = bare_thread(pool, (org, project, actor, grant), "completed").await?;
        let sandbox = thread.to_string();
        sqlx::query("UPDATE team_work SET workspace_observation=$2 WHERE thread_id=$1")
            .bind(thread)
            .bind(json!({"sessionId":"minion-session","provider":"openshell","sandboxId":sandbox,"sandboxName":"tm-turnless","generation":1,"phase":"suspended","draftCheckpoint":stopped_with}))
            .execute(pool)
            .await?;
        let (b1, b2) = (Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,last_preview_at) VALUES($1,'openshell','starting',2,$2,'tm-turnless',now())")
            .bind(thread).bind(&sandbox).execute(pool).await?;
        sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,preview_ports,state) VALUES($1,$3,1,$4,'tm-turnless','http://127.0.0.1:1/','{3000}','revoked'),($2,$3,2,$4,'tm-turnless','http://127.0.0.1:1/','{3000}','active')")
            .bind(b1).bind(b2).bind(thread).bind(&sandbox).execute(pool).await?;
        sqlx::query("INSERT INTO team_delivery_suspensions(thread_id,generation,binding_id,operation_id,draft_checkpoint,acknowledged_at,stopped_at) VALUES($1,1,$2,'minion-suspend',$3,now(),now())")
            .bind(thread).bind(b1).bind(&stopped_with).execute(pool).await?;
        if message {
            sqlx::query("INSERT INTO team_deliveries(id,thread_id,text) VALUES($1,$2,'Also fix the footer.')")
                .bind(Uuid::new_v4()).bind(thread).execute(pool).await?;
        }
        lifecycle_action(
            state,
            &json!({"action":"ready","threadId":thread,"generation":2}),
        )
        .await?;
        threads.push(thread);
    }
    let [previewed, messaged] = threads[..] else {
        unreachable!()
    };
    let asked = |thread: Uuid| {
        sqlx::query_as::<_, (String, bool, Option<String>, Option<String>)>("SELECT e.phase,e.preview_hold_started_at IS NOT NULL,s.operation_id,s.draft_checkpoint FROM team_delivery_environments e LEFT JOIN team_delivery_suspensions s ON s.thread_id=e.thread_id AND s.generation=e.generation WHERE e.thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
    };
    assert_eq!(
        asked(previewed).await?,
        (
            "active".into(),
            true,
            Some("backstop:2".into()),
            Some(stopped_with.clone())
        ),
        "Studio asks for the turnless generation, deferred by the preview"
    );
    assert_eq!(
        status(state, actor, org, previewed).await?["workspace"]["previewHeld"],
        true
    );
    assert_eq!(
        asked(messaged).await?,
        ("active".into(), false, None, None),
        "a generation woken for a message runs a turn, which asks itself"
    );
    idle_one(state).await?;
    assert_eq!(asked(previewed).await?.0, "active", "the preview is in use");
    sqlx::query("UPDATE team_delivery_environments SET last_preview_at=now()-interval '11 minutes' WHERE thread_id=$1")
        .bind(previewed)
        .execute(pool)
        .await?;
    assert!(idle_one(state).await?);
    assert_eq!(
        asked(previewed).await?,
        (
            "suspend_requested".into(),
            false,
            Some("backstop:2".into()),
            Some(stopped_with)
        ),
        "idle for 11 minutes: suspended"
    );
    sqlx::query("DELETE FROM team_deliveries WHERE thread_id=$1")
        .bind(messaged)
        .execute(pool)
        .await?;
    Ok(())
}

/// One suspension that cannot be observed never stalls the others: a thread whose
/// grant ended has no turn left to wait for, and any other failure moves its thread
/// behind the rest.
async fn unstalled(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    grant: Uuid,
) -> anyhow::Result<()> {
    let ended = Uuid::new_v4();
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Ended',$5,now()-interval '1 minute')")
        .bind(ended).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(pool).await?;
    // Oldest first: an ended grant, then a live one whose history cannot be read
    // (it has no route), then a live one waiting behind both.
    let mut threads = Vec::new();
    for (age, grant) in [(3, ended), (2, grant), (1, grant)] {
        let thread = bare_thread(pool, (org, project, actor, grant), "running").await?;
        sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,updated_at) VALUES($1,'openshell','suspend_requested',1,$2,'tm-stalled',now()-make_interval(days=>$3))")
            .bind(thread).bind(thread.to_string()).bind(age).execute(pool).await?;
        threads.push(thread);
    }
    let row = |thread: Uuid| {
        sqlx::query_as::<_, (String, String, bool)>("SELECT e.phase,w.state,e.updated_at>now()-interval '1 minute' FROM team_delivery_environments e JOIN team_work w USING(thread_id) WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
    };
    assert!(reconcile_one(state).await?);
    assert_eq!(
        row(threads[0]).await?,
        ("quiesced".into(), "blocked".into(), true),
        "an ended grant leaves nothing running: the owner may stop it"
    );
    assert!(reconcile_one(state).await.is_err());
    assert_eq!(
        row(threads[1]).await?,
        ("suspend_requested".into(), "running".into(), true),
        "an unreadable history waits behind the rest"
    );
    let _ = reconcile_one(state).await;
    assert!(
        row(threads[2]).await?.2,
        "the next thread is still observed"
    );
    Ok(())
}

/// A tool result can print raw bytes, such as `head` of a binary file. Postgres `jsonb`
/// cannot hold U+0000, yet its history is copied and its finished turn observed.
async fn nul_history(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    actor: Uuid,
    grant: Uuid,
) -> anyhow::Result<()> {
    let events = [
        json!({"type":"turn.started","meta":{"id":"nul-1"}}),
        json!({"type":"tool.completed","meta":{"id":"nul-2"},"data":{"output":{"stdout":"==> src/app/favicon.ico <==\n\u{0}\u{0}\u{1}\u{0}","stderr":""}}}),
        json!({"type":"turn.completed","meta":{"id":"nul-3"}}),
        json!({"type":"session.waiting","meta":{"id":"nul-4"}}),
    ];
    let body = events.iter().map(|e| format!("{e}\n")).collect::<String>();
    let running_body = events[..2]
        .iter()
        .map(|e| format!("{e}\n"))
        .collect::<String>();
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let observed_finished = finished.clone();
    let harness = axum::Router::new().route(
        "/sandboxes/tm-nul/eve/v1/session/minion-session/stream",
        axum::routing::get(move || {
            let body = if observed_finished.load(std::sync::atomic::Ordering::SeqCst) {
                body.clone()
            } else {
                running_body.clone()
            };
            std::future::ready(body)
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, harness).await;
    });
    let thread = bare_thread(pool, (org, project, actor, grant), "running").await?;
    // A started thread's conversation carries the organization's execution profile.
    sqlx::query("UPDATE agent_conversations SET execution_tenant='contract',execution_project='contract',runtime_url='http://127.0.0.1:1/',application_revision='contract-revision' WHERE thread_id=$1")
        .bind(thread).execute(pool).await?;
    // Oldest of every suspension, so this scenario's thread is observed first.
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name,updated_at) VALUES($1,'openshell','active',1,$2,'tm-nul',now()-interval '30 days')")
        .bind(thread).bind(thread.to_string()).execute(pool).await?;
    sqlx::query("INSERT INTO team_delivery_bindings(id,thread_id,generation,sandbox_id,sandbox_name,route_url,preview_ports) VALUES($1,$2,1,$3,'tm-nul',$4,'{3000}')")
        .bind(Uuid::new_v4()).bind(thread).bind(thread.to_string())
        .bind(format!("http://127.0.0.1:{port}/sandboxes/tm-nul/")).execute(pool).await?;
    assert!(
        idle_one(state).await?,
        "idle without a draft requests retained suspension"
    );
    sqlx::query("UPDATE team_delivery_environments SET updated_at=now()-interval '30 days' WHERE thread_id=$1")
        .bind(thread).execute(pool).await?;
    assert!(reconcile_one(state).await?);
    let phase: String =
        sqlx::query_scalar("SELECT phase FROM team_delivery_environments WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    assert_eq!(
        phase, "suspend_requested",
        "a live turn still blocks a no-checkpoint idle stop"
    );
    finished.store(true, std::sync::atomic::Ordering::SeqCst);
    sqlx::query("UPDATE team_delivery_environments SET updated_at=now()-interval '30 days' WHERE thread_id=$1")
        .bind(thread).execute(pool).await?;
    let reconciled = reconcile_one(state).await;
    server.abort();
    assert!(reconciled?, "the thread is observed");
    let (phase, work): (String, String) = sqlx::query_as("SELECT e.phase,w.state FROM team_delivery_environments e JOIN team_work w USING(thread_id) WHERE thread_id=$1")
        .bind(thread).fetch_one(pool).await?;
    assert_eq!(
        (phase.as_str(), work.as_str()),
        ("quiesced", "ready"),
        "a finished turn quiesces"
    );
    let stdout: String = sqlx::query_scalar("SELECT e.event->'data'->'output'->>'stdout' FROM conversation_events e JOIN team_work w USING(conversation_id) WHERE w.thread_id=$1 AND e.event->>'type'='tool.completed'")
        .bind(thread).fetch_one(pool).await?;
    assert_eq!(
        stdout,
        "==> src/app/favicon.ico <==\n\u{FFFD}\u{FFFD}\u{1}\u{FFFD}"
    );
    // Native delivery links the conversation through team_work even when the
    // conversation-level thread ID is absent. Do not probe the lost session as
    // a retained workspace: the harness conceals missing sessions with a 403.
    let conversation: Uuid =
        sqlx::query_scalar("SELECT conversation_id FROM team_work WHERE thread_id=$1")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    let mut current = conversations::authorized(state, actor, conversation, "read").await?;
    current.thread = None;
    let mut replacement = route(state, conversation).await?.unwrap();
    replacement.binding = Uuid::new_v4();
    current.minion = Some(replacement);
    conversations::transcripts::recover_workspace_session(state, &mut current, actor).await?;
    assert_eq!(
        conversations::transcripts::sync(state, &current, actor).await?,
        conversations::transcripts::Sync::Lost,
        "delivery replacement ends the old session without contacting the missing harness"
    );
    Ok(())
}

/// A conversation in a serving workspace takes the organization's current owner and
/// keeps its session, so it names no retained owner. Without a recorded revision the
/// conversation's own revision is what Studio signs, and it is left alone.
async fn workspace_conversations_follow_the_current_owner(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    chief: Uuid,
    runtime: &str,
) -> anyhow::Result<()> {
    type Stamp = (Option<String>, Option<String>, Option<String>);
    const STAMP: &str = "SELECT runtime_url,application_revision,harness_session_id FROM agent_conversations WHERE id=$1";
    let current = crate::integrations::clients::organization_execution(org)?;
    assert_eq!(current.runtime_url, runtime);
    let before: Stamp = sqlx::query_as(STAMP).bind(chief).fetch_one(pool).await?;
    let retained = || {
        sqlx::query("UPDATE agent_conversations SET runtime_url='http://127.0.0.1:17316/',application_revision='source:retained',harness_session_id='kept-session' WHERE id=$1")
            .bind(chief)
    };
    let recorded = |revision: Option<&'static str>| {
        sqlx::query("UPDATE team_workspace_bindings SET application_revision=$2 WHERE project_id=$1 AND state='active'")
            .bind(project)
            .bind(revision)
    };
    let mut connection = pool.acquire().await?;
    retained().execute(pool).await?;
    recorded(None).execute(pool).await?;
    let followed =
        crate::integrations::current_owner::follow_workspaces(&mut connection, org, &current)
            .await?;
    assert_eq!(followed, 0, "an owner that reported no revision");
    recorded(Some("source:booted")).execute(pool).await?;
    let followed =
        crate::integrations::current_owner::follow_workspaces(&mut connection, org, &current)
            .await?;
    assert_eq!(followed, 1);
    let after: Stamp = sqlx::query_as(STAMP).bind(chief).fetch_one(pool).await?;
    assert_eq!(
        after,
        (
            Some(current.runtime_url.clone()),
            Some(current.revision.clone()),
            Some("kept-session".to_owned())
        )
    );
    sqlx::query("UPDATE agent_conversations SET runtime_url=$2,application_revision=$3,harness_session_id=$4 WHERE id=$1")
        .bind(chief)
        .bind(before.0)
        .bind(before.1)
        .bind(before.2)
        .execute(pool)
        .await?;
    Ok(())
}

/// A workspace generation admits a new external-agent root under the revision it
/// booted with, not the organization's current one, and the root's conversation is
/// stamped with it.
async fn workspace_admits_a_native_root_under_its_booted_revision(
    state: &AppState,
    pool: &PgPool,
    workspace: axum::http::HeaderMap,
    grant: Uuid,
) -> anyhow::Result<()> {
    let admit = |session: &str, revision: &str| {
        crate::intelligence::external_native::admit_for_test(
            state,
            workspace.clone(),
            json!({"grantId":grant,"sessionId":session,"applicationId":"system-agent",
                "applicationRevision":revision}),
        )
    };
    assert!(
        matches!(
            admit("native-root-current", "contract-revision").await,
            Err(AppError::Forbidden)
        ),
        "the organization's revision is not this generation's"
    );
    admit("native-root-booted", "source:booted").await?;
    let stamped: Option<String> = sqlx::query_scalar("SELECT c.application_revision FROM intelligence_external_native_sessions b JOIN agent_conversations c ON c.id=b.conversation_id WHERE b.root_session_id='native-root-booted'")
        .fetch_one(pool)
        .await?;
    assert_eq!(stamped.as_deref(), Some("source:booted"));
    Ok(())
}

/// Passive reads preserve the owner's quiet clock; messages and workspace callbacks
/// refresh it. Copied-output accounting is exercised through real HTTP transcripts in
/// `diagnostic::postgres_ordinary_silent_running_turn_stays_active`.
async fn only_traffic_counts_as_workspace_activity(
    state: &AppState,
    pool: &PgPool,
    project: Uuid,
    chief: Uuid,
    actor: Uuid,
) -> anyhow::Result<()> {
    let rest = || {
        sqlx::query("UPDATE team_workspaces SET last_activity_at=now()-interval '10 minutes' WHERE project_id=$1")
            .bind(project)
    };
    let quiet = || async {
        environment(state, project).await.map(|workspace| {
            workspace.expect("serving")["quietSeconds"]
                .as_i64()
                .unwrap()
        })
    };
    rest().execute(pool).await?;
    assert!(
        crate::team_work::workspace::route_without_activity(state, chief)
            .await?
            .is_some()
    );
    assert!(quiet().await? >= 600, "the transcript copy's read");
    // What the stream handler loads with, as often as a browser reopens the stream.
    // The fixture's workspace has no agent to answer, so only the route matters here.
    let _ = conversations::load_without_activity(state, actor, chief, "read").await;
    assert!(quiet().await? >= 600, "a viewer's event stream");
    crate::team_work::workspace::touch(state, project).await?;
    assert!(quiet().await? < 60, "workspace callback activity");
    rest().execute(pool).await?;
    assert!(
        crate::team_work::workspace::route(state, chief)
            .await?
            .is_some()
    );
    assert!(quiet().await? < 60, "a message");
    Ok(())
}

/// When the owner permanently parks a workspace with `failureClass = "startup_failed"`
/// and `nextAttemptAt = null`, hosted instances direct the person to Hamster support
/// and self-hosted instances direct them to an admin of their instance, without exposing
/// the internal "Studio" name.
#[test]
fn parked_workspace_startup_failed_message_names_hamster_support() {
    let hosted = crate::team_work::workspace::start_failed(
        Some("startup_failed"),
        None,
        Some("agent did not answer beyond the startup window"),
        true,
    );
    assert_eq!(
        hosted.to_string(),
        "Chief's workspace could not start. The workspace did not become ready. Contact the Hamster team at support@tryhamster.com to restore it."
    );
    let self_hosted = crate::team_work::workspace::start_failed(
        Some("startup_failed"),
        None,
        Some("agent did not answer beyond the startup window"),
        false,
    );
    assert_eq!(
        self_hosted.to_string(),
        "Chief's workspace could not start. The workspace did not become ready. Ask an admin of this instance to restore it."
    );
}
