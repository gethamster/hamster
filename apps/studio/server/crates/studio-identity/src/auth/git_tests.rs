use super::*;
use axum::{Json, routing::get};
use serde_json::json;
use tower::ServiceExt;

#[tokio::test]
async fn git_bursts_do_not_consume_interactive_signin_budget() -> anyhow::Result<()> {
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/unused")?;
    let state = super::super::identity_tests::state(pool).await?;
    let router = super::super::router().with_state(state);
    let cookie = format!("rate-fixture={}", Uuid::new_v4());
    for _ in 0..121 {
        let response = router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/internal/git/authorize")
                    .header(header::COOKIE, &cookie)
                    .body(axum::body::Body::empty())?,
            )
            .await?;
        assert_ne!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    }
    let response = router
        .oneshot(
            axum::http::Request::builder()
                .uri("/auth/session")
                .header(header::COOKIE, cookie)
                .body(axum::body::Body::empty())?,
        )
        .await?;
    assert_ne!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    Ok(())
}

fn headers(method: &str, path: &str) -> HeaderMap {
    HeaderMap::from_iter([
        (
            "x-original-method".parse().unwrap(),
            method.parse().unwrap(),
        ),
        ("x-original-uri".parse().unwrap(), path.parse().unwrap()),
        (
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer test-proof"),
        ),
    ])
}

#[test]
fn requests_are_classified_before_authorization() {
    for (method, path, action, repository) in [
        ("GET", "/git/", Access::Read, None),
        ("GET", "/git/api/v1", Access::Read, None),
        ("GET", "/git/api/v1/me", Access::Read, None),
        (
            "GET",
            "/git/api-browser/v1/authenticate",
            Access::Read,
            None,
        ),
        ("GET", "/git/services/api/owners", Access::Read, None),
        (
            "GET",
            "/git/team/app.git/info/refs?service=git-upload-pack",
            Access::Read,
            Some("team/app"),
        ),
        (
            "POST",
            "/git/team/app.git/git-upload-pack",
            Access::Read,
            Some("team/app"),
        ),
        (
            "GET",
            "/git/team/app.git/info/refs?service=git-receive-pack",
            Access::Write,
            Some("team/app"),
        ),
        (
            "POST",
            "/git/team/app.git/git-receive-pack",
            Access::Receive,
            Some("team/app"),
        ),
        (
            "POST",
            "/git/team/app.git/info/lfs/objects/batch",
            Access::Read,
            Some("team/app"),
        ),
        (
            "GET",
            "/git/team/app/api/tree/main",
            Access::Read,
            Some("team/app"),
        ),
        (
            "PUT",
            "/git/team/app/api/policy",
            Access::Admin,
            Some("team/app"),
        ),
        (
            "POST",
            "/git/team/app/api-browser/settings/validate",
            Access::Admin,
            Some("team/app"),
        ),
    ] {
        assert_eq!(
            target(&headers(method, path)).unwrap(),
            Target {
                repository: repository.map(str::to_owned),
                access: action
            }
        );
    }
    for (method, path) in [
        ("GET", "/git-other/team/app"),
        ("POST", "/git/"),
        ("GET", "https://foreign.invalid/git/team/app"),
        ("GET", "/git/team/../app/info/refs"),
        ("GET", "/git/team//app"),
        ("GET", "/git/team%2fapp/repo"),
        ("POST", "/git/team/app/unknown"),
        (
            "GET",
            "/git/team/app/info/refs?service=git-receive-pack&service=git-upload-pack",
        ),
    ] {
        assert!(target(&headers(method, path)).is_err(), "{method} {path}");
    }
}

#[test]
fn credential_destinations_are_fixed_loopback_endpoints() {
    for url in [
        "http://127.0.0.1:1234/_auth/me",
        "http://[::1]:1234/_auth/me",
        "https://localhost/_auth/me",
    ] {
        assert!(auth_url_checked(url).is_ok(), "{url}");
    }
    for url in [
        "http://remote.invalid/_auth/me",
        "https://remote.invalid/_auth/me",
        "http://user:secret@127.0.0.1/_auth/me",
        "http://127.0.0.1/_auth/me?target=x",
        "http://127.0.0.1/elsewhere",
    ] {
        assert!(auth_url_checked(url).is_err(), "{url}");
    }
}

async fn verifier(write: bool) -> (Config, tokio::task::JoinHandle<()>) {
    verifier_with_repos(write, vec!["app".into()]).await
}

