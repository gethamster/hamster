//! Exchange an explicitly approved browser sign-in for a separate desktop session.

use super::*;
use axum::{
    Form,
    extract::DefaultBodyLimit,
    http::HeaderValue,
    response::{Html, Redirect},
};
use url::Url;

const AUTHORIZE: &str = "/auth/desktop/authorize";
const BINDING: &str = "desktop-authorization";
const REQUEST_SECONDS: i64 = 600;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route(AUTHORIZE, get(authorize).post(approve))
        .route("/auth/desktop/exchange", post(exchange))
        .layer(DefaultBodyLimit::max(4096))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    state: String,
    code_challenge: String,
    redirect_uri: String,
}

impl Request {
    fn validate(&self) -> AppResult<()> {
        if !unreserved(&self.state, 16)
            || !encoded_secret(&self.code_challenge)
            || callback_url(&self.redirect_uri).is_none()
        {
            return Err(AppError::Invalid(
                "Start sign-in again from Studio Desktop.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Allow,
    Cancel,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    csrf_token: String,
    decision: Decision,
    state: String,
    code_challenge: String,
    redirect_uri: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    code: String,
    code_verifier: String,
    redirect_uri: String,
}

fn unreserved(value: &str, minimum: usize) -> bool {
    (minimum..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-._~".contains(&byte))
}

fn encoded_secret(value: &str) -> bool {
    value.len() == 43
        && URL_SAFE_NO_PAD
            .decode(value)
            .is_ok_and(|bytes| bytes.len() == 32)
}

fn callback_url(value: &str) -> Option<Url> {
    let url = Url::parse(value).ok()?;
    let port = url.port().filter(|port| *port >= 1024)?;
    (value == format!("http://127.0.0.1:{port}/callback")).then_some(url)
}

fn require_origin(state: &AppState, headers: &HeaderMap) -> AppResult<()> {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    if origins.next().and_then(|value| value.to_str().ok())
        != Some(state.config.public_origin.as_str())
        || origins.next().is_some()
    {
        return Err(AppError::Forbidden);
    }
    Ok(())
}

fn private(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

async fn authorize(
    State(state): State<AppState>,
    headers: HeaderMap,
    uri: axum::http::Uri,
) -> AppResult<Response> {
    if uri.query().is_some() {
        let Query(request) =
            Query::<Request>::try_from_uri(&uri).map_err(|_| AppError::Unauthorized)?;
        return start(&state, request).await;
    }

    let binding = cookie(&headers, &cookie_name(&state, BINDING))?;
    let binding_hash = hash(&binding);
    let row: Option<(String, String, String)> = sqlx::query_as(
        "SELECT state,code_challenge,redirect_uri FROM desktop_authorizations \
         WHERE binding_hash=$1 AND expires_at>now() AND code_hash IS NULL AND used_at IS NULL",
    )
    .bind(&binding_hash)
    .fetch_optional(&state.pool)
    .await?;
    let (request_state, code_challenge, redirect_uri) = row.ok_or(AppError::LoginExpired)?;
    let user = match authenticated(&state, &headers, &Method::GET).await {
        Ok(user) => user,
        Err(AppError::Unauthorized) => {
            let next = format!("/?desktopSignIn={binding_hash}");
            return Ok(private(Redirect::to(&next).into_response()));
        }
        Err(error) => return Err(error),
    };
    let request = Request {
        state: request_state,
        code_challenge,
        redirect_uri,
    };
    consent(&state, user, &request).await
}

async fn start(state: &AppState, request: Request) -> AppResult<Response> {
    request.validate()?;
    let binding = random()?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("DELETE FROM desktop_authorizations WHERE expires_at<=now()")
        .execute(&mut *tx)
        .await?;
    let inserted = sqlx::query(
        "INSERT INTO desktop_authorizations (state,binding_hash,redirect_uri,code_challenge,expires_at) \
         VALUES ($1,$2,$3,$4,now()+$5*interval '1 second') ON CONFLICT (state) DO NOTHING",
    )
    .bind(request.state)
    .bind(hash(&binding))
    .bind(request.redirect_uri)
    .bind(request.code_challenge)
    .bind(REQUEST_SECONDS as f64)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(AppError::LoginExpired);
    }
    tx.commit().await?;
    let mut result = private(Redirect::to(AUTHORIZE).into_response());
    set_cookie(state, &mut result, BINDING, &binding, REQUEST_SECONDS)?;
    Ok(result)
}

/// Only the browser holding this live intent can continue after normal sign-in.
pub(super) async fn pending(state: &AppState, headers: &HeaderMap) -> AppResult<Option<String>> {
    let Ok(binding) = cookie(headers, &cookie_name(state, BINDING)) else {
        return Ok(None);
    };
    Ok(sqlx::query_scalar(
        "SELECT binding_hash FROM desktop_authorizations \
         WHERE binding_hash=$1 AND expires_at>now() AND code_hash IS NULL AND used_at IS NULL",
    )
    .bind(hash(&binding))
    .fetch_optional(&state.pool)
    .await?)
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

async fn consent(state: &AppState, user: CurrentUser, request: &Request) -> AppResult<Response> {
    let (name, csrf): (String, String) = sqlx::query_as(
        "SELECT u.name,s.csrf_token FROM browser_sessions s JOIN users u ON u.id=s.user_id \
         WHERE s.id=$1 AND s.user_id=$2 AND s.expires_at>now()",
    )
    .bind(user.session_id)
    .bind(user.user_id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Unauthorized)?;
    let mut result = Html(format!(
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Sign in to Studio Desktop</title>
<style>html{{color-scheme:light dark}}body{{font:1rem/1.5 system-ui,sans-serif;margin:0;padding:2rem;min-height:80vh;display:grid;place-items:center}}main{{width:min(100%,25rem)}}h1{{font-size:1.25rem;margin:0}}button{{font:inherit;padding:.45rem 1rem;border-radius:2rem;margin:.5rem .5rem 0 0}}button:focus-visible{{outline-offset:2px}}</style>
</head><body><main><h1>Sign in to Studio Desktop</h1>
<p>Continue as {}.</p>
<form method="post" action="{AUTHORIZE}">
<input type="hidden" name="csrf_token" value="{}">
<input type="hidden" name="state" value="{}">
<input type="hidden" name="code_challenge" value="{}">
<input type="hidden" name="redirect_uri" value="{}">
<button name="decision" value="allow">Continue</button>
<button name="decision" value="cancel">Cancel</button>
</form></main></body></html>"#,
            escape(&name),
            escape(&csrf),
            escape(&request.state),
            escape(&request.code_challenge),
            escape(&request.redirect_uri),
    ))
    .into_response();
    // A same-origin form POST needs its Origin header. The callback response
    // independently suppresses referrers to loopback.
    result.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    result.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&format!(
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; \
             base-uri 'none'; form-action 'self' {}",
            request.redirect_uri
        ))
        .map_err(|_| AppError::Internal(anyhow::anyhow!("invalid desktop consent policy")))?,
    );
    Ok(result)
}

async fn approve(
    State(state): State<AppState>,
    mut headers: HeaderMap,
    Form(approval): Form<Approval>,
) -> AppResult<Response> {
    require_origin(&state, &headers)?;
    headers.insert(
        "x-studio-csrf",
        HeaderValue::from_str(&approval.csrf_token).map_err(|_| AppError::Forbidden)?,
    );
    let user = authenticated(&state, &headers, &Method::POST).await?;
    let binding = cookie(&headers, &cookie_name(&state, BINDING))?;
    let mut target = callback_url(&approval.redirect_uri).ok_or(AppError::Unauthorized)?;
    let code = match approval.decision {
        Decision::Allow => Some(random()?),
        Decision::Cancel => None,
    };
    let updated = sqlx::query(
        "UPDATE desktop_authorizations SET code_hash=$5,code_expires_at=now()+interval '60 seconds', \
                browser_session_id=$6,used_at=CASE WHEN $5 IS NULL THEN now() END \
         WHERE state=$1 AND binding_hash=$2 AND redirect_uri=$3 AND code_challenge=$4 \
               AND expires_at>now() AND code_hash IS NULL AND used_at IS NULL",
    )
    .bind(&approval.state)
    .bind(hash(&binding))
    .bind(&approval.redirect_uri)
    .bind(&approval.code_challenge)
    .bind(code.as_deref().map(hash))
    .bind(user.session_id)
    .execute(&state.pool)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(AppError::LoginExpired);
    }
    {
        let mut query = target.query_pairs_mut();
        match code.as_deref() {
            Some(code) => query.append_pair("code", code),
            None => query.append_pair("error", "access_denied"),
        };
        query.append_pair("state", &approval.state);
    }
    let mut result = private(Redirect::to(target.as_str()).into_response());
    set_cookie(&state, &mut result, BINDING, "", 0)?;
    Ok(result)
}

async fn exchange(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Exchange>,
) -> AppResult<Response> {
    require_origin(&state, &headers)?;
    if !encoded_secret(&input.code)
        || !unreserved(&input.code_verifier, 43)
        || callback_url(&input.redirect_uri).is_none()
    {
        return Err(AppError::Unauthorized);
    }
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(input.code_verifier.as_bytes()));
    let code_hash = hash(&input.code);
    let (browser_session, user): (Uuid, Uuid) = sqlx::query_as(
        "SELECT s.id,s.user_id FROM desktop_authorizations a \
         JOIN browser_sessions s ON s.id=a.browser_session_id \
         WHERE a.code_hash=$1 AND a.redirect_uri=$2 AND a.code_challenge=$3 \
               AND a.expires_at>now() AND a.code_expires_at>now() AND a.used_at IS NULL",
    )
    .bind(&code_hash)
    .bind(&input.redirect_uri)
    .bind(challenge)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Unauthorized)?;
    if !session_active(&state, browser_session, user).await? {
        return Err(AppError::Unauthorized);
    }
    issue(&state, browser_session, user, &code_hash).await
}

/// Keep the source login kind, its provider binding and its actual authentication time.
/// The new secret and session ID let desktop sign-out revoke only the application session.
async fn issue(
    state: &AppState,
    browser_session: Uuid,
    user: Uuid,
    code_hash: &str,
) -> AppResult<Response> {
    let mut tx = state.pool.begin().await?;
    let consumed = sqlx::query(
        "UPDATE desktop_authorizations SET used_at=now() WHERE code_hash=$1 AND browser_session_id=$2 \
         AND expires_at>now() AND code_expires_at>now() AND used_at IS NULL",
    )
    .bind(code_hash)
    .bind(browser_session)
    .execute(&mut *tx)
    .await?;
    if consumed.rows_affected() != 1 {
        return Err(AppError::Unauthorized);
    }
    let token = random()?;
    let session = Uuid::new_v4();
    let (kind, age): (String, i64) = sqlx::query_as(
        "INSERT INTO browser_sessions \
             (id,user_id,session_hash,csrf_token,login_kind,expires_at,federation_identity, \
              identity_id,provider_session_id,provider_verified_at,authentication_time) \
         SELECT $1,s.user_id,$2,$3,s.login_kind,s.expires_at,s.federation_identity, \
                s.identity_id,s.provider_session_id,s.provider_verified_at,s.authentication_time \
         FROM browser_sessions s JOIN users u ON u.id=s.user_id \
         WHERE s.id=$4 AND s.user_id=$5 AND s.expires_at>now() AND u.active \
               AND s.login_kind <> 'smoke' \
         RETURNING login_kind,floor(extract(epoch FROM expires_at-now()))::bigint",
    )
    .bind(session)
    .bind(hash(&token))
    .bind(random()?)
    .bind(browser_session)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::Unauthorized)?;
    if kind == "tenant" {
        let binding = sqlx::query(
            "INSERT INTO federation_tenant_sessions (session_id,upstream_session_id,tenant_id) \
             SELECT $1,upstream_session_id,tenant_id FROM federation_tenant_sessions WHERE session_id=$2",
        )
        .bind(session)
        .bind(browser_session)
        .execute(&mut *tx)
        .await?;
        if binding.rows_affected() != 1 {
            return Err(AppError::Unauthorized);
        }
    }
    if age <= 0 {
        return Err(AppError::Unauthorized);
    }
    let mut result = response(StatusCode::OK, json!({"userId":user}));
    set_cookie(state, &mut result, "session", &token, age)?;
    tx.commit().await?;
    Ok(result)
}

#[cfg(test)]
#[path = "desktop_tests.rs"]
mod tests;
