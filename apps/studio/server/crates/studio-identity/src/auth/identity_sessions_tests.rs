use super::*;
use crate::auth::{CurrentUser, identity::IdentityConfig};
use axum::{Json, Router, http::StatusCode, routing::get};
use sqlx::Row;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU16, AtomicUsize, Ordering},
};
use uuid::Uuid;

async fn load_auth_session(pool: &PgPool, user: CurrentUser) -> AppResult<AuthenticatedSession> {
    let row = sqlx::query(
        "SELECT s.id, s.user_id, u.name, u.email, s.csrf_token, s.login_kind, s.expires_at, \
                s.provider_session_id, e.subject AS identity_subject, e.issuer AS identity_issuer, \
                EXISTS(SELECT 1 FROM memberships WHERE user_id = u.id AND active) AS has_active_membership \
         FROM browser_sessions s \
         JOIN users u ON u.id = s.user_id \
         LEFT JOIN external_identities e ON e.id = s.identity_id AND e.user_id = u.id \
         WHERE s.id = $1 AND s.user_id = $2 AND s.expires_at > now() AND u.active",
    )
    .bind(user.session_id)
    .bind(user.user_id)
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::Unauthorized)?;
    Ok(AuthenticatedSession {
        user,
        name: row.get("name"),
        email: row.get("email"),
        csrf_token: row.get("csrf_token"),
        login_kind: row.get("login_kind"),
        expires_at: row.get("expires_at"),
        provider_session_id: row.get("provider_session_id"),
        identity_subject: row.get("identity_subject"),
        identity_issuer: row.get("identity_issuer"),
        has_active_membership: row.get("has_active_membership"),
        is_installation_admin: false,
    })
}

#[derive(Clone)]
struct Provider {
    session: Arc<Mutex<Value>>,
    status: Arc<AtomicU16>,
    renewals: Arc<AtomicUsize>,
}

