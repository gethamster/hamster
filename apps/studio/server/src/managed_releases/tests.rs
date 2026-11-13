use super::*;
use axum::http::{HeaderMap, StatusCode};
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_managed_releases_authorizes_scope_without_delivery_runtime() -> anyhow::Result<()>
{
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let scratch = studio_db::test_util::TestSchema::create("managed_releases", 4).await?;
    let pool = scratch.pool();
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: std::env::var("TEST_DATABASE_URL")?,
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "managed-release-test".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let result = exercise(&state).await;
    scratch.drop().await?;
    result
}

async fn exercise(state: &AppState) -> anyhow::Result<()> {
    let actor = Uuid::new_v4();
    let stranger = Uuid::new_v4();
    let project = Uuid::new_v4();
    let initial_project = Uuid::new_v4();
    let mut tx = state.pool.begin().await?;
    for user in [actor, stranger] {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Managed release test')")
            .bind(user)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Releases','releases','tenant','repo')").bind(project).bind(org).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'New releases','new-releases')",
    )
    .bind(initial_project)
    .bind(org)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(initial_project).bind(org).bind(actor).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,42,'example','Organization')").bind(org).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,base_branch) VALUES($1,$2,42,43,'example/component','main','release')").bind(initial_project).bind(org).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO project_variables(project_id,environment,name,kind,value,consumers) VALUES($1,'qa','GREETING','variable','build-bound',ARRAY['build']),($1,'qa','DELIVERY_ONLY','variable','excluded',ARRAY['delivery'])")
        .bind(initial_project).execute(&mut *tx).await?;
    tx.commit().await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let initial_path = format!("/v1/managed/{org}/{initial_project}");
    let app = Router::new()
        .route(&format!("{initial_path}/configuration"), get(|| async { Json(Value::Null) }).put(move |Json(configuration):Json<Value>| async move {
            assert_eq!(configuration["revision"],1);
            assert_eq!(configuration["environment"],"qa");
            assert_eq!(configuration["variables"],json!({"GREETING":"build-bound"}));
            assert_eq!(configuration["source"]["tenant_id"],org.to_string());
            assert_eq!(configuration["source"]["project_id"],initial_project.to_string());
            assert_eq!(configuration["source"]["remote"],"https://github.com/example/component.git");
            assert_eq!(configuration["source"]["branch"],"release");
            assert_eq!(configuration["source"]["repository_id"],"43");
            assert_eq!(configuration["source"]["credential_broker"],"studio");
            StatusCode::NO_CONTENT
        }))
        .route("/v1/managed/tenant/repo/capabilities", get(|| async { Json(json!({"publication":false})) }))
        .route("/v1/managed/tenant/repo/configuration", get(|headers: HeaderMap| async move {
            assert_eq!(headers.get("authorization").unwrap(), "Bearer managed-fixture");
            Json(json!({"mode":"build_only","revision":1,"recipe":"release.json","platform":"linux/amd64","required_checks":["test"],"source":{"provider":"github","repository_id":"repo","branch":"main","credential_env":"PRIVATE_REFERENCE"}}))
        }).put(|headers: HeaderMap, Json(configuration): Json<Value>| async move {
            assert_eq!(headers.get("authorization").unwrap(), "Bearer managed-fixture");
            assert_eq!(configuration["source"]["credential_env"], "PRIVATE_REFERENCE");
            assert_eq!(configuration["source"]["branch"], "main");
            assert_eq!(configuration["revision"], 2);
            assert_eq!(configuration["recipe"], "ci/release.json");
            StatusCode::NO_CONTENT
        }))
        .route("/v1/managed/tenant/repo/builds", get(|| async { Json(json!([])) }))
        .route("/v1/managed/tenant/repo/builds/{build}", get(|Path(build): Path<String>| async move { Json(json!({"build":{"id":build},"result":null,"publications":[]})) }))
        .route("/v1/managed/tenant/repo/builds/{build}/artifacts/{digest}", get(|headers: HeaderMap, Path((_build, digest)): Path<(String, String)>| async move {
            use sha2::Digest;
            assert_eq!(headers.get("authorization").unwrap(), "Bearer managed-fixture");
            let content = b"verified artifact";
            let expected = hex::encode(sha2::Sha256::digest(content));
            assert_eq!(digest, expected);
            axum::response::Response::builder().header("content-length", content.len()).header("x-content-sha256", expected).body(axum::body::Body::from(content.as_slice())).unwrap()
        }))
        .route("/v1/managed/tenant/foreign/configuration", get(|| async { StatusCode::FORBIDDEN }));
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    // SAFETY: this ignored database probe runs alone in its own process.
    unsafe {
        std::env::set_var("STUDIO_MANAGED_RELEASES_URL", endpoint);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", json!({"repo":{"organizationId":org,"tenantId":"tenant","releasesToken":"managed-fixture"}}).to_string());
        std::env::remove_var("STUDIO_HARNESS_SERVICE_SECRET");
    }
    crate::dependency_preparations::exercise_permissions(
        state,
        org,
        actor,
        stranger,
        initial_project,
    )
    .await?;
    crate::dependency_preparations::slots_tests::exercise(state, org, initial_project).await?;
    let request = || {
        serde_json::from_value::<source_credentials::Request>(json!({
            "repository_id":"1","remote":"https://github.com/example/repository.git","branch":"main"
        }))
        .unwrap()
    };
    assert!(matches!(
        source_credentials::lease(
            State(state.clone()),
            Path(("tenant".into(), "repo".into())),
            HeaderMap::new(),
            Json(request())
        )
        .await,
        Err(AppError::Unauthorized)
    ));
    let mut headers = HeaderMap::new();
    headers.insert("authorization", "Bearer managed-fixture".parse()?);
    assert!(matches!(
        source_credentials::lease(
            State(state.clone()),
            Path(("tenant".into(), "repo".into())),
            headers.clone(),
            Json(request())
        )
        .await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        source_credentials::lease(
            State(state.clone()),
            Path(("tenant".into(), "foreign".into())),
            headers,
            Json(request())
        )
        .await,
        Err(AppError::Unauthorized)
    ));
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let outsider = CurrentUser {
        user_id: stranger,
        session_id: Uuid::new_v4(),
    };
    let result = overview(
        State(state.clone()),
        user,
        Path((org, project)),
        Query(Default::default()),
    )
    .await?
    .0;
    assert_eq!(result["available"], true);
    assert_eq!(result["configuration"]["source"]["branch"], "main");
    assert!(!result.to_string().contains("PRIVATE_REFERENCE"));
    assert!(!result.to_string().contains("managed-fixture"));
    let unchanged = serde_json::from_value::<mutations::Input>(
        json!({"mode":"build_only","recipe":"release.json","platform":"linux/amd64","requiredChecks":["test"],"expectedRevision":1}),
    )?;
    assert_eq!(
        mutations::save(
            State(state.clone()),
            user,
            Path((org, project)),
            Query(Default::default()),
            Json(unchanged)
        )
        .await?
        .0["revision"],
        1
    );
    let input = |revision| {
        serde_json::from_value::<mutations::Input>(json!({"mode":"build_only","recipe":"ci/release.json","platform":"linux/amd64","requiredChecks":["test"],"expectedRevision":revision})).unwrap()
    };
    let saved = mutations::save(
        State(state.clone()),
        user,
        Path((org, project)),
        Query(Default::default()),
        Json(input(1)),
    )
    .await?
    .0;
    assert_eq!(saved["revision"], 2);
    assert!(!saved.to_string().contains("PRIVATE_REFERENCE"));
    assert!(matches!(
        mutations::save(
            State(state.clone()),
            user,
            Path((org, project)),
            Query(Default::default()),
            Json(input(2))
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        mutations::save(
            State(state.clone()),
            outsider,
            Path((org, project)),
            Query(Default::default()),
            Json(input(1))
        )
        .await,
        Err(AppError::Forbidden)
    ));
    let audit: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE resource_id=$1 AND action='project.release.configure_requested'").bind(project).fetch_one(&state.pool).await?;
    assert_eq!(audit, 1);
    let build_id = "a".repeat(64);
    let detail = build(
        State(state.clone()),
        user,
        Path((org, project, build_id.clone())),
        Query(Default::default()),
    )
    .await?
    .0;
    assert_eq!(detail["build"]["id"], build_id);
    use sha2::Digest;
    let digest = hex::encode(sha2::Sha256::digest(b"verified artifact"));
    let response = artifacts::download(
        State(state.clone()),
        user,
        Path((org, project, build_id.clone(), digest.clone())),
        Query(Default::default()),
    )
    .await?;
    assert_eq!(response.headers()["content-disposition"], "attachment");
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    assert_eq!(
        axum::body::to_bytes(response.into_body(), 1024)
            .await?
            .as_ref(),
        b"verified artifact"
    );
    assert!(matches!(
        artifacts::download(
            State(state.clone()),
            outsider,
            Path((org, project, build_id, digest)),
            Query(Default::default()),
        )
        .await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        overview(
            State(state.clone()),
            outsider,
            Path((org, project)),
            Query(Default::default())
        )
        .await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        overview(
            State(state.clone()),
            user,
            Path((org, Uuid::new_v4())),
            Query(Default::default())
        )
        .await,
        Err(AppError::NotFound)
    ));
    // SAFETY: this ignored database probe runs alone in its own process.
    unsafe {
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", json!({"repo":{"organizationId":Uuid::new_v4(),"tenantId":"tenant","releasesToken":"managed-fixture"}}).to_string());
    }
    assert!(matches!(
        overview(
            State(state.clone()),
            user,
            Path((org, project)),
            Query(Default::default())
        )
        .await,
        Err(AppError::Forbidden)
    ));
    // SAFETY: this ignored probe runs alone, and enrollment is installation configuration.
    unsafe {
        std::env::set_var(
            "STUDIO_MANAGED_RELEASES_ORGANIZATIONS",
            json!([org]).to_string(),
        );
        std::env::set_var("STUDIO_MANAGED_RELEASES_TOKEN", "e".repeat(40));
    }
    assert!(client::token_for(org, &org.to_string(), &project.to_string())?.is_some());
    let initial = serde_json::from_value::<mutations::Input>(
        json!({"mode":"build_only","recipe":"release.json","platform":"linux/amd64","requiredChecks":["test"],"expectedRevision":0,"environment":"qa"}),
    )?;
    let created = mutations::save(
        State(state.clone()),
        user,
        Path((org, initial_project)),
        Query(Default::default()),
        Json(initial),
    )
    .await?
    .0;
    assert_eq!(created["revision"], 1);
    assert_eq!(created["source"]["branch"], "release");
    assert!(!created.to_string().contains("credential_broker"));

    assert!(client::token_for(stranger, &stranger.to_string(), &project.to_string())?.is_none());
    assert!(client::token_for(org, "another-tenant", &project.to_string())?.is_none());
    // SAFETY: this ignored database probe runs alone in its own process.
    unsafe {
        std::env::set_var(
            "STUDIO_BACKEND_CREDENTIALS_JSON",
            json!({initial_project.to_string(): {
                "organizationId": org,
                "tenantId": org.to_string(),
                "releasesToken": "managed-fixture",
                "releasesScope": {"tenantId": "tenant", "projectId": "repo"}
            }})
            .to_string(),
        );
    }
    let connected = overview(
        State(state.clone()),
        user,
        Path((org, initial_project)),
        Query(Default::default()),
    )
    .await?
    .0;
    assert_eq!(connected["available"], true);
    assert_eq!(connected["configurationEditable"], false);
    assert_eq!(connected["variablesChanged"], false);
    assert_eq!(connected["configuration"]["source"]["repositoryId"], "repo");
    assert!(matches!(
        mutations::save(
            State(state.clone()),
            user,
            Path((org, initial_project)),
            Query(Default::default()),
            Json(input(1))
        )
        .await,
        Err(AppError::Forbidden)
    ));
    assert!(matches!(
        client::Client::configured(stranger, &org.to_string(), &initial_project.to_string()),
        Err(AppError::Forbidden)
    ));
    moved_source_scopes(state, org, actor, project, initial_project).await?;
    server.abort();
    Ok(())
}

