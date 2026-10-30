use super::{guard, password, username};
use crate::{
    AppState,
    auth::CurrentUser,
    error::{AppError, AppResult},
};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use subtle::ConstantTimeEq;
use uuid::Uuid;
const SESSION_SECONDS: i64 = 12 * 60 * 60;

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/auth/local/setup", post(setup))
        .route("/auth/local/login", post(login))
        .route("/auth/local/account", get(account).put(enroll))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Setup {
    setup_token: String,
    name: String,
    username: String,
    password: String,
}
async fn setup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Setup>,
) -> AppResult<Response> {
    guard(&state, &headers, true)?;
    let secret = state
        .config
        .local_auth
        .setup_token
        .as_deref()
        .ok_or(AppError::NotFound)?;
    if input.setup_token.len() > 128
        || crate::auth::hash(&input.setup_token)
            .as_bytes()
            .ct_eq(crate::auth::hash(secret).as_bytes())
            .unwrap_u8()
            != 1
    {
        return Err(AppError::Unauthorized);
    }
    let name = input.name.trim();
    if name.is_empty() || name.len() > 200 {
        return Err(AppError::Invalid("Provide a name up to 200 bytes.".into()));
    }
    let username = username(&input.username)?;
    password::validate(&input.password)?;
    let encoded = password::hash(input.password).await?;
    let mut tx = state.pool.begin().await?;
    sqlx::query("SET LOCAL lock_timeout='3s'")
        .execute(&mut *tx)
        .await?;
    sqlx::query("LOCK TABLE users IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users) OR EXISTS(SELECT 1 FROM organizations)",
    )
    .fetch_one(&mut *tx)
    .await?;
    if used {
        return Err(AppError::Conflict(
            "Local setup is already complete. Sign in with an existing account.".into(),
        ));
    }
    let user = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,$2)")
        .bind(user)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO local_credentials(user_id,username,password_hash) VALUES($1,$2,$3)")
        .bind(user)
        .bind(username)
        .bind(encoded)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, user).await?;
    sqlx::query("INSERT INTO browser_bootstraps(user_id,org_id) VALUES($1,$2)")
        .bind(user)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO local_auth_grants(user_id,org_id) VALUES($1,$2)")
        .bind(user)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    let response = crate::auth::issue_session_in_tx(
        &state,
        &mut tx,
        user,
        "local",
        chrono::Utc::now().timestamp() + SESSION_SECONDS,
        false,
    )
    .await?;
    tx.commit().await?;
    Ok(response)
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    username: Option<String>,
    password: String,
}
async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Login>,
) -> AppResult<Response> {
    guard(&state, &headers, true)?;
    let username = match input.username {
        Some(value) => username(&value)?,
        None => {
            let names: Vec<String> = sqlx::query_scalar("SELECT c.username FROM local_credentials c JOIN users u ON u.id=c.user_id WHERE c.active AND u.active LIMIT 2").fetch_all(&state.pool).await?;
            if names.len() != 1 {
                return Err(AppError::Invalid("Enter your local sign-in handle.".into()));
            }
            names[0].clone()
        }
    };
    if input.password.len() > 1024 {
        return Err(AppError::Unauthorized);
    }
    sqlx::query("DELETE FROM local_auth_attempts WHERE window_start<now()-interval '10 minutes'")
        .execute(&state.pool)
        .await?;
    let attempts: i32 = sqlx::query_scalar("INSERT INTO local_auth_attempts(username_hash) VALUES($1) ON CONFLICT(username_hash) DO UPDATE SET attempts=CASE WHEN local_auth_attempts.window_start<now()-interval '1 minute' THEN 1 ELSE local_auth_attempts.attempts+1 END,window_start=CASE WHEN local_auth_attempts.window_start<now()-interval '1 minute' THEN now() ELSE local_auth_attempts.window_start END RETURNING attempts")
        .bind(crate::auth::hash(&username)).fetch_one(&state.pool).await?;
    if attempts > 10 {
        return Ok(crate::auth::response(
            StatusCode::TOO_MANY_REQUESTS,
            json!({"error":"Too many sign-in attempts. Try again shortly."}),
        ));
    }
    let row = sqlx::query("SELECT c.user_id,c.password_hash,c.active AND u.active AS active FROM local_credentials c JOIN users u ON u.id=c.user_id WHERE c.username=$1")
        .bind(&username).fetch_optional(&state.pool).await?;
    let Some(row) = row else {
        password::hash(input.password).await?;
        return Err(AppError::Unauthorized);
    };
    if !password::verify(input.password, row.get("password_hash")).await?
        || !row.get::<bool, _>("active")
    {
        return Err(AppError::Unauthorized);
    }
    sqlx::query("DELETE FROM local_auth_attempts WHERE username_hash=$1")
        .bind(crate::auth::hash(&username))
        .execute(&state.pool)
        .await?;
    issue_verified_session(
        &state,
        row.get("user_id"),
        &row.get::<String, _>("password_hash"),
    )
    .await
}
// The password may change while Argon2 runs. Pin its snapshot until insertion,
// using the same user-then-credential lock order as credential enrollment.
pub(super) async fn issue_verified_session(
    state: &AppState,
    user: Uuid,
    verified_hash: &str,
) -> AppResult<Response> {
    let mut tx = state.pool.begin().await?;
    let active: bool = sqlx::query_scalar("SELECT active FROM users WHERE id=$1 FOR UPDATE")
        .bind(user)
        .fetch_one(&mut *tx)
        .await?;
    let credential: Option<(String, bool)> = sqlx::query_as(
        "SELECT password_hash,active FROM local_credentials WHERE user_id=$1 FOR UPDATE",
    )
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    if !active || !credential.is_some_and(|(hash, enabled)| enabled && hash == verified_hash) {
        return Err(AppError::Unauthorized);
    }
    let response = crate::auth::issue_session_in_tx(
        state,
        &mut tx,
        user,
        "local",
        chrono::Utc::now().timestamp() + SESSION_SECONDS,
        false,
    )
    .await?;
    tx.commit().await?;
    Ok(response)
}

