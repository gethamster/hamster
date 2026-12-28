//! PostgreSQL contract for Chief's delivery routing with and without a decision model. With
//! one (the model broker), the model decides which repositories the work needs and a failed
//! call starts no work. Without one (no model broker, as on a self-hosted install without
//! OpenRouter), the repositories the brief names decide, and they still decide ownership.
use super::delegation_tests::{Member, member, state};
use super::project_routing::{self, Resolution};
use super::*;
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_delivery_routes_by_named_repositories_without_a_decision_model()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("delivery_without_model", move |pool| {
        without_model(pool, url)
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_a_configured_decision_model_still_decides_delivery_ownership()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("delivery_with_model", move |pool| with_model(pool, url)).await
}

/// Platform (home: oss-sre, oss-dashboard) and System (oss-sre, oss-system); Chief answers in
/// Platform and its connection also covers System.
pub(super) async fn fixture(
    pool: &PgPool,
    url: String,
) -> anyhow::Result<(AppState, Member, Uuid, Uuid)> {
    // SAFETY: these ignored database tests run alone, one per process.
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "routing-test");
    }
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
    // A delivery start signs in through it after this returns; one test per process.
    let identity = Box::leak(Box::new(identity));
    let _ = &identity;
    let state = state(
        pool,
        url,
        crate::authz::Authorization::new(pool.clone()).await?,
    );
    let actor = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Delivery requester')")
        .bind(actor)
        .execute(pool)
        .await?;
    let org = state.authz.bootstrap_org(actor).await?;
    // SAFETY: as above; Chief's execution for this organization only.
    unsafe {
        std::env::set_var("STUDIO_ORGANIZATION_EXECUTION_JSON", json!({org.to_string():{"tenantId":"routing-test","projectId":"chief","runtimeUrl":"http://127.0.0.1:1/","applicationId":"system-agent","revision":"routing-test"}}).to_string());
    }
    let (platform, system) = (Uuid::new_v4(), Uuid::new_v4());
    for (id, name) in [(platform, "Platform"), (system, "System")] {
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
            .bind(id)
            .bind(org)
            .bind(name)
            .bind(name.to_lowercase())
            .execute(pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(id).bind(org).bind(actor).execute(pool).await?;
    }
    for (project, repository) in [
        (platform, "gethamster/oss-sre"),
        (platform, "gethamster/oss-dashboard"),
        (system, "gethamster/oss-sre"),
        (system, "gethamster/oss-system"),
    ] {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state,public_config) VALUES($1,'routing-test','our-git','token',$2,'organization',$3,'Our Git',$2,'default','active','{\"remote\":\"http://127.0.0.1:1/fixture.git\"}')")
            .bind(id).bind(format!("source-{id}")).bind(org).execute(pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,$3,'main',true)")
            .bind(id).bind(project).bind(repository).execute(pool).await?;
    }
    let chief = member(&state, actor, org, platform).await?;
    sqlx::query(
        "INSERT INTO agent_connection_projects(connection_id,org_id,project_id) VALUES($1,$2,$3)",
    )
    .bind(chief.grant.id)
    .bind(org)
    .bind(system)
    .execute(pool)
    .await?;
    Ok((state, chief, platform, system))
}

