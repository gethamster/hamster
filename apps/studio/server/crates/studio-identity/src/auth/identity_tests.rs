use super::*;
use crate::{authz::Authorization, config::Config};
use std::sync::Arc;

#[test]
fn login_flow_session_tokens_are_bound_to_both_the_flow_and_browser() -> AppResult<()> {
    let key = uuid::Uuid::new_v4().simple().to_string();
    let sealed = studio_core::column_seal::seal_with(
        &key,
        studio_core::column_seal::IDENTITY_LOGIN_FLOW_SESSION_TOKEN,
        "flow",
        "browser",
        "session",
    )?;
    let open = |id, binding| identity::open_login_flow_token(Some(&key), id, binding, &sealed);
    assert_eq!(open("flow", "browser")?, "session");
    assert!(open("other", "browser").is_err());
    assert!(open("flow", "other").is_err());
    Ok(())
}

pub(crate) async fn state(pool: sqlx::PgPool) -> AppResult<AppState> {
    Ok(AppState {
        authz: Arc::new(Authorization::new(pool.clone()).await?),
        pool,
        config: Arc::new(Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:18410".parse().unwrap(),
            database_url: "isolated".into(),
            public_origin: "http://localhost:18410".into(),
            web_dir: "/nonexistent".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "identity-regression".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    })
}
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_identity_role_projection_preserves_local_authority() -> anyhow::Result<()> {
    studio_db::test_util::isolated("identity_roles",|pool| async move {
        let s=state(pool.clone()).await?;
        let owner=Uuid::new_v4();let user=Uuid::new_v4();
        for id in [owner,user] { sqlx::query("INSERT INTO users(id,name) VALUES($1,'Identity test')").bind(id).execute(&pool).await?; }
        let org=s.authz.bootstrap_org(owner).await?;
        let mut tx=pool.begin().await?;
        s.authz.synchronize_identity_role_in_tx(&mut tx,org,user,Some("admin")).await?;tx.commit().await?;
        s.authz.check(user,org,org,"manage_org").await?;
        for action in ["comment", "edit", "execute", "release", "manage_access", "delegate"] {
            s.authz.check(user,org,org,action).await?;
        }
        let grants:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM authz_grants WHERE org_id=$1 AND subject_id=$2 AND source='tenant_identity' ORDER BY id").bind(org).bind(user).fetch_all(&pool).await?;
        let mut tx=pool.begin().await?;
        s.authz.synchronize_identity_role_in_tx(&mut tx,org,user,Some("admin")).await?;tx.commit().await?;
        let repeated:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM authz_grants WHERE org_id=$1 AND subject_id=$2 AND source='tenant_identity' ORDER BY id").bind(org).bind(user).fetch_all(&pool).await?;
        assert_eq!(grants,repeated,"unchanged admin synchronization must preserve grants");
        let mut tx=pool.begin().await?;
        s.authz.synchronize_identity_role_in_tx(&mut tx,org,user,Some("member")).await?;tx.commit().await?;
        for action in ["read", "comment", "edit", "create", "execute", "approve", "release", "git_merge"] {
            s.authz.check(user,org,org,action).await?;
        }
        for action in ["manage_access", "manage_org", "delegate"] {
            assert!(s.authz.check(user,org,org,action).await.is_err(),"member downgrade must revoke {action}");
        }
        let mut tx=pool.begin().await?;
        s.authz.synchronize_identity_role_in_tx(&mut tx,org,user,Some("admin")).await?;tx.commit().await?;
        sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2").bind(org).bind(user).execute(&pool).await?;
        let mut tx=pool.begin().await?;
        s.authz.synchronize_identity_role_in_tx(&mut tx,org,user,Some("admin")).await?;tx.commit().await?;
        let active:bool=sqlx::query_scalar("SELECT active FROM memberships WHERE org_id=$1 AND user_id=$2").bind(org).bind(user).fetch_one(&pool).await?;
        assert!(!active,"provider role must not reactivate a locally suspended membership");
        assert!(s.authz.check(user,org,org,"manage_org").await.is_err());
        sqlx::query("UPDATE memberships SET active=true WHERE org_id=$1 AND user_id=$2").bind(org).bind(user).execute(&pool).await?;
        let mut seed=pool.acquire().await?;
        crate::authz::test_roles::seed_test_roles(&mut seed,org).await?;
        drop(seed);
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$2,'user',$3,id,'allow','manual' FROM authz_roles WHERE org_id=$2 AND name='Viewer'").bind(Uuid::new_v4()).bind(org).bind(user).execute(&pool).await?;
        let mut tx=pool.begin().await?;
        s.authz.synchronize_identity_role_in_tx(&mut tx,org,user,Some("admin")).await?;
        s.authz.synchronize_identity_role_in_tx(&mut tx,org,user,None).await?;tx.commit().await?;
        s.authz.check(user,org,org,"read").await?;
        assert!(s.authz.check(user,org,org,"manage_org").await.is_err(),"provider-owned admin grant must be revoked");
        assert!(s.authz.check(user,org,org,"execute").await.is_err(),"provider-owned execution grant must be revoked");
        let provider:i64=sqlx::query_scalar("SELECT count(*) FROM authz_grants WHERE org_id=$1 AND subject_id=$2 AND source='tenant_identity'").bind(org).bind(user).fetch_one(&pool).await?;
        assert_eq!(provider,0);Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_identity_member_converges_from_viewer_without_overriding_local_policy()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("identity_member_convergence",|pool| async move {
        let s=state(pool.clone()).await?;
        let owner=Uuid::new_v4();let user=Uuid::new_v4();let invited=Uuid::new_v4();
        for id in [owner,user,invited] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,'Identity test')").bind(id).execute(&pool).await?;
        }
        let org=s.authz.bootstrap_org(owner).await?;
        let mut seed=pool.acquire().await?;
        crate::authz::test_roles::seed_test_roles(&mut seed,org).await?;
        drop(seed);
        for id in [user,invited] {
            sqlx::query("INSERT INTO memberships(org_id,user_id,active) VALUES($1,$2,true)").bind(org).bind(id).execute(&pool).await?;
        }
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$2,'user',$3,id,'allow','tenant_identity' FROM authz_roles WHERE org_id=$2 AND name='Viewer'").bind(Uuid::new_v4()).bind(org).bind(user).execute(&pool).await?;
        let local_allow=Uuid::new_v4();let local_deny=Uuid::new_v4();
        for (id,role,effect) in [(local_allow,"Reviewer","allow"),(local_deny,"Executor","deny")] {
            sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$2,'user',$3,id,$4,'manual' FROM authz_roles WHERE org_id=$2 AND name=$5").bind(id).bind(org).bind(user).bind(effect).bind(role).execute(&pool).await?;
        }
        let mut tx=pool.begin().await?;
        s.authz.grant_invited_member_in_tx(&mut tx,org,invited).await?;
        s.authz.synchronize_identity_role_in_tx(&mut tx,org,user,Some("member")).await?;
        tx.commit().await?;
        let hosted:Vec<String>=sqlx::query_scalar("SELECT r.name FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id WHERE g.org_id=$1 AND g.subject_id=$2 AND g.source='tenant_identity' AND g.resource_id=$1 ORDER BY r.name").bind(org).bind(user).fetch_all(&pool).await?;
        let self_hosted:Vec<String>=sqlx::query_scalar("SELECT r.name FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id WHERE g.org_id=$1 AND g.subject_id=$2 AND g.source='invitation' AND g.resource_id=$1 ORDER BY r.name").bind(org).bind(invited).fetch_all(&pool).await?;
        assert_eq!(hosted,self_hosted,"hosted members must receive the self-hosted invited contributor roles");
        for action in ["comment","edit","create","approve"] {
            s.authz.check(user,org,org,action).await?;
        }
        for action in ["read","execute"] {
            assert!(s.authz.check(user,org,org,action).await.is_err(),"explicit local Executor deny must override projected {action} access");
        }
        let before:Vec<(Uuid,String,String)>=sqlx::query_as("SELECT id,effect,source FROM authz_grants WHERE org_id=$1 AND subject_id=$2 ORDER BY id").bind(org).bind(user).fetch_all(&pool).await?;
        assert!(before.contains(&(local_allow,"allow".into(),"manual".into())));
        assert!(before.contains(&(local_deny,"deny".into(),"manual".into())));
        let mut tx=pool.begin().await?;
        s.authz.synchronize_identity_role_in_tx(&mut tx,org,user,Some("member")).await?;
        tx.commit().await?;
        let after:Vec<(Uuid,String,String)>=sqlx::query_as("SELECT id,effect,source FROM authz_grants WHERE org_id=$1 AND subject_id=$2 ORDER BY id").bind(org).bind(user).fetch_all(&pool).await?;
        assert_eq!(before,after,"repeated member sync must preserve projected and local grants");
        sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2").bind(org).bind(user).execute(&pool).await?;
        let mut tx=pool.begin().await?;
        s.authz.synchronize_identity_role_in_tx(&mut tx,org,user,Some("member")).await?;
        tx.commit().await?;
        let active:bool=sqlx::query_scalar("SELECT active FROM memberships WHERE org_id=$1 AND user_id=$2").bind(org).bind(user).fetch_one(&pool).await?;
        assert!(!active,"member sync must preserve local suspension");
        for action in ["read","comment","edit","create","execute","approve"] {
            assert!(s.authz.check(user,org,org,action).await.is_err(),"local suspension must deny {action}");
        }
        let local:Vec<(Uuid,String,String)>=sqlx::query_as("SELECT id,effect,source FROM authz_grants WHERE org_id=$1 AND subject_id=$2 AND source='manual' ORDER BY id").bind(org).bind(user).fetch_all(&pool).await?;
        assert_eq!(local,before.into_iter().filter(|(_,_,source)|source=="manual").collect::<Vec<_>>(),"suspended member sync must preserve independent grants and denies");
        Ok(())
    }).await
}
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_identity_enrollment_is_session_bound_and_single_use() -> anyhow::Result<()> {
    studio_db::test_util::isolated("identity_enrollment",|pool| async move {
        let s=state(pool.clone()).await?;let user=Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Identity test')").bind(user).execute(&pool).await?;
        let first=CurrentUser{user_id:user,session_id:Uuid::new_v4()};let other=CurrentUser{user_id:user,session_id:Uuid::new_v4()};
        for current in [first,other] { sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'test','oidc',now()+interval '1 hour')").bind(current.session_id).bind(user).bind(current.session_id.to_string()).execute(&pool).await?; }
        let flow=identity_admin::enroll_flow(&s,&first,"subject","passkey",Some("passkey-id")).await?;
        assert!(matches!(identity_admin::consume_enrollment(&s,&other,"subject","passkey",&flow,Some("passkey-id")).await,Err(AppError::LoginExpired)));
        assert!(matches!(identity_admin::consume_enrollment(&s,&first,"another-subject","passkey",&flow,Some("passkey-id")).await,Err(AppError::LoginExpired)));
        identity_admin::consume_enrollment(&s,&first,"subject","passkey",&flow,Some("passkey-id")).await?;
        assert!(matches!(identity_admin::consume_enrollment(&s,&first,"subject","passkey",&flow,Some("passkey-id")).await,Err(AppError::LoginExpired)));
        let provider_flow=identity_admin::enroll_flow(&s,&first,"subject","provider",Some("hamster")).await?;
        assert!(matches!(identity_admin::consume_enrollment(&s,&other,"subject","provider",&provider_flow,Some("hamster")).await,Err(AppError::LoginExpired)));
        assert!(matches!(identity_admin::consume_enrollment(&s,&first,"subject","provider",&provider_flow,Some("another-provider")).await,Err(AppError::LoginExpired)));
        identity_admin::consume_enrollment(&s,&first,"subject","provider",&provider_flow,Some("hamster")).await?;
        assert!(matches!(identity_admin::consume_enrollment(&s,&first,"subject","provider",&provider_flow,Some("hamster")).await,Err(AppError::LoginExpired)));
        let flow=identity_admin::enroll_flow(&s,&first,"subject","totp",None).await?;
        sqlx::query("UPDATE identity_enrollment_flows SET expires_at=now()-interval '1 second'").execute(&pool).await?;
        assert!(matches!(identity_admin::consume_enrollment(&s,&first,"subject","totp",&flow,None).await,Err(AppError::LoginExpired)));Ok(())
    }).await
}
#[tokio::test]
async fn retired_native_login_never_verifies_credentials() -> anyhow::Result<()> {
    use tower::ServiceExt;
    let pool = sqlx::postgres::PgPoolOptions::new().connect_lazy("postgres://localhost/unused")?;
    let s = state(pool).await?;
    let response = super::router()
        .with_state(s)
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/auth/local/login")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    r#"{"username":"legacy","password":"anything"}"#,
                ))?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    Ok(())
}

