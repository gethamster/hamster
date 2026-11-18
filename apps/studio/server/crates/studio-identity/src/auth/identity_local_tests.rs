use super::*;
use std::{io::Write, sync::Arc};

#[test]
fn local_authentication_policy_prefers_modern_setting_and_defaults_to_denial() {
    assert!(local_authentication_allowed(
        &json!({"allowLocalAuthentication":true})
    ));
    assert!(local_authentication_allowed(
        &json!({"allowUsernamePassword":true})
    ));
    assert!(!local_authentication_allowed(&json!({
        "allowLocalAuthentication":false,"allowUsernamePassword":true,
    })));
    assert!(!local_authentication_allowed(&json!({})));
    assert!(!local_authentication_allowed(
        &json!({"allowLocalAuthentication":"true"})
    ));
}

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

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_hosted_instance_credentials_require_membership_and_keep_return_path()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("hosted_instance_credentials", |pool| async move {
        let state = super::super::identity_tests::state(pool.clone()).await?;
        let mut fixture = signup_fixture_with_policy(true, true).await?;
        fixture.client.config.setup_token_file = None;
        let z = &fixture.client;
        assert!(
            !z.config
                .permits_private_invitations(&state.config.federation)
        );
        let created = z.request(HttpMethod::POST, "/v2/users/human", Some(json!({
            "email":{"email":"member@example.test"},"profile":{"givenName":"Instance member"},
            "password":{"password":"fixture-current-password"}
        }))).await?;
        let subject = value_string(&created, "/userId")?;
        let mut tx = pool.begin().await?;
        let member = ensure_identity(
            &mut tx,
            &z.config.issuer,
            subject,
            "Instance member",
            Some("member@example.test"),
            false,
        )
        .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, member).await?;
        tx.commit().await?;
        assert!(local_authentication_allowed(&z.login_policy().await?["settings"]));
        assert!(sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM memberships WHERE user_id=$1 AND active)").bind(member).fetch_one(&pool).await?);
        assert!(sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM external_identities WHERE issuer=$1 AND subject=$2)").bind(&z.config.issuer).bind(subject).fetch_one(&pool).await?);
        let response = complete_at(
            &state,
            z,
            subject,
            "proof",
            None,
            "binding",
            Some("/projects/team?view=active"),
        )
        .await.map_err(|error| anyhow::anyhow!("initial hosted completion: {error:?}"))?;
        assert_eq!(response.status(), StatusCode::OK);
        let result = private_invitation_json(response).await?;
        assert_eq!(result["redirectUrl"], "/projects/team?view=active");
        assert_eq!(result["userId"], member.to_string());
        fixture.users.lock().await[0]["totp"] = json!(true);
        let verification = complete_at(&state, z, subject, "proof", None, "binding", Some("/projects/team?view=active")).await?;
        assert_eq!(verification.status(), StatusCode::ACCEPTED);
        let verification = private_invitation_json(verification).await?;
        let flow = sqlx::query("SELECT return_path,provider_session_id FROM identity_login_flows WHERE id_hash=$1 AND binding_hash=$2")
            .bind(hash(verification["flowId"].as_str().unwrap())).bind(hash("binding")).fetch_one(&pool).await?;
        assert_eq!(flow.get::<String,_>("return_path"), "/projects/team?view=active");
        assert_eq!(flow.get::<String,_>("provider_session_id"), subject);
        fixture.users.lock().await[0]["totp"] = json!(false);
        let sessions: i64 =
            sqlx::query_scalar("SELECT count(*) FROM browser_sessions WHERE user_id=$1")
                .bind(member)
                .fetch_one(&pool)
                .await?;
        sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
            .bind(org)
            .bind(member)
            .execute(&pool)
            .await?;
        assert!(matches!(
            complete_at(
                &state,
                z,
                subject,
                "proof",
                None,
                "binding",
                Some("/projects/team")
            )
            .await,
            Err(AppError::Forbidden)
        ));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM browser_sessions WHERE user_id=$1")
                .bind(member)
                .fetch_one(&pool)
                .await?,
            sessions
        );
        let uninvited = z
            .request(
                HttpMethod::POST,
                "/v2/users/human",
                Some(json!({
                    "email":{"email":"uninvited@example.test"},"profile":{"givenName":"Uninvited"},
                    "password":{"password":"fixture-current-password"}
                })),
            )
            .await?;
        assert!(matches!(
            complete_at(
                &state,
                z,
                value_string(&uninvited, "/userId")?,
                "proof",
                None,
                "binding",
                None
            )
            .await,
            Err(AppError::Forbidden)
        ));
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema"]
async fn postgres_provider_cancellation_and_expiry_restore_bound_instance_page()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("provider_return_path", |pool| async move {
        let state = super::super::identity_tests::state(pool.clone()).await?;
        let binding = "b".repeat(43);
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, format!("{}={binding}", cookie_name(&state, "login")).parse()?);
        for (flow, expired, expected) in [("cancelled", false, "cancelled"), ("expired", true, "expired")] {
            sqlx::query("INSERT INTO identity_login_flows(id_hash,binding_hash,provider_session_id,provider_session_token,return_path,expires_at) VALUES($1,$2,'','',$3,now()+$4*interval '1 minute')")
                .bind(hash(flow)).bind(hash(&binding)).bind("/projects/team?view=active").bind(if expired {-1_i32} else {5}).execute(&pool).await?;
            let response = provider_callback(State(state.clone()), headers.clone(), Query(ProviderCallback {
                flow: flow.into(), id: None, token: None, idp_intent_id: None, idp_intent_token: None,
                error: Some("access_denied".into()), user_id: None,
            })).await?;
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            assert_eq!(response.headers()[header::LOCATION], format!("/projects/team?view=active&identityError={expected}"));
        }
        let oidc_state = "s".repeat(43);
        sqlx::query("INSERT INTO browser_logins(state_hash,binding_hash,nonce,verifier,return_path,expires_at) VALUES($1,$2,'nonce','verifier',$3,now()+interval '5 minutes')")
            .bind(hash(&oidc_state)).bind(hash(&binding)).bind("/projects/team?view=active").execute(&pool).await?;
        let cancelled = oidc_callback(&state, &headers, None, Some(&oidc_state), Some("access_denied")).await?;
        assert_eq!(cancelled.headers()[header::LOCATION], "/projects/team?view=active&identityError=cancelled");
        let foreign = provider_callback(State(state), headers, Query(ProviderCallback {
            flow: "foreign".into(), id: None, token: None, idp_intent_id: None, idp_intent_token: None,
            error: None, user_id: None,
        })).await?;
        assert_eq!(foreign.headers()[header::LOCATION], "/?identityError=expired");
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

async fn signup_session(state: &AppState, response: Response) -> anyhow::Result<CurrentUser> {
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
    for case in [
        "upstream_owner",
        "no_setup_file",
        "existing_user",
        "existing_org",
        "empty_setup_file",
        "whitespace_setup_file",
    ] {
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

const PRIVATE_INVITATION_CHILD: &str = "STUDIO_TEST_PRIVATE_INVITATION_CHILD";
const PRIVATE_INVITATION_BINDING: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

async fn private_invitation_child(test: &str, case: &str) -> anyhow::Result<bool> {
    if std::env::var_os(PRIVATE_INVITATION_CHILD).is_some() {
        return Ok(false);
    }
    let fixture = signup_fixture_with_policy(true, case != "password_disabled").await?;
    let config = &fixture.client.config;
    if case == "password_rules" {
        fixture
            .client
            .request(
                HttpMethod::POST,
                "/fixture/password-policy",
                Some(json!({
                    "minLength":12,"hasLowercase":true,"hasUppercase":true,
                    "hasNumber":true,"hasSymbol":true
                })),
            )
            .await?;
    }
    let mut child = tokio::process::Command::new(std::env::current_exe()?);
    child
        .args([
            "--exact",
            test,
            "--include-ignored",
            "--nocapture",
            "--skip",
            "eval",
        ])
        .env(PRIVATE_INVITATION_CHILD, case)
        .env("STUDIO_OIDC_ISSUER", &config.issuer)
        .env("STUDIO_ZITADEL_API_URL", &config.api_url)
        .env("STUDIO_OIDC_CLIENT_ID", &config.client_id)
        .env("STUDIO_ZITADEL_ORG_ID", &config.org_id)
        .env("STUDIO_IDENTITY_MODE", "hosted")
        .env("STUDIO_ZITADEL_PROJECT_ID", "")
        .env(
            "STUDIO_ZITADEL_SERVICE_TOKEN_FILE",
            &config.service_token_file,
        )
        .env(
            "STUDIO_IDENTITY_SETUP_TOKEN_FILE",
            config.setup_token_file.as_ref().unwrap(),
        );
    for name in [
        "STUDIO_ZITADEL_SERVICE_KEY_FILE",
        "STUDIO_OIDC_CLIENT_SECRET_FILE",
        "STUDIO_IDENTITY_BOOTSTRAP_SUBJECT",
        "STUDIO_ZITADEL_UPSTREAM_IDP_ID",
        "STUDIO_FEDERATION_DASHBOARD_ORIGIN",
    ] {
        child.env_remove(name);
    }
    match case {
        "bootstrap" => {
            child.env("STUDIO_IDENTITY_BOOTSTRAP_SUBJECT", "upstream-owner");
        }
        "upstream" => {
            child.env("STUDIO_ZITADEL_UPSTREAM_IDP_ID", "upstream-provider");
        }
        "account_env" => {
            child.env(
                "STUDIO_FEDERATION_DASHBOARD_ORIGIN",
                "https://account.example.test",
            );
        }
        _ => {}
    }
    anyhow::ensure!(
        child.status().await?.success(),
        "{test}: {case} failed in isolated child"
    );
    Ok(true)
}

fn private_invitation_cookie(state: &AppState, response: &Response) -> String {
    let name = super::super::cookie_name(state, "session");
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| value.split(';').next())
        .find(|value| value.starts_with(&format!("{name}=")))
        .expect("successful sign-in must issue a session cookie")
        .to_owned()
}

async fn private_invitation_request(
    state: &AppState,
    method: &str,
    path: &str,
    session_cookie: Option<&str>,
    body: Value,
) -> anyhow::Result<Response> {
    use tower::ServiceExt;
    let mut request = axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header(header::ORIGIN, &state.config.public_origin)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(cookie) = session_cookie {
        let (_, token) = cookie.split_once('=').expect("session cookie has a value");
        let csrf: String =
            sqlx::query_scalar("SELECT csrf_token FROM browser_sessions WHERE session_hash=$1")
                .bind(super::super::hash(token))
                .fetch_one(&state.pool)
                .await?;
        request = request
            .header(header::COOKIE, cookie)
            .header("x-studio-csrf", csrf);
    } else {
        request = request.header(
            header::COOKIE,
            format!(
                "{}={PRIVATE_INVITATION_BINDING}",
                super::super::cookie_name(state, "login"),
            ),
        );
    }
    Ok(router()
        .merge(super::super::identity_admin::router())
        .with_state(state.clone())
        .oneshot(request.body(axum::body::Body::from(serde_json::to_vec(&body)?))?)
        .await?)
}

async fn private_invitation_json(response: Response) -> anyhow::Result<Value> {
    let bytes = axum::body::to_bytes(response.into_body(), 16384).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

async fn private_invitation_owner(
    state: &AppState,
    z: &ZitadelClient,
) -> anyhow::Result<(CurrentUser, Uuid, String)> {
    let response = register(
        state,
        z,
        setup_input(
            "owner@example.test",
            Some("disposable-first-owner-setup-token"),
        ),
    )
    .await?;
    let cookie = private_invitation_cookie(state, &response);
    let owner = signup_session(state, response).await?;
    let org = sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1")
        .bind(owner.user_id)
        .fetch_one(&state.pool)
        .await?;
    Ok((owner, org, cookie))
}

async fn private_invitation_link(
    state: &AppState,
    org: Uuid,
    cookie: &str,
    email: &str,
) -> anyhow::Result<Value> {
    let response = private_invitation_request(
        state,
        "POST",
        &format!("/api/v1/identity/{org}/invitations"),
        Some(cookie),
        json!({"name":"Invited teammate","email":email}),
    )
    .await?;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "commissioned owner must create a private invitation"
    );
    let invitation = private_invitation_json(response).await?;
    let link = invitation["signInUrl"]
        .as_str()
        .expect("invitation must return a private link");
    assert!(link.starts_with(&format!("{}/#invite=", state.config.public_origin)));
    let encoded = link
        .split_once("#invite=")
        .expect("private payload belongs in the fragment")
        .1;
    let payload: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(encoded)?)?;
    assert!(payload["subject"].as_str().is_some());
    assert_eq!(payload["code"], "fixture-reset-code");
    assert_eq!(payload["emailCode"], "fixture-email-code");
    Ok(payload)
}

async fn private_invitation_accept(state: &AppState, payload: &Value) -> anyhow::Result<Response> {
    private_invitation_request(
        state,
        "POST",
        "/auth/recovery/finish",
        None,
        json!({
            "subject":payload["subject"],"code":payload["code"],"emailCode":payload["emailCode"],
            "password":"fixture-current-password","loginToken":PRIVATE_INVITATION_BINDING,
        }),
    )
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_standalone_private_invitation_accepts_and_returns_without_authority()
-> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_standalone_private_invitation_accepts_and_returns_without_authority";
    if private_invitation_child(TEST, "lifecycle").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("private_invitation_lifecycle", |pool| async move {
        let state = super::super::identity_tests::state(pool.clone()).await?;
        let z = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = private_invitation_owner(&state, &z).await?;
        let overview = private_invitation_request(&state, "GET", &format!("/api/v1/identity/{org}"), Some(&cookie), Value::Null).await?;
        assert_eq!(overview.status(), StatusCode::OK);
        assert_eq!(private_invitation_json(overview).await?["capabilities"]["inviteNewIdentity"], true);
        let payload = private_invitation_link(&state, org, &cookie, "teammate@example.test").await?;
        let subject = payload["subject"].as_str().unwrap();
        let pending: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM identity_invitations WHERE subject=$1 AND org_id=$2)")
            .bind(subject).bind(org).fetch_one(&pool).await?;
        assert!(pending);
        let accepted = private_invitation_accept(&state, &payload).await?;
        assert_eq!(accepted.status(), StatusCode::OK);
        let teammate_cookie = private_invitation_cookie(&state, &accepted);
        let user: Uuid = serde_json::from_value(private_invitation_json(accepted).await?["userId"].clone())?;
        assert_ne!(user, owner.user_id);
        let (_, session_token) = teammate_cookie.split_once('=').unwrap();
        let (session_id, login_kind): (Uuid, String) = sqlx::query_as(
            "SELECT id,login_kind FROM browser_sessions WHERE session_hash=$1",
        ).bind(super::super::hash(session_token)).fetch_one(&pool).await?;
        assert_eq!(login_kind, "oidc", "an invited teammate must use an ordinary identity session");
        assert!(!installation_admin(&pool, &CurrentUser { user_id: user, session_id }, &z.config.issuer).await?);
        let recovery: bool = sqlx::query_scalar("SELECT recovery FROM external_identities WHERE issuer=$1 AND subject=$2 AND user_id=$3")
            .bind(&z.config.issuer).bind(subject).bind(user).fetch_one(&pool).await?;
        assert!(!recovery, "invitation must not designate a recovery identity");
        let admins: Vec<Uuid> = sqlx::query_scalar("SELECT e.user_id FROM identity_administrators a JOIN external_identities e ON e.id=a.identity_id")
            .fetch_all(&pool).await?;
        assert_eq!(admins, vec![owner.user_id]);
        let memberships: Vec<Uuid> = sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1 AND active")
            .bind(user).fetch_all(&pool).await?;
        assert_eq!(memberships, vec![org], "invitation must join the owner's workspace, not create one");
        let roles: Vec<String> = sqlx::query_scalar("SELECT r.name FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id WHERE g.subject_id=$1 AND g.org_id=$2 ORDER BY r.name")
            .bind(user).bind(org).fetch_all(&pool).await?;
        assert_eq!(roles, vec!["Editor", "Executor"]);
        for action in ["read", "edit", "execute"] { state.authz.check(user, org, org, action).await?; }
        assert!(state.authz.check(user, org, org, "manage_org").await.is_err());
        let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_invitations WHERE subject=$1")
            .bind(subject).fetch_one(&pool).await?;
        assert_eq!(pending, 0);
        let restarted = ZitadelClient::new(z.config.clone())?;
        assert_eq!(retire_former_owners(&pool, &restarted.config).await?, 0);
        let returned = private_invitation_request(&state, "POST", "/auth/password", None, json!({
            "loginName":"teammate@example.test","password":"fixture-current-password",
            "loginToken":PRIVATE_INVITATION_BINDING,
        })).await?;
        assert_eq!(returned.status(), StatusCode::OK, "returning password login must not need a consumed invitation");
        assert_ne!(private_invitation_cookie(&state, &returned), teammate_cookie);
        assert_eq!(private_invitation_json(returned).await?["userId"], user.to_string());
        let memberships: Vec<Uuid> = sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1")
            .bind(user).fetch_all(&pool).await?;
        assert_eq!(memberships, vec![org]);
        let signup = private_invitation_request(&state, "POST", "/auth/signup", None, json!({
            "email":"uninvited@example.test","password":"fixture-current-password",
            "loginToken":PRIVATE_INVITATION_BINDING,
        })).await?;
        assert_eq!(signup.status(), StatusCode::FORBIDDEN, "private invitations must not open ordinary hosted signup");
        let uninvited = z.request(HttpMethod::POST, "/v2/users/human", Some(json!({
            "email":{"email":"provider-only@example.test"},"profile":{"givenName":"Uninvited"},
        }))).await?;
        assert!(matches!(complete(&state, &restarted, uninvited["userId"].as_str().unwrap(),
            "fixture-session-proof", None, PRIVATE_INVITATION_BINDING).await, Err(AppError::Forbidden)));
        sqlx::query("UPDATE memberships SET active=false WHERE user_id=$1").bind(user).execute(&pool).await?;
        let suspended = private_invitation_request(&state, "POST", "/auth/password", None, json!({
            "loginName":"teammate@example.test","password":"fixture-current-password",
            "loginToken":PRIVATE_INVITATION_BINDING,
        })).await?;
        assert_eq!(suspended.status(), StatusCode::FORBIDDEN);
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_private_invitation_and_hosted_roles_have_day_one_permissions()
-> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_private_invitation_and_hosted_roles_have_day_one_permissions";
    if private_invitation_child(TEST, "lifecycle").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("admission_day_one", |pool| async move {
        let state = super::super::identity_tests::state(pool.clone()).await?;
        let z = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = private_invitation_owner(&state, &z).await?;
        let payload = private_invitation_link(&state, org, &cookie, "teammate@example.test").await?;
        let accepted = private_invitation_accept(&state, &payload).await?;
        assert_eq!(accepted.status(), StatusCode::OK);
        let invited: Uuid = serde_json::from_value(private_invitation_json(accepted).await?["userId"].clone())?;
        let member = Uuid::new_v4();
        let admin = Uuid::new_v4();
        for (actor, role) in [(member, "member"), (admin, "admin")] {
            sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
                .bind(actor).bind(role).execute(&pool).await?;
            let mut tx = pool.begin().await?;
            state.authz.synchronize_identity_role_in_tx(&mut tx, org, actor, Some(role)).await?;
            tx.commit().await?;
        }
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Day one','day-one')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(invited).execute(&pool).await?;
        for (actor, label, administrator) in [
            (invited, "accepted self-host invitation", false),
            (member, "synchronized hosted Member", false),
            (admin, "synchronized hosted Admin", true),
        ] {
            let roles: Vec<String> = sqlx::query_scalar(
                "SELECT r.name FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id WHERE g.org_id=$1 AND g.subject_id=$2 ORDER BY r.name",
            ).bind(org).bind(actor).fetch_all(&pool).await?;
            assert_eq!(roles, if administrator {
                vec!["Content steward", "Organization administrator"]
            } else {
                vec!["Editor", "Executor"]
            }, "{label}");
            let thread = Uuid::new_v4();
            let chief = Uuid::new_v4();
            let mut tx = pool.begin().await?;
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)")
                .bind(thread).bind(org).bind(project).bind(actor).execute(&mut *tx).await?;
            // Match private Chief ownership: conversations.rs:498-503. No project owner grant.
            sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$2,'conversation',true,$4)")
                .bind(chief).bind(org).bind(project).bind(actor).execute(&mut *tx).await?;
            state.authz.grant_owner_in_tx(&mut tx, org, chief, actor).await?;
            tx.commit().await?;
            // These are the exact authorization boundaries, not runtime/provider success claims.
            let gates = [
                (project, "read", true, "conversations.rs:490-494 / project read"),
                (project, "create", true, "workspace/mod.rs:238 / create project thread"),
                (chief, "comment", true, "conversations.rs:612,925 / message own Chief"),
                (project, "edit", true, "knowledge_files/create.rs:42-59 / publish proposed decision or knowledge"),
                (thread, "execute", true, "workspace/commands.rs:270-281 / build, stop, retry"),
                (project, "approve", administrator, "knowledge_files/acceptance.rs:165-176 / approve decision"),
                (project, "git_merge", administrator, "source/submissions.rs:248,264 / approve and merge source"),
                (org, "manage_org", administrator, "source/changes/github.rs:564 and authz/admin_overview.rs:20 / Source administration; People, Groups and Roles settings"),
                (project, "review", administrator, "project review"),
                (project, "git_read", administrator, "project Git read"),
                (project, "git_write", administrator, "project Git write"),
                (project, "manage_access", administrator, "authz/admin.rs:300-425 / project Access settings"),
            ];
            let invitation_gates = [
                (project, "release", false, "invited contributor project release"),
                (project, "delegate", false, "invited contributor project delegation"),
            ];
            for (resource, action, expected, handler) in gates.into_iter().chain(
                invitation_gates.into_iter().filter(|_| actor == invited),
            ) {
                let allowed = match state.authz.check(actor, org, resource, action).await {
                    Ok(()) => true,
                    Err(AppError::Forbidden) => false,
                    Err(error) => return Err(error.into()),
                };
                assert_eq!(allowed, expected, "{label}: {handler}, resource={resource}, action={action}");
            }
        }
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_standalone_private_invitation_rejects_invalid_pending_and_password_policy()
-> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_standalone_private_invitation_rejects_invalid_pending_and_password_policy";
    if std::env::var_os(PRIVATE_INVITATION_CHILD).is_none() {
        for case in ["expired", "revoked", "password_disabled"] {
            private_invitation_child(TEST, case).await?;
        }
        return Ok(());
    }
    let case = std::env::var(PRIVATE_INVITATION_CHILD)?;
    studio_db::test_util::isolated("private_invitation_denied", |pool| async move {
        let state = super::super::identity_tests::state(pool.clone()).await?;
        let z = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = private_invitation_owner(&state, &z).await?;
        let payload = if case == "password_disabled" {
            let users_before = z.request(HttpMethod::POST, "/v2/users", Some(json!({}))).await?;
            assert_eq!(users_before["result"].as_array().unwrap().len(), 1);
            let overview = private_invitation_request(&state, "GET",
                &format!("/api/v1/identity/{org}"), Some(&cookie), Value::Null).await?;
            assert_eq!(overview.status(), StatusCode::OK);
            let overview = private_invitation_json(overview).await?;
            assert_eq!(overview.get("invitationPolicyError"), Some(&Value::Null),
                "disabled passwords are not a failed policy lookup");
            assert_eq!(overview["capabilities"]["inviteNewIdentity"], false,
                "disabled provider passwords must not advertise new-identity invitations");
            let response = private_invitation_request(&state, "POST",
                &format!("/api/v1/identity/{org}/invitations"), Some(&cookie),
                json!({"name":"Denied teammate","email":"denied@example.test"})).await?;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let error = private_invitation_json(response).await?.to_string().to_lowercase();
            assert!(error.contains("enable") && error.contains("local authentication")
                && error.contains("existing") && error.contains("sso"),
                "policy refusal must explain enabling provider local authentication or inviting existing SSO: {error}");
            let users_after = z.request(HttpMethod::POST, "/v2/users", Some(json!({}))).await?;
            assert_eq!(users_after["result"], users_before["result"],
                "policy refusal must not create a provider user");
            let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_invitations")
                .fetch_one(&pool).await?;
            assert_eq!(pending, 0, "policy refusal must not create a pending invitation");

            // An invitation issued before the policy changed must still be refused at acceptance.
            let human = z.request(HttpMethod::POST, "/v2/users/human", Some(json!({
                "username":"denied@example.test","organization":{"orgId":z.config.org_id},
                "profile":{"givenName":"Denied","familyName":"Member"},
                "email":{"email":"denied@example.test","returnCode":{}},
            }))).await?;
            let subject = human["userId"].as_str().unwrap();
            sqlx::query("INSERT INTO identity_invitations(id,org_id,issuer,subject,invited_by,expires_at) VALUES($1,$2,$3,$4,$5,now()+interval '7 days')")
                .bind(Uuid::new_v4()).bind(org).bind(&z.config.issuer).bind(subject)
                .bind(owner.user_id).execute(&pool).await?;
            let reset = z.request(HttpMethod::POST, &format!("/v2/users/{subject}/password_reset"),
                Some(json!({"returnCode":{}}))).await?;
            json!({"subject":subject,"code":reset["verificationCode"],"emailCode":human["emailCode"]})
        } else {
            private_invitation_link(&state, org, &cookie, "denied@example.test").await?
        };
        let subject = payload["subject"].as_str().unwrap();
        match case.as_str() {
            "expired" => { sqlx::query("UPDATE identity_invitations SET expires_at=now()-interval '1 second' WHERE subject=$1").bind(subject).execute(&pool).await?; }
            "revoked" => { sqlx::query("UPDATE identity_invitations SET revoked_at=now() WHERE subject=$1").bind(subject).execute(&pool).await?; }
            "password_disabled" => {}
            _ => unreachable!(),
        }
        let response = private_invitation_accept(&state, &payload).await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{case} must deny an unknown ordinary identity");
        let created: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM external_identities WHERE subject=$1)")
            .bind(subject).fetch_one(&pool).await?;
        assert!(!created, "{case} must not create a Studio identity or membership");
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_standalone_private_invitation_policy_outage_preserves_overview_and_revocation()
-> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_standalone_private_invitation_policy_outage_preserves_overview_and_revocation";
    if std::env::var_os(PRIVATE_INVITATION_CHILD).is_none() {
        for case in ["503", "403"] {
            private_invitation_child(TEST, case).await?;
        }
        return Ok(());
    }
    let status: u16 = std::env::var(PRIVATE_INVITATION_CHILD)?.parse()?;
    studio_db::test_util::isolated("private_invitation_policy_outage", |pool| async move {
        let state = super::super::identity_tests::state(pool.clone()).await?;
        let z = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = private_invitation_owner(&state, &z).await?;
        let payload = private_invitation_link(&state, org, &cookie, "pending@example.test").await?;
        let path = format!("/api/v1/identity/{org}");
        let overview = private_invitation_request(&state, "GET", &path, Some(&cookie), Value::Null).await?;
        assert_eq!(overview.status(), StatusCode::OK);
        let before = private_invitation_json(overview).await?;
        assert_eq!(before["capabilities"]["inviteNewIdentity"], true);
        assert!(before["users"].as_array().unwrap().iter().any(|user| user["id"] == owner.user_id.to_string()));
        let invitations = before["invitations"].as_array().unwrap();
        assert_eq!(invitations.len(), 1);
        assert_eq!(invitations[0]["subject"], payload["subject"]);
        let invitation_id = invitations[0]["id"].as_str().unwrap();
        let users_before = z.request(HttpMethod::POST, "/v2/users", Some(json!({}))).await?;
        let pending_before: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(i) FROM identity_invitations i ORDER BY id")
            .fetch_all(&pool).await?;
        z.request(HttpMethod::POST, "/fixture/login-policy", Some(json!({"status":status}))).await?;

        let overview = private_invitation_request(&state, "GET", &path, Some(&cookie), Value::Null).await?;
        assert_eq!(overview.status(), StatusCode::OK, "provider {status} must not hide identity administration");
        let overview = private_invitation_json(overview).await?;
        for field in ["users", "providers", "invitations"] {
            assert_eq!(overview[field], before[field], "provider {status} must preserve {field}");
        }
        assert_eq!(overview["capabilities"]["manageIdentity"], true);
        assert_eq!(overview["capabilities"]["inviteNewIdentity"], false);
        assert_eq!(overview["invitationPolicyError"].as_str(), Some(
            "Studio could not check the identity provider's sign-in policy. Restore provider access and refresh this page.",
        ), "provider {status} must be distinguished from disabled passwords");

        let response = private_invitation_request(&state, "POST", &format!("{path}/invitations"), Some(&cookie),
            json!({"name":"Denied teammate","email":"denied@example.test"})).await?;
        assert!(response.status().is_client_error() || response.status().is_server_error(),
            "provider {status} must fail closed for new-password invitations");
        let users_after = z.request(HttpMethod::POST, "/v2/users", Some(json!({}))).await?;
        assert_eq!(users_after["result"], users_before["result"], "provider {status} must not create a provider user");
        let pending_after: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(i) FROM identity_invitations i ORDER BY id")
            .fetch_all(&pool).await?;
        assert_eq!(pending_after, pending_before, "provider {status} must not write invitations");

        let response = private_invitation_request(&state, "DELETE", &format!("{path}/invitations/{invitation_id}"),
            Some(&cookie), Value::Null).await?;
        assert_eq!(response.status(), StatusCode::OK, "provider {status} must not prevent revocation");
        let revoked: bool = sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM identity_invitations WHERE id=$1")
            .bind(Uuid::parse_str(invitation_id)?).fetch_one(&pool).await?;
        assert!(revoked);
        let overview = private_invitation_request(&state, "GET", &path, Some(&cookie), Value::Null).await?;
        assert_eq!(overview.status(), StatusCode::OK);
        let overview = private_invitation_json(overview).await?;
        assert_eq!(overview["invitations"], json!([]));
        assert_eq!(overview["users"], before["users"]);
        assert!(overview["invitationPolicyError"].as_str().is_some_and(|error| !error.is_empty()));
        Ok(())
    }).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_standalone_private_invitation_preserves_creation_boundaries() -> anyhow::Result<()>
{
    const TEST: &str = "auth::identity::local_account_tests::postgres_standalone_private_invitation_preserves_creation_boundaries";
    if std::env::var_os(PRIVATE_INVITATION_CHILD).is_none() {
        for case in [
            "stale",
            "non_admin",
            "bootstrap",
            "upstream",
            "account_env",
            "account_config",
            "tenant",
        ] {
            private_invitation_child(TEST, case).await?;
        }
        return Ok(());
    }
    let case = std::env::var(PRIVATE_INVITATION_CHILD)?;
    studio_db::test_util::isolated("private_invitation_boundaries", |pool| async move {
        let mut state = super::super::identity_tests::state(pool.clone()).await?;
        let configured = ZitadelClient::for_state(&state)?;
        // Commission the real owner before applying the centrally owned configuration.
        let mut setup = configured.config.clone();
        setup.bootstrap_subject = None;
        let setup = ZitadelClient::new(setup)?;
        let (owner, org, cookie) = private_invitation_owner(&state, &setup).await?;
        match case.as_str() {
            "stale" => { sqlx::query("UPDATE browser_sessions SET authentication_time=now()-interval '6 minutes' WHERE id=$1").bind(owner.session_id).execute(&pool).await?; }
            "non_admin" => { sqlx::query("DELETE FROM identity_administrators").execute(&pool).await?; }
            "account_config" => { Arc::make_mut(&mut state.config).federation.dashboard_origin = Some("https://account.example.test".into()); }
            "tenant" => { Arc::make_mut(&mut state.config).federation.mode = super::super::federation::config::Mode::Tenant; }
            _ => {}
        }
        let response = private_invitation_request(&state, "POST", &format!("/api/v1/identity/{org}/invitations"),
            Some(&cookie), json!({"name":"Forbidden teammate","email":"forbidden@example.test"})).await?;
        assert!(response.status().is_client_error(), "{case} must reject new-human invitations");
        let users = configured.request(HttpMethod::POST, "/v2/users", Some(json!({}))).await?;
        assert_eq!(users["result"].as_array().unwrap().len(), 1, "{case} must not create a provider human");
        if case != "stale" {
            let overview = private_invitation_request(&state, "GET", &format!("/api/v1/identity/{org}"), Some(&cookie), Value::Null).await?;
            assert_eq!(overview.status(), StatusCode::OK);
            assert_eq!(private_invitation_json(overview).await?["capabilities"]["inviteNewIdentity"], false, "{case}");
        }
        Ok(())
    }).await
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
    signup_fixture_with_policy(hosted, !hosted).await
}

async fn signup_fixture_with_policy(
    hosted: bool,
    allow_local: bool,
) -> anyhow::Result<SignupFixture> {
    let users = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
    let fixture = users.clone();
    let policy_status = Arc::new(tokio::sync::Mutex::new(StatusCode::OK));
    let passwords = Arc::new(PasswordPolicyFixture::default());
    let app = Router::new().fallback(move |request: axum::extract::Request| {
            let fixture = fixture.clone();
            let policy_status = policy_status.clone();
            let passwords = passwords.clone();
            async move {
                let path = request.uri().path().to_owned();
                let method = request.method().clone();
                let bytes = axum::body::to_bytes(request.into_body(), 16384).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let mut users = fixture.lock().await;
                if let Some(response) = password_fixture_reply(&passwords, &method, &path, &body).await {
                    return response;
                }
                let value = match (method.as_str(), path.as_str()) {
                    ("POST", "/v2/users/human") => {
                        if users.iter().any(|user| user["email"] == body["email"]["email"]) {
                            return (StatusCode::CONFLICT, Json(json!({})));
                        }
                        let id = Uuid::new_v4().to_string();
                        users.push(json!({"id":id,"email":body["email"]["email"],"name":body["profile"]["givenName"],"password":body.get("password").is_some()}));
                        json!({"userId":id,"emailCode":"fixture-email-code"})
                    }
                    ("POST", "/v2/users") => {
                        let login = body.pointer("/queries/0/orQuery/queries/0/userNameQuery/userName").and_then(Value::as_str);
                        let result: Vec<_> = users.iter().filter(|user| login.is_none_or(|login| {
                            user["email"].as_str().is_some_and(|email| email.eq_ignore_ascii_case(login))
                                || user["username"].as_str().is_some_and(|name| name.eq_ignore_ascii_case(login))
                        })).cloned().collect();
                        json!({"result":result})
                    }
                    ("POST", "/v2/sessions") => {
                        let checks = &body["checks"];
                        let user = users.iter().find(|user| {
                            user["id"] == checks["user"]["userId"]
                                || user["email"] == checks["user"]["loginName"]
                        }).expect("session must identify a fixture user");
                        assert_eq!(checks["password"]["password"], "fixture-current-password");
                        json!({"sessionId":user["id"],"sessionToken":"fixture-session-proof"})
                    }
                    ("POST", "/fixture/login-policy") => {
                        *policy_status.lock().await = StatusCode::from_u16(body["status"].as_u64().unwrap() as u16).unwrap();
                        json!({})
                    }
                    ("GET", "/v2/settings/login") => {
                        let status = *policy_status.lock().await;
                        if !status.is_success() {
                            return (status, Json(json!({"message":"fixture policy lookup unavailable"})));
                        }
                        json!({"settings":{"allowLocalAuthentication":allow_local,"allowExternalIdp":true}})
                    }
                    _ if path.starts_with("/v2/sessions/") => {
                        let id = path.trim_start_matches("/v2/sessions/");
                        json!({"session":{"expirationDate":(chrono::Utc::now()+chrono::Duration::minutes(5)).to_rfc3339(),"factors":{"user":{"id":id},"password":{"verifiedAt":chrono::Utc::now().to_rfc3339()}}}})
                    }
                    _ if path.ends_with("/authentication_methods") => {
                        let id = path.trim_start_matches("/v2/users/").trim_end_matches("/authentication_methods");
                        let configured = users.iter().find(|user| user["id"] == id).unwrap()["password"] == true;
                        let totp = users.iter().find(|user| user["id"] == id).unwrap()["totp"] == true;
                        let mut methods = if configured {vec!["AUTHENTICATION_METHOD_TYPE_PASSWORD"]} else {vec![]};
                        if totp { methods.push("AUTHENTICATION_METHOD_TYPE_TOTP"); }
                        json!({"authMethodTypes":methods})
                    }
                    _ if method == axum::http::Method::POST && path.ends_with("/email/verify") => {
                        assert_eq!(body["verificationCode"], "fixture-email-code");
                        json!({})
                    }
                    _ if method == axum::http::Method::POST && path.ends_with("/password") => {
                        let id = path.trim_start_matches("/v2/users/").trim_end_matches("/password");
                        let user = users.iter_mut().find(|user| user["id"] == id).unwrap();
                        if body.get("verificationCode").is_some() {
                            assert_eq!(body["verificationCode"], "fixture-reset-code");
                            assert_eq!(body["newPassword"]["password"], "fixture-current-password");
                        } else {
                            if user["password"] == true && body["currentPassword"] != "fixture-current-password" {
                                return (StatusCode::BAD_REQUEST, Json(json!({})));
                            }
                            assert_eq!(body["newPassword"]["password"], "fixture-next-password");
                        }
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
    let app = app.route(
        "/v2/users/{subject}/password_reset",
        post(|Json(body): Json<Value>| async move { Json(reset_response(body)) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let origin = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let mut credential = tempfile::NamedTempFile::new()?;
    writeln!(credential, "disposable-provider-fixture-service-token")?;
    let mut setup = tempfile::NamedTempFile::new()?;
    writeln!(setup, "disposable-first-owner-setup-token")?;
    let z = ZitadelClient::new(IdentityConfig {
        api_url: origin.clone(),
        issuer: origin,
        service_token_file: credential.path().into(),
        service_key_file: None,
        client_id: "fixture-client".into(),
        client_secret_file: None,
        org_id: "fixture-org".into(),
        project_id: String::new(),
        hosted,
        bootstrap_subject: None,
        setup_token_file: Some(setup.path().into()),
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

fn reset_response(body: Value) -> Value {
    let emailed = json!({"sendLink": {
        "urlTemplate": "http://localhost:18410/#reset={{.UserID}}:{{.Code}}"
    }});
    assert!(body == json!({"returnCode":{}}) || body == emailed);
    json!({"verificationCode":"fixture-reset-code"})
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_recovery_notice() -> anyhow::Result<()> {
    if private_invitation_child(
        "auth::identity::local_account_tests::postgres_recovery_notice",
        "recovery_notice",
    )
    .await?
    {
        return Ok(());
    }
    studio_db::test_util::isolated("recovery_notice", |pool| async move {
        let state = super::super::identity_tests::state(pool).await?;
        let provider = ZitadelClient::for_state(&state)?;
        provider
            .request(
                HttpMethod::POST,
                "/v2/users/human",
                Some(json!({
                    "email":{"email":"owner@example.test"},
                    "profile":{"givenName":"Owner"}
                })),
            )
            .await?;
        for login_name in ["owner@example.test", "nobody@example.test"] {
            let response = private_invitation_request(
                &state,
                "POST",
                "/auth/recovery/start",
                None,
                json!({"loginName":login_name,"loginToken":PRIVATE_INVITATION_BINDING}),
            )
            .await?;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                private_invitation_json(response).await?,
                json!({"message":"Check your email."}),
            );
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn recovery_finds_email_and_username_only_when_one_account_matches() -> anyhow::Result<()> {
    let resets = Arc::new(tokio::sync::Mutex::new(Vec::<(String, Value)>::new()));
    let recorded = resets.clone();
    let app = Router::new().fallback(move |request: axum::extract::Request| {
        let recorded = recorded.clone();
        async move {
            let path = request.uri().path().to_owned();
            let bytes = axum::body::to_bytes(request.into_body(), 16384).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            if path == "/v2/users" {
                let login = body["queries"][0]["orQuery"]["queries"][0]["userNameQuery"]["userName"]
                    .as_str().unwrap();
                assert_eq!(body, json!({
                    "queries": [
                        {"orQuery": {"queries": [
                            {"userNameQuery": {"userName": login, "method": "TEXT_QUERY_METHOD_EQUALS_IGNORE_CASE"}},
                            {"emailQuery": {"emailAddress": login, "method": "TEXT_QUERY_METHOD_EQUALS_IGNORE_CASE"}}
                        ]}},
                        {"organizationIdQuery": {"organizationId": "fixture-org"}}
                    ], "query": {"limit": 2}
                }));
                let users = [
                    ("owner", "internal-owner", "owner@example.test", "fixture-org", true),
                    ("legacy", "legacy-handle", "legacy@example.test", "fixture-org", true),
                    ("unverified", "internal-unverified", "unverified@example.test", "fixture-org", false),
                    ("foreign", "internal-foreign", "foreign@example.test", "other-org", true),
                    ("ambiguous-1", "first", "ambiguous@example.test", "fixture-org", true),
                    ("ambiguous-2", "second", "ambiguous@example.test", "fixture-org", true),
                    ("collision-1", "collision@example.test", "separate@example.test", "fixture-org", true),
                    ("collision-2", "another", "collision@example.test", "fixture-org", true),
                ];
                let matches: Vec<_> = users.iter()
                    .filter(|(_, username, email, org, _)| *org == "fixture-org"
                        && (username.eq_ignore_ascii_case(login) || email.eq_ignore_ascii_case(login)))
                    .map(|(id, username, email, _, verified)| json!({
                        "userId": id, "username": username,
                        "human": {"email": {"email": email, "isVerified": verified}}
                    }))
                    .take(2)
                    .collect();
                return Json(json!({"result": matches}));
            }
            assert!(path.ends_with("/password_reset"));
            recorded.lock().await.push((path, body));
            Json(json!({}))
        }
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
        hosted: true,
        bootstrap_subject: None,
        setup_token_file: None,
    })?;
    for login in [
        "OWNER@example.test",
        "legacy-handle",
        "unverified@example.test",
        "unknown@example.test",
        "foreign@example.test",
        "ambiguous@example.test",
        "collision@example.test",
    ] {
        z.request_password_reset(login, "https://instance.example.test")
            .await?;
    }
    let expected_body = json!({"sendLink": {
        "urlTemplate": "https://instance.example.test/#reset={{.UserID}}:{{.Code}}"
    }});
    assert_eq!(
        *resets.lock().await,
        ["owner", "legacy", "unverified"].map(|id| {
            (
                format!("/v2/users/{id}/password_reset"),
                expected_body.clone(),
            )
        })
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn password_sign_in_resolves_an_opaque_subject_and_rejects_ambiguous_accounts()
-> anyhow::Result<()> {
    let sessions = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
    let recorded = sessions.clone();
    let app = Router::new().fallback(move |request: axum::extract::Request| {
        let recorded = recorded.clone();
        async move {
            let path = request.uri().path().to_owned();
            let bytes = axum::body::to_bytes(request.into_body(), 16384)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            if path == "/v2/users" {
                let login =
                    body["queries"][0]["orQuery"]["queries"][0]["userNameQuery"]["userName"]
                        .as_str()
                        .unwrap();
                assert_eq!(
                    body["queries"][1],
                    json!({"organizationIdQuery":{"organizationId":"fixture-org"}})
                );
                let result = match login {
                    "member@example.test" | "internal-member" => {
                        json!([{"userId":"platform-opaque-member"}])
                    }
                    "ambiguous@example.test" => json!([{"userId":"first"},{"userId":"second"}]),
                    _ => json!([]),
                };
                return (StatusCode::OK, Json(json!({"result":result})));
            }
            assert_eq!(path, "/v2/sessions");
            assert_eq!(
                body["checks"]["user"],
                json!({"userId":"platform-opaque-member"})
            );
            recorded.lock().await.push(body.clone());
            if body["checks"]["password"]["password"] != "fixture-current-password" {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"message":"Password invalid"})),
                );
            }
            (
                StatusCode::OK,
                Json(json!({"sessionId":"fixture-session","sessionToken":"fixture-proof"})),
            )
        }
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
        hosted: true,
        bootstrap_subject: None,
        setup_token_file: None,
    })?;
    for login in ["member@example.test", "internal-member"] {
        assert_eq!(
            z.authenticate_password(login, "fixture-current-password")
                .await?["sessionId"],
            "fixture-session"
        );
    }
    for login in ["unknown@example.test", "ambiguous@example.test"] {
        assert!(
            matches!(z.authenticate_password(login,"fixture-current-password").await,
            Err(AppError::Invalid(message)) if message == "The email or password is incorrect.")
        );
    }
    assert_eq!(
        sessions.lock().await.len(),
        2,
        "unknown or ambiguous accounts must not start a session"
    );
    assert!(
        matches!(z.authenticate_password("member@example.test","wrong-password").await,
        Err(AppError::Invalid(message)) if message == "The email or password is incorrect.")
    );
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires STUDIO_PASSWORD_TEST_CONFIG from an isolated loopback identity installation"]
async fn real_identity_reset_sign_out_and_email_sign_in_resolve_the_same_subject()
-> anyhow::Result<()> {
    let path = std::env::var("STUDIO_PASSWORD_TEST_CONFIG")?;
    let configured: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    let value = |key: &str| {
        configured[key]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("test identity setting missing"))
    };
    let api_url = value("STUDIO_ZITADEL_API_URL")?;
    let issuer = value("STUDIO_OIDC_ISSUER")?;
    for origin in [&api_url, &issuer] {
        let url = url::Url::parse(origin)?;
        anyhow::ensure!(
            url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "localhost")),
            "real identity test requires disposable loopback service"
        );
    }
    let z = ZitadelClient::new(IdentityConfig {
        api_url,
        issuer,
        service_token_file: PathBuf::new(),
        service_key_file: Some(value("STUDIO_ZITADEL_SERVICE_KEY_FILE")?.into()),
        client_id: value("STUDIO_OIDC_CLIENT_ID")?,
        client_secret_file: None,
        org_id: value("STUDIO_ZITADEL_ORG_ID")?,
        project_id: value("STUDIO_ZITADEL_PROJECT_ID")?,
        hosted: false,
        bootstrap_subject: None,
        setup_token_file: None,
    })?;
    let suffix = Uuid::new_v4().simple().to_string();
    let subject = format!("platform-{suffix}");
    let email = format!("reset-{suffix}@example.test");
    let password = format!("Fixture-reset-{suffix}");
    z.request(HttpMethod::POST,"/v2/users/human",Some(json!({
        "userId":subject,"username":format!("internal-{suffix}"),"organization":{"orgId":z.config.org_id},
        "profile":{"givenName":"Reset","familyName":"Fixture"},"email":{"email":email,"isVerified":true}
    }))).await?;
    let result: anyhow::Result<()> = async {
        let reset = z.request(HttpMethod::POST,&format!("/v2/users/{subject}/password_reset"),Some(json!({"returnCode":{}}))).await?;
        z.request(HttpMethod::POST,&format!("/v2/users/{subject}/password"),Some(json!({
            "newPassword":{"password":password,"changeRequired":false},"verificationCode":value_string(&reset,"/verificationCode")?
        }))).await?;
        let recovered = z.request(HttpMethod::POST,"/v2/sessions",Some(json!({
            "checks":{"user":{"userId":subject},"password":{"password":password}},"lifetime":"300s"
        }))).await?;
        z.request(HttpMethod::DELETE,&format!("/v2/sessions/{}",value_string(&recovered,"/sessionId")?),None).await?;
        let signed_in = z.authenticate_password(&email,&password).await?;
        let session_id = value_string(&signed_in,"/sessionId")?;
        let session = z.get_session(session_id).await?;
        assert_eq!(session["session"]["factors"]["user"]["id"],subject);
        assert_ne!(signed_in["sessionId"],recovered["sessionId"]);
        z.request(HttpMethod::DELETE,&format!("/v2/sessions/{session_id}"),None).await?;
        Ok(())
    }.await;
    z.request(HttpMethod::DELETE, &format!("/v2/users/{subject}"), None)
        .await?;
    result
}

fn assert_password_rule<T>(result: AppResult<T>, expected: &str) {
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("password policy must reject the request"),
    };
    assert!(
        matches!(&error, AppError::PasswordPolicy(message) if message == expected),
        "password refusal must identify the violated rule"
    );
    let (status, body) = error.answer();
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error":expected,"code":"password_policy"}));
}

#[test]
fn password_complexity_ids_name_rules() {
    for (identifier, expected) in [
        (
            "HuJf6",
            "The new password is too short. Follow the password requirements below.",
        ),
        ("co3Xw", "The new password must contain a lowercase letter."),
        (
            "VoaRj",
            "The new password must contain an uppercase letter.",
        ),
        ("ZBv4H", "The new password must contain a number."),
        ("ZDLwA", "The new password must contain a symbol."),
    ] {
        let error = json!({"code":3,"message":format!("Localized refusal (DOMAIN-{identifier})")});
        let bytes = serde_json::to_vec(&error).unwrap();
        assert_eq!(password_complexity_rejection(&bytes), Some(expected));
    }
    let unknown = br#"{"code":3,"message":"Localized refusal (DOMAIN-unknown)"}"#;
    assert_eq!(password_complexity_rejection(unknown), None);
    assert_eq!(
        password_rejection(unknown),
        concat!(
            "The password could not be changed. Check your current password ",
            "and the password requirements below."
        )
    );
}

#[tokio::test]
async fn password_preflight_reset_retry() -> anyhow::Result<()> {
    const TEST: &str = concat!(
        "auth::identity::local_account_tests::",
        "password_preflight_reset_retry"
    );
    if private_invitation_child(TEST, "password_rules").await? {
        return Ok(());
    }
    let config =
        IdentityConfig::from_env()?.ok_or_else(|| anyhow::anyhow!("missing fixture config"))?;
    let client = ZitadelClient::new(config)?;
    let valid = format!("{}{}{}{}", "a".repeat(12), 'A', '1', '!');
    let cases = [
        (
            format!("{}{}{}{}", 'a', 'A', '1', '!'),
            "The new password is too short. Follow the password requirements below.",
        ),
        (
            format!("{}{}{}", "A".repeat(12), '1', '!'),
            "The new password must contain a lowercase letter.",
        ),
        (
            format!("{}{}{}", "a".repeat(12), '1', '!'),
            "The new password must contain an uppercase letter.",
        ),
        (
            format!("{}{}{}", "a".repeat(12), 'A', '!'),
            "The new password must contain a number.",
        ),
        (
            format!("{}{}{}", "a".repeat(12), 'A', '1'),
            "The new password must contain a symbol.",
        ),
    ];
    for (index, (password, expected)) in cases.iter().enumerate() {
        let path = format!("/v2/users/reset-{index}/password");
        let reset = |password: &str| {
            json!({
                "newPassword":{"password":password,"changeRequired":false},
                "verificationCode":concat!("fixture-", "reset-", "code")
            })
        };
        assert_password_rule(
            client
                .request(HttpMethod::POST, &path, Some(reset(password)))
                .await,
            expected,
        );
        let calls = client
            .request(HttpMethod::GET, "/fixture/password-calls", None)
            .await?;
        assert_eq!(calls["paths"].as_array().unwrap().len(), index);
        client
            .request(HttpMethod::POST, &path, Some(reset(&valid)))
            .await?;
    }
    let calls = client
        .request(HttpMethod::GET, "/fixture/password-calls", None)
        .await?;
    assert_eq!(calls["paths"].as_array().unwrap().len(), cases.len());
    Ok(())
}

#[tokio::test]
async fn password_preflight_creation_change() -> anyhow::Result<()> {
    const TEST: &str = concat!(
        "auth::identity::local_account_tests::",
        "password_preflight_creation_change"
    );
    if private_invitation_child(TEST, "password_rules").await? {
        return Ok(());
    }
    let config =
        IdentityConfig::from_env()?.ok_or_else(|| anyhow::anyhow!("missing fixture config"))?;
    let client = ZitadelClient::new(config)?;
    let weak = "a".repeat(12);
    let expected = "The new password must contain an uppercase letter.";
    assert_password_rule(
        client
            .create_password_account(json!({"password":{"password":weak}}))
            .await,
        expected,
    );
    let created = client
        .create_local_account("policy@example.test", "Policy", &weak)
        .await;
    assert_password_rule(created, expected);
    let valid = format!("{}{}{}{}", "a".repeat(12), 'A', '1', '!');
    let subject = client
        .create_local_account("policy@example.test", "Policy", &valid)
        .await?;
    assert_password_rule(
        client.change_password(&subject, Some(&valid), &weak).await,
        expected,
    );
    let calls = client
        .request(HttpMethod::GET, "/fixture/password-calls", None)
        .await?;
    assert_eq!(calls["paths"], json!(["/v2/users/human"]));
    client
        .change_password(&subject, Some(&valid), &valid)
        .await?;
    let calls = client
        .request(HttpMethod::GET, "/fixture/password-calls", None)
        .await?;
    assert_eq!(calls["paths"].as_array().unwrap().len(), 2);
    client
        .request(
            HttpMethod::POST,
            "/fixture/password-policy",
            Some(Value::Null),
        )
        .await?;
    let fallback = client
        .create_local_account("fallback@example.test", "Fallback", &weak)
        .await?;
    assert!(
        !fallback.is_empty(),
        "a policy outage must retain provider behavior"
    );
    for (identifier, expected) in [
        (
            "VoaRj",
            "The new password must contain an uppercase letter.",
        ),
        (
            "unknown",
            "Identity request was rejected. Check the supplied information.",
        ),
    ] {
        client
            .request(
                HttpMethod::POST,
                "/fixture/password-error",
                Some(
                    json!({"code":3,"message":format!("Localized refusal (DOMAIN-{identifier})")}),
                ),
            )
            .await?;
        let result = client
            .request(
                HttpMethod::POST,
                "/v2/users/provider-refusal/password",
                Some(json!({"newPassword":{"password":valid}})),
            )
            .await;
        if identifier != "unknown" {
            assert_password_rule(result, expected);
            continue;
        }
        let error = result.expect_err("unknown provider refusal must remain rejected");
        assert!(matches!(&error, AppError::Invalid(message) if message == expected));
        let (status, body) = error.answer();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, json!({"error":expected}));
    }
    Ok(())
}

#[derive(Default)]
struct PasswordPolicyFixture {
    policy: tokio::sync::Mutex<Value>,
    error: tokio::sync::Mutex<Value>,
    calls: tokio::sync::Mutex<Vec<String>>,
}

async fn password_fixture_reply(
    fixture: &PasswordPolicyFixture,
    method: &axum::http::Method,
    path: &str,
    body: &Value,
) -> Option<(StatusCode, Json<Value>)> {
    match (method.as_str(), path) {
        ("POST", "/fixture/password-error") => {
            *fixture.error.lock().await = body.clone();
            return Some((StatusCode::OK, Json(json!({}))));
        }
        ("POST", "/fixture/password-policy") => {
            *fixture.policy.lock().await = body.clone();
            return Some((StatusCode::OK, Json(json!({}))));
        }
        ("GET", "/fixture/password-calls") => {
            return Some((
                StatusCode::OK,
                Json(json!({"paths":*fixture.calls.lock().await})),
            ));
        }
        ("GET", "/management/v1/policies/password/complexity") => {
            let policy = fixture.policy.lock().await;
            let status = if policy.is_null() {
                StatusCode::SERVICE_UNAVAILABLE
            } else {
                StatusCode::OK
            };
            return Some((status, Json(json!({"policy":*policy}))));
        }
        _ => {}
    }

    if method != axum::http::Method::POST
        || (path != "/v2/users/human" && !path.ends_with("/password"))
    {
        return None;
    }
    let error = fixture.error.lock().await;
    if !error.is_null() {
        return Some((StatusCode::BAD_REQUEST, Json(error.clone())));
    }
    let mut calls = fixture.calls.lock().await;
    calls.push(path.to_owned());
    if path == "/v2/users/human" || fixture.policy.lock().await.is_null() {
        return None;
    }
    if body.get("verificationCode").is_some() {
        assert!(
            body["verificationCode"] == concat!("fixture-", "reset-", "code"),
            "the original reset proof must be retained"
        );
        if calls
            .iter()
            .filter(|called| called.as_str() == path)
            .count()
            > 1
        {
            return Some((StatusCode::BAD_REQUEST, Json(json!({}))));
        }
    }
    Some((StatusCode::OK, Json(json!({}))))
}
