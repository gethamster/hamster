use super::*;
use std::{io::Write, sync::Arc};

async fn signup_projection_case(
    failures: [usize; 2],
    expected_calls: [usize; 2],
) -> anyhow::Result<()> {
    studio_db::test_util::isolated("signup_projection", move |pool| async move {
        let state = super::super::identity_tests::state(pool.clone()).await?;
        let fixture = signup_fixture(true).await?;
        *fixture.session_failures.lock().await = failures;
        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            register(
                &state,
                &fixture.client,
                SignupInput {
                    email: "owner@example.test".into(),
                    name: None,
                    password: "fixture-current-password".into(),
                    login_token: "fixture-binding".into(),
                    setup_token: Some("disposable-first-owner-setup-token".into()),
                },
            ),
        )
        .await
        .expect("a persistent not-found must fail within the retry bound");
        let elapsed = started.elapsed();
        let calls = fixture_calls(&fixture.client).await?;
        let created = calls
            .iter()
            .filter(|call| call["method"] == "POST" && call["path"] == "/v2/sessions")
            .count();
        let read = calls
            .iter()
            .filter(|call| {
                call["method"] == "GET"
                    && call["path"]
                        .as_str()
                        .is_some_and(|path| path.starts_with("/v2/sessions/"))
            })
            .count();
        eprintln!(
            "signup projection failures={failures:?}, calls={:?}, elapsed_ms={}",
            [created, read],
            elapsed.as_millis()
        );
        assert_eq!(
            [created, read],
            expected_calls,
            "only the lagging call retries"
        );
        assert_eq!(
            calls_ending(&calls, "/v2/users/human").len(),
            1,
            "account creation must never retry"
        );
        assert_eq!(fixture.users.lock().await.len(), 1);
        if failures.iter().any(|count| *count >= 5) {
            assert!(matches!(result, Err(AppError::NotFound)), "{result:?}");
            assert!(
                elapsed >= Duration::from_millis(1500),
                "four bounded backoffs"
            );
            let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM browser_sessions")
                .fetch_one(&pool)
                .await?;
            assert_eq!(
                sessions, 0,
                "failed provider proof issues no browser session"
            );
        } else {
            let response = result?;
            assert_eq!(response.status(), StatusCode::OK);
            let owner = signup_session(&state, response).await?;
            let first: Uuid =
                sqlx::query_scalar("SELECT id FROM users WHERE email='owner@example.test'")
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(owner.user_id, first);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_signup_projection_create_recovers() -> anyhow::Result<()> {
    signup_projection_case([1, 0], [2, 1]).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_signup_projection_read_recovers() -> anyhow::Result<()> {
    signup_projection_case([0, 1], [1, 2]).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_signup_projection_create_is_bounded() -> anyhow::Result<()> {
    signup_projection_case([usize::MAX, 0], [5, 0]).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_signup_projection_read_is_bounded() -> anyhow::Result<()> {
    signup_projection_case([0, usize::MAX], [1, 5]).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_signup_projection_first_success_never_retries() -> anyhow::Result<()> {
    signup_projection_case([0, 0], [1, 1]).await
}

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
        assert!(matches!(register(&state, z, input("owner@example.test", None)).await, Err(AppError::ForbiddenBecause(_))));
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
            Destination::Given(Some("/projects/team?view=active")),
        )
        .await.map_err(|error| anyhow::anyhow!("initial hosted completion: {error:?}"))?;
        assert_eq!(response.status(), StatusCode::OK);
        let result = private_invitation_json(response).await?;
        assert_eq!(result["redirectUrl"], "/projects/team?view=active");
        assert_eq!(result["userId"], member.to_string());
        fixture.users.lock().await[0]["totp"] = json!(true);
        let verification = complete_at(&state, z, subject, "proof", None, "binding", Destination::Given(Some("/projects/team?view=active"))).await?;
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
                Destination::Given(Some("/projects/team"))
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
                Destination::Given(None)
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
                Err(AppError::ForbiddenBecause(message)) if message == "That setup code does not match the one in the setup-token file on the server."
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
        assert_eq!(retire_former_owners(&pool, &restarted.config, false).await?.installation_authority, 1);
        assert!(installation_admin(&pool, &owner, &restarted.config.issuer).await?,
            "startup must preserve the setup owner's real session authority");
        assert_eq!(retire_former_owners(&pool, &restarted.config, false).await?.installation_authority, 0);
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
        assert_eq!(retire_former_owners(&pool, &without_setup, false).await?.installation_authority, 1,
            "recovery administrators are preserved only for a setup-enabled installation");
        sqlx::query("INSERT INTO identity_administrators(identity_id) SELECT id FROM external_identities WHERE user_id IN ($1,$2)")
            .bind(owner.user_id).bind(former).execute(&pool).await?;
        let upstream_owned = IdentityConfig {
            bootstrap_subject: Some("former-owner".into()),
            ..restarted.config.clone()
        };
        assert_eq!(retire_former_owners(&pool, &upstream_owned, false).await?.installation_authority, 1);
        assert!(!installation_admin(&pool, &returning, &upstream_owned.issuer).await?,
            "a configured upstream bootstrap subject must retire the former setup owner");
        let retained: Vec<Uuid> = sqlx::query_scalar(
            "SELECT e.user_id FROM identity_administrators a JOIN external_identities e ON e.id=a.identity_id",
        ).fetch_all(&pool).await?;
        assert_eq!(retained, vec![former]);
        // Standalone has no account-site role to fall back on, so the setup owner stays Admin.
        let sources: Vec<String> = sqlx::query_scalar(
            "SELECT source FROM authz_grants WHERE subject_id=$1 AND org_id=$2",
        ).bind(owner.user_id).bind(org).fetch_all(&pool).await?;
        assert!(sources.iter().any(|source| source == "bootstrap"),
            "the setup owner keeps the bootstrap Admin grant: {sources:?}");
        let kept = state.authz.check(owner.user_id, org, org, "manage_org").await;
        assert!(kept.is_ok(), "the setup owner keeps manage_org: {kept:?}");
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

/// Studio's public address in every invitation child.
const INSTANCE_ORIGIN: &str = "http://localhost:18410";

/// Runs `test` again in a child process whose environment is the install shape `case` names,
/// so Studio reads its configuration from the environment as it does in production.
async fn private_invitation_child(test: &str, case: &str) -> anyhow::Result<bool> {
    if std::env::var_os(PRIVATE_INVITATION_CHILD).is_some() {
        return Ok(false);
    }
    let fixture = signup_fixture_with_policy(true, case != "password_disabled").await?;
    let identity = &fixture.client;
    let config = &identity.config;
    let mut child = tokio::process::Command::new(std::env::current_exe()?);
    child.args([
        "--exact",
        test,
        "--include-ignored",
        "--nocapture",
        "--skip",
        "eval",
    ]);
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("STUDIO_") {
            child.env_remove(name);
        }
    }
    child
        .env(PRIVATE_INVITATION_CHILD, case)
        .env("DATABASE_URL", "isolated")
        .env("STUDIO_PUBLIC_ORIGIN", INSTANCE_ORIGIN)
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
    match case {
        "bootstrap" => {
            let owner = fixture_owner(identity, None).await?;
            child.env("STUDIO_IDENTITY_BOOTSTRAP_SUBJECT", owner);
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
        "standalone_mail" => fixture_email_provider(identity, "smtp").await?,
        // A local install's open sign-up, with the identity service's own mail.
        "open_signup_mail" => {
            child.env("STUDIO_IDENTITY_MODE", "local");
            fixture_email_provider(identity, "smtp").await?;
        }
        "provisioned" => hosted_tenant_environment(&mut child, identity).await?,
        _ => {}
    }
    anyhow::ensure!(
        child.status().await?.success(),
        "{test}: {case} failed in isolated child"
    );
    Ok(true)
}

/// What tenant-manager gives a provisioned tenant (oss-dashboard `kubernetes_secrets.rs`,
/// `studio_environment` and the identity block): the federation settings, the bootstrap
/// owner with a tenant admin grant, role sync and the display name. It also registers the
/// platform mail relay as the identity service's active email provider.
async fn hosted_tenant_environment(
    child: &mut tokio::process::Command,
    identity: &ZitadelClient,
) -> anyhow::Result<()> {
    let owner = fixture_owner(identity, Some("tenant_admin")).await?;
    fixture_email_provider(identity, "http").await?;
    let organization = Uuid::new_v4().to_string();
    child.env_remove("STUDIO_IDENTITY_SETUP_TOKEN_FILE");
    for (name, value) in [
        ("STUDIO_FEDERATION_MODE", "tenant"),
        (
            "STUDIO_FEDERATION_DASHBOARD_API_ORIGIN",
            "https://api.example.test",
        ),
        ("STUDIO_FEDERATION_CA_FILE", "/etc/platform/ca.crt"),
        (
            "STUDIO_FEDERATION_DASHBOARD_ORIGIN",
            "https://account.example.test",
        ),
        ("STUDIO_FEDERATION_TENANT_ID", "fixture-tenant"),
        ("STUDIO_FEDERATION_ORGANIZATION_ID", &organization),
        ("STUDIO_BOOTSTRAP_ORGANIZATION_ID", &organization),
        ("STUDIO_IDENTITY_ROLE_SYNC", "true"),
        ("STUDIO_ZITADEL_PROJECT_ID", "fixture-project"),
        ("STUDIO_IDENTITY_BOOTSTRAP_SUBJECT", &owner),
        ("STUDIO_BOOTSTRAP_ISSUER", &identity.config.issuer),
        ("STUDIO_BOOTSTRAP_SUBJECT", &owner),
        ("STUDIO_ZITADEL_UPSTREAM_IDP_ID", "upstream-provider"),
        ("STUDIO_DISPLAY_NAME", TENANT_DISPLAY_NAME),
    ] {
        child.env(name, value);
    }
    Ok(())
}

const TENANT_DISPLAY_NAME: &str = "Fixture Team";

/// The person who signs in with the platform's provider and owns the instance.
async fn fixture_owner(
    identity: &ZitadelClient,
    tenant_role: Option<&str>,
) -> anyhow::Result<String> {
    let owner = json!({
        "username": "owner@example.test", "email": {"email": "owner@example.test"},
        "profile": {"givenName": "Instance owner"}, "idpLinks": [{"idpId": "upstream-provider"}],
    });
    let created = identity
        .request(HttpMethod::POST, "/v2/users/human", Some(owner))
        .await?;
    let owner = created["userId"].as_str().unwrap().to_owned();
    if let Some(role) = tenant_role {
        let grant = json!({"userId": owner, "role": role});
        identity
            .request(HttpMethod::POST, "/fixture/tenant-role", Some(grant))
            .await?;
    }
    Ok(owner)
}

async fn fixture_email_provider(identity: &ZitadelClient, provider: &str) -> anyhow::Result<()> {
    let body = json!({"provider": provider});
    identity
        .request(HttpMethod::POST, "/fixture/email-provider", Some(body))
        .await?;
    Ok(())
}

/// Studio's state from its own configuration loader, as the binary builds it.
async fn environment_state(pool: sqlx::PgPool) -> anyhow::Result<AppState> {
    Ok(AppState {
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
        pool,
        config: Arc::new(crate::config::Config::from_env()?),
    })
}

/// The instance's owner with a fresh session: the bootstrap owner signing in where the
/// environment names one, otherwise the first owner commissioned with the setup token.
async fn instance_owner(
    state: &AppState,
    identity: &ZitadelClient,
) -> anyhow::Result<(CurrentUser, Uuid, String)> {
    let Some(subject) = identity.config.bootstrap_subject.clone() else {
        return private_invitation_owner(state, identity).await;
    };
    let proof = "fixture-session-proof";
    let response = complete(
        state,
        identity,
        &subject,
        proof,
        None,
        PRIVATE_INVITATION_BINDING,
    )
    .await?;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the bootstrap owner must sign in"
    );
    let cookie = private_invitation_cookie(state, &response);
    let (_, token) = cookie.split_once('=').unwrap();

    let session = "SELECT user_id,id FROM browser_sessions WHERE session_hash=$1";
    let (user_id, session_id): (Uuid, Uuid) = sqlx::query_as(session)
        .bind(super::super::hash(token))
        .fetch_one(&state.pool)
        .await?;
    let org = sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1")
        .bind(user_id)
        .fetch_one(&state.pool)
        .await?;
    Ok((
        CurrentUser {
            user_id,
            session_id,
        },
        org,
        cookie,
    ))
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
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the first owner must sign up"
    );
    let cookie = private_invitation_cookie(state, &response);
    let (_, token) = cookie.split_once('=').unwrap();
    // A hosted owner signs in by recovery, a local one by password; either may invite.
    let session = "SELECT user_id,id FROM browser_sessions WHERE session_hash=$1";
    let (user_id, session_id): (Uuid, Uuid) = sqlx::query_as(session)
        .bind(super::super::hash(token))
        .fetch_one(&state.pool)
        .await?;
    let org = sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1")
        .bind(user_id)
        .fetch_one(&state.pool)
        .await?;
    Ok((
        CurrentUser {
            user_id,
            session_id,
        },
        org,
        cookie,
    ))
}

async fn private_invitation_link(
    state: &AppState,
    org: Uuid,
    cookie: &str,
    email: &str,
) -> anyhow::Result<Value> {
    let payload = private_invitation_issue(state, org, cookie, email).await?;
    assert_eq!(payload["code"], "fixture-reset-code");
    assert_eq!(payload["emailCode"], "fixture-email-code");
    Ok(payload)
}

/// The private link's payload for `email`, as the owner's invitation answers it.
async fn private_invitation_issue(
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
        let state = environment_state(pool.clone()).await?;
        let z = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &z).await?;

        let overview = private_invitation_request(&state, "GET", &format!("/api/v1/identity/{org}"), Some(&cookie), Value::Null).await?;
        assert_eq!(overview.status(), StatusCode::OK);
        let capabilities = private_invitation_json(overview).await?["capabilities"].clone();
        assert_eq!(capabilities["inviteNewIdentity"], true);
        assert_eq!(capabilities["emailInvitations"], false, "a Standalone link is shared by hand");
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
        assert_eq!(roles, vec!["Contributor"]);
        for action in ["read", "edit", "execute"] { state.authz.check(user, org, org, action).await?; }
        assert!(state.authz.check(user, org, org, "manage_org").await.is_err());
        let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_invitations WHERE subject=$1")
            .bind(subject).fetch_one(&pool).await?;
        assert_eq!(pending, 0);

        // A Standalone invitation returns its private link; the identity service sends nothing.
        let calls = fixture_calls(&z).await?;
        assert!(calls_ending(&calls, "/invite_code").is_empty(), "{calls:?}");
        assert!(calls_ending(&calls, "/invite_code/verify").is_empty(), "{calls:?}");

        let restarted = ZitadelClient::new(z.config.clone())?;
        assert_eq!(retire_former_owners(&pool, &restarted.config, false).await?.installation_authority, 0);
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

/// A second private link for a person who has not used the first one invites the same
/// unfinished identity again. The identity service keeps only its newest reset code, so the
/// first link stops working and the second one joins.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_standalone_private_invitation_issued_again_joins_with_the_new_link()
-> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_standalone_private_invitation_issued_again_joins_with_the_new_link";
    if private_invitation_child(TEST, "lifecycle").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("private_invitation_again", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let z = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &z).await?;
        let email = "teammate@example.test";

        let first = private_invitation_link(&state, org, &cookie, email).await?;
        let second = private_invitation_issue(&state, org, &cookie, email).await?;
        assert_eq!(
            second["subject"], first["subject"],
            "the unfinished identity is invited again"
        );
        assert_ne!(second["code"], first["code"]);
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM identity_invitations WHERE org_id=$1 AND revoked_at IS NULL",
        )
        .bind(org)
        .fetch_one(&pool)
        .await?;
        assert_eq!(pending, 1);

        let stale = private_invitation_accept(&state, &first).await?;
        assert_eq!(
            stale.status(),
            StatusCode::BAD_REQUEST,
            "the first link no longer works"
        );
        assert_eq!(
            private_invitation_json(stale).await?["code"],
            "code_invalid_or_expired"
        );
        let accepted = private_invitation_accept(&state, &second).await?;
        assert_eq!(accepted.status(), StatusCode::OK, "the new link joins");
        assert_joined(&pool, org, accepted).await
    })
    .await
}

