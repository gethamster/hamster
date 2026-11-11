use super::*;
use crate::auth::identity::IdentityConfig;
use axum::{Json, Router, http::StatusCode, routing::get};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU16, AtomicUsize, Ordering},
};
use uuid::Uuid;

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
        let expires = renew(&pool, &fixture.client, user).await?;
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
        assert_eq!(renew(&pool, &restarted, user).await?, expires);
        assert_eq!(fixture.provider.renewals.load(Ordering::SeqCst), 1);
        // An old release's still-valid one-hour session adopts the new lifetime on refresh.
        sqlx::query(
            "UPDATE browser_sessions SET expires_at=now()+interval '30 minutes' WHERE id=$1",
        )
        .bind(user.session_id)
        .execute(&pool)
        .await?;
        assert!(
            (renew(&pool, &restarted, user).await? - Utc::now()).num_seconds()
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
        for code in [401, 403, 503] {
            fixture.provider.status.store(code, Ordering::SeqCst);
            assert!(matches!(
                renew(&pool, &fixture.client, user).await,
                Err(AppError::Unavailable(_))
            ));
        }
        fixture.provider.status.store(404, Ordering::SeqCst);
        assert!(matches!(
            renew(&pool, &fixture.client, user).await,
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
            renew(&pool, &fixture.client, user).await,
            Err(AppError::Unauthorized)
        ));
        sqlx::query("UPDATE browser_sessions SET expires_at=now()-interval '1 second' WHERE id=$1")
            .bind(user.session_id)
            .execute(&pool)
            .await?;
        assert!(matches!(
            renew(&pool, &fixture.client, user).await,
            Err(AppError::Unauthorized)
        ));
        sqlx::query("DELETE FROM browser_sessions WHERE id=$1")
            .bind(user.session_id)
            .execute(&pool)
            .await?;
        assert!(matches!(
            renew(&pool, &fixture.client, user).await,
            Err(AppError::Unauthorized)
        ));
        assert_eq!(fixture.provider.renewals.load(Ordering::SeqCst), 0);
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
