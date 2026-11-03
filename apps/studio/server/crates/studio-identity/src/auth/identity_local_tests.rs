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
                    ("GET", "/v2/settings/login") => json!({"settings":{"allowLocalAuthentication":true,"allowExternalIdp":true}}),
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
            org_id: "fixture-org".into(), project_id: String::new(), hosted: false,
            bootstrap_subject: None, setup_token_file: Some(setup.path().into()),
        })?;
        let input = |email: &str, token: Option<&str>| SignupInput {
            email: email.into(), name: None, password: "fixture-current-password".into(),
            login_token: "fixture-binding".into(), setup_token: token.map(str::to_owned),
        };
        assert!(matches!(register(&state, &z, input("owner@example.test", None)).await, Err(AppError::Forbidden)));
        assert!(users.lock().await.is_empty(), "failed first-owner proof must create no identity");
        assert_eq!(register(&state, &z, input("owner@example.test", Some("disposable-first-owner-setup-token"))).await?.status(), StatusCode::OK);
        assert_eq!(register(&state, &z, input("member@example.test", None)).await?.status(), StatusCode::OK);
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
        assert!(register(&state, &z, input("member@example.test", None)).await.is_err());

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
        assert_eq!(complete(&state, &z, external_subject, "fixture-proof", None, "binding").await?.status(), StatusCode::OK);
        let external_user: Uuid = sqlx::query_scalar("SELECT user_id FROM external_identities WHERE subject=$1").bind(external_subject).fetch_one(&pool).await?;
        let external_org: Uuid = sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1").bind(external_user).fetch_one(&pool).await?;
        assert_ne!(external_org, first_org);
        assert_ne!(external_org, second_org);
        assert!(state.authz.check(external_user, first_org, first_org, "read").await.is_err());
        sqlx::query("UPDATE memberships SET active=false WHERE user_id=$1").bind(external_user).execute(&pool).await?;
        assert!(matches!(complete(&state, &z, external_subject, "fixture-proof", None, "binding").await, Err(AppError::Forbidden)), "returning login must not recreate a suspended membership");
        server.abort();
        Ok(())
    }).await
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