/// A withdrawn private invitation can be made again for the same address, and its new link
/// joins.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_standalone_private_invitation_withdrawn_then_invited_again_joins()
-> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_standalone_private_invitation_withdrawn_then_invited_again_joins";
    if private_invitation_child(TEST, "lifecycle").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("private_invitation_withdrawn", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let z = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &z).await?;
        let email = "teammate@example.test";

        let first = private_invitation_link(&state, org, &cookie, email).await?;
        let invitation: Uuid = sqlx::query_scalar(
            "SELECT id FROM identity_invitations WHERE org_id=$1 AND subject=$2",
        )
        .bind(org)
        .bind(first["subject"].as_str().unwrap())
        .fetch_one(&pool)
        .await?;
        let path = format!("/api/v1/identity/{org}/invitations/{invitation}");
        let withdrawn =
            private_invitation_request(&state, "DELETE", &path, Some(&cookie), Value::Null).await?;
        assert_eq!(withdrawn.status(), StatusCode::OK);

        let again = private_invitation_issue(&state, org, &cookie, email).await?;
        assert_eq!(
            again["subject"], first["subject"],
            "the unfinished identity is invited again"
        );
        let accepted = private_invitation_accept(&state, &again).await?;
        assert_eq!(accepted.status(), StatusCode::OK, "the new link joins");
        assert_joined(&pool, org, accepted).await
    })
    .await
}

/// The accepted invitation's person is a member of `org` and nothing is left pending there.
async fn assert_joined(pool: &sqlx::PgPool, org: Uuid, accepted: Response) -> anyhow::Result<()> {
    let user: Uuid =
        serde_json::from_value(private_invitation_json(accepted).await?["userId"].clone())?;
    let memberships: Vec<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1 AND active")
            .bind(user)
            .fetch_all(pool)
            .await?;
    assert_eq!(memberships, vec![org]);
    let pending: i64 =
        sqlx::query_scalar("SELECT count(*) FROM identity_invitations WHERE org_id=$1")
            .bind(org)
            .fetch_one(pool)
            .await?;
    assert_eq!(pending, 0);
    Ok(())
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
        let state = environment_state(pool.clone()).await?;
        let z = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &z).await?;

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
                vec!["Admin"]
            } else {
                vec!["Contributor"]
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
                (project, "approve", true, "knowledge_files/acceptance.rs:165-176 / approve decision"),
                (project, "git_merge", true, "source/submissions.rs:248,264 / approve and merge source"),
                (org, "manage_org", administrator, "source/changes/github.rs:564 and authz/admin_overview.rs:22 / Source administration; People, Groups and Roles settings"),
                (project, "review", true, "project review"),
                (project, "git_read", true, "project Git read"),
                (project, "git_write", true, "project Git write"),
                (project, "manage_access", administrator, "authz/admin.rs:300-425 / project Access settings"),
            ];
            let invitation_gates = [
                (project, "release", true, "invited contributor project release"),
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
        let state = environment_state(pool.clone()).await?;
        let z = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &z).await?;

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
            assert!(error.contains("existing account"), "{error}");
            if z.config.hosted {
                assert!(error.contains("tryhamster.dev") && !error.contains("enable local authentication"), "{error}");
            } else {
                assert!(error.contains("enable local authentication"), "{error}");
            }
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
        let state = environment_state(pool.clone()).await?;
        let z = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &z).await?;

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

/// Who may invite a new identity is decided by the admin's own rights; the install's shape
/// no longer is. A commissioned owner on an install with a bootstrap owner, an upstream
/// provider or an account-site address was refused before; with no mail it now shares a
/// private link like any self-hosted install.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_new_identity_invitations_follow_admin_rights_not_install_shape()
-> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::\
        postgres_new_identity_invitations_follow_admin_rights_not_install_shape";
    if std::env::var_os(PRIVATE_INVITATION_CHILD).is_none() {
        for case in ["stale", "non_admin", "bootstrap", "upstream", "account_env"] {
            private_invitation_child(TEST, case).await?;
        }
        return Ok(());
    }
    let case = std::env::var(PRIVATE_INVITATION_CHILD)?;
    studio_db::test_util::isolated("private_invitation_boundaries", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &identity).await?;

        let refused = match case.as_str() {
            "stale" => {
                let stale = "UPDATE browser_sessions SET authentication_time=now()-interval '6 minutes' \
                    WHERE id=$1";
                sqlx::query(stale).bind(owner.session_id).execute(&pool).await?;
                true
            }
            "non_admin" => {
                sqlx::query("DELETE FROM identity_administrators").execute(&pool).await?;
                true
            }
            "bootstrap" | "upstream" | "account_env" => false,
            other => unreachable!("{other}"),
        };
        let invited = "invited@example.test";
        let (overview, response) = invitation_outcome(&state, org, &cookie, invited).await?;
        let users = identity.request(HttpMethod::POST, "/v2/users", Some(json!({}))).await?;
        let created = users["result"].as_array().unwrap().len() - 1;

        if refused {
            assert!(response.status().is_client_error(), "{case} must reject new-human invitations");
            assert_eq!(created, 0, "{case} must not create a provider human");
        } else {
            assert_eq!(response.status(), StatusCode::OK, "{case} invites like any install");
            let invitation = private_invitation_json(response).await?;
            let link = invitation["signInUrl"].as_str().unwrap_or_default();
            assert!(link.starts_with(&format!("{INSTANCE_ORIGIN}/#invite=")), "{case}: {invitation}");
            assert_eq!(created, 1, "{case}");
            let calls = fixture_calls(&identity).await?;
            assert!(calls_ending(&calls, "/invite_code").is_empty(), "{case} has no mail");
        }
        // A stale session still reads the overview; only a non-admin loses the invitation.
        let capabilities = &overview["capabilities"];
        assert_eq!(capabilities["inviteNewIdentity"], case != "non_admin", "{case}");
        assert_eq!(capabilities["emailInvitations"], false, "{case}");
        Ok(())
    }).await
}

async fn fixture_calls(z: &ZitadelClient) -> anyhow::Result<Vec<Value>> {
    let log = z
        .request(HttpMethod::POST, "/fixture/calls", Some(json!({})))
        .await?;
    Ok(log["calls"].as_array().cloned().unwrap_or_default())
}

fn calls_ending<'a>(calls: &'a [Value], suffix: &str) -> Vec<&'a Value> {
    calls
        .iter()
        .filter(|call| {
            call["path"]
                .as_str()
                .is_some_and(|path| path.ends_with(suffix))
        })
        .collect()
}

/// The overview's invitation flags, then the outcome of one new-identity invitation.
async fn invitation_outcome(
    state: &AppState,
    org: Uuid,
    cookie: &str,
    email: &str,
) -> anyhow::Result<(Value, Response)> {
    let path = format!("/api/v1/identity/{org}");
    let overview =
        private_invitation_request(state, "GET", &path, Some(cookie), Value::Null).await?;
    assert_eq!(overview.status(), StatusCode::OK);
    let overview = private_invitation_json(overview).await?;

    let invitation = json!({"name": "Invited teammate", "email": email});
    let path = format!("{path}/invitations");
    let response =
        private_invitation_request(state, "POST", &path, Some(cookie), invitation).await?;
    Ok((overview, response))
}

/// The configuration tenant-manager writes reaches the emailed invitation. Before, the
/// gate read the parsed federation mode, which an install with its own identity service
/// never sets, so no hosted tenant could email an invitation.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_hosted_tenant_environment_reaches_the_emailed_invitation() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::\
        postgres_hosted_tenant_environment_reaches_the_emailed_invitation";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("tenant_environment_email", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;

        let (overview, response) =
            invitation_outcome(&state, org, &cookie, "mate@example.test").await?;
        assert_eq!(overview["capabilities"]["inviteNewIdentity"], true);
        assert_eq!(overview["capabilities"]["emailInvitations"], true);
        assert_eq!(response.status(), StatusCode::OK);
        let invitation = private_invitation_json(response).await?;
        assert!(invitation.get("signInUrl").is_none(), "{invitation}");

        let sent = fixture_calls(&identity).await?;
        assert_eq!(calls_ending(&sent, "/invite_code").len(), 1, "{sent:?}");
        Ok(())
    })
    .await
}

/// People invites by address alone: with no name, an empty one or only spaces, the new
/// identity is named by the part of the address before the `@`. A given name is kept.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_invitation_without_a_name_is_named_by_its_address() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::\
        postgres_invitation_without_a_name_is_named_by_its_address";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("unnamed_invitation", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        let path = format!("/api/v1/identity/{org}/invitations");

        for (invitation, named) in [
            (json!({"email": "absent@example.test"}), "absent"),
            (json!({"name": "", "email": "empty@example.test"}), "empty"),
            (
                json!({"name": "   ", "email": "spaces@example.test"}),
                "spaces",
            ),
            (
                json!({"name": "Given Name", "email": "given@example.test"}),
                "Given Name",
            ),
        ] {
            let before = fixture_calls(&identity).await?.len();
            let body = invitation.clone();
            let response =
                private_invitation_request(&state, "POST", &path, Some(&cookie), body).await?;
            assert_eq!(response.status(), StatusCode::OK, "{invitation}");

            let calls = fixture_calls(&identity).await?;
            let created = calls_ending(&calls[before..], "/v2/users/human");
            assert_eq!(created.len(), 1, "{invitation}: {calls:?}");
            let profile = &created[0]["body"]["profile"];
            assert_eq!(profile["givenName"], named, "{invitation}");
            assert_eq!(profile["displayName"], named, "{invitation}");
        }
        Ok(())
    })
    .await
}

/// A self-hosted install whose identity service has its own mail emails the invitation in
/// the instance's name; the inviter is never shown a link or code.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_standalone_invitation_is_emailed_where_identity_has_mail() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::\
        postgres_standalone_invitation_is_emailed_where_identity_has_mail";
    if private_invitation_child(TEST, "standalone_mail").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("standalone_invitation_email", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;

        let (overview, response) =
            invitation_outcome(&state, org, &cookie, "mate@example.test").await?;
        assert_eq!(overview["capabilities"]["emailInvitations"], true);
        assert_eq!(response.status(), StatusCode::OK);
        let invitation = private_invitation_json(response).await?;
        assert!(invitation.get("signInUrl").is_none(), "{invitation}");

        let calls = fixture_calls(&identity).await?;
        let sent = calls_ending(&calls, "/invite_code");
        assert_eq!(sent.len(), 1, "{calls:?}");
        let named = &sent[0]["body"]["sendCode"]["applicationName"];
        assert_eq!(
            named,
            studio_core::PRODUCT_NAME,
            "no display name is configured"
        );
        assert!(
            calls_ending(&calls, "/password_reset").is_empty(),
            "{calls:?}"
        );
        Ok(())
    })
    .await
}

/// When the identity service's mail cannot be read (a service account without permission,
/// an outage, a provider that is not active), nothing is created and nothing is sent.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_invitation_creates_nothing_when_mail_delivery_is_unknown() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::\
        postgres_invitation_creates_nothing_when_mail_delivery_is_unknown";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("invitation_delivery_unknown", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        let users_before = identity
            .request(HttpMethod::POST, "/v2/users", Some(json!({})))
            .await?;

        let outage = (
            StatusCode::SERVICE_UNAVAILABLE,
            "Sign-in is unavailable. Try again in a few minutes.",
        );
        let refused = (StatusCode::BAD_REQUEST, IDENTITY_REQUEST_REJECTED);
        for (provider, (status, message)) in [
            ("forbidden", refused),
            ("denied", refused),
            ("inactive", refused),
            ("unavailable", outage),
            ("throttled", outage),
        ] {
            fixture_email_provider(&identity, provider).await?;
            let invited = "who@example.test";
            let (overview, response) = invitation_outcome(&state, org, &cookie, invited).await?;
            let capabilities = &overview["capabilities"];
            assert_eq!(capabilities["inviteNewIdentity"], false, "{provider}");
            assert_eq!(capabilities["emailInvitations"], false, "{provider}");
            assert!(overview["invitationPolicyError"].is_string(), "{provider}");

            assert_eq!(response.status(), status, "{provider}");
            let answer = private_invitation_json(response).await?["error"].clone();
            assert_eq!(answer, message, "{provider}");
        }

        let users_after = identity
            .request(HttpMethod::POST, "/v2/users", Some(json!({})))
            .await?;
        assert_eq!(
            users_after["result"], users_before["result"],
            "no identity is created"
        );
        let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_invitations")
            .fetch_one(&pool)
            .await?;
        assert_eq!(pending, 0, "no invitation is stored");
        let calls = fixture_calls(&identity).await?;
        assert!(calls_ending(&calls, "/invite_code").is_empty(), "{calls:?}");
        assert!(
            calls_ending(&calls, "/password_reset").is_empty(),
            "{calls:?}"
        );
        Ok(())
    })
    .await
}