async fn verifier_with_repos(
    write: bool,
    repositories: Vec<String>,
) -> (Config, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = Router::new().route(
        "/_auth/me",
        get(move |headers: HeaderMap| async move {
            assert!(!headers.contains_key("x-walgit-principal"));
            if headers
                .get(header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                != Some("Bearer test-proof")
            {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            Json(json!({"principal":"member@example.test","write":write})).into_response()
        }),
    );
    let app = app
        .route("/services/api/owners", get(|| async { Json(vec!["team"]) }))
        .route(
            "/services/api/owners/team",
            get(move || {
                let repositories = repositories.clone();
                async move { Json(repositories) }
            }),
        );
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (
        Config {
            auth_url: auth_url_checked(&format!("http://{address}/_auth/me")).unwrap(),
            services: HashSet::new(),
            merge_services: HashSet::new(),
            merge_authorization: None,
            read_authorization: None,
            member_authorization: None,
            delivery_authorizations: Vec::new(),
            organization: None,
        },
        task,
    )
}

#[tokio::test]
async fn service_bypass_still_requires_verified_identity_and_write_capability() -> anyhow::Result<()>
{
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/unused")?;
    let state = super::super::identity_tests::state(pool).await?;
    let (mut config, task) = verifier(false).await;
    config.services.insert("member@example.test".into());
    let mut request = headers("GET", "/git/team/app.git/info/refs?service=git-upload-pack");
    request.insert(
        "x-walgit-principal",
        HeaderValue::from_static("administrator"),
    );
    assert!(
        authorize_request(&state, &request, &config, None, None)
            .await
            .is_ok()
    );
    assert_eq!(
        authorize_request(
            &state,
            &headers("POST", "/git/team/app.git/git-receive-pack"),
            &config,
            None,
            None
        )
        .await,
        Err(StatusCode::FORBIDDEN)
    );
    request.insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer forged"),
    );
    assert_eq!(
        authorize_request(&state, &request, &config, None, None).await,
        Err(StatusCode::UNAUTHORIZED)
    );
    task.abort();
    Ok(())
}

/// Receive-pack has one authority, the receive route, which reads its ref commands.
/// The general route refuses every form of it, even for a writer it would otherwise
/// admit, so a URL form the edge's receive location misses fails closed.
#[tokio::test]
async fn general_route_refuses_every_receive_pack_form() -> anyhow::Result<()> {
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/unused")?;
    let state = super::super::identity_tests::state(pool).await?;
    let (mut config, task) = verifier(true).await;
    config.services.insert("member@example.test".into());
    for path in [
        "/git/team/app.git/git-receive-pack",
        "/git/team/app/git-receive-pack",
        "/git/team/app/api/git-receive-pack",
        "/git/team/app.git/api/git-receive-pack",
    ] {
        assert_eq!(
            authorize_request(&state, &headers("POST", path), &config, None, None).await,
            Err(StatusCode::FORBIDDEN),
            "{path}"
        );
    }
    assert!(
        authorize_request(
            &state,
            &headers("GET", "/git/team/app/info/refs?service=git-receive-pack"),
            &config,
            None,
            None
        )
        .await
        .is_ok(),
        "the push advertisement stays on the general route"
    );
    task.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and loopback identity fixtures"]
async fn postgres_git_permissions_follow_project_grants_and_revocation() -> anyhow::Result<()> {
    studio_db::test_util::isolated("git_permissions", |pool| async move {
        // Authorization must not acquire another connection while holding its transaction.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(2))
            .connect_with(pool.connect_options().as_ref().clone())
            .await?;
        let state = super::super::identity_tests::state(pool.clone()).await?;
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name,email) VALUES($1,'Git member','member@example.test')").bind(user).execute(&pool).await?;
        let owner = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Git owner')").bind(owner).execute(&pool).await?;
        let org = state.authz.bootstrap_org(owner).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)").bind(org).bind(user).execute(&pool).await?;
        sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,'https://identity.example.test','git-member')").bind(Uuid::new_v4()).bind(user).execute(&pool).await?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Git project','git-project')").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{\"name\":\"Git project\"}',$3)").bind(project).bind(org).bind(user).execute(&pool).await?;
        let repository = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'git-test','our-git','token','git-test','organization',$2,$3,'Git','git-provider','git-profile','{}','active')").bind(repository).bind(org).bind(user).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch) VALUES($1,$2,'team/app','main')").bind(repository).bind(project).execute(&pool).await?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let provider = Router::new().route("/v2/users/git-member", get(|| async { Json(json!({"user":{"userId":"git-member","state":"USER_STATE_ACTIVE","human":{"email":{"email":"member@example.test","isVerified":true}}}})) }));
        let provider_task = tokio::spawn(async move { axum::serve(listener, provider).await.unwrap() });
        let mut credential = tempfile::NamedTempFile::new()?;
        use std::io::Write;
        writeln!(credential, "fixture-service-token")?;
        let identity = ZitadelClient::new(super::super::identity::IdentityConfig {
            api_url: format!("http://{address}"), issuer: "https://identity.example.test".into(),
            service_token_file: credential.path().into(), service_key_file: None,
            client_id: "fixture".into(), client_secret_file: None, org_id: "fixture".into(),
            project_id: "fixture".into(), hosted: false, bootstrap_subject: None, setup_token_file: None,
        })?;
        let (mut config, verifier_task) = verifier(true).await;
        config.organization = Some(org);
        let mut tx = pool.begin().await?;
        // A member who can read but holds no Git action (the Contributor tier includes Git).
        crate::authz::test_roles::seed_test_roles(&mut tx, org).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$2,'user',$3,id,'allow','invitation' FROM authz_roles WHERE org_id=$2 AND name='Viewer'").bind(Uuid::new_v4()).bind(org).bind(user).execute(&mut *tx).await?;
        tx.commit().await?;
        assert_eq!(state.authz.accessible_projects(user).await?[0]["canReadGit"], json!(false));
        let read = headers("GET", "/git/team/app.git/info/refs?service=git-upload-pack");
        let write = headers("GET", "/git/team/app.git/info/refs?service=git-receive-pack");
        let role = Uuid::new_v4();
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Git test reader',ARRAY['git_read'])").bind(role).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'user',$4,$5,'allow','manual')").bind(grant).bind(org).bind(project).bind(user).bind(role).execute(&pool).await?;
        assert!(authorize_request(&state, &read, &config, Some(&identity), None).await.is_ok());
        assert_eq!(state.authz.accessible_projects(user).await?[0]["canReadGit"], json!(true));
        assert_eq!(authorize_request(&state, &write, &config, Some(&identity), None).await, Err(StatusCode::FORBIDDEN));
        sqlx::query("UPDATE authz_roles SET actions=ARRAY['git_read','git_write'] WHERE id=$1").bind(role).execute(&pool).await?;
        assert!(authorize_request(&state, &write, &config, Some(&identity), None).await.is_ok());
        sqlx::query("DELETE FROM authz_grants WHERE id=$1").bind(grant).execute(&pool).await?;
        assert_eq!(state.authz.accessible_projects(user).await?[0]["canReadGit"], json!(false));
        assert_eq!(authorize_request(&state, &read, &config, Some(&identity), None).await, Err(StatusCode::FORBIDDEN));
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'user',$4,$5,'allow','manual')").bind(grant).bind(org).bind(project).bind(user).bind(role).execute(&pool).await?;
        assert_eq!(authorize_request(&state, &headers("GET", "/git/team/unknown.git/info/refs"), &config, Some(&identity), None).await, Err(StatusCode::FORBIDDEN));
        assert_eq!(authorize_request(&state, &headers("PUT", "/git/team/app/api/policy"), &config, Some(&identity), None).await, Err(StatusCode::FORBIDDEN));
        // Listing names is allowed only when every advertised repository is bound and readable.
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$2,'user',$3,$4,'allow','manual')").bind(Uuid::new_v4()).bind(org).bind(user).bind(role).execute(&pool).await?;
        let listing = headers("GET", "/git/api/v1/owners");
        assert!(authorize_request(&state, &listing, &config, Some(&identity), None).await.is_ok());
        let denied = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'user',$4,$5,'deny','manual')").bind(denied).bind(org).bind(project).bind(user).bind(role).execute(&pool).await?;
        assert_eq!(authorize_request(&state, &listing, &config, Some(&identity), None).await, Err(StatusCode::FORBIDDEN));
        sqlx::query("DELETE FROM authz_grants WHERE id=$1").bind(denied).execute(&pool).await?;
        let (mut unbound_config, unbound_task) = verifier_with_repos(true, vec!["app".into(), "unregistered".into()]).await;
        unbound_config.organization = Some(org);
        assert_eq!(authorize_request(&state, &listing, &unbound_config, Some(&identity), None).await, Err(StatusCode::FORBIDDEN));
        unbound_task.abort();
        // Connecting the same repository to another project keeps every connecting
        // project's members able to reach it, and grants nothing to anyone else.
        let other = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Other project','other-project')").bind(other).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,data,creator_id) VALUES($1,$2,$1,$2,'project','{\"name\":\"Other project\"}',$3)").bind(other).bind(org).bind(user).execute(&pool).await?;
        let shared = Uuid::new_v4();
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'git-test','our-git','token','git-test-shared','organization',$2,$3,'Git','git-provider-shared','git-profile-shared','{}','active')").bind(shared).bind(org).bind(user).execute(&pool).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch) VALUES($1,$2,'team/app','main')").bind(shared).bind(other).execute(&pool).await?;
        sqlx::query("DELETE FROM authz_grants WHERE resource_id=$1 AND subject_id=$2 AND effect='allow' AND id<>$3").bind(org).bind(user).bind(grant).execute(&pool).await?;
        assert!(authorize_request(&state, &read, &config, Some(&identity), None).await.is_ok());
        assert!(authorize_request(&state, &write, &config, Some(&identity), None).await.is_ok());
        sqlx::query("DELETE FROM authz_grants WHERE id=$1").bind(grant).execute(&pool).await?;
        assert_eq!(authorize_request(&state, &read, &config, Some(&identity), None).await, Err(StatusCode::FORBIDDEN));
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) VALUES($1,$2,$3,'user',$4,$5,'allow','manual')").bind(Uuid::new_v4()).bind(org).bind(other).bind(user).bind(role).execute(&pool).await?;
        assert!(authorize_request(&state, &read, &config, Some(&identity), None).await.is_ok());
        sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2").bind(org).bind(user).execute(&pool).await?;
        assert_eq!(authorize_request(&state, &read, &config, Some(&identity), None).await, Err(StatusCode::FORBIDDEN));
        verifier_task.abort();
        provider_task.abort();
        Ok(())
    }).await
}