async fn with_model(pool: PgPool, url: String) -> anyhow::Result<()> {
    use axum::{Json, Router, routing::post};
    // A loopback decision model: only oss-sre is required, whatever the brief names.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let broker = format!("http://{}", listener.local_addr()?);
    let app = Router::new().route(
        "/sessions/decision",
        post(|Json(request): Json<Value>| async move {
            let answers: serde_json::Map<String, Value> = request["questions"]
                .as_object()
                .expect("decision questions")
                .iter()
                .map(|(key, question)| {
                    let instruction = question["instructions"].as_str().unwrap_or_default();
                    let yes =
                        !key.starts_with('r') || instruction.contains("in gethamster/oss-sre?");
                    (key.clone(), json!({"noul": if yes { 1.0 } else { 0.0 }}))
                })
                .collect();
            Json(json!({"answers": answers}))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // SAFETY: this ignored database test runs alone, with a loopback decision fixture.
    unsafe {
        std::env::set_var("STUDIO_VERTEX_BROKER_URL", broker);
        std::env::set_var("STUDIO_VERTEX_BROKER_AUTHORITY", "isolated-routing-fixture");
    }
    let (state, chief, platform, _) = fixture(&pool, url).await?;
    // The model, not the names in the brief, decides: oss-sre keeps the home project.
    let request =
        json!({"title": "Fix delivery routing", "message": "The bug is in gethamster/oss-system."});
    match project_routing::resolve(&state, &chief.context, &request).await? {
        Resolution::Ready { context, .. } => assert_eq!(context.project_id, Some(platform)),
        Resolution::Unsure { context, .. } => {
            panic!("the model required oss-sre only: {:?}", context.project_id)
        }
    }
    // A configured model that fails starts no work and never falls back to the names.
    server.abort();
    let _ = server.await;
    assert!(matches!(
        project_routing::resolve(&state, &chief.context, &request).await,
        Err(AppError::Unavailable(_))
    ));
    Ok(())
}

async fn without_model(pool: PgPool, url: String) -> anyhow::Result<()> {
    // SAFETY: this ignored database test runs alone; with no broker, no decision model is
    // configured, as on an installation without one.
    unsafe {
        std::env::remove_var("STUDIO_VERTEX_BROKER_URL");
        std::env::remove_var("STUDIO_VERTEX_BROKER_AUTHORITY");
    }
    let (state, chief, platform, system) = fixture(&pool, url).await?;
    let route = |title: &str, message: &str| json!({"title": title, "message": message});

    // A named repository that only System holds routes there, away from the home project.
    let named = route(
        "Fix delivery routing",
        "The bug is in gethamster/oss-system.",
    );
    match project_routing::resolve(&state, &chief.context, &named).await? {
        Resolution::Ready { context, .. } => assert_eq!(context.project_id, Some(system)),
        Resolution::Unsure { context, .. } => {
            panic!("System holds oss-system: {:?}", context.project_id)
        }
    }
    // A short name counts; both projects hold oss-sre, so the home project is kept.
    let shared = route("Tune the updater", "Change the oss-sre updater timer.");
    match project_routing::resolve(&state, &chief.context, &shared).await? {
        Resolution::Ready { context, .. } => assert_eq!(context.project_id, Some(platform)),
        Resolution::Unsure { context, .. } => {
            panic!("Platform holds oss-sre: {:?}", context.project_id)
        }
    }
    // Ownership is still enforced: no project holds both named repositories.
    let split = route(
        "Span two projects",
        "Change oss-dashboard and gethamster/oss-system together.",
    );
    match project_routing::resolve(&state, &chief.context, &split).await? {
        Resolution::Ready { context, .. } => {
            panic!("no project holds both: {:?}", context.project_id)
        }
        // Never a question: the home project is the best guess, and nothing starts there.
        Resolution::Unsure {
            context,
            alternates,
            ..
        } => {
            assert_eq!(context.project_id, Some(platform));
            assert!(alternates.is_empty());
        }
    }
    // A name that only continues a repository's name is not a mention of it.
    let unnamed = route("Polish the copy", "Reword the oss-system-docs banner.");
    match project_routing::resolve(&state, &chief.context, &unnamed).await? {
        Resolution::Ready { context, .. } => panic!("nothing was named: {:?}", context.project_id),
        Resolution::Unsure { context, .. } => assert_eq!(context.project_id, Some(platform)),
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_the_delivery_gate_opens_held_threads_in_the_project_holding_the_code()
-> anyhow::Result<()> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    studio_db::test_util::isolated("delivery_gate", move |pool| gate(pool, url)).await
}

/// A risky fix ask with Chief's `startDelivery: true`, and a local-session record, both routed
/// by ownership: neither starts work, both land in System, and the receipt says why.
async fn gate(pool: PgPool, url: String) -> anyhow::Result<()> {
    use axum::{Json, Router, routing::post};
    // A loopback decision model: the work needs oss-system; "deploy" is risky; "local session"
    // is built elsewhere; nobody said "build it in the cloud".
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let broker = format!("http://{}", listener.local_addr()?);
    let gate_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = gate_calls.clone();
    let app = Router::new().route(
        "/sessions/decision",
        post(move |Json(request): Json<Value>| async move {
            if request["questions"].get("explicit").is_some() {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            let state = request["state"].as_str().unwrap_or_default().to_owned();
            let answers: serde_json::Map<String, Value> = request["questions"]
                .as_object()
                .expect("decision questions")
                .iter()
                .map(|(key, question)| {
                    let instruction = question["instructions"].as_str().unwrap_or_default();
                    let yes = match key.as_str() {
                        "elsewhere" => state.contains("local session"),
                        "explicit" | "nothing_asked" => false,
                        "risky" => state.contains("deploy"),
                        r if r.starts_with('r') && r[1..].parse::<u32>().is_ok() => {
                            instruction.contains("in gethamster/oss-system?")
                        }
                        _ => true,
                    };
                    (key.clone(), json!({"noul": if yes { 1.0 } else { 0.0 }}))
                })
                .collect();
            Json(json!({"answers": answers}))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // SAFETY: this ignored database test runs alone, with a loopback decision fixture.
    unsafe {
        std::env::set_var("STUDIO_VERTEX_BROKER_URL", broker);
        std::env::set_var("STUDIO_VERTEX_BROKER_AUTHORITY", "isolated-routing-fixture");
    }
    let (state, chief, platform, system) = fixture(&pool, url).await?;

    let risky = json!({
        "title": "Fix invite codes refused after three claims",
        "message": "Set the dashboard deploy settings so the client IP is read from the load balancer.",
        "startDelivery": true,
    });
    // The member's message this ask answers; a retry of it is the same ask.
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,'typed-0','agent_message','typed-0',$4,'complete')")
        .bind(chief.context.organization_id)
        .bind(chief.context.conversation_id)
        .bind(chief.context.actor_id)
        .bind(json!({"text": "Invite codes are refused after three claims.", "sourceKind": "human"}))
        .execute(&pool)
        .await?;
    let receipt = delegate(&state, &chief.context, &risky).await?;
    assert_eq!(receipt["startDelivery"], false, "{receipt}");
    assert_eq!(receipt["delivery"]["started"], false, "{receipt}");
    assert_eq!(receipt["delivery"]["reason"], "risky", "{receipt}");
    assert_eq!(receipt["delivery"]["offer"], true, "{receipt}");
    assert_eq!(receipt["project"]["id"], json!(system), "{receipt}");
    assert_eq!(
        receipt["title"],
        "Fix invite codes refused after three claims"
    );
    let note = receipt["note"].as_str().unwrap_or_default();
    assert!(note.starts_with("No work started"), "{note}");
    let thread: Uuid = receipt["threadId"].as_str().unwrap().parse()?;
    let brief: String = sqlx::query_scalar("SELECT brief FROM workspace_threads WHERE id=$1")
        .bind(thread)
        .fetch_one(&pool)
        .await?;
    assert!(
        brief.contains("load balancer"),
        "the record keeps Chief's brief: {brief}"
    );
    assert!(!has_work(&pool, thread).await?);

    // A retry of the same message replays the hold: no second model sample can start work.
    let asked = gate_calls.load(std::sync::atomic::Ordering::SeqCst);
    let again = delegate(&state, &chief.context, &risky).await?;
    assert_eq!(again["threadId"], receipt["threadId"], "{again}");
    assert_eq!(again["delivery"]["reason"], "risky", "{again}");
    assert_eq!(again["delivery"].get("asked"), None, "{again}");
    assert!(!has_work(&pool, thread).await?);
    assert_eq!(gate_calls.load(std::sync::atomic::Ordering::SeqCst), asked);
    assert!(matches!(
        delegate(&state, &chief.context, &json!([])).await,
        Err(AppError::Invalid(_))
    ));

    // The member's own typed words are what the gate reads; a relayed turn is not theirs.
    let said = |operation: &'static str, text: &'static str, provenance: Value| {
        let (pool, context) = (pool.clone(), chief.context.clone());
        async move {
            sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,$4,'agent_message',$4,$5,'complete')")
                .bind(context.organization_id)
                .bind(context.conversation_id)
                .bind(context.actor_id)
                .bind(operation)
                .bind(json!({"text": text, "sourceKind": "human", "provenance": provenance}))
                .execute(&pool)
                .await
        }
    };
    said(
        "typed-1",
        "Fix the deploy settings for the client IP.",
        Value::Null,
    )
    .await?;
    said(
        "relayed-1",
        "Build it in the cloud now.",
        json!({"forwardedBy": "agent"}),
    )
    .await?;
    // The older words are no go-ahead for the relayed turn: it holds without the model.
    let heard = delivery_gate::said(&state, &chief.context).await;
    assert!(heard.passed_on);
    assert_eq!(heard.words, None);
    let decided = gate_calls.load(std::sync::atomic::Ordering::SeqCst);
    let relayed = delegate(&state, &chief.context, &risky).await?;
    assert_eq!(relayed["threadId"], receipt["threadId"], "{relayed}");
    assert_eq!(relayed["delivery"]["reason"], "risky", "{relayed}");
    assert_eq!(
        gate_calls.load(std::sync::atomic::Ordering::SeqCst),
        decided
    );
    // A newer message from the member decides again (one more model call), and stays held:
    // it names a risky area and asks for no build.
    let text = "The deploy settings are wrong for the client IP.";
    said("typed-2", text, Value::Null).await?;
    let newer = delegate(&state, &chief.context, &risky).await?;
    assert_eq!(newer["threadId"], receipt["threadId"], "{newer}");
    assert_eq!(newer["delivery"]["reason"], "risky", "{newer}");
    assert_eq!(
        gate_calls.load(std::sync::atomic::Ordering::SeqCst),
        decided + 1
    );

    // A local session's record: another conversation of the same member.
    let mut local = chief.context.clone();
    local.conversation_id = Some(
        conversations::ensure_isolated(
            &state,
            chief.context.actor_id,
            chief.context.organization_id,
            None,
            Some(chief.grant.project_id),
            "chief-local-session",
        )
        .await?,
    );
    let ask = json!({
        "title": "Record the oss-system routing idea",
        "message": "Built in a local session on gethamster/oss-system, branch x. No delivery sandbox.",
        "startDelivery": false,
    });
    let receipt = delegate(&state, &local, &ask).await?;
    assert_eq!(
        receipt["delivery"]["reason"], "builds_elsewhere",
        "{receipt}"
    );
    assert_eq!(receipt["project"]["id"], json!(system), "{receipt}");

    // In a chat with no clear project, Chief is told to call again naming one. A project's name
    // is enough for that, and wins over the project the code would choose.
    let mut naming = chief.context.clone();
    naming.conversation_id = Some(
        conversations::ensure_isolated(
            &state,
            chief.context.actor_id,
            chief.context.organization_id,
            None,
            Some(chief.grant.project_id),
            "chief-named-project",
        )
        .await?,
    );
    sqlx::query("INSERT INTO backend_operations(org_id,resource_id,actor_id,operation_id,action,request_hash,request,state) VALUES($1,$2,$3,'unclear-0','agent_message','unclear-0',$4,'complete')")
        .bind(naming.organization_id)
        .bind(naming.conversation_id)
        .bind(naming.actor_id)
        .bind(json!({"chat": {"homeFallback": true}}))
        .execute(&pool)
        .await?;
    let start = async |project: Option<&str>| {
        let mut args = ask.clone();
        if let Some(project) = project {
            args["projectId"] = json!(project);
        }
        crate::intelligence::execute(&state, &naming, "team.delegate", args).await
    };
    match start(None).await {
        Err(AppError::InvalidCode { code, .. }) => assert_eq!(code, "project_unclear"),
        other => anyhow::bail!("the project is not clear: {other:?}"),
    }
    match start(Some("Finance")).await {
        Err(AppError::Invalid(why)) => assert!(why.contains("organization_list"), "{why}"),
        other => anyhow::bail!("no project has that name: {other:?}"),
    }
    let receipt = start(Some("platform")).await?;
    let opened: Uuid = receipt["threadId"].as_str().unwrap().parse()?;
    let home: Uuid = sqlx::query_scalar("SELECT project_id FROM resources WHERE id=$1")
        .bind(opened)
        .fetch_one(&pool)
        .await?;
    assert_eq!(home, platform, "{receipt}");
    server.abort();
    Ok(())
}