async fn tenant_invite(
    state: &AppState,
    org: Uuid,
    cookie: &str,
    name: &str,
    email: &str,
) -> anyhow::Result<Value> {
    let path = format!("/api/v1/identity/{org}/invitations");
    let response = private_invitation_request(
        state,
        "POST",
        &path,
        Some(cookie),
        json!({"name":name,"email":email}),
    )
    .await?;
    assert_eq!(response.status(), StatusCode::OK);
    private_invitation_json(response).await
}

async fn finish_invitation(
    state: &AppState,
    subject: &str,
    code: &str,
    password: &str,
) -> anyhow::Result<Response> {
    let body = json!({
        "subject":subject,"code":code,"invite":true,"password":password,
        "loginToken":PRIVATE_INVITATION_BINDING,
    });
    private_invitation_request(state, "POST", "/auth/recovery/finish", None, body).await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_tenant_invitation_emails_an_instance_invite_and_admits_the_member()
-> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::\
        postgres_tenant_invitation_emails_an_instance_invite_and_admits_the_member";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("tenant_invitation_email", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &identity).await?;
        let overview_path = format!("/api/v1/identity/{org}");
        let overview =
            private_invitation_request(&state, "GET", &overview_path, Some(&cookie), Value::Null)
                .await?;
        let capabilities = private_invitation_json(overview).await?["capabilities"].clone();
        assert_eq!(capabilities["inviteNewIdentity"], true);
        assert_eq!(capabilities["emailInvitations"], true);

        let invitation = tenant_invite(
            &state,
            org,
            &cookie,
            "Invited teammate",
            "teammate@example.test",
        )
        .await?;
        assert!(invitation["invitationId"].is_string());
        assert_eq!(invitation["sent"], true);
        assert_eq!(invitation["email"], "teammate@example.test");
        assert!(
            invitation.get("signInUrl").is_none(),
            "the code goes to the mailbox, never the inviter: {invitation}"
        );
        let subject: String =
            sqlx::query_scalar("SELECT subject FROM identity_invitations WHERE org_id=$1")
                .bind(org)
                .fetch_one(&pool)
                .await?;
        let calls = fixture_calls(&identity).await?;
        let sent = calls_ending(&calls, "/invite_code");
        assert_eq!(sent.len(), 1, "{calls:?}");
        assert_eq!(sent[0]["path"], format!("/v2/users/{subject}/invite_code"));
        let template = format!(
            "{}/#invite={{{{.UserID}}}}:{{{{.Code}}}}",
            state.config.public_origin
        );
        let send = json!({"urlTemplate": template, "applicationName": TENANT_DISPLAY_NAME});
        assert_eq!(sent[0]["body"], json!({"sendCode": send}));
        assert!(
            calls_ending(&calls, "/password_reset").is_empty(),
            "{calls:?}"
        );
        // No email-verification code is asked for: the identity service then sends no mail of
        // its own at creation, and verifying the invite code is the mailbox proof.
        let created = calls_ending(&calls, "/v2/users/human");
        assert_eq!(
            created.last().unwrap()["body"]["email"],
            json!({"email":"teammate@example.test","isVerified":false})
        );

        // A password the policy refuses is refused by its rule, for the password field, and
        // leaves the emailed code unspent.
        let rules = json!({"minLength": 12, "hasLowercase": true});
        identity
            .request(HttpMethod::POST, "/fixture/password-policy", Some(rules))
            .await?;
        for (password, rule) in [
            (
                "too-short",
                "The new password is too short. Follow the password requirements below.",
            ),
            (
                "NO-LOWERCASE-HERE",
                "The new password must contain a lowercase letter.",
            ),
        ] {
            let refused =
                finish_invitation(&state, &subject, "fixture-invite-code", password).await?;
            assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{password}");
            let refusal = json!({"error": rule, "code": "password_policy"});
            assert_eq!(
                private_invitation_json(refused).await?,
                refusal,
                "{password}"
            );
        }
        let calls = fixture_calls(&identity).await?;
        let verified = calls_ending(&calls, "/invite_code/verify");
        assert!(
            verified.is_empty(),
            "a refused password must not spend the code: {verified:?}"
        );
        let wrong =
            finish_invitation(&state, &subject, "not-the-code", "fixture-current-password").await?;
        assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            private_invitation_json(wrong).await?,
            dead_invitation_link()
        );
        let admitted: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM external_identities WHERE subject=$1)")
                .bind(&subject)
                .fetch_one(&pool)
                .await?;
        assert!(!admitted, "a refused code must not admit anyone");

        let accepted = finish_invitation(
            &state,
            &subject,
            "fixture-invite-code",
            "fixture-current-password",
        )
        .await?;
        assert_eq!(accepted.status(), StatusCode::OK);
        let user: Uuid =
            serde_json::from_value(private_invitation_json(accepted).await?["userId"].clone())?;
        assert_ne!(user, owner.user_id);
        // The same link once used is dead, in the same words as a wrong or expired one.
        let again = finish_invitation(
            &state,
            &subject,
            "fixture-invite-code",
            "fixture-current-password",
        )
        .await?;
        assert_eq!(again.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            private_invitation_json(again).await?,
            dead_invitation_link()
        );
        let memberships: Vec<Uuid> =
            sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1 AND active")
                .bind(user)
                .fetch_all(&pool)
                .await?;
        assert_eq!(memberships, vec![org]);
        let roles: Vec<String> = sqlx::query_scalar(
            "SELECT r.name FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id \
             WHERE g.subject_id=$1 AND g.org_id=$2 ORDER BY r.name",
        )
        .bind(user)
        .bind(org)
        .fetch_all(&pool)
        .await?;
        assert_eq!(roles, vec!["Contributor"]);
        let calls = fixture_calls(&identity).await?;
        // The wrong code and the acceptance; never a refused password, and never the used
        // link, whose invitation the acceptance consumed.
        assert_eq!(
            calls_ending(&calls, "/invite_code/verify").len(),
            2,
            "the short password must not reach verification: {calls:?}"
        );
        assert!(
            calls_ending(&calls, "/email/verify").is_empty(),
            "the verified invite code is the mailbox proof: {calls:?}"
        );

        let replay = finish_invitation(
            &state,
            &subject,
            "fixture-invite-code",
            "fixture-current-password",
        )
        .await?;
        assert_eq!(
            replay.status(),
            StatusCode::BAD_REQUEST,
            "a spent code must not sign in again"
        );
        Ok(())
    })
    .await
}

/// A mailed invitation revoked as on People leaves its link dead: the code is never verified,
/// no password is set and nobody is admitted.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_revoked_invitation_link_is_dead() -> anyhow::Result<()> {
    const TEST: &str =
        "auth::identity::local_account_tests::postgres_revoked_invitation_link_is_dead";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("revoked_mailed_invitation", |pool| async move {
        let state = environment_state(pool.clone()).await?;

        let identity = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &identity).await?;

        let email = "revoked@example.test";
        let invitation = tenant_invite(&state, org, &cookie, "Revoked teammate", email).await?;
        let id: Uuid = serde_json::from_value(invitation["invitationId"].clone())?;
        let subject: String =
            sqlx::query_scalar("SELECT subject FROM identity_invitations WHERE id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await?;
        super::super::identity_admin::revoke_invitation_as(&state, owner.user_id, org, id).await?;

        let password = "fixture-current-password";
        let refused = finish_invitation(&state, &subject, "fixture-invite-code", password).await?;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            private_invitation_json(refused).await?,
            dead_invitation_link()
        );
        let calls = fixture_calls(&identity).await?;
        assert!(
            calls_ending(&calls, "/invite_code/verify").is_empty(),
            "{calls:?}"
        );
        assert!(calls_ending(&calls, "/password").is_empty(), "{calls:?}");
        let admitted: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM external_identities WHERE subject=$1)")
                .bind(&subject)
                .fetch_one(&pool)
                .await?;
        assert!(!admitted, "a revoked invitation must not admit anyone");
        Ok(())
    })
    .await
}

/// The password policy is checked before the mailed code is spent, so a failed policy read
/// spends nothing: no verification call, and the same code admits once the read works.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_policy_outage_keeps_code() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_policy_outage_keeps_code";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("policy_read_keeps_code", |pool| async move {
        let state = environment_state(pool.clone()).await?;

        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;

        let email = "policy@example.test";
        tenant_invite(&state, org, &cookie, "Policy teammate", email).await?;
        let subject: String =
            sqlx::query_scalar("SELECT subject FROM identity_invitations WHERE org_id=$1")
                .bind(org)
                .fetch_one(&pool)
                .await?;
        let set_policy = |policy: Value| {
            let identity = &identity;
            async move {
                let path = "/fixture/password-policy";
                identity.request(HttpMethod::POST, path, Some(policy)).await
            }
        };

        set_policy(Value::Null).await?;
        let password = "fixture-current-password";
        let failed = finish_invitation(&state, &subject, "fixture-invite-code", password).await?;
        assert_eq!(failed.status(), StatusCode::SERVICE_UNAVAILABLE);
        let calls = fixture_calls(&identity).await?;
        let verified = calls_ending(&calls, "/invite_code/verify");
        assert!(
            verified.is_empty(),
            "a failed policy read spends nothing: {verified:?}"
        );

        set_policy(json!({"minLength": 8})).await?;
        let admitted = finish_invitation(&state, &subject, "fixture-invite-code", password).await?;
        assert_eq!(admitted.status(), StatusCode::OK);
        Ok(())
    })
    .await
}

/// A reset by mail for an identity whose address was never verified and holds no email code,
/// as a mailed invitee who never opened the invitation.
async fn finish_mailed_reset(state: &AppState, subject: &str) -> anyhow::Result<Response> {
    let body = json!({
        "subject": subject, "code": "fixture-reset-code", "password": "fixture-current-password",
        "loginToken": PRIVATE_INVITATION_BINDING,
    });
    private_invitation_request(state, "POST", "/auth/recovery/finish", None, body).await
}

/// [`finish_mailed_reset`]'s status, whether it set a session cookie, and its body.
async fn reset_outcome(
    state: &AppState,
    subject: &str,
) -> anyhow::Result<(StatusCode, bool, Value)> {
    let reset = finish_mailed_reset(state, subject).await?;
    let status = reset.status();
    let session = reset.headers().contains_key(header::SET_COOKIE);
    Ok((status, session, private_invitation_json(reset).await?))
}

#[path = "identity_recovery_return_tests.rs"]
mod recovery_return_tests;

/// A mailed invitee who loses the invitation and resets by mail: the reset code came back
/// from the mailbox, so the address is verified, a session is issued and the pending
/// invitation admits them to the team.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_mailed_reset_admits() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_mailed_reset_admits";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mailed_reset_pending", |pool| async move {
        let state = environment_state(pool.clone()).await?;

        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;

        tenant_invite(&state, org, &cookie, "Pending", "pending@example.test").await?;
        let subject: String =
            sqlx::query_scalar("SELECT subject FROM identity_invitations WHERE org_id=$1")
                .bind(org)
                .fetch_one(&pool)
                .await?;

        let reset = finish_mailed_reset(&state, &subject).await?;
        assert_eq!(reset.status(), StatusCode::OK);
        let user: Uuid =
            serde_json::from_value(private_invitation_json(reset).await?["userId"].clone())?;
        let account = identity
            .request(HttpMethod::GET, &format!("/v2/users/{subject}"), None)
            .await?;
        assert_eq!(
            account["user"]["human"]["email"]["isVerified"], true,
            "{account}"
        );
        let sessions: i64 =
            sqlx::query_scalar("SELECT count(*) FROM browser_sessions WHERE user_id=$1")
                .bind(user)
                .fetch_one(&pool)
                .await?;
        assert_eq!(sessions, 1);

        let teams: Vec<Uuid> =
            sqlx::query_scalar("SELECT org_id FROM memberships WHERE user_id=$1 AND active")
                .bind(user)
                .fetch_all(&pool)
                .await?;
        assert_eq!(teams, vec![org]);
        let pending: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_invitations")
            .fetch_one(&pool)
            .await?;
        assert_eq!(pending, 0, "the sign-in consumed the invitation");
        Ok(())
    })
    .await
}