async fn account(
    State(state): State<AppState>,
    headers: HeaderMap,
    user: CurrentUser,
) -> AppResult<Json<Value>> {
    guard(&state, &headers, false)?;
    let name: Option<String> =
        sqlx::query_scalar("SELECT username FROM local_credentials WHERE user_id=$1 AND active")
            .bind(user.user_id)
            .fetch_optional(&state.pool)
            .await?;
    Ok(Json(json!({"configured":name.is_some(),"username":name})))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Enrollment {
    #[serde(default)]
    username: Option<String>,
    password: String,
    current_password: Option<String>,
}
async fn enroll(
    State(state): State<AppState>,
    headers: HeaderMap,
    user: CurrentUser,
    Json(input): Json<Enrollment>,
) -> AppResult<Json<Value>> {
    guard(&state, &headers, true)?;
    password::validate(&input.password)?;
    let previous: Option<(String, String, bool)> = sqlx::query_as(
        "SELECT username,password_hash,active FROM local_credentials WHERE user_id=$1",
    )
    .bind(user.user_id)
    .fetch_optional(&state.pool)
    .await?;
    // This is a credential key, not a new principal or an editable identity field.
    let name = previous
        .as_ref()
        .map(|(handle, _, _)| handle.clone())
        .unwrap_or_else(|| user.user_id.to_string());
    if input
        .username
        .as_ref()
        .is_some_and(|supplied| supplied != &name)
    {
        return Err(AppError::Invalid(
            "Local sign-in handle cannot be changed here.".into(),
        ));
    }
    if let Some((_, hash, active)) = &previous
        && (!active
            || !password::verify(
                input
                    .current_password
                    .filter(|p| p.len() <= 1024)
                    .ok_or(AppError::Unauthorized)?,
                hash.clone(),
            )
            .await?)
    {
        return Err(AppError::Unauthorized);
    }
    let encoded = password::hash(input.password).await?;
    let mut tx = state.pool.begin().await?;
    let active: bool = sqlx::query_scalar("SELECT active FROM users WHERE id=$1 FOR UPDATE")
        .bind(user.user_id)
        .fetch_one(&mut *tx)
        .await?;
    if !active {
        return Err(AppError::Unauthorized);
    }
    let current: Option<(String, String, bool)> = sqlx::query_as(
        "SELECT username,password_hash,active FROM local_credentials WHERE user_id=$1 FOR UPDATE",
    )
    .bind(user.user_id)
    .fetch_optional(&mut *tx)
    .await?;
    if current != previous {
        return Err(AppError::Conflict(
            "Local credentials changed. Try again.".into(),
        ));
    }
    let result = sqlx::query("INSERT INTO local_credentials(user_id,username,password_hash) VALUES($1,$2,$3) ON CONFLICT(user_id) DO UPDATE SET password_hash=excluded.password_hash")
        .bind(user.user_id).bind(&name).bind(encoded).execute(&mut *tx).await;
    match result {
        Ok(_) => {}
        Err(sqlx::Error::Database(error)) if error.is_unique_violation() => {
            return Err(AppError::Conflict(
                "Local credential identifier is unavailable.".into(),
            ));
        }
        Err(error) => return Err(error.into()),
    }
    if previous.is_none() {
        // An invited external membership is not a grant of independent local ownership.
        sqlx::query("INSERT INTO local_auth_grants(user_id,org_id) SELECT b.user_id,b.org_id FROM browser_bootstraps b JOIN memberships m ON m.user_id=b.user_id AND m.org_id=b.org_id WHERE b.user_id=$1 AND m.active AND b.org_id IS NOT NULL ON CONFLICT DO NOTHING")
            .bind(user.user_id).execute(&mut *tx).await?;
    }
    sqlx::query("DELETE FROM browser_sessions WHERE user_id=$1 AND login_kind='local' AND id<>$2")
        .bind(user.user_id)
        .bind(user.session_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"configured":true,"username":name})))
}