struct Fixture {
    provider: Provider,
    client: ZitadelClient,
    server: tokio::task::JoinHandle<()>,
    _directory: tempfile::TempDir,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Fixture {
    async fn new() -> anyhow::Result<Self> {
        let provider = Provider {
            session: Arc::new(Mutex::new(json!({"session": {
                "factors": {"user": {"id": "member"}},
                "expirationDate": (Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
            }}))),
            status: Arc::new(AtomicU16::new(200)),
            renewals: Arc::new(AtomicUsize::new(0)),
        };
        let app = Router::new()
            .route("/v2/sessions/provider-session", get(read).patch(update))
            .with_state(provider.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let directory = tempfile::tempdir()?;
        let token = directory.path().join("service-token");
        std::fs::write(&token, "isolated-session-renewal-test-token")?;
        let client = ZitadelClient::new(IdentityConfig {
            api_url: origin.clone(),
            issuer: origin,
            service_token_file: token,
            service_key_file: None,
            client_id: "test".into(),
            client_secret_file: None,
            org_id: "test".into(),
            project_id: "test".into(),
            hosted: false,
            bootstrap_subject: None,
            setup_token_file: None,
        })?;
        Ok(Self {
            provider,
            client,
            server,
            _directory: directory,
        })
    }
}

async fn read(State(provider): State<Provider>) -> (StatusCode, Json<Value>) {
    (
        StatusCode::from_u16(provider.status.load(Ordering::SeqCst)).unwrap(),
        Json(provider.session.lock().unwrap().clone()),
    )
}

async fn update(
    State(provider): State<Provider>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    assert_eq!(body, json!({"lifetime": "64800s"}));
    provider.renewals.fetch_add(1, Ordering::SeqCst);
    let status = StatusCode::from_u16(provider.status.load(Ordering::SeqCst)).unwrap();
    if status.is_success() {
        provider.session.lock().unwrap()["session"]["expirationDate"] =
            json!((Utc::now() + chrono::Duration::seconds(LIFETIME_SECONDS)).to_rfc3339());
    }
    (status, Json(json!({})))
}

async fn seed(pool: &PgPool, issuer: &str) -> anyhow::Result<CurrentUser> {
    let user = Uuid::new_v4();
    let identity = Uuid::new_v4();
    let session = Uuid::new_v4();
    let state = crate::auth::identity_tests::state(pool.clone()).await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Session renewal')")
        .bind(user)
        .execute(pool)
        .await?;
    state.authz.bootstrap_org(user).await?;
    sqlx::query(
        "INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,$3,'member')",
    )
    .bind(identity)
    .bind(user)
    .bind(issuer)
    .execute(pool)
    .await?;
    sqlx::query("INSERT INTO browser_sessions(id,user_id,identity_id,session_hash,csrf_token,login_kind,expires_at,provider_session_id,provider_verified_at) VALUES($1,$2,$3,'original-hash','original-csrf','oidc',now()+interval '1 hour','provider-session',now())")
        .bind(session).bind(user).bind(identity).execute(pool).await?;
    Ok(CurrentUser {
        user_id: user,
        session_id: session,
    })
}

#[test]
fn provider_expiration_requires_current_matching_identity() {
    let valid = json!({"session": {"factors": {"user": {"id":"member"}},
        "expirationDate": (Utc::now() + chrono::Duration::hours(1)).to_rfc3339()}});
    assert!(provider_expiry(&valid, "member").is_ok());
    assert!(matches!(
        provider_expiry(&valid, "someone-else"),
        Err(AppError::Unauthorized)
    ));
    let expired = json!({"session": {"factors": {"user": {"id":"member"}},
        "expirationDate": (Utc::now() - chrono::Duration::seconds(1)).to_rfc3339()}});
    assert!(matches!(
        provider_expiry(&expired, "member"),
        Err(AppError::Unauthorized)
    ));
    assert!(matches!(
        provider_expiry(&json!({}), "member"),
        Err(AppError::Unauthorized)
    ));
}

#[tokio::test]
async fn service_auth_failures_preserve_user_authentication_status() -> anyhow::Result<()> {
    let fixture = Fixture::new().await?;
    for code in [401, 403, 503] {
        fixture.provider.status.store(code, Ordering::SeqCst);
        assert!(
            matches!(
                fixture.client.get_session("provider-session").await,
                Err(AppError::Unavailable(_))
            ),
            "upstream {code}"
        );
        assert!(matches!(
            super::super::identity::provider_session_valid(
                &fixture.client,
                "provider-session",
                "member"
            )
            .await,
            Err(AppError::Unavailable(_))
        ));
    }
    fixture.provider.status.store(404, Ordering::SeqCst);
    assert!(
        !super::super::identity::provider_session_valid(
            &fixture.client,
            "provider-session",
            "member"
        )
        .await?
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_renewal_preserves_session_and_survives_reconstruction() -> anyhow::Result<()> {
    studio_db::test_util::isolated("session_renewal", |pool| async move {
        let fixture = Fixture::new().await?;
        let user = seed(&pool, &fixture.client.config.issuer).await?;
        let verified: DateTime<Utc> =
            sqlx::query_scalar("SELECT provider_verified_at FROM browser_sessions WHERE id=$1")
                .bind(user.session_id)
                .fetch_one(&pool)
                .await?;
        let auth = load_auth_session(&pool, user).await?;
        let expires = renew_with_session(&pool, &fixture.client, &auth).await?;
        let after: DateTime<Utc> =
            sqlx::query_scalar("SELECT provider_verified_at FROM browser_sessions WHERE id=$1")
                .bind(user.session_id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(
            after, verified,
            "renewal must preserve the full identity recheck deadline"
        );
        assert!((expires - Utc::now()).num_seconds() >= LIFETIME_SECONDS - 5);
        let row = sqlx::query("SELECT session_hash,csrf_token FROM browser_sessions WHERE id=$1")
            .bind(user.session_id)
            .fetch_one(&pool)
            .await?;
        assert_eq!(row.get::<String, _>("session_hash"), "original-hash");
        assert_eq!(row.get::<String, _>("csrf_token"), "original-csrf");
        let restarted = ZitadelClient::new(fixture.client.config.clone())?;
        let auth_after = load_auth_session(&pool, user).await?;
        assert_eq!(
            renew_with_session(&pool, &restarted, &auth_after).await?,
            expires
        );
        assert_eq!(fixture.provider.renewals.load(Ordering::SeqCst), 1);
        // An old release's still-valid one-hour session adopts the new lifetime on refresh.
        sqlx::query(
            "UPDATE browser_sessions SET expires_at=now()+interval '30 minutes' WHERE id=$1",
        )
        .bind(user.session_id)
        .execute(&pool)
        .await?;
        let auth_short = load_auth_session(&pool, user).await?;
        assert!(
            (renew_with_session(&pool, &restarted, &auth_short).await? - Utc::now()).num_seconds()
                >= LIFETIME_SECONDS - 5
        );
        assert_eq!(fixture.provider.renewals.load(Ordering::SeqCst), 2);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_renewal_keeps_failed_checks_and_revocations_effective() -> anyhow::Result<()> {
    studio_db::test_util::isolated("session_renewal_failure", |pool| async move {
        let fixture = Fixture::new().await?;
        let user = seed(&pool, &fixture.client.config.issuer).await?;
        let before: DateTime<Utc> =
            sqlx::query_scalar("SELECT expires_at FROM browser_sessions WHERE id=$1")
                .bind(user.session_id)
                .fetch_one(&pool)
                .await?;
        let auth = load_auth_session(&pool, user).await?;
        for code in [401, 403, 503] {
            fixture.provider.status.store(code, Ordering::SeqCst);
            assert!(matches!(
                renew_with_session(&pool, &fixture.client, &auth).await,
                Err(AppError::Unavailable(_))
            ));
        }
        fixture.provider.status.store(404, Ordering::SeqCst);
        assert!(matches!(
            renew_with_session(&pool, &fixture.client, &auth).await,
            Err(AppError::Unauthorized)
        ));
        let after: DateTime<Utc> =
            sqlx::query_scalar("SELECT expires_at FROM browser_sessions WHERE id=$1")
                .bind(user.session_id)
                .fetch_one(&pool)
                .await?;
        assert_eq!(before, after);
        fixture.provider.status.store(200, Ordering::SeqCst);
        fixture.provider.session.lock().unwrap()["session"]["factors"]["user"]["id"] =
            json!("other");
        assert!(matches!(
            renew_with_session(&pool, &fixture.client, &auth).await,
            Err(AppError::Unauthorized)
        ));
        // Even if an already-loaded `AuthenticatedSession` is passed after the session expires or
        // is deleted in Postgres, `renew_with_session` / `renew_loaded` rejects it.
        fixture.provider.session.lock().unwrap()["session"]["factors"]["user"]["id"] =
            json!("member");
        sqlx::query("UPDATE browser_sessions SET expires_at=now()-interval '1 second' WHERE id=$1")
            .bind(user.session_id)
            .execute(&pool)
            .await?;
        assert!(matches!(
            load_auth_session(&pool, user).await,
            Err(AppError::Unauthorized)
        ));
        assert!(matches!(
            renew_with_session(&pool, &fixture.client, &auth).await,
            Err(AppError::Unauthorized)
        ));
        sqlx::query("DELETE FROM browser_sessions WHERE id=$1")
            .bind(user.session_id)
            .execute(&pool)
            .await?;
        assert!(matches!(
            load_auth_session(&pool, user).await,
            Err(AppError::Unauthorized)
        ));
        assert!(matches!(
            renew_with_session(&pool, &fixture.client, &auth).await,
            Err(AppError::Unauthorized)
        ));
        // Deactivated membership is rejected directly by `renew_with_session`.
        let mut inactive_auth = auth;
        inactive_auth.has_active_membership = false;
        assert!(matches!(
            renew_with_session(&pool, &fixture.client, &inactive_auth).await,
            Err(AppError::Unauthorized)
        ));
        assert_eq!(fixture.provider.renewals.load(Ordering::SeqCst), 2);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL, a local identity service and STUDIO_SESSION_TEST_CREDENTIALS_FILE"]
async fn live_browser_session_renews_across_restart() -> anyhow::Result<()> {
    let credentials: Value = serde_json::from_slice(&std::fs::read(std::env::var(
        "STUDIO_SESSION_TEST_CREDENTIALS_FILE",
    )?)?)?;
    let account = &credentials["accounts"]["smoke:team-founder"];
    let identity = ZitadelClient::new(
        IdentityConfig::from_env()?
            .ok_or_else(|| anyhow::anyhow!("test identity configuration is missing"))?,
    )?;
    let created = identity
        .authenticate_password(
            account["email"].as_str().unwrap(),
            account["password"].as_str().unwrap(),
        )
        .await?;
    let provider_session = created["sessionId"].as_str().unwrap().to_owned();
    let result = live_browser_round_trip(identity.clone(), provider_session.clone()).await;
    identity
        .request(
            Method::DELETE,
            &format!("/v2/sessions/{provider_session}"),
            None,
        )
        .await?;
    result
}

async fn live_browser_round_trip(
    identity: ZitadelClient,
    provider_session: String,
) -> anyhow::Result<()> {
    use tower::ServiceExt;
    let provider = identity.get_session(&provider_session).await?;
    let subject = provider["session"]["factors"]["user"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        (provider_expiry(&provider, &subject)? - Utc::now()).num_seconds() >= LIFETIME_SECONDS - 10
    );
    studio_db::test_util::isolated("live_browser_session", |pool| async move {
        let user = seed(&pool, &identity.config.issuer).await?;
        let token = super::super::random()?;
        sqlx::query("UPDATE external_identities SET subject=$2 WHERE user_id=$1")
            .bind(user.user_id)
            .bind(&subject)
            .execute(&pool)
            .await?;
        sqlx::query(
            "UPDATE browser_sessions SET provider_session_id=$2,session_hash=$3 WHERE id=$1",
        )
        .bind(user.session_id)
        .bind(&provider_session)
        .bind(super::super::hash(&token))
        .execute(&pool)
        .await?;
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        let cookie = format!("{}={token}", cookie_name(&state, "session"));
        for _ in 0..2 {
            // Recreate the application state and router with the same persisted session.
            let state = crate::auth::identity_tests::state(pool.clone()).await?;
            let app = super::super::router().with_state(state);
            let response = app
                .oneshot(
                    axum::http::Request::builder()
                        .uri("/auth/session")
                        .header("cookie", &cookie)
                        .body(axum::body::Body::empty())?,
                )
                .await?;
            assert_eq!(response.status(), StatusCode::OK);
            let renewed_cookie = response.headers()["set-cookie"].to_str()?;
            assert!(renewed_cookie.starts_with(&cookie));
            let max_age: i64 = renewed_cookie.split("Max-Age=").nth(1).unwrap().parse()?;
            assert!((LIFETIME_SECONDS - 10..=LIFETIME_SECONDS).contains(&max_age));
            let body: Value =
                serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 65536).await?)?;
            assert_eq!(body["user"]["id"], json!(user.user_id));
            assert_eq!(body["csrfToken"], "original-csrf");
        }
        let renewed = identity.get_session(&provider_session).await?;
        assert!(
            (provider_expiry(&renewed, &subject)? - Utc::now()).num_seconds()
                >= LIFETIME_SECONDS - 10
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL with pg_stat_statements"]
async fn postgres_auth_session_consolidates_browser_sessions_to_one_query() -> anyhow::Result<()> {
    use tower::ServiceExt;
    studio_db::test_util::isolated("auth_session_query_count", |pool| async move {
        let user_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let token = "1234567890123456789012345678901234567890123"; // 43 chars

        sqlx::query("INSERT INTO users(id,name,email,active) VALUES($1,'Session Query Test','sqt@example.test',true)")
            .bind(user_id)
            .execute(&pool)
            .await?;
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let _org_id = authz.bootstrap_org(user_id).await?;
        sqlx::query(
            "INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) \
             VALUES($1,$2,$3,'sqt-csrf','smoke',now() + interval '1 hour')",
        )
        .bind(session_id)
        .bind(user_id)
        .bind(super::super::hash(token))
        .execute(&pool)
        .await?;

        let mut state = crate::auth::identity_tests::state(pool.clone()).await?;
        let mut config = (*state.config).clone();
        config.smoke_token = Some("isolated-smoke-token-000000000000000000000".into());
        state.config = std::sync::Arc::new(config);
        let cookie = format!("{}={token}", cookie_name(&state, "session"));
        let app = super::super::router().with_state(state);

        // Warm up prepared statements once before measuring.
        let warm = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/auth/session")
                    .header("cookie", &cookie)
                    .body(axum::body::Body::empty())?,
            )
            .await?;
        assert_eq!(warm.status(), StatusCode::OK);

        sqlx::query("SELECT public.pg_stat_statements_reset()")
            .execute(&pool)
            .await?;

        let response = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/auth/session")
                    .header("cookie", &cookie)
                    .body(axum::body::Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&axum::body::to_bytes(response.into_body(), 65536).await?)?;
        assert_eq!(body["user"]["id"], json!(user_id));
        assert_eq!(body["csrfToken"], "sqt-csrf");
        assert_eq!(body["organizations"].as_array().map(Vec::len), Some(1));

        let browser_session_queries: i64 = sqlx::query_scalar(
            "SELECT COALESCE(sum(calls), 0)::bigint \
             FROM public.pg_stat_statements \
             WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
               AND query ILIKE '%browser_sessions%' \
               AND query NOT ILIKE '%pg_stat_statements%'",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(
            browser_session_queries, 1,
            "GET /auth/session must execute exactly 1 browser_sessions query"
        );

        // 401 on expired session
        sqlx::query("UPDATE browser_sessions SET expires_at = now() - interval '1 second' WHERE id = $1")
            .bind(session_id)
            .execute(&pool)
            .await?;
        let expired_res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/auth/session")
                    .header("cookie", &cookie)
                    .body(axum::body::Body::empty())?,
            )
            .await?;
        assert_eq!(expired_res.status(), StatusCode::UNAUTHORIZED);

        // 401 on deleted session
        sqlx::query("DELETE FROM browser_sessions WHERE id = $1")
            .bind(session_id)
            .execute(&pool)
            .await?;
        let deleted_res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/auth/session")
                    .header("cookie", &cookie)
                    .body(axum::body::Body::empty())?,
            )
            .await?;
        assert_eq!(deleted_res.status(), StatusCode::UNAUTHORIZED);

        // 401 on inactive user with an otherwise valid session
        let fresh_session = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at) \
             VALUES($1,$2,$3,'sqt-csrf-2','smoke',now() + interval '1 hour')",
        )
        .bind(fresh_session)
        .bind(user_id)
        .bind(super::super::hash(token))
        .execute(&pool)
        .await?;
        sqlx::query("UPDATE users SET active = false WHERE id = $1")
            .bind(user_id)
            .execute(&pool)
            .await?;
        let inactive_res = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/auth/session")
                    .header("cookie", &cookie)
                    .body(axum::body::Body::empty())?,
            )
            .await?;
        assert_eq!(inactive_res.status(), StatusCode::UNAUTHORIZED);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn postgres_auth_session_rejects_oidc_with_deactivated_membership() -> anyhow::Result<()> {
    use tower::ServiceExt;
    let issuer = match IdentityConfig::from_env()? {
        Some(config) => config.issuer,
        None => {
            // Run in an isolated child process with OIDC env vars so parallel tests are unaffected.
            let result = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "auth::identity_sessions::tests::postgres_auth_session_rejects_oidc_with_deactivated_membership",
                    "--ignored",
                ])
                .env("STUDIO_OIDC_ISSUER", "http://localhost:9")
                .env("STUDIO_ZITADEL_API_URL", "http://127.0.0.1:9")
                .env("STUDIO_OIDC_CLIENT_ID", "fixture")
                .env("STUDIO_ZITADEL_ORG_ID", "fixture")
                .status()?;
            assert!(result.success());
            return Ok(());
        }
    };
    studio_db::test_util::isolated("oidc_deactivated_membership", |pool| async move {
        let user = seed(&pool, &issuer).await?;
        let token = "abcdef0123456789abcdef0123456789abcdef01234"; // 43 chars
        sqlx::query(
            "UPDATE browser_sessions SET session_hash = $2, expires_at = now() + interval '18 hours', provider_verified_at = now() WHERE id = $1",
        )
        .bind(user.session_id)
        .bind(super::super::hash(token))
        .execute(&pool)
        .await?;
        let state = crate::auth::identity_tests::state(pool.clone()).await?;
        let cookie = format!("{}={token}", cookie_name(&state, "session"));
        let app = super::super::router().with_state(state);

        // Active membership succeeds.
        let ok_res = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/auth/session")
                    .header("cookie", &cookie)
                    .body(axum::body::Body::empty())?,
            )
            .await?;
        assert_eq!(ok_res.status(), StatusCode::OK);

        // Deactivate membership -> GET /auth/session immediately refuses with 401.
        sqlx::query("UPDATE memberships SET active = false WHERE user_id = $1")
            .bind(user.user_id)
            .execute(&pool)
            .await?;
        let denied_res = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/auth/session")
                    .header("cookie", &cookie)
                    .body(axum::body::Body::empty())?,
            )
            .await?;
        assert_eq!(denied_res.status(), StatusCode::UNAUTHORIZED);
        Ok(())
    })
    .await
}
