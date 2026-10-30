use super::{LocalAuthConfig, password, routes};
use crate::{AppState, authz::Authorization, config::Config, error::AppError};
use axum::{body::Body, http::Request};
use sqlx::PgPool;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops only a random private schema"]
async fn postgres_local_rotation_rejects_previously_verified_password() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("local_auth", 5).await?;
    let result = rotation_case(scratch.pool()).await;
    scratch.drop().await?;
    result
}
async fn rotation_case(pool: PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let config = Config {
        local_auth: LocalAuthConfig {
            setup_token: Some("isolated-local-setup-capability-32bytes".into()),
        },
        federation: Default::default(),
        bind: "127.0.0.1:18410".parse()?,
        database_url: "isolated".into(),
        public_origin: "http://localhost:18410".into(),
        web_dir: "/nonexistent".into(),
        google_client_id: None,
        google_client_secret: None,
        bootstrap_subject: None,
        installation: "local-auth-regression".into(),
        smoke_token: None,
        local_container: false,
        agent_mcp_url: None,
        agent_oauth_clients: vec![],
        harness_service_secret: None,
    };
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(config),
        authz: Arc::new(Authorization::new(pool.clone()).await?),
    };
    let request = Request::builder().method("POST").uri("/auth/local/setup")
        .header("host", "localhost:18410").header("origin", "http://localhost:18410")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({"setupToken":"isolated-local-setup-capability-32bytes","name":"Local owner","username":"owner","password":"isolated-old-password"}).to_string()))?;
    let response = crate::auth::router()
        .with_state(state.clone())
        .oneshot(request)
        .await?;
    assert_eq!(response.status(), 200, "actual first-user setup succeeds");
    let (user, previously_verified): (Uuid, String) =
        sqlx::query_as("SELECT user_id,password_hash FROM local_credentials")
            .fetch_one(&pool)
            .await?;
    assert!(password::verify("isolated-old-password".into(), previously_verified.clone()).await?);
    // Represents rotation after an in-flight request verified the old hash.
    let changed = password::hash("isolated-new-password".into()).await?;
    sqlx::query("UPDATE local_credentials SET password_hash=$1 WHERE user_id=$2")
        .bind(&changed)
        .bind(user)
        .execute(&pool)
        .await?;
    sqlx::query("DELETE FROM browser_sessions WHERE user_id=$1")
        .bind(user)
        .execute(&pool)
        .await?;
    assert!(matches!(
        routes::issue_verified_session(&state, user, &previously_verified).await,
        Err(AppError::Unauthorized)
    ));
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM browser_sessions")
        .fetch_one(&pool)
        .await?;
    assert_eq!(
        count, 0,
        "stale verification cannot issue a post-rotation session"
    );
    assert!(
        routes::issue_verified_session(&state, user, &changed)
            .await
            .is_ok()
    );
    for payload in [
        serde_json::json!({"password":"isolated-new-password"}),
        serde_json::json!({"username":"owner","password":"isolated-new-password"}),
    ] {
        let req = Request::builder()
            .method("POST")
            .uri("/auth/local/login")
            .header("host", "localhost:18410")
            .header("origin", "http://localhost:18410")
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))?;
        assert_eq!(
            crate::auth::router()
                .with_state(state.clone())
                .oneshot(req)
                .await?
                .status(),
            200,
            "one account accepts password-only and existing handle sign-in"
        );
    }
    retained_enrollment_case(&state).await?;
    let req = Request::builder()
        .method("POST")
        .uri("/auth/local/login")
        .header("host", "localhost:18410")
        .header("origin", "http://localhost:18410")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({"password":"isolated-new-password"}).to_string(),
        ))?;
    assert_eq!(
        crate::auth::router()
            .with_state(state)
            .oneshot(req)
            .await?
            .status(),
        400,
        "multiple accounts must not guess which password to check"
    );
    Ok(())
}

