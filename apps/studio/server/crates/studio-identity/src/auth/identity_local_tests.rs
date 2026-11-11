use super::*;
use std::{io::Write, sync::Arc};

#[test]
fn email_sign_in_rejects_handles_and_preserves_password_independence() {
    assert_eq!(
        email_address(" Owner@Example.test ").unwrap(),
        "owner@example.test"
    );
    for invalid in [
        "owner",
        "@example.test",
        "owner@",
        "owner @example.test",
        "owner@example@test",
    ] {
        assert!(email_address(invalid).is_err(), "{invalid}");
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_local_signup_keeps_workspaces_and_installation_authority_separate()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("local_signup", |pool| async move {
        let state = super::super::identity_tests::state(pool.clone()).await?;
        let fixture = signup_fixture(false).await?;
        let z = &fixture.client;
        let users = &fixture.users;
        let input = |email: &str, token: Option<&str>| SignupInput {
            email: email.into(), name: None, password: "fixture-current-password".into(),
            login_token: "fixture-binding".into(), setup_token: token.map(str::to_owned),
        };
        assert!(matches!(register(&state, z, input("owner@example.test", None)).await, Err(AppError::Forbidden)));
        assert!(users.lock().await.is_empty(), "failed first-owner proof must create no identity");
        assert_eq!(register(&state, z, input("owner@example.test", Some("disposable-first-owner-setup-token"))).await?.status(), StatusCode::OK);
        assert_eq!(register(&state, z, input("member@example.test", None)).await?.status(), StatusCode::OK);
        let first: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email='owner@example.test'").fetch_one(&pool).await?;
        let second: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE email='member@example.test'").fetch_one(&pool).await?;
        let first_org: Uuid = sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1").bind(first).fetch_one(&pool).await?;
        let second_org: Uuid = sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1").bind(second).fetch_one(&pool).await?;
        assert_ne!(first_org, second_org);
        state.authz.check(first, first_org, first_org, "manage_org").await?;
        state.authz.check(second, second_org, second_org, "manage_org").await?;
        assert!(state.authz.check(second, first_org, first_org, "read").await.is_err());
        let admins: Vec<Uuid> = sqlx::query_scalar("SELECT e.user_id FROM identity_administrators a JOIN external_identities e ON e.id=a.identity_id").fetch_all(&pool).await?;
        assert_eq!(admins, vec![first]);
        assert!(register(&state, z, input("member@example.test", None)).await.is_err());

        let subject = users.lock().await[1]["id"].as_str().unwrap().to_owned();
        users.lock().await[1]["password"] = json!(false);
        assert!(!z.password_configured(&subject).await?);
        z.change_password(&subject, None, "fixture-next-password").await?;
        assert!(z.password_configured(&subject).await?);
        assert!(z.change_password(&subject, None, "fixture-next-password").await.is_err());
        z.change_password(&subject, Some("fixture-current-password"), "fixture-next-password").await?;
        let unchanged: Uuid = sqlx::query_scalar("SELECT user_id FROM external_identities WHERE subject=$1").bind(&subject).fetch_one(&pool).await?;
        assert_eq!(unchanged, second);
        let native: i64 = sqlx::query_scalar("SELECT count(*) FROM local_credentials").fetch_one(&pool).await?;
        assert_eq!(native, 0);
        let external = z.request(HttpMethod::POST, "/v2/users/human", Some(json!({
            "email":{"email":"provider@example.test"},"profile":{"givenName":"Provider account"}
        }))).await?;
        let external_subject = external["userId"].as_str().unwrap();
        assert_eq!(complete(&state, z, external_subject, "fixture-proof", None, "binding").await?.status(), StatusCode::OK);
        let external_user: Uuid = sqlx::query_scalar("SELECT user_id FROM external_identities WHERE subject=$1").bind(external_subject).fetch_one(&pool).await?;
        let external_org: Uuid = sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1").bind(external_user).fetch_one(&pool).await?;
        assert_ne!(external_org, first_org);
        assert_ne!(external_org, second_org);
        assert!(state.authz.check(external_user, first_org, first_org, "read").await.is_err());
        sqlx::query("UPDATE memberships SET active=false WHERE user_id=$1").bind(external_user).execute(&pool).await?;
        assert!(matches!(complete(&state, z, external_subject, "fixture-proof", None, "binding").await, Err(AppError::Forbidden)), "returning login must not recreate a suspended membership");
        Ok(())
    }).await
}

fn setup_input(email: &str, proof: Option<&str>) -> SignupInput {
    SignupInput {
        email: email.into(),
        name: None,
        password: "fixture-current-password".into(),
        login_token: "fixture-binding".into(),
        setup_token: proof.map(str::to_owned),
    }
}

async fn signup_session(
    state: &AppState,
    response: Response,
) -> anyhow::Result<CurrentUser> {
    assert_eq!(response.status(), StatusCode::OK);
    let name = super::super::cookie_name(state, "session");
    let token = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| value.split(';').next()?.split_once('='))
        .find_map(|(key, value)| (key == name).then_some(value))
        .expect("successful setup or sign-in must return a browser session cookie");
    let session_hash = super::super::hash(token);
    drop(response);
    let row = sqlx::query(
        "SELECT user_id,id,login_kind FROM browser_sessions WHERE session_hash=$1 AND expires_at>now()",
    )
    .bind(session_hash)
    .fetch_one(&state.pool)
    .await?;
    assert_eq!(row.get::<String, _>("login_kind"), "recovery");
    Ok(CurrentUser {
        user_id: row.get("user_id"),
        session_id: row.get("id"),
    })
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_standalone_first_owner_setup_survives_restart() -> anyhow::Result<()> {
    studio_db::test_util::isolated("standalone_owner", |pool| async move {
        let state = super::super::identity_tests::state(pool.clone()).await?;
        let fixture = signup_fixture(true).await?;
        let z = &fixture.client;
        for proof in [None, Some("wrong-setup-token")] {
            assert!(matches!(
                register(&state, z, setup_input("owner@example.test", proof)).await,
                Err(AppError::Forbidden)
            ));
            assert!(fixture.users.lock().await.is_empty(), "invalid setup proof must not create a provider user");
        }
        let (first, competing) = tokio::join!(
            register(
                &state, z,
                setup_input("owner@example.test", Some("disposable-first-owner-setup-token")),
            ),
            register(
                &state, z,
                setup_input("competing-owner@example.test", Some("disposable-first-owner-setup-token")),
            ),
        );
        let response = match (first, competing) {
            (Ok(response), Err(AppError::Forbidden))
            | (Err(AppError::Forbidden), Ok(response)) => response,
            _ => panic!("concurrent valid setup requests must produce exactly one success and one Forbidden"),
        };
        assert_eq!(fixture.users.lock().await.len(), 1, "only the winning setup may create a provider user");
        let admins: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_administrators")
            .fetch_one(&pool).await?;
        assert_eq!(admins, 1, "concurrent setup must designate exactly one installation administrator");
        let owner = signup_session(&state, response).await?;
        let (subject, recovery): (String, bool) = sqlx::query_as(
            "SELECT subject,recovery FROM external_identities WHERE user_id=$1 AND issuer=$2",
        ).bind(owner.user_id).bind(&z.config.issuer).fetch_one(&pool).await?;
        assert!(recovery, "hosted setup must designate the owner as a recovery identity");
        assert!(installation_admin(&pool, &owner, &z.config.issuer).await?);
        let org: Uuid = sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1")
            .bind(owner.user_id).fetch_one(&pool).await?;
        state.authz.check(owner.user_id, org, org, "manage_org").await?;
        for proof in [Some("disposable-first-owner-setup-token"), None] {
            assert!(matches!(
                register(&state, z, setup_input("second@example.test", proof)).await,
                Err(AppError::Forbidden)
            ), "neither the same setup capability nor ordinary signup may add another hosted identity");
            assert_eq!(fixture.users.lock().await.len(), 1);
        }

        let mut tx = pool.begin().await?;
        let former = ensure_identity(
            &mut tx, &z.config.issuer, "former-owner", "Former owner", None, false,
        ).await?;
        sqlx::query("INSERT INTO identity_administrators(identity_id) SELECT id FROM external_identities WHERE user_id=$1")
            .bind(former).execute(&mut *tx).await?;
        tx.commit().await?;
        let restarted = ZitadelClient::new(z.config.clone())?;
        assert_eq!(retire_former_owners(&pool, &restarted.config).await?, 1);
        assert!(installation_admin(&pool, &owner, &restarted.config.issuer).await?,
            "startup must preserve the setup owner's real session authority");
        assert_eq!(retire_former_owners(&pool, &restarted.config).await?, 0);
        let former_admin: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM identity_administrators a JOIN external_identities e ON e.id=a.identity_id WHERE e.user_id=$1)",
        ).bind(former).fetch_one(&pool).await?;
        assert!(!former_admin, "startup must still retire non-recovery administrators");
        let signed_in = complete(
            &state, &restarted, &subject, "fixture-session-proof", None, "fixture-binding",
        ).await?;
        let returning = signup_session(&state, signed_in).await?;
        assert_eq!(returning.user_id, owner.user_id);
        assert_ne!(returning.session_id, owner.session_id);
        assert!(installation_admin(&pool, &returning, &restarted.config.issuer).await?);

        let without_setup = IdentityConfig {
            setup_token_file: None,
            ..restarted.config.clone()
        };
        assert_eq!(retire_former_owners(&pool, &without_setup).await?, 1,
            "recovery administrators are preserved only for a setup-enabled installation");
        sqlx::query("INSERT INTO identity_administrators(identity_id) SELECT id FROM external_identities WHERE user_id IN ($1,$2)")
            .bind(owner.user_id).bind(former).execute(&pool).await?;
        let upstream_owned = IdentityConfig {
            bootstrap_subject: Some("former-owner".into()),
            ..restarted.config.clone()
        };
        assert_eq!(retire_former_owners(&pool, &upstream_owned).await?, 1);
        assert!(!installation_admin(&pool, &returning, &upstream_owned.issuer).await?,
            "a configured upstream bootstrap subject must retire the former setup owner");
        let retained: Vec<Uuid> = sqlx::query_scalar(
            "SELECT e.user_id FROM identity_administrators a JOIN external_identities e ON e.id=a.identity_id",
        ).fetch_all(&pool).await?;
        assert_eq!(retained, vec![former]);
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_standalone_first_owner_refuses_ineligible_installations() -> anyhow::Result<()> {
    for case in ["upstream_owner", "no_setup_file", "existing_user", "existing_org", "empty_setup_file", "whitespace_setup_file"] {
        studio_db::test_util::isolated("standalone_ineligible", |pool| async move {
            let state = super::super::identity_tests::state(pool.clone()).await?;
            let fixture = signup_fixture(true).await?;
            let mut config = fixture.client.config.clone();
            match case {
                "upstream_owner" => config.bootstrap_subject = Some("upstream-owner".into()),
                "no_setup_file" => config.setup_token_file = None,
                "empty_setup_file" | "whitespace_setup_file" => {
                    let secret = if case == "empty_setup_file" { "" } else { " \t\n" };
                    tokio::fs::write(fixture._setup.path(), secret).await?;
                }
                "existing_user" => {
                    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Existing user')")
                        .bind(Uuid::new_v4()).execute(&pool).await?;
                }
                "existing_org" => {
                    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Existing workspace','existing')")
                        .bind(Uuid::new_v4()).execute(&pool).await?;
                }
                _ => unreachable!(),
            }
            let z = ZitadelClient::new(config)?;
            for proof in [None, Some(""), Some("disposable-first-owner-setup-token")] {
                assert!(matches!(
                    register(
                        &state, &z,
                        setup_input("owner@example.test", proof),
                    ).await,
                    Err(AppError::Forbidden)
                ), "{case} must refuse setup regardless of the supplied proof");
                assert!(fixture.users.lock().await.is_empty(), "{case} must not create a provider user");
            }
            let admins: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_administrators")
                .fetch_one(&pool).await?;
            assert_eq!(admins, 0, "{case} must not grant installation authority");
            Ok(())
        }).await?;
    }
    Ok(())
}

struct SignupFixture {
    client: ZitadelClient,
    users: Arc<tokio::sync::Mutex<Vec<Value>>>,
    _credential: tempfile::NamedTempFile,
    _setup: tempfile::NamedTempFile,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Drop for SignupFixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn signup_fixture(hosted: bool) -> anyhow::Result<SignupFixture> {
        let users = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
        let fixture = users.clone();
        let app = Router::new().fallback(move |request: axum::extract::Request| {
            let fixture = fixture.clone();
            async move {
                let path = request.uri().path().to_owned();
                let method = request.method().clone();
                let bytes = axum::body::to_bytes(request.into_body(), 16384).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let mut users = fixture.lock().await;
                let value = match (method.as_str(), path.as_str()) {
                    ("POST", "/v2/users/human") => {
                        if users.iter().any(|user| user["email"] == body["email"]["email"]) {
                            return (StatusCode::CONFLICT, Json(json!({})));
                        }
                        let id = Uuid::new_v4().to_string();
                        users.push(json!({"id":id,"email":body["email"]["email"],"name":body["profile"]["givenName"],"password":body.get("password").is_some()}));
                        json!({"userId":id})
                    }
                    ("POST", "/v2/sessions") => json!({"sessionId":body["checks"]["user"]["userId"],"sessionToken":"fixture-session-proof"}),
                    ("GET", "/v2/settings/login") => json!({"settings":{"allowLocalAuthentication":!hosted,"allowExternalIdp":true}}),
                    _ if path.starts_with("/v2/sessions/") => {
                        let id = path.trim_start_matches("/v2/sessions/");
                        json!({"session":{"expirationDate":(chrono::Utc::now()+chrono::Duration::minutes(5)).to_rfc3339(),"factors":{"user":{"id":id},"password":{"verifiedAt":chrono::Utc::now().to_rfc3339()}}}})
                    }
                    _ if path.ends_with("/authentication_methods") => {
                        let id = path.trim_start_matches("/v2/users/").trim_end_matches("/authentication_methods");
                        let configured = users.iter().find(|user| user["id"] == id).unwrap()["password"] == true;
                        json!({"authMethodTypes":if configured {vec!["AUTHENTICATION_METHOD_TYPE_PASSWORD"]} else {vec![]}})
                    }
                    _ if method == axum::http::Method::POST && path.ends_with("/password") => {
                        let id = path.trim_start_matches("/v2/users/").trim_end_matches("/password");
                        let user = users.iter_mut().find(|user| user["id"] == id).unwrap();
                        if user["password"] == true && body["currentPassword"] != "fixture-current-password" {
                            return (StatusCode::BAD_REQUEST, Json(json!({})));
                        }
                        assert_eq!(body["newPassword"]["password"], "fixture-next-password");
                        user["password"] = json!(true);
                        json!({})
                    }
                    _ if path.starts_with("/v2/users/") => {
                        let id = path.trim_start_matches("/v2/users/");
                        let user = users.iter().find(|user| user["id"] == id).unwrap();
                        json!({"user":{"state":"USER_STATE_ACTIVE","details":{"resourceOwner":"fixture-org"},"human":{"profile":{"displayName":user["name"]},"email":{"email":user["email"]}}}})
                    }
                    _ => return (StatusCode::NOT_FOUND, Json(json!({}))),
                };
                (StatusCode::OK, Json(value))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let mut credential = tempfile::NamedTempFile::new()?;
        writeln!(credential, "disposable-provider-fixture-service-token")?;
        let mut setup = tempfile::NamedTempFile::new()?;
        writeln!(setup, "disposable-first-owner-setup-token")?;
        let z = ZitadelClient::new(IdentityConfig {
            api_url: origin.clone(), issuer: origin, service_token_file: credential.path().into(),
            service_key_file: None, client_id: "fixture-client".into(), client_secret_file: None,
            org_id: "fixture-org".into(), project_id: String::new(), hosted,
            bootstrap_subject: None, setup_token_file: Some(setup.path().into()),
        })?;
    Ok(SignupFixture {
        client: z,
        users,
        _credential: credential,
        _setup: setup,
        server,
    })
}

#[test]
fn signup_password_policy_rejection_is_actionable() {
    let bytes = br#"{"code":3,"message":"Password must contain upper case (COMMA-VoaRj)"}"#;
    assert_eq!(
        password_rejection(bytes),
        "The new password must contain an uppercase letter."
    );
}

#[tokio::test]
async fn security_settings_read_only_the_subject_factors() -> anyhow::Result<()> {
    let app = Router::new().fallback(|request: axum::extract::Request| async move {
        let value = match (request.method().as_str(), request.uri().path()) {
            ("POST", "/v2/users/with-factors/passkeys/_search") => json!({"result":[
                {"id":"passkey-1","state":"AUTH_FACTOR_STATE_READY","name":"MacBook"},
                {"id":"passkey-2","state":"AUTH_FACTOR_STATE_READY"},
            ]}),
            ("GET", "/v2/users/with-factors/authentication_methods") => json!({"authMethodTypes":[
                "AUTHENTICATION_METHOD_TYPE_PASSKEY","AUTHENTICATION_METHOD_TYPE_TOTP",
            ]}),
            ("POST", "/v2/users/without-factors/passkeys/_search") => json!({"details":{}}),
            ("GET", "/v2/users/without-factors/authentication_methods") => json!({}),
            ("POST", "/v2/users/malformed/passkeys/_search") => {
                json!({"result":[{"name":"No id"}]})
            }
            _ => return (StatusCode::NOT_FOUND, Json(json!({}))),
        };
        (StatusCode::OK, Json(value))
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let mut credential = tempfile::NamedTempFile::new()?;
    writeln!(credential, "disposable-provider-fixture-service-token")?;
    let z = ZitadelClient::new(IdentityConfig {
        api_url: origin.clone(),
        issuer: origin,
        service_token_file: credential.path().into(),
        service_key_file: None,
        client_id: "fixture-client".into(),
        client_secret_file: None,
        org_id: "fixture-org".into(),
        project_id: String::new(),
        hosted: false,
        bootstrap_subject: None,
        setup_token_file: None,
    })?;
    assert_eq!(
        z.passkeys("with-factors").await?,
        vec![
            json!({"id":"passkey-1","name":"MacBook"}),
            json!({"id":"passkey-2","name":""}),
        ]
    );
    assert!(z.totp_configured("with-factors").await?);
    assert!(!z.password_configured("with-factors").await?);
    assert!(z.passkeys("without-factors").await?.is_empty());
    assert!(!z.totp_configured("without-factors").await?);
    assert!(matches!(
        z.passkeys("malformed").await,
        Err(AppError::Unavailable(_))
    ));
    assert!(
        z.passkeys("../with-factors").await.is_err(),
        "subjects stay one path segment"
    );
    server.abort();
    Ok(())
}
