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
async fn fixture(pool: &PgPool, url: String) -> anyhow::Result<(AppState, Member, Uuid, Uuid)> {
    // SAFETY: these ignored database tests run alone, one per process.
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "routing-test");
    }
    let identity = crate::identity_fixture::Fixture::start().await?;
    identity.enable_management();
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
        Resolution::Ready(_, context) => assert_eq!(context.project_id, Some(platform)),
        Resolution::Clarify(receipt) => panic!("the model required oss-sre only: {receipt}"),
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
        Resolution::Ready(_, context) => assert_eq!(context.project_id, Some(system)),
        Resolution::Clarify(receipt) => panic!("System holds oss-system: {receipt}"),
    }
    // A short name counts; both projects hold oss-sre, so the home project is kept.
    let shared = route("Tune the updater", "Change the oss-sre updater timer.");
    match project_routing::resolve(&state, &chief.context, &shared).await? {
        Resolution::Ready(_, context) => assert_eq!(context.project_id, Some(platform)),
        Resolution::Clarify(receipt) => panic!("Platform holds oss-sre: {receipt}"),
    }
    // Ownership is still enforced: no project holds both named repositories.
    let split = route(
        "Span two projects",
        "Change oss-dashboard and gethamster/oss-system together.",
    );
    match project_routing::resolve(&state, &chief.context, &split).await? {
        Resolution::Ready(_, context) => panic!("no project holds both: {:?}", context.project_id),
        Resolution::Clarify(receipt) => {
            assert_eq!(receipt["started"], false);
            assert_eq!(receipt["routingReason"], "repositories_unavailable");
        }
    }
    // A name that only continues a repository's name is not a mention of it.
    let unnamed = route("Polish the copy", "Reword the oss-system-docs banner.");
    match project_routing::resolve(&state, &chief.context, &unnamed).await? {
        Resolution::Ready(_, context) => panic!("nothing was named: {:?}", context.project_id),
        Resolution::Clarify(receipt) => {
            assert_eq!(receipt["started"], false);
            assert_eq!(receipt["routingReason"], "repositories_unidentified");
        }
    }
    Ok(())
}