/// Once the password is changed, a reset is done: when verifying the address afterwards
/// fails, or its audit entry cannot be written, the person is still signed in. The spent link
/// is dead and the new password signs in.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_reset_done_signs_in_despite_later_failures() -> anyhow::Result<()> {
    const TEST: &str =
        "auth::identity::local_account_tests::postgres_reset_done_signs_in_despite_later_failures";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("reset_done_signs_in", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, _) = instance_owner(&state, &identity).await?;
        let email = "member@example.test";
        let person = json!({"email": {"email": email}, "profile": {"givenName": "Member"},
            "password": {"password": "fixture-current-password"}});
        let created = identity
            .request(HttpMethod::POST, "/v2/users/human", Some(person))
            .await?;
        let subject = created["userId"].as_str().unwrap().to_owned();
        let issuer = identity.config.issuer.clone();
        team_member(&pool, org, &issuer, &subject, "Member", email).await?;

        // Verifying the address after the password change fails.
        let path = "/fixture/email-send";
        let refused = json!({"status": 503});
        identity
            .request(HttpMethod::POST, path, Some(refused))
            .await?;
        let (status, session, body) = reset_outcome(&state, &subject).await?;

        let (again_status, _, again) = reset_outcome(&state, &subject).await?;
        assert_eq!(again_status, StatusCode::BAD_REQUEST);
        assert_eq!(again["code"], "code_invalid_or_expired", "{again}");
        let password = join_tests::password_sign_in(&state, email).await?;
        assert_eq!(password.status(), StatusCode::OK);
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(session, "the reset signs the person in");
        let account = identity
            .request(HttpMethod::GET, &format!("/v2/users/{subject}"), None)
            .await?;
        assert_eq!(account["user"]["human"]["email"]["isVerified"], false);

        // The audit entry of a later reset cannot be written.
        let restored = json!({"status": 200});
        identity
            .request(HttpMethod::POST, path, Some(restored))
            .await?;
        sqlx::query(
            "CREATE FUNCTION refuse_recovery_audit() RETURNS trigger LANGUAGE plpgsql \
             AS $$BEGIN RAISE EXCEPTION 'audit unavailable'; END$$",
        )
        .execute(&pool)
        .await?;
        sqlx::query(
            "CREATE TRIGGER refuse_recovery_audit BEFORE INSERT ON audit_events FOR EACH ROW \
             WHEN (NEW.action='identity.recovery.complete') \
             EXECUTE FUNCTION refuse_recovery_audit()",
        )
        .execute(&pool)
        .await?;

        let start = json!({"loginName": email, "loginToken": PRIVATE_INVITATION_BINDING});
        let mailed =
            private_invitation_request(&state, "POST", "/auth/recovery/start", None, start).await?;
        assert_eq!(mailed.status(), StatusCode::OK);
        let (status, session, body) = reset_outcome(&state, &subject).await?;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(session, "the reset signs the person in");

        let account = identity
            .request(HttpMethod::GET, &format!("/v2/users/{subject}"), None)
            .await?;
        assert_eq!(account["user"]["human"]["email"]["isVerified"], true);
        Ok(())
    })
    .await
}

/// The startup heal verifies a member whose invited address has no email code, and goes on
/// to the next member instead of stopping at the first.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_heal_without_email_code() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_heal_without_email_code";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("heal_without_email_code", |pool| async move {
        let state = environment_state(pool.clone()).await?;

        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;

        // Two members of the team whose mailed invitations they never opened: unverified
        // addresses with no email code, as after a reset that could not verify them.
        let mut subjects = Vec::new();
        for (name, email) in [
            ("First", "first@example.test"),
            ("Second", "second@example.test"),
        ] {
            let invited = tenant_invite(&state, org, &cookie, name, email).await?;
            let id: Uuid = serde_json::from_value(invited["invitationId"].clone())?;
            let subject: String =
                sqlx::query_scalar("SELECT subject FROM identity_invitations WHERE id=$1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await?;
            team_member(&pool, org, &identity.config.issuer, &subject, name, email).await?;
            subjects.push(subject);
        }

        let healed =
            super::super::email_verification::heal_invited_members(&state, &identity).await?;
        assert_eq!(healed, 2);
        for subject in subjects {
            let path = format!("/v2/users/{subject}");
            let account = identity.request(HttpMethod::GET, &path, None).await?;
            assert_eq!(
                account["user"]["human"]["email"]["isVerified"], true,
                "{account}"
            );
        }
        Ok(())
    })
    .await
}

/// An emailed invitation hands the administrator no credential, so People sends it without a
/// recent sign-in, as the agent's path does. The private link still needs one
/// (`postgres_new_identity_invitations_follow_admin_rights_not_install_shape`, case `stale`).
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_emailed_without_reauth() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_emailed_without_reauth";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("emailed_without_recent", |pool| async move {
        let state = environment_state(pool.clone()).await?;

        let identity = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &identity).await?;

        let stale = "UPDATE browser_sessions SET authentication_time=now()-interval '6 minutes' \
            WHERE id=$1";
        sqlx::query(stale)
            .bind(owner.session_id)
            .execute(&pool)
            .await?;
        let email = "stale@example.test";
        let invitation = tenant_invite(&state, org, &cookie, "Stale session", email).await?;
        assert_eq!(invitation["sent"], true, "{invitation}");
        Ok(())
    })
    .await
}

/// A person whose invitation was revoked can still reset by mail, and then reads sign-in's own
/// access-denied answer: the account does not have access to this instance.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_revoked_reset_denied() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_revoked_reset_denied";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("revoked_reset_denied", |pool| async move {
        let state = environment_state(pool.clone()).await?;

        let identity = ZitadelClient::for_state(&state)?;
        let (owner, org, cookie) = instance_owner(&state, &identity).await?;

        let email = "revoked@example.test";
        let invitation = tenant_invite(&state, org, &cookie, "Revoked", email).await?;
        let id: Uuid = serde_json::from_value(invitation["invitationId"].clone())?;
        let subject: String =
            sqlx::query_scalar("SELECT subject FROM identity_invitations WHERE id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await?;
        super::super::identity_admin::revoke_invitation_as(&state, owner.user_id, org, id).await?;

        let refused = finish_mailed_reset(&state, &subject).await?;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        let denied = "This account does not have access to this instance. \
            Use another account or ask an administrator for access.";
        let expected = json!({"error": denied, "code": "access_denied"});
        assert_eq!(private_invitation_json(refused).await?, expected);
        Ok(())
    })
    .await
}

/// Hours from now until an invitation's stored expiry.
async fn hours_left(pool: &sqlx::PgPool, id: Uuid) -> anyhow::Result<f64> {
    let left = "SELECT (EXTRACT(EPOCH FROM expires_at-now())/3600)::float8 \
        FROM identity_invitations WHERE id=$1";
    Ok(sqlx::query_scalar(left).bind(id).fetch_one(pool).await?)
}

/// A mailed invitation expires when its invite code does: the identity service's invite-code
/// lifetime (72 hours by default), read when the invitation is sent. People's list carries
/// that moment.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_mailed_expiry() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_mailed_expiry";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mailed_expiry", |pool| async move {
        let state = environment_state(pool.clone()).await?;

        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;

        let email = "expiry@example.test";
        let invitation = tenant_invite(&state, org, &cookie, "Expiry", email).await?;
        let id: Uuid = serde_json::from_value(invitation["invitationId"].clone())?;
        let hours = hours_left(&pool, id).await?;
        assert!((71.9..=72.0).contains(&hours), "{hours} hours");

        let path = format!("/api/v1/identity/{org}");
        let overview =
            private_invitation_request(&state, "GET", &path, Some(&cookie), Value::Null).await?;
        let overview = private_invitation_json(overview).await?;
        let listed: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(overview["invitations"][0]["expiresAt"].clone())?;
        let stored: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("SELECT expires_at FROM identity_invitations WHERE id=$1")
                .bind(id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(listed, stored);
        Ok(())
    })
    .await
}

/// Without the invite-code lifetime there is no honest expiry to store, so nothing happens:
/// no identity, no invitation, no mail.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_unread_lifetime() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_unread_lifetime";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("mailed_lifetime_unread", |pool| async move {
        let state = environment_state(pool.clone()).await?;

        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;

        let unavailable = json!({"status": 503});
        let path = "/fixture/invite-generator";
        identity
            .request(HttpMethod::POST, path, Some(unavailable))
            .await?;
        let before = fixture_calls(&identity).await?.len();
        let invitation = json!({"name": "Unread", "email": "unread@example.test"});
        let path = format!("/api/v1/identity/{org}/invitations");
        let refused =
            private_invitation_request(&state, "POST", &path, Some(&cookie), invitation).await?;
        assert_eq!(refused.status(), StatusCode::SERVICE_UNAVAILABLE);

        let calls = fixture_calls(&identity).await?;
        let after = &calls[before..];
        assert!(
            calls_ending(after, "/v2/users/human").is_empty(),
            "{after:?}"
        );
        assert!(calls_ending(after, "/invite_code").is_empty(), "{after:?}");
        let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_invitations")
            .fetch_one(&pool)
            .await?;
        assert_eq!(stored, 0);
        Ok(())
    })
    .await
}

/// A private link and an existing-account invitation still store seven days.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_unmailed_expiry() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_unmailed_expiry";
    if private_invitation_child(TEST, "lifecycle").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("unmailed_seven_days", |pool| async move {
        let state = environment_state(pool.clone()).await?;

        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;

        let (_, private) = invitation_outcome(&state, org, &cookie, "private@example.test").await?;
        assert_eq!(private.status(), StatusCode::OK);
        let private = private_invitation_json(private).await?;

        let user = json!({
            "username": "existing@example.test", "organization": {"orgId": "fixture-org"},
            "profile": {"givenName": "Existing", "familyName": "Account"},
            "email": {"email": "existing@example.test", "isVerified": true},
            "password": {"password": "fixture-current-password"},
        });
        identity
            .request(HttpMethod::POST, "/v2/users/human", Some(user))
            .await?;
        let (_, existing) =
            invitation_outcome(&state, org, &cookie, "existing@example.test").await?;
        assert_eq!(existing.status(), StatusCode::OK);
        let existing = private_invitation_json(existing).await?;
        assert!(existing["joinUrl"].is_string(), "{existing}");

        for invitation in [private, existing] {
            let id: Uuid = serde_json::from_value(invitation["invitationId"].clone())?;
            let hours = hours_left(&pool, id).await?;
            assert!(
                (167.9..=168.0).contains(&hours),
                "{hours} hours: {invitation}"
            );
        }
        Ok(())
    })
    .await
}

/// A signed-in member of `org` holding the `role` tier, who is not the installation
/// administrator. Returns the member's session cookie.
async fn tier_member_session(state: &AppState, org: Uuid, role: &str) -> anyhow::Result<String> {
    let user = Uuid::new_v4();
    let pool = &state.pool;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
        .bind(user)
        .bind(role)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(user)
        .execute(pool)
        .await?;
    let grant = "INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) \
        SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name=$4";
    let granted = sqlx::query(grant)
        .bind(Uuid::new_v4())
        .bind(org)
        .bind(user)
        .bind(role)
        .execute(pool)
        .await?;
    assert_eq!(granted.rows_affected(), 1, "the {role} role exists");
    let identity = Uuid::new_v4();
    let issuer = ZitadelClient::for_state(state)?.config.issuer;
    sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,$3,$4)")
        .bind(identity)
        .bind(user)
        .bind(issuer)
        .bind(format!("{role}-subject"))
        .execute(pool)
        .await?;
    let token = format!("{role:-<43}");
    let session = "INSERT INTO browser_sessions(id,user_id,identity_id,session_hash,csrf_token,\
        login_kind,expires_at,provider_session_id,provider_verified_at,authentication_time) \
        VALUES($1,$2,$3,$4,'csrf','oidc',now()+interval '1 hour','provider-session',now(),now())";
    sqlx::query(session)
        .bind(Uuid::new_v4())
        .bind(user)
        .bind(identity)
        .bind(super::super::hash(&token))
        .execute(pool)
        .await?;
    Ok(format!(
        "{}={token}",
        super::super::cookie_name(state, "session")
    ))
}

/// A workspace Admin who is not the installation administrator invites by email where the
/// instance sends mail, and sees the invitation form; a Contributor is refused.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_workspace_admin_invites_by_email() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::\
        postgres_workspace_admin_invites_by_email";
    if private_invitation_child(TEST, "standalone_mail").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("workspace_admin_email", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, _) = instance_owner(&state, &identity).await?;
        let admin = tier_member_session(&state, org, "Admin").await?;

        let (overview, response) =
            invitation_outcome(&state, org, &admin, "mate@example.test").await?;
        assert_eq!(overview["capabilities"]["manageIdentity"], false);
        assert_eq!(overview["capabilities"]["inviteMembers"], true);
        assert_eq!(overview["capabilities"]["emailInvitations"], true);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(private_invitation_json(response).await?["sent"], true);

        let contributor = tier_member_session(&state, org, "Contributor").await?;
        let path = format!("/api/v1/identity/{org}/invitations");
        let refused = private_invitation_request(
            &state,
            "POST",
            &path,
            Some(&contributor),
            json!({"name": "Other", "email": "other@example.test"}),
        )
        .await?;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        Ok(())
    })
    .await
}

/// Where the instance sends no mail, a workspace Admin who is not the installation
/// administrator gets the join link for an existing account and is told whom to ask for a
/// new one.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_workspace_admin_gets_a_join_link_without_mail() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::\
        postgres_workspace_admin_gets_a_join_link_without_mail";
    if private_invitation_child(TEST, "lifecycle").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("workspace_admin_join_link", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, _) = instance_owner(&state, &identity).await?;
        let admin = tier_member_session(&state, org, "Admin").await?;

        let user = json!({
            "username": "existing@example.test", "organization": {"orgId": "fixture-org"},
            "profile": {"givenName": "Existing", "familyName": "Account"},
            "email": {"email": "existing@example.test", "isVerified": true},
            "password": {"password": "fixture-current-password"},
        });
        identity
            .request(HttpMethod::POST, "/v2/users/human", Some(user))
            .await?;
        let (overview, existing) =
            invitation_outcome(&state, org, &admin, "existing@example.test").await?;
        assert_eq!(overview["capabilities"]["inviteMembers"], true);
        assert_eq!(overview["capabilities"]["emailInvitations"], false);
        assert_eq!(existing.status(), StatusCode::OK);
        assert!(private_invitation_json(existing).await?["joinUrl"].is_string());

        let (_, new) = invitation_outcome(&state, org, &admin, "new@example.test").await?;
        assert_eq!(new.status(), StatusCode::BAD_REQUEST);
        let said = private_invitation_json(new).await?;
        assert_eq!(
            said["error"],
            super::super::identity_admin::NEW_ACCOUNT_NEEDS_INSTALLATION_ADMIN,
            "{said}"
        );
        Ok(())
    })
    .await
}

