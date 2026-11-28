use super::*;
use axum::{body::Body, http::Request as HttpRequest};
use std::sync::Arc;
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:18410";
const CALLBACK: &str = "http://127.0.0.1:53564/callback";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

#[test]
fn accepts_only_the_canonical_ipv4_loopback_callback() {
    assert!(callback_url(CALLBACK).is_some());
    for invalid in [
        "https://127.0.0.1:53564/callback",
        "http://127.0.0.1/callback",
        "http://127.0.0.1:80/callback",
        "http://127.0.0.1:01024/callback",
        "http://localhost:53564/callback",
        "http://127.1:53564/callback",
        "http://[::1]:53564/callback",
        "http://user@127.0.0.1:53564/callback",
        "http://127.0.0.1:53564/a/../callback",
        "http://127.0.0.1:53564/callback?extra=1",
        "http://127.0.0.1:53564/callback#fragment",
        "http://127.0.0.1.example.test:53564/callback",
    ] {
        assert!(callback_url(invalid).is_none(), "{invalid}");
    }
}

async fn send(
    app: &Router,
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    body: String,
) -> anyhow::Result<Response> {
    let mut request = HttpRequest::builder().method(method).uri(path);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    Ok(app.clone().oneshot(request.body(Body::from(body))?).await?)
}

fn set_cookie_pair(response: &Response) -> anyhow::Result<&str> {
    Ok(response.headers()[header::SET_COOKIE]
        .to_str()?
        .split(';')
        .next()
        .expect("cookie stems are nonempty"))
}

async fn json_body(response: Response) -> anyhow::Result<Value> {
    let bytes = axum::body::to_bytes(response.into_body(), 128 * 1024).await?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn authorization_fields(state: &str) -> url::form_urlencoded::Serializer<'static, String> {
    let mut fields = url::form_urlencoded::Serializer::new(String::new());
    fields
        .append_pair("state", state)
        .append_pair("code_challenge", CHALLENGE)
        .append_pair("redirect_uri", CALLBACK);
    fields
}

async fn begin(app: &Router, state: &str) -> anyhow::Result<Response> {
    let query = authorization_fields(state).finish();
    send(
        app,
        Method::GET,
        &format!("{AUTHORIZE}?{query}"),
        &[],
        String::new(),
    )
    .await
}

async fn submit(
    app: &Router,
    state: &str,
    browser: &str,
    csrf: &str,
    decision: &str,
    origin: &str,
) -> anyhow::Result<Response> {
    let body = {
        let mut fields = authorization_fields(state);
        fields
            .append_pair("csrf_token", csrf)
            .append_pair("decision", decision);
        fields.finish()
    };
    send(
        app,
        Method::POST,
        AUTHORIZE,
        &[
            ("origin", origin),
            ("cookie", browser),
            ("content-type", "application/x-www-form-urlencoded"),
        ],
        body,
    )
    .await
}

async fn redeem(
    app: &Router,
    code: &str,
    verifier: &str,
    redirect: &str,
    origin: &str,
) -> anyhow::Result<Response> {
    send(
        app,
        Method::POST,
        "/auth/desktop/exchange",
        &[("origin", origin), ("content-type", "application/json")],
        json!({"code":code,"code_verifier":verifier,"redirect_uri":redirect}).to_string(),
    )
    .await
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; uses an isolated migrated schema"]
async fn postgres_desktop_handoff_requires_browser_approval_and_exchanges_once()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("desktop_auth", exercise_desktop_handoff).await
}