/// The old component's approval remains valid after its repository is moved,
/// and its backend scope cannot approve source from the other repository.
async fn moved_source_scopes(
    state: &AppState,
    org: Uuid,
    actor: Uuid,
    old: Uuid,
    other_old: Uuid,
) -> anyhow::Result<()> {
    let grouped = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Grouped sources','grouped-sources')")
        .bind(grouped).bind(org).execute(&state.pool).await?;
    let one = Uuid::new_v4();
    let two = Uuid::new_v4();
    let backend_one = Uuid::new_v4();
    let backend_two = Uuid::new_v4();
    let sha = "a".repeat(40);
    let tree = "b".repeat(40);
    for (repo, backend, original, evidence, name) in [
        (one, backend_one, old, old, "one"),
        (two, backend_two, other_old, grouped, "two"),
    ] {
        let remote = format!("https://forge.example/fixture/{name}.git");
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token',$2,'organization',$3,$4,'Our Git',$2,$2,$5,'active')")
            .bind(repo).bind(format!("source-{repo}")).bind(org).bind(actor)
            .bind(json!({"remote":remote})).execute(&state.pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected,access_project_id) VALUES($1,$2,$3,'main',true,$4)")
            .bind(repo).bind(grouped).bind(format!("fixture/{name}")).bind(original).execute(&state.pool).await?;
        sqlx::query("INSERT INTO source_release_scopes(project_id,provider,repository_id,backend_tenant_id,backend_project_id,credentials_project_id) VALUES($1,'our_git',$2,$3,$4,$5)")
            .bind(grouped).bind(repo.to_string()).bind(org.to_string()).bind(backend.to_string()).bind(original)
            .execute(&state.pool).await?;
        sqlx::query("INSERT INTO source_merged_revisions(project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at) VALUES($1,'our_git',$2,'refs/heads/main',$3,$4,$5,now())")
            .bind(evidence).bind(repo.to_string()).bind(&sha).bind(&tree).bind(format!("our_git:{repo}"))
            .execute(&state.pool).await?;
    }
    sqlx::query("UPDATE projects SET archived_at=now() WHERE id IN ($1,$2)")
        .bind(old)
        .bind(other_old)
        .execute(&state.pool)
        .await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {}", "e".repeat(40)).parse()?,
    );
    let ask = |repository: Uuid,
               name: &str|
     -> anyhow::Result<source_credentials::ApprovalRequest> {
        Ok(serde_json::from_value(json!({
            "repository_id":repository,"remote":format!("https://forge.example/fixture/{name}.git"),
            "branch":"main","commit_sha":sha,"tree_sha":tree
        }))?)
    };
    for (repo, backend, name) in [(one, backend_one, "one"), (two, backend_two, "two")] {
        let approved = source_credentials::approval(
            State(state.clone()),
            Path((org.to_string(), backend.to_string())),
            headers.clone(),
            Json(ask(repo, name)?),
        )
        .await?
        .0;
        assert_eq!(approved["approved"], true);
    }
    assert!(matches!(
        source_credentials::approval(
            State(state.clone()),
            Path((org.to_string(), backend_one.to_string())),
            headers,
            Json(ask(two, "two")?),
        )
        .await,
        Err(AppError::Forbidden)
    ));
    Ok(())
}