/// Makes `subject` an active member of `org`, as a sign-in that admitted them would.
async fn team_member(
    pool: &sqlx::PgPool,
    org: Uuid,
    issuer: &str,
    subject: &str,
    name: &str,
    email: &str,
) -> anyhow::Result<()> {
    let user = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name,email) VALUES($1,$2,$3)")
        .bind(user)
        .bind(name)
        .bind(email)
        .execute(pool)
        .await?;

    let identity = "INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,$3,$4)";
    sqlx::query(identity)
        .bind(Uuid::new_v4())
        .bind(user)
        .bind(issuer)
        .bind(subject)
        .execute(pool)
        .await?;

    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(user)
        .execute(pool)
        .await?;
    Ok(())
}

/// The refusal for an invitation link whose code is wrong, used or expired.
fn dead_invitation_link() -> Value {
    json!({"error": AppError::InvitationLinkDead.to_string(), "code": "invitation_link_dead"})
}

/// As the identity service does (`AddHuman.ensureDisplayName`): an explicit display name,
/// else given and family name joined by a space. Fixture bodies with no family name keep
/// the given name.
fn fixture_display_name(profile: &Value) -> Value {
    let given = profile["givenName"].as_str().unwrap_or_default();
    match (
        profile["displayName"].as_str(),
        profile["familyName"].as_str(),
    ) {
        (Some(display), _) if !display.trim().is_empty() => json!(display),
        (_, Some(family)) if !family.trim().is_empty() => json!(format!("{given} {family}")),
        _ => json!(given),
    }
}

/// The identity service's ids for a reset code it will not take, keyed by fixture code:
/// wrong (`CODE-woT0xc`), expired (`CODE-QvUQ4P`), spent or never issued (`COMMAND-2M9fs`).
fn dead_reset_code(code: &Value) -> Option<&'static str> {
    match code.as_str()? {
        "wrong-reset-code" => Some("CODE-woT0xc"),
        "expired-reset-code" => Some("CODE-QvUQ4P"),
        "spent-reset-code" => Some("COMMAND-2M9fs"),
        _ => None,
    }
}

/// A reset link whose code the identity service will not take is dead: the person is told
/// so in the account site's words, with a code the sign-in page uses to drop the password
/// entry. Any other refusal keeps its text.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_dead_reset_link_says_so() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_dead_reset_link_says_so";
    if private_invitation_child(TEST, "lifecycle").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("dead_reset_link", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let person = json!({"email":{"email":"reset@example.test"},"profile":{"givenName":"Reset"},
            "password":{"password":"fixture-current-password"}});
        let created = identity
            .request(HttpMethod::POST, "/v2/users/human", Some(person))
            .await?;
        let dead = json!({
            "error": "This verification code no longer works or has expired. Request a new code.",
            "code": "code_invalid_or_expired",
        });
        for code in ["wrong-reset-code", "expired-reset-code", "spent-reset-code"] {
            let body = json!({"subject": created["userId"], "code": code,
                "password": "fixture-current-password", "loginToken": PRIVATE_INVITATION_BINDING});
            let refused =
                private_invitation_request(&state, "POST", "/auth/recovery/finish", None, body)
                    .await?;
            assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{code}");
            assert_eq!(private_invitation_json(refused).await?, dead, "{code}");
        }
        Ok(())
    })
    .await
}

/// An address held by an identity that can already sign in (a password, passkey or provider
/// link) gets no new identity and no invite code: holding an address is no mailbox proof. The
/// invitation is stored as proof-required and the identity service mails a join link to the
/// address. A plain sign-in by that identity is still refused access.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_ready_address_refused() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_ready_address_refused";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("tenant_invitation_existing", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        let ready = [
            (
                "linked@example.test",
                json!({"idpLinks":[{"idpId":"upstream-provider"}]}),
                None,
            ),
            (
                "password@example.test",
                json!({"password":{"password":"fixture-current-password"}}),
                None,
            ),
            ("passkey@example.test", json!({}), Some("passkey")),
        ];
        for (email, credential, factor) in ready {
            let mut body = json!({"email":{"email":email},"profile":{"givenName":"Ready person"}});
            let fields = body.as_object_mut().unwrap();
            fields.extend(credential.as_object().unwrap().clone());
            let existing = identity
                .request(HttpMethod::POST, "/v2/users/human", Some(body))
                .await?;
            if let Some(factor) = factor {
                let marked = json!({"userId": existing["userId"], "factor": factor});
                identity
                    .request(HttpMethod::POST, "/fixture/factor", Some(marked))
                    .await?;
            }
            let (_, response) = invitation_outcome(&state, org, &cookie, email).await?;
            assert_eq!(response.status(), StatusCode::OK, "{email}");
            let sent = private_invitation_json(response).await?;
            assert_eq!(sent["sent"], true, "{email}");
            assert_eq!(sent["existingAccount"], true, "{email}");
            assert_eq!(sent["email"], email, "{email}");
            assert!(sent.get("signInUrl").is_none(), "no link to the caller");
            join_tests::mailed_join_token(&identity, existing["userId"].as_str().unwrap()).await?;
        }
        let unproven: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM identity_invitations WHERE org_id=$1 AND proof_required",
        )
        .bind(org)
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            unproven, 3,
            "each invitation waits for the mailed link, never a plain sign-in"
        );
        let signed_in = join_tests::password_sign_in(&state, "password@example.test").await?;
        assert_eq!(signed_in.status(), StatusCode::FORBIDDEN, "no access yet");
        assert!(!join_tests::member(&pool, org, "password@example.test").await?);
        let users = identity
            .request(HttpMethod::POST, "/v2/users", Some(json!({})))
            .await?;
        assert_eq!(
            users["result"].as_array().unwrap().len(),
            4,
            "owner and the three, no second user"
        );
        let calls = fixture_calls(&identity).await?;
        assert!(calls_ending(&calls, "/invite_code").is_empty(), "{calls:?}");
        Ok(())
    })
    .await
}

/// Sign-up limits a name to 200 characters, counted as characters: 150 two-byte letters are
/// accepted, 201 are refused.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_signup_name_limit_counts_characters() -> anyhow::Result<()> {
    const TEST: &str =
        "auth::identity::local_account_tests::postgres_signup_name_limit_counts_characters";
    if private_invitation_child(TEST, "open_signup_mail").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("signup_name_limit", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        instance_owner(&state, &identity).await?;
        let signup = |email: &str, letters: usize| {
            json!({
                "email": email, "name": "é".repeat(letters),
                "password": "fixture-current-password", "loginToken": PRIVATE_INVITATION_BINDING,
            })
        };

        let fits = signup("fits@example.test", 150);
        let accepted =
            private_invitation_request(&state, "POST", "/auth/signup", None, fits).await?;
        assert_eq!(accepted.status(), StatusCode::OK);

        let over = signup("over@example.test", 201);
        let refused =
            private_invitation_request(&state, "POST", "/auth/signup", None, over).await?;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        let refusal = private_invitation_json(refused).await?;
        assert_eq!(
            refusal["error"], "Enter a name of at most 200 characters.",
            "{refusal}"
        );
        Ok(())
    })
    .await
}

/// Open sign-up never checks a mailbox, so someone can register under a teammate's address.
/// The owner's invitation for that address must not admit that account: the join link goes
/// to the mailbox, and neither a plain sign-in nor a guessed token admits the account.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_registered_address_refused() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_registered_address_refused";
    if private_invitation_child(TEST, "open_signup_mail").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("invitation_registered_address", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        let teammate = "teammate@example.test";
        let credentials = json!({
            "email": teammate, "password": "fixture-current-password",
            "loginToken": PRIVATE_INVITATION_BINDING,
        });
        let registered =
            private_invitation_request(&state, "POST", "/auth/signup", None, credentials.clone())
                .await?;
        assert_eq!(
            registered.status(),
            StatusCode::OK,
            "open sign-up takes any address"
        );

        let (overview, response) = invitation_outcome(&state, org, &cookie, teammate).await?;
        assert_eq!(overview["capabilities"]["emailInvitations"], true);
        assert_eq!(response.status(), StatusCode::OK);
        let sent = private_invitation_json(response).await?;
        assert_eq!(sent["existingAccount"], true);
        let impostor: String = sqlx::query_scalar(
            "SELECT subject FROM identity_invitations WHERE org_id=$1 AND proof_required",
        )
        .bind(org)
        .fetch_one(&pool)
        .await?;
        // The link goes to the mailbox, which the account holder does not read.
        join_tests::mailed_join_token(&identity, &impostor).await?;
        let guessed = join_tests::hold_response(&state, &impostor, "GUESSED").await?;
        assert_eq!(guessed.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            private_invitation_json(guessed).await?,
            dead_invitation_link()
        );

        let signed_in = private_invitation_request(
            &state,
            "POST",
            "/auth/password",
            None,
            json!({
                "loginName": teammate, "password": "fixture-current-password",
                "loginToken": PRIVATE_INVITATION_BINDING,
            }),
        )
        .await?;
        let account: Option<Uuid> = sqlx::query_scalar("SELECT id FROM users WHERE email=$1")
            .bind(teammate)
            .fetch_optional(&pool)
            .await?;
        let pending: Vec<(bool,)> =
            sqlx::query_as("SELECT proof_required FROM identity_invitations WHERE org_id=$1")
                .bind(org)
                .fetch_all(&pool)
                .await?;
        assert_eq!(
            pending,
            vec![(true,)],
            "one invitation that only the mailed link admits"
        );
        let member: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM memberships WHERE org_id=$1 AND user_id=$2)",
        )
        .bind(org)
        .bind(account)
        .fetch_one(&pool)
        .await?;
        assert!(
            !member,
            "no membership in the owner's organization ({})",
            signed_in.status()
        );
        let roles: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM authz_grants WHERE org_id=$1 AND subject_id=$2",
        )
        .bind(org)
        .bind(account)
        .fetch_one(&pool)
        .await?;
        assert_eq!(roles, 0, "no roles in the owner's organization");
        let calls = fixture_calls(&identity).await?;
        assert!(
            calls_ending(&calls, "/invite_code").is_empty(),
            "no invite code: {calls:?}"
        );
        Ok(())
    })
    .await
}

#[path = "identity_join_tests.rs"]
mod join_tests;

#[path = "identity_scope_tests.rs"]
mod scope_tests;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_tenant_invitation_selects_only_the_identity_holding_the_email()
-> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::\
        postgres_tenant_invitation_selects_only_the_identity_holding_the_email";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("tenant_invitation_email_owner", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        let path = format!("/api/v1/identity/{org}/invitations");
        let rejected = "Identity request was rejected. Check the supplied information.";
        let create = |username: &str, email: &str| {
            json!({
                "username":username,"email":{"email":email},"profile":{"givenName":"Existing"},
                "password":{"password":"fixture-current-password"},
            })
        };
        // A user whose login name is the invited address but whose mailbox is another one.
        identity
            .request(
                HttpMethod::POST,
                "/v2/users/human",
                Some(create("alex@example.test", "different@example.test")),
            )
            .await?;
        // Two users holding the same address.
        identity
            .request(
                HttpMethod::POST,
                "/v2/users/human",
                Some(create("twin-one", "twin@example.test")),
            )
            .await?;
        identity
            .request(
                HttpMethod::POST,
                "/v2/users/human",
                Some(create("twin-two", "twin@example.test")),
            )
            .await?;
        let before = identity
            .request(HttpMethod::POST, "/v2/users", Some(json!({})))
            .await?;

        for email in ["twin@example.test", "alex@example.test"] {
            let response = private_invitation_request(
                &state,
                "POST",
                &path,
                Some(&cookie),
                json!({"name":"Invited","email":email}),
            )
            .await?;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{email}");
            assert_eq!(
                private_invitation_json(response).await?["error"],
                rejected,
                "{email}"
            );
        }
        let pending: i64 =
            sqlx::query_scalar("SELECT count(*) FROM identity_invitations WHERE org_id=$1")
                .bind(org)
                .fetch_one(&pool)
                .await?;
        assert_eq!(pending, 0, "neither address renews anyone's admission");
        let after = identity
            .request(HttpMethod::POST, "/v2/users", Some(json!({})))
            .await?;
        assert_eq!(after["result"], before["result"], "no user is created");
        let calls = fixture_calls(&identity).await?;
        assert!(calls_ending(&calls, "/invite_code").is_empty(), "{calls:?}");
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_tenant_invitation_emails_an_identity_with_only_second_factors()
-> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::\
        postgres_tenant_invitation_emails_an_identity_with_only_second_factors";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("tenant_invitation_second_factor", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        let created = identity
            .request(
                HttpMethod::POST,
                "/v2/users/human",
                Some(json!({
                    "email":{"email":"factor@example.test"},"profile":{"givenName":"Factor person"},
                })),
            )
            .await?;
        let subject = created["userId"].as_str().unwrap().to_owned();
        for factor in ["totp", "u2f", "otpEmail"] {
            identity
                .request(
                    HttpMethod::POST,
                    "/fixture/factor",
                    Some(json!({"userId":subject,"factor":factor})),
                )
                .await?;
        }

        let invitation =
            tenant_invite(&state, org, &cookie, "Factor person", "factor@example.test").await?;
        assert!(invitation.get("signInUrl").is_none(), "{invitation}");
        let calls = fixture_calls(&identity).await?;
        let sent = calls_ending(&calls, "/invite_code");
        assert_eq!(sent.len(), 1, "{calls:?}");
        assert_eq!(sent[0]["path"], format!("/v2/users/{subject}/invite_code"));
        let subjects: Vec<String> =
            sqlx::query_scalar("SELECT subject FROM identity_invitations WHERE org_id=$1")
                .bind(org)
                .fetch_all(&pool)
                .await?;
        assert_eq!(subjects, vec![subject]);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_tenant_invitation_retry_emails_a_fresh_code_to_an_unfinished_identity()
-> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::\
        postgres_tenant_invitation_retry_emails_a_fresh_code_to_an_unfinished_identity";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("tenant_invitation_retry", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        let path = format!("/api/v1/identity/{org}/invitations");
        let body = json!({"name":"Retried teammate","email":"retried@example.test"});
        let pending = || {
            sqlx::query_scalar::<_, String>(
                "SELECT subject FROM identity_invitations WHERE org_id=$1",
            )
            .bind(org)
            .fetch_all(&pool)
        };

        // The first send fails after the invitation is recorded: the owner sees the failure and
        // the pending invitation stays, so a person who did get the mail is still admitted.
        identity
            .request(
                HttpMethod::POST,
                "/fixture/invite-code",
                Some(json!({"status":503})),
            )
            .await?;
        let failed =
            private_invitation_request(&state, "POST", &path, Some(&cookie), body.clone()).await?;
        assert!(failed.status().is_server_error(), "{}", failed.status());
        let recorded = pending().await?;
        assert_eq!(
            recorded.len(),
            1,
            "exactly one pending invitation after a failed send"
        );
        let subject = recorded[0].clone();

        // The retry finds that identity with no sign-in method and emails it a fresh code.
        identity
            .request(
                HttpMethod::POST,
                "/fixture/invite-code",
                Some(json!({"status":200})),
            )
            .await?;
        let retried = tenant_invite(
            &state,
            org,
            &cookie,
            "Retried teammate",
            "retried@example.test",
        )
        .await?;
        assert!(retried.get("signInUrl").is_none(), "{retried}");
        assert_eq!(
            pending().await?,
            vec![subject.clone()],
            "the retry renews the same row"
        );
        let calls = fixture_calls(&identity).await?;
        assert_eq!(calls_ending(&calls, "/invite_code").len(), 2, "{calls:?}");
        assert_eq!(
            calls_ending(&calls, "/v2/users/human").len(),
            2,
            "owner and one invitee only: {calls:?}"
        );

        // The emailed code expires unused; a re-invite sends another and renews the invitation.
        identity
            .request(
                HttpMethod::POST,
                "/fixture/expire-invite-codes",
                Some(json!({})),
            )
            .await?;
        let expired = finish_invitation(
            &state,
            &subject,
            "fixture-invite-code",
            "fixture-current-password",
        )
        .await?;
        assert_eq!(expired.status(), StatusCode::BAD_REQUEST);
        let reinvited = tenant_invite(
            &state,
            org,
            &cookie,
            "Retried teammate",
            "retried@example.test",
        )
        .await?;
        assert!(reinvited.get("signInUrl").is_none(), "{reinvited}");
        assert_eq!(pending().await?, vec![subject.clone()]);
        let calls = fixture_calls(&identity).await?;
        assert_eq!(calls_ending(&calls, "/invite_code").len(), 3, "{calls:?}");

        let accepted = finish_invitation(
            &state,
            &subject,
            "fixture-invite-code",
            "fixture-current-password",
        )
        .await?;
        assert_eq!(accepted.status(), StatusCode::OK);
        Ok(())
    })
    .await
}

/// The invitation is recorded before the identity service is asked to send: when recording
/// fails, nothing is sent, so no one holds a mailed code that admission would refuse.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_emailed_invitation_sends_nothing_when_it_cannot_be_recorded() -> anyhow::Result<()>
{
    const TEST: &str = "auth::identity::local_account_tests::\
        postgres_emailed_invitation_sends_nothing_when_it_cannot_be_recorded";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("invitation_store_failure", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        sqlx::query(
            "CREATE FUNCTION refuse_invitation() RETURNS trigger LANGUAGE plpgsql AS \
            $$BEGIN RAISE EXCEPTION 'fixture store failure'; END$$",
        )
        .execute(&pool)
        .await?;
        sqlx::query(
            "CREATE TRIGGER refuse_invitation BEFORE INSERT OR UPDATE ON identity_invitations \
            FOR EACH ROW EXECUTE FUNCTION refuse_invitation()",
        )
        .execute(&pool)
        .await?;

        let (_, response) =
            invitation_outcome(&state, org, &cookie, "unrecorded@example.test").await?;
        assert!(response.status().is_server_error(), "{}", response.status());
        let calls = fixture_calls(&identity).await?;
        assert!(
            calls_ending(&calls, "/invite_code").is_empty(),
            "no send without a record: {calls:?}"
        );
        Ok(())
    })
    .await
}

/// An interrupted password write leaves the verified code spent. The invitee needs a new link
/// if the write did not apply, or can sign in with the password if only the reply was lost.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_invite_recovery() -> anyhow::Result<()> {
    const TEST: &str = "auth::identity::local_account_tests::postgres_invite_recovery";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("invitation_spent_code", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        let password = "fixture-current-password";
        let code = "fixture-invite-code";
        let grants = "SELECT r.name FROM authz_grants g JOIN authz_roles r ON r.id=g.role_id \
                      JOIN external_identities e ON e.user_id=g.subject_id \
                      WHERE e.subject=$1 AND g.org_id=$2 ORDER BY r.name";
        for (email, apply_before_error) in [
            ("interrupted@example.test", false),
            ("unanswered@example.test", true),
        ] {
            let name = "Invited teammate";
            tenant_invite(&state, org, &cookie, name, email).await?;
            let subject = identity.find_by_email(email).await?.unwrap();
            identity
                .request(
                    HttpMethod::POST,
                    "/fixture/fail-next-password-write",
                    Some(json!({"applyBeforeError": apply_before_error})),
                )
                .await?;

            let interrupted = finish_invitation(&state, &subject, code, password).await?;
            assert_eq!(interrupted.status(), StatusCode::BAD_REQUEST);
            assert_eq!(
                private_invitation_json(interrupted).await?,
                dead_invitation_link()
            );
            let same_link = finish_invitation(&state, &subject, code, password).await?;
            assert_eq!(
                private_invitation_json(same_link).await?,
                dead_invitation_link()
            );

            assert_eq!(
                identity.password_configured(&subject).await?,
                apply_before_error
            );
            let login = json!({
                "loginName": email, "password": password,
                "loginToken": PRIVATE_INVITATION_BINDING,
            });
            let signed_in = if apply_before_error {
                private_invitation_request(&state, "POST", "/auth/password", None, login).await?
            } else {
                let fresh = tenant_invite(&state, org, &cookie, name, email).await?;
                assert!(fresh.get("signInUrl").is_none(), "{fresh}");
                finish_invitation(&state, &subject, code, password).await?
            };
            assert_eq!(signed_in.status(), StatusCode::OK);
            private_invitation_cookie(&state, &signed_in);

            let roles: Vec<String> = sqlx::query_scalar(grants)
                .bind(&subject)
                .bind(org)
                .fetch_all(&pool)
                .await?;
            assert_eq!(roles, vec!["Contributor"]);
        }
        Ok(())
    })
    .await
}

/// The identity service refuses the password after the invitation code was verified. The
/// invitee sees the dead link's sentence; the operator sees a refusal with its status, as an
/// outage shows as unavailable, and never the password, the code or the service's words.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_refused_invite_password_warns() -> anyhow::Result<()> {
    const TEST: &str =
        "auth::identity::local_account_tests::postgres_refused_invite_password_warns";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    let log = tempfile::NamedTempFile::new()?;
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(log.reopen()?)
        .finish();
    let _capture = tracing::subscriber::set_default(subscriber);

    studio_db::test_util::isolated("refused_invite_password", |pool| async move {
        let state = environment_state(pool).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        let password = "fixture-current-password";
        let code = "fixture-invite-code";
        for (email, failure) in [
            ("refused@example.test", json!({"refuse": true})),
            ("outage@example.test", json!({"applyBeforeError": false})),
        ] {
            tenant_invite(&state, org, &cookie, "Invited teammate", email).await?;
            let subject = identity.find_by_email(email).await?.unwrap();
            let path = "/fixture/fail-next-password-write";
            identity
                .request(HttpMethod::POST, path, Some(failure))
                .await?;

            let refused = finish_invitation(&state, &subject, code, password).await?;
            assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{email}");
            assert_eq!(
                private_invitation_json(refused).await?,
                dead_invitation_link(),
                "{email}"
            );
            assert!(!identity.password_configured(&subject).await?, "{email}");
        }
        Ok(())
    })
    .await?;

    let captured = std::fs::read_to_string(log.path())?;
    let warnings: Vec<&str> = captured
        .lines()
        .filter(|line| line.contains("Invitation password write failed"))
        .collect();
    assert_eq!(warnings.len(), 2, "{captured}");
    assert!(
        warnings[0].contains("status=400 classification=\"refused\""),
        "{captured}"
    );
    assert!(
        warnings[1].contains("status=503 classification=\"unavailable\""),
        "{captured}"
    );
    for secret in [
        "fixture-current-password",
        "fixture-invite-code",
        "COMMA-ZDLwA",
    ] {
        assert!(!captured.contains(secret), "{secret}: {captured}");
    }
    Ok(())
}

/// A pending invitation names its person as Members does: an admitted person from their
/// Studio user, anyone else from the identity service's profile.
#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; isolated migrated schema and local provider fixture"]
async fn postgres_pending_invitations_name_their_person() -> anyhow::Result<()> {
    const TEST: &str =
        "auth::identity::local_account_tests::postgres_pending_invitations_name_their_person";
    if private_invitation_child(TEST, "provisioned").await? {
        return Ok(());
    }
    studio_db::test_util::isolated("pending_invitation_names", |pool| async move {
        let state = environment_state(pool.clone()).await?;
        let identity = ZitadelClient::for_state(&state)?;
        let (_, org, cookie) = instance_owner(&state, &identity).await?;
        tenant_invite(&state, org, &cookie, "New teammate", "new@example.test").await?;
        let existing = json!({"email":{"email":"known@example.test"},"profile":{"givenName":"Known teammate"},
            "password":{"password":"fixture-current-password"}});
        let known = identity.request(HttpMethod::POST, "/v2/users/human", Some(existing)).await?;
        assert!(known["userId"].is_string());
        tenant_invite(&state, org, &cookie, "Known teammate", "known@example.test").await?;
        // The admitted owner, invited again, is named by their Studio user.
        sqlx::query("UPDATE users SET name='Owner in Studio' WHERE email='owner@example.test'").execute(&pool).await?;
        tenant_invite(&state, org, &cookie, "Owner again", "owner@example.test").await?;

        let overview = private_invitation_request(&state, "GET", &format!("/api/v1/identity/{org}"), Some(&cookie), Value::Null).await?;
        let overview = private_invitation_json(overview).await?;
        let mut named: Vec<(Value, Value)> = overview["invitations"].as_array().unwrap().iter()
            .map(|row| (row["name"].clone(), row["email"].clone())).collect();
        named.sort_by_key(|(name, _)| name.to_string());
        assert_eq!(named, vec![
            (json!("Known teammate"), json!("known@example.test")),
            (json!("New teammate"), json!("new@example.test")),
            (json!("Owner in Studio"), json!("owner@example.test")),
        ]);
        Ok(())
    }).await
}