async fn exercise_desktop_handoff(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let mut state = crate::auth::identity_tests::state(pool.clone()).await?;
    Arc::make_mut(&mut state.config).bootstrap_subject = Some("desktop-person".into());
    let token = random()?;
    let csrf = random()?;
    let user = Uuid::new_v4();
    let session = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users (id,name,google_subject) VALUES ($1,'Ada <Member>','desktop-person')",
    )
    .bind(user)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO browser_sessions (id,user_id,session_hash,csrf_token,login_kind,expires_at,authentication_time) \
         VALUES ($1,$2,$3,$4,'google',now()+interval '30 minutes',now()-interval '10 minutes')",
    )
    .bind(session)
    .bind(user)
    .bind(hash(&token))
    .bind(&csrf)
    .execute(&pool)
    .await?;
    let app = super::super::router().with_state(state.clone());
    let browser = format!("{}={token}", cookie_name(&state, "session"));
    let attempt = random()?;
    let start = begin(&app, &attempt).await?;
    assert_eq!(start.status(), StatusCode::SEE_OTHER);
    assert_eq!(start.headers()[header::LOCATION], AUTHORIZE);
    assert_eq!(start.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(begin(&app, &attempt).await?.status(), StatusCode::CONFLICT);
    let binding = set_cookie_pair(&start)?;
    let unauthed = send(
        &app,
        Method::GET,
        AUTHORIZE,
        &[("cookie", binding)],
        String::new(),
    )
    .await?;
    let marker = unauthed.headers()[header::LOCATION]
        .to_str()?
        .strip_prefix("/?desktopSignIn=")
        .expect("browser can continue after normal sign in");
    assert_eq!(marker.len(), 64);
    let browser_and_binding = format!("{browser}; {binding}");
    let normal = send(
        &app,
        Method::GET,
        "/auth/session",
        &[("cookie", &browser)],
        String::new(),
    )
    .await?;
    assert!(
        json_body(normal)
            .await?
            .get("desktopAuthorization")
            .is_none()
    );
    let pending = send(
        &app,
        Method::GET,
        "/auth/session",
        &[("cookie", &browser_and_binding)],
        String::new(),
    )
    .await?;
    assert_eq!(json_body(pending).await?["desktopAuthorization"], marker);
    let page = send(
        &app,
        Method::GET,
        AUTHORIZE,
        &[("cookie", &browser_and_binding)],
        String::new(),
    )
    .await?;
    assert_eq!(page.status(), StatusCode::OK);
    assert!(
        page.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()?
            .contains("frame-ancestors 'none'")
    );
    let body = axum::body::to_bytes(page.into_body(), 8192).await?;
    assert!(std::str::from_utf8(&body)?.contains("Ada &lt;Member&gt;"));
    assert_eq!(
        submit(
            &app,
            &attempt,
            &browser_and_binding,
            &csrf,
            "allow",
            "https://other.example"
        )
        .await?
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        submit(
            &app,
            &attempt,
            &browser_and_binding,
            "wrong",
            "allow",
            ORIGIN
        )
        .await?
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        submit(&app, &attempt, &browser, &csrf, "allow", ORIGIN)
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let accepted = submit(&app, &attempt, &browser_and_binding, &csrf, "allow", ORIGIN).await?;
    assert_eq!(accepted.status(), StatusCode::SEE_OTHER);
    assert_eq!(accepted.headers()[header::REFERRER_POLICY], "no-referrer");
    let target = Url::parse(accepted.headers()[header::LOCATION].to_str()?)?;
    let pairs: std::collections::HashMap<_, _> = target.query_pairs().collect();
    assert_eq!(pairs["state"], attempt);
    let code = &pairs["code"];
    let probe = send(
        &app,
        Method::GET,
        "/auth/desktop/exchange",
        &[],
        String::new(),
    )
    .await?;
    assert_eq!(probe.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(probe.headers()[header::ALLOW], "POST");
    assert_eq!(
        redeem(&app, code, VERIFIER, CALLBACK, "https://other.example")
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        redeem(&app, code, &random()?, CALLBACK, ORIGIN)
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        redeem(
            &app,
            code,
            VERIFIER,
            "http://127.0.0.1:53565/callback",
            ORIGIN
        )
        .await?
        .status(),
        StatusCode::UNAUTHORIZED
    );
    let (first, second) = tokio::join!(
        redeem(&app, code, VERIFIER, CALLBACK, ORIGIN),
        redeem(&app, code, VERIFIER, CALLBACK, ORIGIN),
    );
    let (first, second) = (first?, second?);
    let (accepted, rejected) = if first.status() == StatusCode::OK {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(accepted.status(), StatusCode::OK);
    assert_eq!(rejected.status(), StatusCode::UNAUTHORIZED);
    let desktop = set_cookie_pair(&accepted)?;
    assert_ne!(desktop, browser);
    let desktop_user = authenticated(
        &state,
        &HeaderMap::from_iter([(header::COOKIE, HeaderValue::from_str(desktop)?)]),
        &Method::GET,
    )
    .await?;
    assert_eq!(desktop_user.user_id, user);
    assert_ne!(desktop_user.session_id, session);
    let same_age: bool = sqlx::query_scalar("SELECT a.authentication_time=b.authentication_time AND a.expires_at=b.expires_at FROM browser_sessions a, browser_sessions b WHERE a.id=$1 AND b.id=$2")
        .bind(session)
        .bind(desktop_user.session_id)
        .fetch_one(&pool)
        .await?;
    assert!(same_age);
    let desktop_session = send(
        &app,
        Method::GET,
        "/auth/session",
        &[("cookie", desktop)],
        String::new(),
    )
    .await?;
    let desktop_session = json_body(desktop_session).await?;
    let desktop_csrf = desktop_session["csrfToken"]
        .as_str()
        .expect("session supplies CSRF");
    assert_ne!(desktop_csrf, csrf);
    let logout = send(
        &app,
        Method::POST,
        "/auth/logout",
        &[
            ("origin", ORIGIN),
            ("cookie", desktop),
            ("x-studio-csrf", desktop_csrf),
        ],
        String::new(),
    )
    .await?;
    assert_eq!(logout.status(), StatusCode::OK);
    assert!(!session_active(&state, desktop_user.session_id, user).await?);
    assert!(session_active(&state, session, user).await?);
    let next_attempt = random()?;
    let next = begin(&app, &next_attempt).await?;
    let next_browser = format!("{browser}; {}", set_cookie_pair(&next)?);
    let cancel = submit(&app, &next_attempt, &next_browser, &csrf, "cancel", ORIGIN).await?;
    assert_eq!(cancel.status(), StatusCode::SEE_OTHER);
    let location = cancel.headers()[header::LOCATION].to_str()?;
    assert_eq!(
        location,
        format!("{CALLBACK}?error=access_denied&state={next_attempt}")
    );
    assert_eq!(
        submit(&app, &next_attempt, &next_browser, &csrf, "allow", ORIGIN)
            .await?
            .status(),
        StatusCode::CONFLICT
    );

    let late_attempt = random()?;
    let late = begin(&app, &late_attempt).await?;
    let late_browser = format!("{browser}; {}", set_cookie_pair(&late)?);
    let late = submit(&app, &late_attempt, &late_browser, &csrf, "allow", ORIGIN).await?;
    let location = Url::parse(late.headers()[header::LOCATION].to_str()?)?;
    let (_, late_code) = location
        .query_pairs()
        .find(|(key, _)| key == "code")
        .expect("approval returned a code");
    sqlx::query("UPDATE desktop_authorizations SET code_expires_at=now()-interval '1 second' WHERE state=$1")
        .bind(late_attempt)
        .execute(&pool)
        .await?;
    assert_eq!(
        redeem(&app, &late_code, VERIFIER, CALLBACK, ORIGIN)
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}