// A retained-provider session is seeded inside this private integration schema;
// this tests authenticated enrollment, not a production identity-provider login.
async fn retained_enrollment_case(initial: &AppState) -> anyhow::Result<()> {
    let mut config = (*initial.config).clone();
    config.bootstrap_subject = Some("retained-fixture-subject".into());
    let state = AppState {
        config: Arc::new(config),
        ..initial.clone()
    };
    let pool = &state.pool;
    let user = Uuid::new_v4();
    let other_org = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name,google_subject) VALUES($1,'Retained owner','retained-fixture-subject')")
        .bind(user).execute(pool).await?;
    let home = state.authz.bootstrap_org(user).await?;
    sqlx::query("INSERT INTO browser_bootstraps(user_id,org_id) VALUES($1,$2)")
        .bind(user)
        .bind(home)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Invited team',$2)")
        .bind(other_org)
        .bind(other_org.to_string())
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(other_org)
        .bind(user)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO browser_invitations(id,google_subject,org_id) VALUES($1,'retained-fixture-subject',$2)")
        .bind(Uuid::new_v4()).bind(other_org).execute(pool).await?;
    sqlx::query("INSERT INTO federation_identities(id,provider,issuer,subject,user_id) VALUES($1,'google','https://accounts.google.com','retained-fixture-subject',$2)").bind(Uuid::new_v4()).bind(user).execute(pool).await?;
    let principal_before: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(u) FROM users u WHERE id=$1")
            .bind(user)
            .fetch_one(pool)
            .await?;
    let identities_before: serde_json::Value = sqlx::query_scalar("SELECT coalesce(jsonb_agg(to_jsonb(i) ORDER BY i.id), '[]'::jsonb) FROM federation_identities i WHERE user_id=$1").bind(user).fetch_one(pool).await?;
    let grants_before: serde_json::Value = sqlx::query_scalar("SELECT coalesce(jsonb_agg(to_jsonb(g) ORDER BY g.id), '[]'::jsonb) FROM authz_grants g WHERE subject_id=$1").bind(user).fetch_one(pool).await?;
    let before: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT org_id,kind,active FROM memberships WHERE user_id=$1 ORDER BY org_id",
    )
    .bind(user)
    .fetch_all(pool)
    .await?;
    let response = crate::auth::issue_session(
        &state,
        user,
        "google",
        chrono::Utc::now().timestamp() + 3600,
        false,
    )
    .await?;
    let cookies = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|value| value.to_str().unwrap().split(';').next().unwrap())
        .collect::<Vec<_>>()
        .join("; ");
    let csrf: String =
        sqlx::query_scalar("SELECT csrf_token FROM browser_sessions WHERE user_id=$1")
            .bind(user)
            .fetch_one(pool)
            .await?;
    let request = Request::builder()
        .method("PUT")
        .uri("/auth/local/account")
        .header("host", "localhost:18410")
        .header("origin", "http://localhost:18410")
        .header("cookie", cookies.clone())
        .header("x-foundry-csrf", csrf.clone())
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({"password":"retained-fixture-password"}).to_string(),
        ))?;
    let enrolled = crate::auth::router()
        .with_state(state.clone())
        .oneshot(request)
        .await?;
    assert_eq!(
        enrolled.status(),
        200,
        "retained user can add local credentials"
    );
    let credential_user: Uuid =
        sqlx::query_scalar("SELECT user_id FROM local_credentials WHERE user_id=$1")
            .bind(user)
            .fetch_one(pool)
            .await?;
    assert_eq!(
        credential_user, user,
        "enrollment preserves the existing identity"
    );
    let handle: String =
        sqlx::query_scalar("SELECT username FROM local_credentials WHERE user_id=$1")
            .bind(user)
            .fetch_one(pool)
            .await?;
    assert_eq!(
        handle,
        user.to_string(),
        "storage handle reuses the existing principal ID"
    );
    let principal_after: serde_json::Value =
        sqlx::query_scalar("SELECT to_jsonb(u) FROM users u WHERE id=$1")
            .bind(user)
            .fetch_one(pool)
            .await?;
    let identities_after: serde_json::Value = sqlx::query_scalar("SELECT coalesce(jsonb_agg(to_jsonb(i) ORDER BY i.id), '[]'::jsonb) FROM federation_identities i WHERE user_id=$1").bind(user).fetch_one(pool).await?;
    let grants_after: serde_json::Value = sqlx::query_scalar("SELECT coalesce(jsonb_agg(to_jsonb(g) ORDER BY g.id), '[]'::jsonb) FROM authz_grants g WHERE subject_id=$1").bind(user).fetch_one(pool).await?;
    assert_eq!(
        principal_before, principal_after,
        "principal fields are unchanged"
    );
    assert_eq!(
        identities_before, identities_after,
        "external identity mappings are unchanged"
    );
    assert_eq!(grants_before, grants_after, "resource grants are unchanged");
    for (payload, status) in [
        (
            serde_json::json!({"username":"different","password":"replacement-fixture-password","currentPassword":"retained-fixture-password"}),
            400,
        ),
        (
            serde_json::json!({"password":"replacement-fixture-password","currentPassword":"retained-fixture-password"}),
            200,
        ),
    ] {
        let req = Request::builder()
            .method("PUT")
            .uri("/auth/local/account")
            .header("host", "localhost:18410")
            .header("origin", "http://localhost:18410")
            .header("cookie", cookies.clone())
            .header("x-foundry-csrf", csrf.clone())
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))?;
        assert_eq!(
            crate::auth::router()
                .with_state(state.clone())
                .oneshot(req)
                .await?
                .status()
                .as_u16(),
            status
        );
    }
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT username FROM local_credentials WHERE user_id=$1")
            .bind(user)
            .fetch_one(pool)
            .await?,
        handle
    );
    let req = Request::builder()
        .method("POST")
        .uri("/auth/local/login")
        .header("host", "localhost:18410")
        .header("origin", "http://localhost:18410")
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::json!({"username":handle,"password":"replacement-fixture-password"})
                .to_string(),
        ))?;
    assert_eq!(
        crate::auth::router()
            .with_state(state.clone())
            .oneshot(req)
            .await?
            .status(),
        200,
        "existing credential handle remains usable"
    );
    let req = Request::builder()
        .uri("/auth/session")
        .header("cookie", cookies.clone())
        .body(Body::empty())?;
    assert_eq!(
        crate::auth::router()
            .with_state(state.clone())
            .oneshot(req)
            .await?
            .status(),
        200,
        "existing signed-in session remains valid"
    );
    let grants: Vec<Uuid> =
        sqlx::query_scalar("SELECT org_id FROM local_auth_grants WHERE user_id=$1")
            .bind(user)
            .fetch_all(pool)
            .await?;
    assert_eq!(
        grants,
        vec![home],
        "an invited membership is not local ownership"
    );
    let after: Vec<(Uuid, String, bool)> = sqlx::query_as(
        "SELECT org_id,kind,active FROM memberships WHERE user_id=$1 ORDER BY org_id",
    )
    .bind(user)
    .fetch_all(pool)
    .await?;
    assert_eq!(
        before, after,
        "enrollment does not rewrite memberships or roles"
    );
    let permitted: bool = sqlx::query_scalar("SELECT authz_member_valid($1,$2)")
        .bind(other_org)
        .bind(user)
        .fetch_one(pool)
        .await?;
    assert!(
        permitted,
        "a current legacy Google invitation survives enrollment"
    );
    sqlx::query("UPDATE browser_invitations SET revoked_at=now() WHERE org_id=$1 AND google_subject='retained-fixture-subject'")
        .bind(other_org).execute(pool).await?;
    let revoked: bool = sqlx::query_scalar("SELECT authz_member_valid($1,$2)")
        .bind(other_org)
        .bind(user)
        .fetch_one(pool)
        .await?;
    assert!(
        !revoked,
        "local enrollment does not preserve a revoked invitation"
    );
    Ok(())
}