struct SignupFixture {
    client: ZitadelClient,
    users: Arc<tokio::sync::Mutex<Vec<Value>>>,
    session_failures: Arc<tokio::sync::Mutex<[usize; 2]>>,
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
    let invite_status = Arc::new(tokio::sync::Mutex::new(StatusCode::OK));
    let email_send_status = Arc::new(tokio::sync::Mutex::new(StatusCode::OK));
    let generator_status = Arc::new(tokio::sync::Mutex::new(StatusCode::OK));
    let fail_next_password = Arc::new(tokio::sync::Mutex::new(None));
    let calls = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
    let passwords = Arc::new(PasswordRefusalFixture::default());
    let session_failures = Arc::new(tokio::sync::Mutex::new([0usize; 2]));
    let failures = session_failures.clone();
    let app = fixture_mail_and_grants(users.clone()).fallback(move |request: axum::extract::Request| {
            let fixture = fixture.clone();
            let policy_status = policy_status.clone();
            let invite_status = invite_status.clone();
            let email_send_status = email_send_status.clone();
            let generator_status = generator_status.clone();
            let fail_next_password = fail_next_password.clone();
            let calls = calls.clone();
            let passwords = passwords.clone();
            let failures = failures.clone();
            async move {
                let path = request.uri().path().to_owned();
                let method = request.method().clone();
                let bytes = axum::body::to_bytes(request.into_body(), 16384).await.unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                // Child-process tests read this log over HTTP: the fixture lives in the parent.
                let mut calls = calls.lock().await;
                if path == "/fixture/calls" {
                    return (StatusCode::OK, Json(json!({"calls": *calls})));
                }
                calls.push(json!({"method": method.as_str(), "path": path, "body": body}));
                drop(calls);
                let session_step = match (method.as_str(), path.as_str()) {
                    ("POST", "/v2/sessions") => Some(0),
                    ("GET", path) if path.starts_with("/v2/sessions/") => Some(1),
                    _ => None,
                };
                if let Some(step) = session_step {
                    let mut failures = failures.lock().await;
                    if failures[step] > 0 {
                        failures[step] -= 1;
                        return (StatusCode::NOT_FOUND, Json(json!({})));
                    }
                }
                let mut users = fixture.lock().await;
                if let Some(response) = password_fixture_reply(&passwords, &method, &path, &body).await {
                    return response;
                }
                let value = match (method.as_str(), path.as_str()) {
                    ("POST", "/v2/users/human") => {
                        // As the identity service does: the username is unique, the email is not.
                        let username = body["username"].as_str().or(body["email"]["email"].as_str()).unwrap_or_default().to_owned();
                        if users.iter().any(|user| user["username"].as_str().is_some_and(|name| name.eq_ignore_ascii_case(&username))) {
                            return (StatusCode::CONFLICT, Json(json!({"message":"Errors.User.AlreadyExists"})));
                        }
                        let id = Uuid::new_v4().to_string();
                        let name = fixture_display_name(&body["profile"]);
                        // As the identity service does: an address created unverified gets an
                        // email code only when one is asked for (`returnCode`).
                        let verified = body["email"]["isVerified"] == true;
                        let code = if body["email"].get("returnCode").is_some() { json!("fixture-email-code") } else { Value::Null };
                        users.push(json!({"id":id,"username":username,"email":body["email"]["email"],"name":name,"password":body.get("password").is_some(),"idp":body.get("idpLinks").is_some(),"emailVerified":verified,"emailCode":code}));
                        json!({"userId":id,"emailCode":"fixture-email-code"})
                    }
                    ("POST", "/v2/users") => {
                        let login = body.pointer("/queries/0/orQuery/queries/0/userNameQuery/userName").and_then(Value::as_str);
                        let email_only = body.pointer("/queries/0/emailQuery/emailAddress").and_then(Value::as_str);
                        let ids = body.pointer("/queries/0/inUserIdsQuery/userIds").and_then(Value::as_array);
                        let result: Vec<_> = users.iter().filter(|user| {
                            if let Some(ids) = ids { return ids.contains(&user["id"]); }
                            let email = user["email"].as_str().unwrap_or_default();
                            let name = user["username"].as_str().unwrap_or_default();
                            match (email_only, login) {
                                (Some(address), _) => email.eq_ignore_ascii_case(address),
                                (None, Some(login)) => email.eq_ignore_ascii_case(login) || name.eq_ignore_ascii_case(login),
                                (None, None) => true,
                            }
                        }).map(|user| {
                            let mut row = user.clone();
                            row["userId"] = user["id"].clone();
                            row["human"] = json!({"email":{"email":user["email"]},"profile":{"displayName":user["name"]}});
                            row
                        }).collect();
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
                    ("POST", "/fixture/email-send") => {
                        *email_send_status.lock().await = StatusCode::from_u16(body["status"].as_u64().unwrap() as u16).unwrap();
                        json!({})
                    }
                    ("POST", "/fixture/invite-code") => {
                        *invite_status.lock().await = StatusCode::from_u16(body["status"].as_u64().unwrap() as u16).unwrap();
                        json!({})
                    }
                    ("POST", "/fixture/invite-generator") => {
                        *generator_status.lock().await = StatusCode::from_u16(body["status"].as_u64().unwrap() as u16).unwrap();
                        json!({})
                    }
                    // The identity service's default invite-code lifetime (72 hours).
                    ("GET", "/admin/v1/secretgenerators/SECRET_GENERATOR_TYPE_INVITE_CODE") => {
                        let status = *generator_status.lock().await;
                        if !status.is_success() {
                            return (status, Json(json!({"message":"fixture generator unavailable"})));
                        }
                        json!({"secretGenerator":{"generatorType":"SECRET_GENERATOR_TYPE_INVITE_CODE","length":6,"expiry":"259200s"}})
                    }
                    ("POST", "/fixture/fail-next-password-write") => {
                        *fail_next_password.lock().await = Some(PasswordWriteFailure::from_request(&body));
                        json!({})
                    }
                    ("POST", "/fixture/expire-invite-codes") => {
                        for user in users.iter_mut() { user["inviteCode"] = Value::Null; }
                        json!({})
                    }
                    ("POST", "/fixture/factor") => {
                        let user = users.iter_mut().find(|user| user["id"] == body["userId"]).unwrap();
                        user[body["factor"].as_str().unwrap()] = json!(true);
                        json!({})
                    }
                    ("GET", "/v2/settings/login") => {
                        let status = *policy_status.lock().await;
                        if !status.is_success() {
                            return (status, Json(json!({"message":"fixture policy lookup unavailable"})));
                        }
                        json!({"settings":{"allowLocalAuthentication":allow_local,"allowExternalIdp":true}})
                    }
                    // As the identity service does: a session's TOTP check adds its factor.
                    _ if path.starts_with("/v2/sessions/") => {
                        let id = path.trim_start_matches("/v2/sessions/");
                        if method == axum::http::Method::PATCH {
                            if let Some(user) = users.iter_mut().find(|user| user["id"] == id) {
                                user["sessionTotp"] = json!(body["checks"]["totp"]["code"] == "123456");
                            }
                            return (StatusCode::OK, Json(json!({"sessionToken":"fixture-session-proof"})));
                        }
                        let checked = users.iter().any(|user| user["id"] == id && user["sessionTotp"] == true);
                        let now = chrono::Utc::now().to_rfc3339();
                        let mut factors = json!({"user":{"id":id},"password":{"verifiedAt":now}});
                        if checked { factors["totp"] = json!({"verifiedAt":now}); }
                        json!({"session":{"expirationDate":(chrono::Utc::now()+chrono::Duration::minutes(5)).to_rfc3339(),"factors":factors}})
                    }
                    _ if path.ends_with("/authentication_methods") => {
                        let id = path.trim_start_matches("/v2/users/").trim_end_matches("/authentication_methods");
                        let configured = users.iter().find(|user| user["id"] == id).unwrap()["password"] == true;
                        let user = users.iter().find(|user| user["id"] == id).unwrap();
                        let mut methods = if configured {vec!["AUTHENTICATION_METHOD_TYPE_PASSWORD"]} else {vec![]};
                        for (flag, method) in [
                            ("passkey", "AUTHENTICATION_METHOD_TYPE_PASSKEY"),
                            ("idp", "AUTHENTICATION_METHOD_TYPE_IDP"),
                            ("totp", "AUTHENTICATION_METHOD_TYPE_TOTP"),
                            ("u2f", "AUTHENTICATION_METHOD_TYPE_U2F"),
                            ("otpEmail", "AUTHENTICATION_METHOD_TYPE_OTP_EMAIL"),
                        ] {
                            if user[flag] == true { methods.push(method); }
                        }
                        json!({"authMethodTypes":methods})
                    }
                    _ if method == axum::http::Method::POST && path.ends_with("/invite_code/verify") => {
                        let id = path.trim_start_matches("/v2/users/").trim_end_matches("/invite_code/verify");
                        let user = users.iter_mut().find(|user| user["id"] == id).unwrap();
                        if user["inviteCode"].is_null() || user["inviteCode"] != body["verificationCode"] {
                            let detail = json!({"@type":"type.googleapis.com/zitadel.v1.ErrorDetail","id":"COMMAND-Wgn4q"});
                            return (StatusCode::BAD_REQUEST, Json(json!({"code":3,"message":"Code is invalid (COMMAND-Wgn4q)","details":[detail]})));
                        }
                        // As the identity service does: a verified code is spent and proves the mailbox.
                        user["inviteCode"] = Value::Null;
                        user["inviteVerified"] = json!(true);
                        user["emailVerified"] = json!(true);
                        json!({})
                    }
                    _ if method == axum::http::Method::POST && path.ends_with("/invite_code") => {
                        let id = path.trim_start_matches("/v2/users/").trim_end_matches("/invite_code");
                        let status = *invite_status.lock().await;
                        if !status.is_success() {
                            return (status, Json(json!({"message":"fixture invite delivery unavailable"})));
                        }
                        let user = users.iter_mut().find(|user| user["id"] == id).unwrap();
                        // As the identity service does (`CreationAllowed`): only a user with no
                        // password, passkey or provider link; second factors do not count.
                        if user["password"] == true || user["idp"] == true || user["passkey"] == true {
                            return (StatusCode::BAD_REQUEST, Json(json!({"message":"Errors.User.AlreadyInitialised"})));
                        }
                        user["inviteCode"] = json!("fixture-invite-code");
                        json!({"details":{}})
                    }
                    // Here rather than its own route so the call log records it.
                    _ if method == axum::http::Method::POST && path.ends_with("/password_reset") => {
                        reset_response(&mut users, &path, body)
                    }
                    _ if method == axum::http::Method::POST && path.ends_with("/email/verify") => {
                        assert_eq!(body["verificationCode"], "fixture-email-code");
                        let id = path.trim_start_matches("/v2/users/").trim_end_matches("/email/verify");
                        if let Some(user) = users.iter_mut().find(|user| user["id"] == id) {
                            user["emailVerified"] = json!(true);
                            user["emailCode"] = Value::Null;
                        }
                        json!({})
                    }
                    // As the identity service does: resend needs an earlier code
                    // (`EMAIL-5w5ilin4yt`); send issues one either way.
                    _ if method == axum::http::Method::POST && path.ends_with("/email/resend") => {
                        let id = path.trim_start_matches("/v2/users/").trim_end_matches("/email/resend");
                        let user = users.iter().find(|user| user["id"] == id).unwrap();
                        if user["emailCode"].is_null() {
                            let detail = json!({"@type":"type.googleapis.com/zitadel.v1.ErrorDetail","id":"EMAIL-5w5ilin4yt"});
                            return (StatusCode::BAD_REQUEST, Json(json!({"code":9,"message":"Code is empty (EMAIL-5w5ilin4yt)","details":[detail]})));
                        }
                        json!({"verificationCode":"fixture-email-code"})
                    }
                    // The invitation email: the passkey registration link, with its text
                    // written for the invitation. Neither touches the verification message.
                    _ if path == "/admin/v1/languages" => json!({"languages":["en"]}),
                    _ if path.starts_with("/admin/v1/text/message/") => {
                        if method == axum::http::Method::GET { json!({"customText":{}}) } else { json!({}) }
                    }
                    _ if method == axum::http::Method::POST && path.ends_with("/passkeys/registration_link") => {
                        let id = path.trim_start_matches("/v2/users/").trim_end_matches("/passkeys/registration_link");
                        assert!(users.iter().any(|user| user["id"] == id), "{id}");
                        assert!(body["sendLink"]["urlTemplate"].is_string(), "{body}");
                        json!({"details":{}})
                    }
                    _ if method == axum::http::Method::POST && path.ends_with("/email/send") => {
                        let status = *email_send_status.lock().await;
                        if !status.is_success() {
                            return (status, Json(json!({"message":"fixture email code unavailable"})));
                        }
                        let id = path.trim_start_matches("/v2/users/").trim_end_matches("/email/send");
                        let user = users.iter_mut().find(|user| user["id"] == id).unwrap();
                        // As the identity service does: `sendCode` mails the code and returns
                        // none; only `returnCode` hands it to the caller. Either replaces the
                        // earlier code and leaves a verified address verified.
                        if body.get("sendCode").is_some() {
                            user["emailCode"] = json!("fixture-mailed-email-code");
                            json!({"details":{}})
                        } else {
                            user["emailCode"] = json!("fixture-email-code");
                            json!({"verificationCode":"fixture-email-code"})
                        }
                    }
                    _ if method == axum::http::Method::POST && path.ends_with("/links/_search") => json!({"result":[]}),
                    _ if method == axum::http::Method::POST && path.ends_with("/password") => {
                        let failure = fail_next_password.lock().await.take();
                        return fixture_password_write(&mut users, &path, &body, failure);
                    }
                    _ if path.starts_with("/v2/users/") => {
                        let id = path.trim_start_matches("/v2/users/");
                        let user = users.iter().find(|user| user["id"] == id).unwrap();
                        json!({"user":{"state":"USER_STATE_ACTIVE","details":{"resourceOwner":"fixture-org"},"human":{"profile":{"displayName":user["name"]},"email":{"email":user["email"],"isVerified":user["emailVerified"] == true}}}})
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
        session_failures,
        _credential: credential,
        _setup: setup,
        server,
    })
}

type FixtureUsers = Arc<tokio::sync::Mutex<Vec<Value>>>;
type FixtureProvider = Arc<tokio::sync::Mutex<String>>;

#[derive(PartialEq)]
enum PasswordWriteFailure {
    BeforeApply,
    AfterApply,
    Refused,
}

impl PasswordWriteFailure {
    fn from_request(body: &Value) -> Self {
        if body["refuse"] == true {
            Self::Refused
        } else if body["applyBeforeError"] == true {
            Self::AfterApply
        } else {
            Self::BeforeApply
        }
    }
}

fn fixture_password_write(
    users: &mut [Value],
    path: &str,
    body: &Value,
    failure: Option<PasswordWriteFailure>,
) -> (StatusCode, Json<Value>) {
    if failure == Some(PasswordWriteFailure::BeforeApply) {
        return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
    }
    // As the identity service does when the policy changed after Studio's own check.
    if failure == Some(PasswordWriteFailure::Refused) {
        let refusal = json!({"code":3,"message":"Password must contain symbol (COMMA-ZDLwA)"});
        return (StatusCode::BAD_REQUEST, Json(refusal));
    }
    let id = path
        .trim_start_matches("/v2/users/")
        .trim_end_matches("/password");
    let user = users.iter_mut().find(|user| user["id"] == id).unwrap();
    if let Some(code) = body.get("verificationCode") {
        // As the identity service does: a newer reset code replaces the earlier one, which
        // then fails as a wrong code, and a code that set the password is spent.
        let latest = user
            .get("resetCode")
            .cloned()
            .unwrap_or(json!("fixture-reset-code"));
        let replaced = (*code != latest).then_some("CODE-woT0xc");
        let spent = (user["spentResetCode"] == *code).then_some("COMMAND-2M9fs");
        if let Some(id) = dead_reset_code(code).or(spent).or(replaced) {
            let detail = json!({"@type":"type.googleapis.com/zitadel.v1.ErrorDetail","id":id});
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"code":9,"details":[detail]})),
            );
        }
        assert_eq!(body["newPassword"]["password"], "fixture-current-password");
        user["spentResetCode"] = code.clone();
    } else if user["inviteVerified"] == true && user["password"] != true {
        let invited = json!({
            "newPassword": {"password":"fixture-current-password","changeRequired":false}
        });
        assert_eq!(*body, invited);
    } else {
        if user["password"] == true && body["currentPassword"] != "fixture-current-password" {
            return (StatusCode::BAD_REQUEST, Json(json!({})));
        }
        assert_eq!(body["newPassword"]["password"], "fixture-next-password");
    }
    user["password"] = json!(true);
    let status = if failure == Some(PasswordWriteFailure::AfterApply) {
        StatusCode::GATEWAY_TIMEOUT
    } else {
        StatusCode::OK
    };
    (status, Json(json!({})))
}

/// The identity service's email provider and tenant grant endpoints, each with its own state.
fn fixture_mail_and_grants(users: FixtureUsers) -> Router {
    let provider: FixtureProvider = Arc::new(tokio::sync::Mutex::new("none".into()));
    let mail = Router::new()
        .route("/admin/v1/email", axum::routing::get(fixture_email_answer))
        .route(
            "/fixture/email-provider",
            axum::routing::post(fixture_set_email_provider),
        )
        .with_state(provider);
    let grants = Router::new()
        .route(
            "/management/v1/users/grants/_search",
            axum::routing::post(fixture_tenant_grants),
        )
        .route(
            "/fixture/tenant-role",
            axum::routing::post(fixture_set_tenant_role),
        )
        .with_state(users);
    // The identity service always has a complexity policy; a test may set another, or null
    // to make the read fail.
    let complexity = Arc::new(tokio::sync::Mutex::new(json!({"minLength": 8})));
    let policy = Router::new()
        .route(
            "/management/v1/policies/password/complexity",
            axum::routing::get(fixture_complexity_policy),
        )
        .route(
            "/fixture/password-policy",
            axum::routing::post(fixture_set_complexity_policy),
        )
        .with_state(complexity);
    mail.merge(grants).merge(policy)
}