#[tokio::test]
async fn dedicated_provider_session_revocation_invalidates_authority() -> anyhow::Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let revoked = Arc::new(AtomicBool::new(false));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let status = revoked.clone();
    let app=axum::Router::new().route("/v2/sessions/session-id",axum::routing::get(move|| {
        let revoked=status.load(Ordering::SeqCst);
        async move {
            if revoked { return (StatusCode::NOT_FOUND,Json(json!({}))); }
            (StatusCode::OK,Json(json!({"session":{"expirationDate":(chrono::Utc::now()+chrono::Duration::minutes(5)).to_rfc3339(),"factors":{"user":{"id":"subject"}}}})))
        }
    }));
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let mut credential = tempfile::NamedTempFile::new()?;
    use std::io::Write;
    writeln!(
        credential,
        "disposable-mock-service-token-no-provider-authority"
    )?;
    let z = identity::ZitadelClient::new(identity::IdentityConfig {
        api_url: format!("http://{address}"),
        issuer: format!("http://{address}"),
        service_token_file: credential.path().into(),
        service_key_file: None,
        client_id: "mock-client".into(),
        client_secret_file: None,
        org_id: "mock-org".into(),
        project_id: String::new(),
        hosted: false,
        bootstrap_subject: None,
        setup_token_file: None,
    })?;
    assert!(identity::provider_session_valid(&z, "session-id", "subject").await?);
    assert!(!identity::provider_session_valid(&z, "session-id", "another-user").await?);
    revoked.store(true, Ordering::SeqCst);
    assert!(
        !identity::provider_session_valid(&z, "session-id", "subject").await?,
        "central session termination must revoke Studio's provider authority"
    );
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema and loopback mock"]
async fn postgres_third_party_login_does_not_grant_studio_authority() -> anyhow::Result<()> {
    studio_db::test_util::isolated("third_party_identity",|pool| async move {
        use axum::{extract::Path,routing::{get,post}};
        use std::sync::atomic::{AtomicBool,AtomicUsize,Ordering};
        use tower::ServiceExt;
        let state=state(pool.clone()).await?;
        let callbacks=Arc::new(AtomicUsize::new(0));let completed=callbacks.clone();
        let foreign_org=Arc::new(AtomicBool::new(false));let user_org=foreign_org.clone();
        let listener=tokio::net::TcpListener::bind("127.0.0.1:0").await?;let address=listener.local_addr()?;
        let app=axum::Router::new()
            .route("/v2/sessions/provider-session",get(||async {Json(json!({"session":{"expirationDate":(chrono::Utc::now()+chrono::Duration::minutes(5)).to_rfc3339(),"factors":{"user":{"id":"provider-only-user"},"password":{"verifiedAt":chrono::Utc::now().to_rfc3339()}}}}))}))
            .route("/v2/settings/login",get(||async {Json(json!({"settings":{"allowLocalAuthentication":true}}))}))
            .route("/v2/users/provider-only-user/authentication_methods",get(||async {Json(json!({"authMethodTypes":[]}))}))
            .route("/v2/users/provider-only-user",get(move|| {let foreign=user_org.load(Ordering::SeqCst);async move {Json(json!({"user":{"state":"USER_STATE_ACTIVE","details":{"resourceOwner":if foreign{"foreign-org"}else{"provider-org"}}}}))}}))
            .route("/v2/oidc/auth_requests/{request}",get(|Path(request):Path<String>|async move {
                if request=="unknown-request" {return (StatusCode::NOT_FOUND,Json(json!({})));}
                (StatusCode::OK,Json(json!({"authRequest":{"clientId":if request=="studio-request"{"studio-client"}else{"rustfs-client"}}})))
            }).merge(post(move|Path(request):Path<String>,Json(body):Json<Value>| {
                let completed=completed.clone();async move {
                    completed.fetch_add(1,Ordering::SeqCst);
                    if request=="denied-request" { return (StatusCode::FORBIDDEN,Json(json!({"error":"project access denied"}))); }
                    assert_eq!(body["session"]["sessionId"],"provider-session");assert_eq!(body["session"]["sessionToken"],"provider-session-proof");
                    (StatusCode::OK,Json(json!({"callbackUrl":"http://localhost:18882/callback?code=disposable"})))
                }
            })));
        let server=tokio::spawn(async move{axum::serve(listener,app).await});
        let mut credential=tempfile::NamedTempFile::new()?;use std::io::Write;
        writeln!(credential,"disposable-mock-service-token-no-provider-authority")?;
        let z=identity::ZitadelClient::new(identity::IdentityConfig{api_url:format!("http://{address}"),issuer:format!("http://{address}"),service_token_file:credential.path().into(),service_key_file:None,client_id:"studio-client".into(),client_secret_file:None,org_id:"provider-org".into(),project_id:String::new(),hosted:true,bootstrap_subject:None,setup_token_file:None})?;
        let response=identity::complete(&state,&z,"provider-session","provider-session-proof",Some("third-party-request"),"browser-binding").await?;
        assert_eq!(response.status(),StatusCode::OK);assert!(!response.headers().contains_key(header::SET_COOKIE),"third-party completion must not issue a Studio cookie");
        assert_eq!(callbacks.load(Ordering::SeqCst),1);
        assert!(matches!(identity::complete(&state,&z,"provider-session","provider-session-proof",Some("studio-request"),"browser-binding").await,Err(AppError::Forbidden)),"the Studio client still needs workspace admission");
        assert_eq!(callbacks.load(Ordering::SeqCst),1,"Studio denial must precede provider completion");
        assert!(matches!(identity::complete(&state,&z,"provider-session","provider-session-proof",Some("denied-request"),"browser-binding").await,Err(AppError::Forbidden)),"provider project denial must remain authoritative");
        assert!(matches!(identity::complete(&state,&z,"provider-session","provider-session-proof",None,"browser-binding").await,Err(AppError::Forbidden)),"direct Studio login still requires membership");
        assert!(matches!(identity::complete(&state,&z,"provider-session","provider-session-proof",Some("unknown-request"),"browser-binding").await,Err(AppError::NotFound)),"unknown provider auth requests must fail closed");
        let before_foreign=callbacks.load(Ordering::SeqCst);foreign_org.store(true,Ordering::SeqCst);
        assert!(matches!(identity::complete(&state,&z,"provider-session","provider-session-proof",Some("third-party-request"),"browser-binding").await,Err(AppError::Unauthorized)),"third-party login cannot cross the configured identity organization");
        assert_eq!(callbacks.load(Ordering::SeqCst),before_foreign,"foreign identities must not reach provider callback completion");
        for table in ["users","external_identities","memberships","authz_grants","browser_sessions","identity_administrators"] {
            let count:i64=sqlx::query_scalar(&format!("SELECT count(*) FROM {table}")).fetch_one(&pool).await?;
            assert_eq!(count,0,"third-party login must leave {table} unchanged");
        }
        for path in ["/auth/session","/auth/tenants"] {
            let response=super::router().with_state(state.clone()).oneshot(axum::http::Request::builder().uri(path).body(axum::body::Body::empty())?).await?;
            assert_eq!(response.status(),StatusCode::UNAUTHORIZED,"provider login grants no Studio authority at {path}");
        }
        server.abort();Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL and dedicated identity env configuration; isolated schema only"]
async fn postgres_dedicated_authority_denies_legacy_sessions_without_data_changes()
-> anyhow::Result<()> {
    use tower::ServiceExt;
    if identity::IdentityConfig::from_env()?.is_none() {
        // Keep ordinary database CI independent of a running identity provider.
        // Per-child settings avoid process-global environment mutation in parallel tests.
        let result=std::process::Command::new(std::env::current_exe()?)
            .args(["--exact","auth::identity_tests::postgres_dedicated_authority_denies_legacy_sessions_without_data_changes","--ignored"])
            .env("STUDIO_OIDC_ISSUER","http://localhost:9")
            .env("STUDIO_ZITADEL_API_URL","http://127.0.0.1:9")
            .env("STUDIO_OIDC_CLIENT_ID","fixture")
            .env("STUDIO_ZITADEL_ORG_ID","fixture")
            .env("STUDIO_IDENTITY_MODE","local")
            .status()?;
        anyhow::ensure!(
            result.success(),
            "isolated dedicated-authority regression failed"
        );
        return Ok(());
    }
    studio_db::test_util::isolated("dedicated_authority",|pool| async move {
        let mut s=state(pool.clone()).await?;
        let config=Arc::make_mut(&mut s.config);config.smoke_token=Some("legacy-smoke-test-token-long-enough-for-validation".into());config.bootstrap_subject=Some("legacy-google-subject".into());config.google_client_id=Some("retained-google-client".into());
        let user=Uuid::new_v4();sqlx::query("INSERT INTO users(id,google_subject,name) VALUES($1,'legacy-google-subject','Retained legacy user')").bind(user).execute(&pool).await?;
        let org=s.authz.bootstrap_org(user).await?;sqlx::query("INSERT INTO browser_bootstraps(user_id,org_id) VALUES($1,$2)").bind(user).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO local_credentials(user_id,username,password_hash) VALUES($1,'retained-legacy','retained-original-hash')").bind(user).execute(&pool).await?;
        sqlx::query("INSERT INTO local_auth_grants(user_id,org_id) VALUES($1,$2)").bind(user).bind(org).execute(&pool).await?;
        let grants:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM authz_grants ORDER BY id").fetch_all(&pool).await?;
        for kind in ["google","federation","tenant","local","smoke"] {
            let id=Uuid::new_v4();let token=random()?;
            sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'csrf',$4,now()+interval '1 hour')").bind(id).bind(user).bind(hash(&token)).bind(kind).execute(&pool).await?;
            let response=super::router().with_state(s.clone()).oneshot(axum::http::Request::builder().uri("/auth/session").header(header::COOKIE,format!("{}={token}",cookie_name(&s,"session"))).body(axum::body::Body::empty())?).await?;
            assert_eq!(response.status(),StatusCode::UNAUTHORIZED,"dedicated policy must reject retained {kind} browser sessions");
            assert!(!super::session_active(&s,id,user).await?,"upgraded connections must reject retained {kind} sessions too");
        }
        for path in ["/auth/login?provider=google","/auth/consume?request=00000000-0000-0000-0000-000000000001&code=unused","/auth/local?code=unused"] {
            let response=super::router().with_state(s.clone()).oneshot(axum::http::Request::builder().uri(path).body(axum::body::Body::empty())?).await?;
            assert_eq!(response.status(),StatusCode::CONFLICT,"retired authority path must fail before provider or user writes: {path}");
        }
        let response=super::router().with_state(s.clone()).oneshot(axum::http::Request::builder().method("POST").uri("/auth/smoke").header(header::CONTENT_TYPE,"application/json").body(axum::body::Body::from(r#"{"identity":"must-not-be-created"}"#))?).await?;
        assert_eq!(response.status(),StatusCode::CONFLICT);
        let response=super::router().with_state(s.clone()).oneshot(axum::http::Request::builder().uri("/auth/callback?code=unused&state=unused").body(axum::body::Body::empty())?).await?;
        // A bad callback goes back to sign-in with an error (e2aefacf7); it must not set a session.
        assert_eq!(response.status(),StatusCode::SEE_OTHER,"legacy callback cannot issue independent authority even if legacy env flag is set");
        assert!(response.headers()[header::LOCATION].to_str()?.contains("identityError=expired"),"{:?}",response.headers());
        assert!(response.headers().get_all(header::SET_COOKIE).iter().all(|c|!c.to_str().unwrap_or("").starts_with(&cookie_name(&s,"session"))),"{:?}",response.headers());
        let response=super::router().with_state(s.clone()).oneshot(axum::http::Request::builder().uri("/auth/config").body(axum::body::Body::empty())?).await?;
        let body=axum::body::to_bytes(response.into_body(),65536).await?;let config:Value=serde_json::from_slice(&body)?;
        // The fixture's identity provider is unreachable, so this reads its login policy and fails; either way it never offers federation.
        assert!(config["providers"].as_array().is_none_or(|ps|ps.iter().all(|provider|provider["kind"]!="federation")),"legacy env flag must not re-enable direct provider login: {config}");
        let mut tx=pool.begin().await?;assert!(matches!(super::issue_session_in_tx(&s,&mut tx,user,"google",chrono::Utc::now().timestamp()+300,false).await,Err(AppError::Unauthorized)));tx.rollback().await?;
        let sessions:i64=sqlx::query_scalar("SELECT count(*) FROM browser_sessions").fetch_one(&pool).await?;assert_eq!(sessions,5,"old session records are retained without new bypass sessions");
        let after:Vec<Uuid>=sqlx::query_scalar("SELECT id FROM authz_grants ORDER BY id").fetch_all(&pool).await?;assert_eq!(after,grants,"credential cutover must preserve resource grants");
        let encoded:String=sqlx::query_scalar("SELECT password_hash FROM local_credentials WHERE user_id=$1").bind(user).fetch_one(&pool).await?;assert_eq!(encoded,"retained-original-hash");
        let users:i64=sqlx::query_scalar("SELECT count(*) FROM users").fetch_one(&pool).await?;assert_eq!(users,1);
        let active:bool=sqlx::query_scalar("SELECT active FROM memberships WHERE org_id=$1 AND user_id=$2").bind(org).bind(user).fetch_one(&pool).await?;assert!(active);Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_dedicated_dashboard_continuation_is_bound_and_single_use() -> anyhow::Result<()> {
    studio_db::test_util::isolated("dedicated_continuation",|pool| async move {
        let s=state(pool.clone()).await?;let continuation=Uuid::new_v4();
        sqlx::query("INSERT INTO federation_logins(state_hash,binding_hash,provider,issuer,nonce,verifier,continuation) VALUES($1,$2,'dedicated_identity','http://localhost:18883','nonce','verifier',$3)").bind(hash("login-state")).bind(hash("browser-binding")).bind(continuation).execute(&pool).await?;
        assert_eq!(identity::take_continuation(&s,"login-state","foreign-browser","http://localhost:18883").await?,None);
        assert_eq!(identity::take_continuation(&s,"login-state","browser-binding","http://foreign-issuer").await?,None);
        assert_eq!(identity::take_continuation(&s,"login-state","browser-binding","http://localhost:18883").await?,Some(continuation));
        assert_eq!(identity::take_continuation(&s,"login-state","browser-binding","http://localhost:18883").await?,None);Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema only"]
async fn postgres_session_reports_organization_and_installation_management() -> anyhow::Result<()> {
    let issuer = identity::IdentityConfig::from_env()?.map(|config| config.issuer);
    let configured = issuer.is_some();
    let issuer = issuer.unwrap_or_else(|| "http://localhost:9".into());
    studio_db::test_util::isolated("session_management",|pool| async move {
        let s=state(pool.clone()).await?;
        let admin=Uuid::new_v4();let member=Uuid::new_v4();
        for id in [admin,member] { sqlx::query("INSERT INTO users(id,name) VALUES($1,'Session test')").bind(id).execute(&pool).await?; }
        let org=s.authz.bootstrap_org(admin).await?;
        let mut tx=pool.begin().await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,'member')").bind(org).bind(member).execute(&mut *tx).await?;
        s.authz.grant_invited_member_in_tx(&mut tx,org,member).await?;tx.commit().await?;
        let mut sessions=Vec::new();
        for user in [admin,member] {
            let identity=Uuid::new_v4();let session=Uuid::new_v4();
            let token=random()?;
            sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,$3,$4)").bind(identity).bind(user).bind(&issuer).bind(user.to_string()).execute(&pool).await?;
            sqlx::query("INSERT INTO browser_sessions(id,user_id,identity_id,session_hash,csrf_token,login_kind,expires_at,provider_verified_at) VALUES($1,$2,$3,$4,'csrf','oidc',now()+interval '1 hour',now())").bind(session).bind(user).bind(identity).bind(hash(&token)).execute(&pool).await?;
            sessions.push((CurrentUser{user_id:user,session_id:session},token));
        }
        sqlx::query("INSERT INTO identity_administrators(identity_id) SELECT id FROM external_identities WHERE user_id=$1").bind(admin).execute(&pool).await?;
        for ((user,token),manages) in sessions.into_iter().zip([true,false]) {
            let mut headers=HeaderMap::new();
            headers.insert(header::COOKIE,format!("{}={token}",cookie_name(&s,"session")).parse()?);
            let auth = if configured {
                super::authenticated_session(&s,&headers,&Method::GET).await?
            } else {
                super::AuthenticatedSession {
                    user,
                    name: "Session test".into(),
                    email: None,
                    csrf_token: "csrf".into(),
                    login_kind: "oidc".into(),
                    expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
                    provider_session_id: None,
                    identity_subject: Some(user.user_id.to_string()),
                    identity_issuer: Some(issuer.clone()),
                    has_active_membership: true,
                    is_installation_admin: false,
                }
            };
            let response=super::session_with_auth(&s,&auth,&headers).await?;
            let body:Value=serde_json::from_slice(&axum::body::to_bytes(response.into_body(),65536).await?)?;
            assert_eq!(body["organizations"][0]["id"],json!(org));
            assert_eq!(body["organizations"][0]["canManageOrganization"],json!(manages),"only organization administrators manage the organization");
            assert_eq!(body["canManageInstance"],json!(configured&&manages),"only a configured installation administrator manages the installation");
        }
        Ok(())
    }).await?;
    if !configured {
        // Per-child settings avoid process-global environment mutation in parallel tests.
        let result=std::process::Command::new(std::env::current_exe()?)
            .args(["--exact","auth::identity_tests::postgres_session_reports_organization_and_installation_management","--ignored"])
            .env("STUDIO_OIDC_ISSUER","http://localhost:9")
            .env("STUDIO_ZITADEL_API_URL","http://127.0.0.1:9")
            .env("STUDIO_OIDC_CLIENT_ID","fixture")
            .env("STUDIO_ZITADEL_ORG_ID","fixture")
            .env("STUDIO_IDENTITY_MODE","local")
            .status()?;
        anyhow::ensure!(
            result.success(),
            "configured installation session regression failed"
        );
    }
    Ok(())
}

#[tokio::test]
async fn identity_transport_reuses_connections_without_caching_credentials() -> anyhow::Result<()> {
    use axum::{extract::ConnectInfo, http::HeaderMap, routing::get};
    use std::{collections::HashSet, io::Write, net::SocketAddr, sync::Mutex};
    let peers = Arc::new(Mutex::new(HashSet::new()));
    let observed = peers.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = Router::new().route(
        "/probe",
        get(
            move |ConnectInfo(peer): ConnectInfo<SocketAddr>, headers: HeaderMap| {
                let observed = observed.clone();
                async move {
                    observed.lock().unwrap().insert(peer);
                    Json(json!({"authorization":headers["authorization"].to_str().unwrap()}))
                }
            },
        ),
    );
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
    });
    for token in [
        "first-disposable-test-token",
        "second-disposable-test-token",
    ] {
        let mut credential = tempfile::NamedTempFile::new()?;
        writeln!(credential, "{token}")?;
        let client = identity::ZitadelClient::new(identity::IdentityConfig {
            api_url: format!("http://{address}"),
            issuer: format!("http://{address}"),
            service_token_file: credential.path().into(),
            service_key_file: None,
            client_id: "test".into(),
            client_secret_file: None,
            org_id: "test".into(),
            project_id: String::new(),
            hosted: false,
            bootstrap_subject: None,
            setup_token_file: None,
        })?;
        let response = client.request(reqwest::Method::GET, "/probe", None).await?;
        assert_eq!(response["authorization"], format!("Bearer {token}"));
    }
    assert_eq!(peers.lock().unwrap().len(), 1);
    server.abort();
    Ok(())
}

/// The session check `active` makes every 30 seconds says when the identity service gave
/// no answer (a restart): only then may a recent check stand in. A refusal or a missing
/// session is an answer.
#[tokio::test]
async fn a_session_check_tells_an_unanswered_identity_service_from_an_answer() -> anyhow::Result<()>
{
    use std::sync::atomic::{AtomicU16, Ordering};
    let session_status = Arc::new(AtomicU16::new(200));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let status = session_status.clone();
    let app = axum::Router::new()
        .route(
            "/v2/sessions/session-id",
            axum::routing::get(move || {
                let code = StatusCode::from_u16(status.load(Ordering::SeqCst)).unwrap();
                async move {
                    (code, Json(json!({"session":{"expirationDate":(chrono::Utc::now()+chrono::Duration::minutes(5)).to_rfc3339(),"factors":{"user":{"id":"subject"}}}})))
                }
            }),
        )
        .route(
            "/v2/users/subject",
            axum::routing::get(|| async { Json(json!({"user":{"state":"USER_STATE_ACTIVE"}})) }),
        )
        // A restarting service's front page, and an answer too large to read.
        .route(
            "/v2/sessions/html-session",
            axum::routing::get(|| async { (StatusCode::OK, "<html>Restarting</html>") }),
        )
        .route(
            "/v2/sessions/huge-session",
            axum::routing::get(|| async { (StatusCode::OK, "x".repeat(600 * 1024)) }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let mut credential = tempfile::NamedTempFile::new()?;
    use std::io::Write;
    writeln!(
        credential,
        "disposable-mock-service-token-no-provider-authority"
    )?;
    let client = |port: u16| {
        identity::ZitadelClient::new(identity::IdentityConfig {
            api_url: format!("http://127.0.0.1:{port}"),
            issuer: format!("http://{address}"),
            service_token_file: credential.path().into(),
            service_key_file: None,
            client_id: "mock-client".into(),
            client_secret_file: None,
            org_id: "mock-org".into(),
            project_id: String::new(),
            hosted: false,
            bootstrap_subject: None,
            setup_token_file: None,
        })
    };
    let z = client(address.port())?;
    let check = || identity::provider_session_and_user_active(&z, "session-id", "subject");
    assert!(matches!(check().await, Ok(true)));
    for (code, unanswered) in [
        (503, true),
        (502, true),
        (504, true),
        (401, false),
        (500, false),
    ] {
        session_status.store(code, Ordering::SeqCst);
        let failed = check().await.expect_err("a failed check");
        assert_eq!(failed.unanswered, unanswered, "{code}");
    }
    session_status.store(404, Ordering::SeqCst);
    assert!(
        matches!(check().await, Ok(false)),
        "a missing session is an answer"
    );
    // A 200 Studio cannot read is no answer, never a pass.
    for unreadable in ["html-session", "huge-session"] {
        let failed = identity::provider_session_and_user_active(&z, unreadable, "subject")
            .await
            .expect_err(unreadable);
        assert!(failed.unanswered, "{unreadable} must be no answer");
    }
    // Nothing listens: no answer.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await?
        .local_addr()?
        .port();
    let gone = client(closed)?;
    let failed = identity::provider_session_and_user_active(&gone, "session-id", "subject")
        .await
        .expect_err("no identity service");
    assert!(failed.unanswered);
    server.abort();
    Ok(())
}

/// Jeremiah's conditions (decision 37008aac), for browser sessions: with a recent pass
/// remembered, every answer refuses and only no answer rides through; a negative answer
/// or a refusal clears the pass at once; the pass is the exact session's and subject's.
#[test]
fn with_a_recent_pass_only_an_unanswered_check_rides_through() {
    use identity::{Failed, SessionCheck, settle_session_check};
    let answered = |error: AppError| Failed {
        error,
        unanswered: false,
    };
    let unanswered = || Failed {
        error: AppError::Unavailable("no answer".into()),
        unanswered: true,
    };
    let user = Uuid::new_v4();
    let pass = |session: Uuid| {
        assert_eq!(
            settle_session_check(
                session,
                user,
                "subject",
                std::time::Instant::now(),
                Ok(true)
            )
            .unwrap(),
            SessionCheck::Passed
        );
    };
    // Each answer during a remembered pass refuses, and clears the pass: a later outage refuses.
    for (case, checked) in [
        (
            "500",
            Err(answered(AppError::Unavailable("identity 500".into()))),
        ),
        ("refusal", Err(answered(AppError::Unauthorized))),
        ("missing or ended session", Ok(false)),
        ("inactive user", Ok(false)),
    ] {
        let session = Uuid::new_v4();
        pass(session);
        let settled =
            settle_session_check(session, user, "subject", std::time::Instant::now(), checked);
        assert!(
            !matches!(
                settled,
                Ok(SessionCheck::Passed | SessionCheck::RodeThrough)
            ),
            "{case} must refuse"
        );
        assert!(
            settle_session_check(
                session,
                user,
                "subject",
                std::time::Instant::now(),
                Err(unanswered())
            )
            .is_err(),
            "{case}: then an outage"
        );
    }
    // No answer rides through a recent pass of the same session and subject only.
    let session = Uuid::new_v4();
    pass(session);
    assert_eq!(
        settle_session_check(
            session,
            user,
            "subject",
            std::time::Instant::now(),
            Err(unanswered())
        )
        .unwrap(),
        SessionCheck::RodeThrough
    );
    assert!(
        settle_session_check(
            session,
            user,
            "another-subject",
            std::time::Instant::now(),
            Err(unanswered())
        )
        .is_err(),
        "wrong subject"
    );
    assert!(
        settle_session_check(
            Uuid::new_v4(),
            user,
            "subject",
            std::time::Instant::now(),
            Err(unanswered())
        )
        .is_err(),
        "another session"
    );
    // The window runs from the last real pass and ends at 120 seconds.
    let old = Uuid::new_v4();
    identity::remember_session_pass_at(
        old,
        "subject",
        std::time::Instant::now() - std::time::Duration::from_secs(119),
    );
    assert_eq!(
        settle_session_check(
            old,
            user,
            "subject",
            std::time::Instant::now(),
            Err(unanswered())
        )
        .unwrap(),
        SessionCheck::RodeThrough
    );
    identity::remember_session_pass_at(
        old,
        "subject",
        std::time::Instant::now() - std::time::Duration::from_secs(121),
    );
    assert!(
        settle_session_check(
            old,
            user,
            "subject",
            std::time::Instant::now(),
            Err(unanswered())
        )
        .is_err(),
        "past 120 seconds"
    );
}

/// A ride-through never extends the pass: the 120 seconds run from the last real pass.
/// Re-arming the pass when it stands in makes the second unanswered check pass.
#[tokio::test]
async fn a_session_ride_through_never_extends_the_pass() {
    use identity::{Failed, SessionCheck, settle_session_check};
    let unanswered = || Failed {
        error: AppError::Unavailable("no answer".into()),
        unanswered: true,
    };
    let (session, user) = (Uuid::new_v4(), Uuid::new_v4());
    identity::remember_session_pass_at(
        session,
        "subject",
        std::time::Instant::now() - std::time::Duration::from_secs(120)
            + std::time::Duration::from_millis(500),
    );
    let check = || {
        settle_session_check(
            session,
            user,
            "subject",
            std::time::Instant::now(),
            Err(unanswered()),
        )
    };
    assert_eq!(check().unwrap(), SessionCheck::RodeThrough);
    tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
    assert!(
        check().is_err(),
        "the 120 seconds end at the last real pass"
    );
}

/// A pass answering a question asked before a refusal never brings the session back.
#[test]
fn a_late_session_pass_does_not_outrun_a_refusal() {
    use identity::{Failed, SessionCheck, settle_session_check};
    let (session, user) = (Uuid::new_v4(), Uuid::new_v4());
    let asked = std::time::Instant::now();
    assert_eq!(
        settle_session_check(
            session,
            user,
            "subject",
            std::time::Instant::now(),
            Ok(false)
        )
        .unwrap(),
        SessionCheck::Refused
    );
    assert_eq!(
        settle_session_check(session, user, "subject", asked, Ok(true)).unwrap(),
        SessionCheck::Refused,
        "the refusal is the newer answer"
    );
    let unanswered = Failed {
        error: AppError::Unavailable("no answer".into()),
        unanswered: true,
    };
    assert!(
        settle_session_check(
            session,
            user,
            "subject",
            std::time::Instant::now(),
            Err(unanswered)
        )
        .is_err()
    );
}

/// A refusal also clears the 30-second shortcut on the session, so `active` cannot keep a
/// refused session through it; a pass sets it and a ride-through leaves it alone.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_a_refused_session_check_clears_the_shortcut() -> anyhow::Result<()> {
    studio_db::test_util::isolated("identity_ride_through", |pool| async move {
        use identity::{Failed, apply_session_check};
        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Ride-through test')").bind(user).execute(&pool).await?;
        let shortcut = |session: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>("SELECT provider_verified_at FROM browser_sessions WHERE id=$1")
                    .bind(session).fetch_one(&pool).await
            }
        };
        for (case, checked, kept) in [
            ("refused", Ok(false), false),
            ("500", Err(Failed { error: AppError::Unavailable("identity 500".into()), unanswered: false }), false),
        ] {
            let session = Uuid::new_v4();
            sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at,provider_verified_at) VALUES($1,$2,$3,'csrf','oidc',now()+interval '1 hour',now())")
                .bind(session).bind(user).bind(session.to_string()).execute(&pool).await?;
            let active = apply_session_check(&pool, session, user, "subject", std::time::Instant::now(), checked).await;
            assert!(!matches!(active, Ok(true)), "{case} must refuse");
            assert_eq!(shortcut(session).await?.is_some(), kept, "{case}: the shortcut is cleared");
        }
        // A pass sets the shortcut; a ride-through then leaves it as it was.
        let session = Uuid::new_v4();
        sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) VALUES($1,$2,$3,'csrf','oidc',now()+interval '1 hour')")
            .bind(session).bind(user).bind(session.to_string()).execute(&pool).await?;
        assert!(apply_session_check(&pool, session, user, "subject", std::time::Instant::now(), Ok(true)).await?);
        let passed = shortcut(session).await?.expect("a pass sets the shortcut");
        let unanswered = Failed { error: AppError::Unavailable("no answer".into()), unanswered: true };
        assert!(apply_session_check(&pool, session, user, "subject", std::time::Instant::now(), Err(unanswered)).await?);
        assert_eq!(shortcut(session).await?, Some(passed), "a ride-through does not move it");
        Ok(())
    }).await
}

#[test]
fn display_name_validation_trims_and_rejects_unsafe_input() {
    use identity_admin::{validate_display_name, zitadel_profile_for_update};

    assert_eq!(
        validate_display_name("  Edwin Chow  ").unwrap(),
        "Edwin Chow"
    );
    let exact_max = "é".repeat(200);
    assert_eq!(validate_display_name(&exact_max).unwrap(), exact_max);

    for bad in [
        "",
        "   ",
        &"a".repeat(201),
        "Edwin\nChow",
        "Edwin\rChow",
        "Edwin\tChow",
        "Edwin\0Chow",
        "\nEdwin",
        "Edwin <edwin@example.com>",
        "Edwin > Chow",
    ] {
        assert!(
            matches!(validate_display_name(bad), Err(AppError::Invalid(_))),
            "expected AppError::Invalid for {bad:?}"
        );
    }

    // Splits multi-word display names into givenName, familyName, and displayName so
    // ZITADEL emails ({{.FirstName}} {{.LastName}}) stay in sync with displayName.
    assert_eq!(
        zitadel_profile_for_update("Edwin Chow"),
        json!({"givenName": "Edwin", "familyName": "Chow", "displayName": "Edwin Chow"})
    );
    assert_eq!(
        zitadel_profile_for_update("  Edwin   C. Chow  "),
        json!({"givenName": "Edwin", "familyName": "C. Chow", "displayName": "Edwin   C. Chow"})
    );

    // Mononyms populate both givenName and familyName (matching dashboard-auth human_profile).
    assert_eq!(
        zitadel_profile_for_update("Edwin"),
        json!({"givenName": "Edwin", "familyName": "Edwin", "displayName": "Edwin"})
    );
    assert_eq!(
        zitadel_profile_for_update("  Cher  "),
        json!({"givenName": "Cher", "familyName": "Cher", "displayName": "Cher"})
    );
}

#[test]
fn hosted_account_profile_url_reflects_hosted_mode_and_validates_origin() {
    use super::federation::config::{FederationConfig, Mode};
    use super::hosted_account_profile_url;

    let off = FederationConfig::default();

    // Non-hosted local installs never report a hosted account.
    assert_eq!(
        hosted_account_profile_url(&off, false, "oidc", Some("https://account.example.test")),
        (false, None)
    );

    // Local recovery accounts on a hosted instance are managed locally, not on the account site.
    assert_eq!(
        hosted_account_profile_url(&off, true, "recovery", Some("https://account.example.test")),
        (false, None)
    );

    // Hosted OIDC sessions expose the normalized /settings/profile link from env origin.
    assert_eq!(
        hosted_account_profile_url(
            &off,
            true,
            "oidc",
            Some("  https://account.example.test/  ")
        ),
        (
            true,
            Some("https://account.example.test/settings/profile".into())
        )
    );

    // Loopback HTTP origins are allowed for local eval stacks.
    assert_eq!(
        hosted_account_profile_url(&off, true, "oidc", Some("http://127.0.0.1:18400")),
        (true, Some("http://127.0.0.1:18400/settings/profile".into()))
    );

    // Invalid or unsafe origins omit the link while still marking the session as hosted.
    for bad in [
        "",
        "   ",
        "javascript:alert(1)",
        "http://insecure.example.test",
        "https://account.example.test/extra-path",
        "https://account.example.test?foo=bar",
        "https://account.example.test#frag",
    ] {
        assert_eq!(
            hosted_account_profile_url(&off, true, "oidc", Some(bad)),
            (true, None),
            "expected unsafe origin {bad:?} to be rejected"
        );
    }

    // Legacy tenant federation mode uses federation.dashboard_origin.
    let tenant = FederationConfig {
        mode: Mode::Tenant,
        dashboard_origin: Some("https://platform.example.test".into()),
        ..Default::default()
    };
    assert_eq!(
        hosted_account_profile_url(&tenant, false, "tenant", None),
        (
            true,
            Some("https://platform.example.test/settings/profile".into())
        )
    );
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_self_service_profile_update_updates_user_and_audits() -> anyhow::Result<()> {
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    studio_db::test_util::isolated("identity_profile_update", |pool| async move {
        let mut s = state(pool.clone()).await?;
        let mut cfg = (*s.config).clone();
        cfg.smoke_token = Some("profile-test-smoke".into());
        s.config = Arc::new(cfg);

        let user = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name,email,active) VALUES($1,'Original Name','member@example.test',true)")
            .bind(user)
            .execute(&pool)
            .await?;
        let org = s.authz.bootstrap_org(user).await?;

        let raw_token = random()?;
        let csrf = random()?;
        sqlx::query(
            "INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) \
             VALUES($1,$2,$3,$4,'smoke',now()+interval '1 hour')",
        )
        .bind(Uuid::new_v4())
        .bind(user)
        .bind(hash(&raw_token))
        .bind(&csrf)
        .execute(&pool)
        .await?;

        let app = super::router().with_state(s.clone());
        let session_cookie = format!("{}={raw_token}", cookie_name(&s, "session"));

        // 1. Unauthenticated request returns 401.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri("/api/v1/identity/me/profile")
                    .header("content-type", "application/json")
                    .header("origin", &s.config.public_origin)
                    .body(Body::from(r#"{"name":"New Name"}"#))?,
            )
            .await?;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        // 2. Invalid names return 400 and leave users.name unchanged.
        for bad_json in [
            r#"{"name":""}"#,
            r#"{"name":"   "}"#,
            &format!(r#"{{"name":"{}"}}"#, "x".repeat(201)),
            r#"{"name":"Bad\nName"}"#,
            r#"{"name":"Bad <tag>"}"#,
        ] {
            let res = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("PATCH")
                        .uri("/api/v1/identity/me/profile")
                        .header("content-type", "application/json")
                        .header("origin", &s.config.public_origin)
                        .header("cookie", &session_cookie)
                        .header("x-studio-csrf", &csrf)
                        .body(Body::from(bad_json.to_owned()))?,
                )
                .await?;
            assert_eq!(res.status(), StatusCode::BAD_REQUEST, "input: {bad_json}");
        }

        // 3. Valid name trims, updates public.users.name, records audit event, and returns 200.
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri("/api/v1/identity/me/profile")
                    .header("content-type", "application/json")
                    .header("origin", &s.config.public_origin)
                    .header("cookie", &session_cookie)
                    .header("x-studio-csrf", csrf)
                    .body(Body::from(r#"{"name":"  Updated Name  "}"#))?,
            )
            .await?;
        assert_eq!(res.status(), StatusCode::OK);
        let body: Value = serde_json::from_slice(&to_bytes(res.into_body(), 4096).await?)?;
        assert_eq!(body, json!({ "name": "Updated Name" }));

        let stored: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
            .bind(user)
            .fetch_one(&pool)
            .await?;
        assert_eq!(stored, "Updated Name");

        let audited: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_events WHERE org_id = $1 AND actor_id = $2 AND action = 'identity.profile.update'",
        )
        .bind(org)
        .bind(user)
        .fetch_one(&pool)
        .await?;
        assert_eq!(audited, 1);

        // 4. GET /auth/session immediately reflects the updated name.
        let session_res = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/auth/session")
                    .header("cookie", &session_cookie)
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(session_res.status(), StatusCode::OK);
        let session_body: Value =
            serde_json::from_slice(&to_bytes(session_res.into_body(), 65536).await?)?;
        assert_eq!(session_body["user"]["name"], "Updated Name");
        Ok(())
    }).await
}