type FixtureComplexity = Arc<tokio::sync::Mutex<Value>>;

async fn fixture_complexity_policy(
    axum::extract::State(policy): axum::extract::State<FixtureComplexity>,
) -> (StatusCode, Json<Value>) {
    let policy = policy.lock().await.clone();
    let status = if policy.is_null() {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    };
    (status, Json(json!({"policy": policy})))
}

async fn fixture_set_complexity_policy(
    axum::extract::State(policy): axum::extract::State<FixtureComplexity>,
    Json(body): Json<Value>,
) -> Json<Value> {
    *policy.lock().await = body;
    Json(json!({}))
}

async fn fixture_email_answer(
    axum::extract::State(provider): axum::extract::State<FixtureProvider>,
) -> (StatusCode, Json<Value>) {
    let (status, reply) = email_provider_reply(&provider.lock().await);
    (status, Json(reply))
}

async fn fixture_set_email_provider(
    axum::extract::State(provider): axum::extract::State<FixtureProvider>,
    Json(body): Json<Value>,
) -> Json<Value> {
    *provider.lock().await = body["provider"].as_str().unwrap().to_owned();
    Json(json!({}))
}

async fn fixture_set_tenant_role(
    axum::extract::State(users): axum::extract::State<FixtureUsers>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let mut users = users.lock().await;
    let user = users
        .iter_mut()
        .find(|user| user["id"] == body["userId"])
        .unwrap();
    user["tenantRole"] = body["role"].clone();
    Json(json!({}))
}

/// The tenant project's grants for the queried user, as `tenant_roles` searches them.
async fn fixture_tenant_grants(
    axum::extract::State(users): axum::extract::State<FixtureUsers>,
    Json(body): Json<Value>,
) -> Json<Value> {
    let subject = body
        .pointer("/queries/0/userIdQuery/userId")
        .cloned()
        .unwrap_or_default();
    let project = body
        .pointer("/queries/1/projectIdQuery/projectId")
        .cloned()
        .unwrap_or_default();
    let users = users.lock().await;
    let holders = users
        .iter()
        .filter(|user| user["id"] == subject && user["tenantRole"].is_string());
    let grants: Vec<Value> = holders
        .map(|user| {
            json!({
                "userId": user["id"], "projectId": project,
                "state": "USER_GRANT_STATE_ACTIVE", "roleKeys": [user["tenantRole"]],
            })
        })
        .collect();
    Json(json!({"result": grants}))
}

/// The identity service's error body, with its detail id.
fn identity_error(id: &str, message: &str) -> Value {
    let kind = "type.googleapis.com/zitadel.v1.ErrorDetail";
    let detail = json!({"@type": kind, "id": id, "message": message});
    json!({"code": 5, "message": format!("{message} ({id})"), "details": [detail]})
}

/// The identity service's `GET /admin/v1/email` answers, as a live instance gave them.
fn email_provider_reply(provider: &str) -> (StatusCode, Value) {
    let relay =
        json!({"endpoint": "https://relay.example.test/notify", "signingKey": "fixture-key"});
    let smtp = json!({"senderAddress": "noreply@example.test", "host": "mail.example.test:587"});
    match provider {
        "none" => (
            StatusCode::NOT_FOUND,
            identity_error("QUERY-fwofw", "SMTP configuration not found"),
        ),
        "forbidden" => (
            StatusCode::NOT_FOUND,
            identity_error("AUTHZ-cdgFk", "membership not found"),
        ),
        "denied" => (
            StatusCode::FORBIDDEN,
            identity_error("AUTH-5mWD2", "No matching permissions found"),
        ),
        "unavailable" => (StatusCode::SERVICE_UNAVAILABLE, json!({})),
        "throttled" => (StatusCode::TOO_MANY_REQUESTS, json!({})),
        "http" => (
            StatusCode::OK,
            json!({"config": {"state": "EMAIL_PROVIDER_ACTIVE", "http": relay}}),
        ),
        "smtp" => (
            StatusCode::OK,
            json!({"config": {"state": "EMAIL_PROVIDER_ACTIVE", "smtp": smtp}}),
        ),
        "inactive" => {
            let config = json!({"state": "EMAIL_PROVIDER_INACTIVE", "smtp": smtp});
            (StatusCode::OK, json!({"config": config}))
        }
        other => panic!("unknown fixture email provider {other}"),
    }
}

/// Only the identity service's own answers decide; anything else is an error, never "no mail".
#[tokio::test]
async fn email_delivery_reads_only_an_active_provider_or_its_absence() -> anyhow::Result<()> {
    let fixture = signup_fixture(false).await?;
    let identity = &fixture.client;
    let known = [("none", false), ("http", true), ("smtp", true)];
    for (provider, delivery) in known {
        fixture_email_provider(identity, provider).await?;
        assert_eq!(
            identity.email_delivery().await.ok(),
            Some(delivery),
            "{provider}"
        );
    }
    for provider in ["forbidden", "denied", "inactive"] {
        fixture_email_provider(identity, provider).await?;
        let refusal = identity
            .email_delivery()
            .await
            .err()
            .map(|error| error.to_string());
        assert_eq!(
            refusal.as_deref(),
            Some(IDENTITY_REQUEST_REJECTED),
            "{provider}"
        );
    }
    for provider in ["unavailable", "throttled"] {
        fixture_email_provider(identity, provider).await?;
        let outage = identity.email_delivery().await.err();
        let unavailable = matches!(&outage, Some(AppError::Unavailable(message)) if message == SIGN_IN_UNAVAILABLE);
        assert!(unavailable, "{provider}");
    }
    Ok(())
}

#[test]
fn email_provider_warnings_are_bounded() -> anyhow::Result<()> {
    let log = tempfile::NamedTempFile::new()?;
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(log.reopen()?)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        for provider in ["none", "forbidden", "unavailable"] {
            let (status, reply) = email_provider_reply(provider);
            email_provider_failure(status.as_u16(), reply.to_string().as_bytes());
        }
    });
    let warnings = std::fs::read_to_string(log.path())?;
    assert_eq!(warnings.lines().count(), 2, "{warnings}");
    assert!(warnings.contains("status=404 classification=\"refused\""));
    assert!(warnings.contains("status=503 classification=\"unavailable\""));
    assert!(!warnings.contains("AUTHZ-cdgFk"), "{warnings}");
    Ok(())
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

/// A reset code for the user `path` names. As the identity service does, each code replaces
/// the user's earlier one. A mailed code keeps one text, since tests cannot read the mail.
fn reset_response(users: &mut [Value], path: &str, body: Value) -> Value {
    let emailed = json!({"sendLink": {
        "urlTemplate": "http://localhost:18410/#reset={{.UserID}}:{{.Code}}"
    }});
    let returned = body == json!({"returnCode":{}});
    assert!(returned || body == emailed);
    let id = path
        .trim_start_matches("/v2/users/")
        .trim_end_matches("/password_reset");
    let Some(user) = users.iter_mut().find(|user| user["id"] == id) else {
        return json!({"verificationCode":"fixture-reset-code"});
    };
    let issued = user["resetCodes"].as_u64().unwrap_or(0) + 1;
    let code = if returned && issued > 1 {
        format!("fixture-reset-code-{issued}")
    } else {
        "fixture-reset-code".to_owned()
    };
    user["resetCodes"] = json!(issued);
    user["resetCode"] = json!(code);
    user["spentResetCode"] = Value::Null;
    json!({"verificationCode":code})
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
async fn real_identity_reset_retry() -> anyhow::Result<()> {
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
    let password = format!("Fixture-reset-1-{suffix}!");
    z.request(HttpMethod::POST,"/v2/users/human",Some(json!({
        "userId":subject,"username":format!("internal-{suffix}"),"organization":{"orgId":z.config.org_id},
        "profile":{"givenName":"Reset","familyName":"Fixture"},"email":{"email":email,"isVerified":true}
    }))).await?;
    let result: anyhow::Result<()> = async {
        let reset = z
            .request(
                HttpMethod::POST,
                &format!("/v2/users/{subject}/password_reset"),
                Some(json!({"returnCode":{}})),
            )
            .await?;
        let policy = z.password_policy().await?;
        anyhow::ensure!(
            policy["hasSymbol"] == true,
            "real identity test requires a password policy with symbols"
        );
        let code = value_string(&reset, "/verificationCode")?;
        assert_password_rule(
            z.request(
                HttpMethod::POST,
                &format!("/v2/users/{subject}/password"),
                Some(json!({
                    "newPassword":{"password":format!("FixtureReset1{suffix}"),"changeRequired":false},
                    "verificationCode":code
                })),
            )
            .await,
            PASSWORD_NEEDS_SYMBOL,
        );
        z.request(HttpMethod::POST,&format!("/v2/users/{subject}/password"),Some(json!({
            "newPassword":{"password":password,"changeRequired":false},"verificationCode":code
        }))).await?;
        let recovered = z.request(HttpMethod::POST,"/v2/sessions",Some(json!({
            "checks":{"user":{"userId":subject},"password":{"password":password}},"lifetime":"300s"
        }))).await?;
        z.request(
            HttpMethod::DELETE,
            &format!("/v2/sessions/{}", value_string(&recovered, "/sessionId")?),
            None,
        )
        .await?;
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
async fn provider_password_refusals_name_rules() -> anyhow::Result<()> {
    const TEST: &str = concat!(
        "auth::identity::local_account_tests::",
        "provider_password_refusals_name_rules"
    );
    if private_invitation_child(TEST, "password_refusals").await? {
        return Ok(());
    }
    let config =
        IdentityConfig::from_env()?.ok_or_else(|| anyhow::anyhow!("missing fixture config"))?;
    let client = ZitadelClient::new(config)?;
    for (path, kind, family, unknown) in [
        (
            "/v2/users/provider-refusal/password",
            IdentityRequestKind::General,
            "DOMAIN",
            "Identity request was rejected. Check the supplied information.",
        ),
        (
            "/v2/users/human",
            IdentityRequestKind::PasswordSignup,
            "COMMA",
            "Could not create this account. Check your email and the password requirements.",
        ),
        (
            "/v2/users/human",
            IdentityRequestKind::General,
            "COMMA",
            "Identity request was rejected. Check the supplied information.",
        ),
    ] {
        for (identifier, expected) in [
            ("HuJf6", Some(PASSWORD_TOO_SHORT)),
            ("co3Xw", Some(PASSWORD_NEEDS_LOWERCASE)),
            ("VoaRj", Some(PASSWORD_NEEDS_UPPERCASE)),
            ("ZBv4H", Some(PASSWORD_NEEDS_NUMBER)),
            ("ZDLwA", Some(PASSWORD_NEEDS_SYMBOL)),
            ("unknown", None),
        ] {
            let error = json!({
                "code":3,"message":format!("Mot de passe refusé ({family}-{identifier})")
            });
            client
                .request(HttpMethod::POST, "/fixture/password-error", Some(error))
                .await?;
            let field = if path == "/v2/users/human" {
                "password"
            } else {
                "newPassword"
            };
            let request = json!({field:{"password":"Fixture-password-1!"}});
            let result = client
                .send_typed(HttpMethod::POST, path, Some(request), true, kind)
                .await;
            if let Some(expected) = expected {
                assert_password_rule(result, expected);
                continue;
            }
            let error = result.expect_err("unknown provider refusal must remain rejected");
            assert!(matches!(&error, AppError::Invalid(message) if message == unknown));
            let (status, body) = error.answer();
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(body, json!({"error":unknown}));
        }
    }
    Ok(())
}

#[derive(Default)]
struct PasswordRefusalFixture {
    error: tokio::sync::Mutex<Value>,
}

async fn password_fixture_reply(
    fixture: &PasswordRefusalFixture,
    method: &axum::http::Method,
    path: &str,
    body: &Value,
) -> Option<(StatusCode, Json<Value>)> {
    if method == axum::http::Method::POST && path == "/fixture/password-error" {
        *fixture.error.lock().await = body.clone();
        return Some((StatusCode::OK, Json(json!({}))));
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
    None
}

#[tokio::test]
async fn totp_session_refusals() -> anyhow::Result<()> {
    assert_authenticator_refusals(
        HttpMethod::PATCH,
        "/v2/sessions/fixture-session",
        json!({"checks":{"totp":{"code":"000000"}}}),
    )
    .await
}

#[tokio::test]
async fn totp_enrollment_refusals() -> anyhow::Result<()> {
    assert_authenticator_refusals(
        HttpMethod::POST,
        "/v2/users/fixture-user/totp/verify",
        json!({"code":"000000"}),
    )
    .await
}

async fn assert_authenticator_refusals(
    method: HttpMethod,
    path: &str,
    request: Value,
) -> anyhow::Result<()> {
    for (identifier, expected) in [
        ("EVENT-8isk2", Some("authenticator_code")),
        ("TOTP-Auw0a", None),
        ("COMMAND-SF3fg", None),
    ] {
        let app = Router::new().fallback(move || async move {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"code":3,"message":format!("Localized refusal ({identifier})")})),
            )
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let mut credential = tempfile::NamedTempFile::new()?;
        writeln!(credential, "disposable-provider-fixture-service-token")?;
        let client = ZitadelClient::new(IdentityConfig {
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
        let error = client
            .request(method.clone(), path, Some(request.clone()))
            .await
            .unwrap_err();
        let (status, body) = error.answer();
        assert_eq!(status, StatusCode::BAD_REQUEST, "{identifier} at {path}");
        let expected_body = match expected {
            Some(code) => json!({
                "error":"The sign-in credentials or authenticator code are incorrect.",
                "code":code,
            }),
            None => json!({
                "error":"Identity request was rejected. Check the supplied information.",
            }),
        };
        assert_eq!(body, expected_body, "{identifier} at {path}");
        server.abort();
    }
    Ok(())
}
