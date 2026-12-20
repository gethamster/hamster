//! Browser approval of a machine key, independent of a member's Git credentials.
use super::*;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    routing::{get, post},
};
use ring::signature::{ECDSA_P384_SHA384_ASN1, UnparsedPublicKey};
use serde::Deserialize;
use sha2::{Digest, Sha384};

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/build-runners/register", post(start))
        .route_layer(axum::middleware::from_fn(crate::auth::registration_limit))
        .route("/api/v1/build-runners/install.rs", get(installer))
        .route(
            "/api/v1/build-runners/register/{id}",
            get(status).post(prove),
        )
        .route(
            "/api/v1/build-runners/approval/{id}",
            get(view).post(decide),
        )
        .layer(DefaultBodyLimit::max(65536))
}

async fn installer() -> impl axum::response::IntoResponse {
    const INSTALLER: &str = include_str!(concat!(env!("OUT_DIR"), "/hamster-install.rs"));
    let digest = hex::encode(Sha384::digest(INSTALLER));
    (
        [
            ("content-type", "text/plain; charset=utf-8".to_owned()),
            ("cache-control", "no-store".to_owned()),
            ("x-content-sha384", digest),
        ],
        INSTALLER,
    )
}

fn closed() -> AppError {
    invalid("This request has expired or closed. Start registration again on the Mac.")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Start {
    id: Uuid,
    label: String,
    platform: String,
    public_key: String,
}

async fn start(State(state): State<AppState>, Json(input): Json<Start>) -> AppResult<Json<Value>> {
    let key = hex::decode(input.public_key).map_err(|_| invalid("Use a P-384 machine key."))?;
    if key.len() != 97 || key[0] != 4 {
        return Err(invalid("Use an uncompressed P-384 machine key."));
    }
    if !matches!(input.platform.as_str(), "darwin/arm64" | "darwin/amd64")
        || input.label.trim().is_empty()
        || input.label.len() > 100
        || !input
            .label
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " ._-".contains(c))
    {
        return Err(invalid(
            "Check the Mac name and processor type. Start registration again.",
        ));
    }
    let id = input.id;
    if id.get_version_num() != 4 {
        return Err(invalid("Start registration again on the Mac."));
    }
    let mut challenge = [0u8; 48];
    getrandom::fill(&mut challenge).map_err(|_| {
        AppError::Unavailable("Registration is unavailable. Try again shortly.".into())
    })?;
    let tenant = tenant()?;
    sqlx::query("DELETE FROM build_runner_requests WHERE expires_at <= now()")
        .execute(&state.pool)
        .await?;
    let inserted = sqlx::query("INSERT INTO build_runner_requests(id, tenant_id, label, platform, public_key, challenge) VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING")
        .bind(id).bind(tenant).bind(input.label).bind(input.platform).bind(key).bind(challenge.as_slice())
        .execute(&state.pool).await?;
    if inserted.rows_affected() != 1 {
        return Err(closed());
    }
    Ok(Json(json!({"id":id, "challenge":hex::encode(challenge)})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    signature: String,
}

async fn prove(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(proof): Json<Proof>,
) -> AppResult<Json<Value>> {
    let tenant = tenant()?;
    let row = sqlx::query("SELECT challenge,public_key,label,platform FROM build_runner_requests WHERE id=$1 AND tenant_id=$2 AND code IS NULL AND expires_at>now()")
        .bind(id).bind(&tenant).fetch_optional(&state.pool).await?.ok_or_else(closed)?;
    let key: Vec<u8> = row.get("public_key");
    let challenge = hex::encode(row.get::<Vec<u8>, _>("challenge"));
    let origin = state.config.origin();
    let label: &str = row.get("label");
    let platform: &str = row.get("platform");
    let message =
        format!("hamster.build.register.v1\n{origin}\n{id}\n{challenge}\n{platform}\n{label}");
    let signature = hex::decode(proof.signature).map_err(|_| AppError::Forbidden)?;
    UnparsedPublicKey::new(&ECDSA_P384_SHA384_ASN1, &key)
        .verify(message.as_bytes(), &signature)
        .map_err(|_| AppError::Forbidden)?;
    let code = Uuid::new_v4().simple().to_string()[..8].to_uppercase();
    let code = format!("{}-{}", &code[..4], &code[4..]);
    let updated = sqlx::query("UPDATE build_runner_requests SET code=$3 WHERE id=$1 AND tenant_id=$2 AND code IS NULL AND expires_at>now()")
        .bind(id).bind(tenant).bind(&code).execute(&state.pool).await?;
    if updated.rows_affected() != 1 {
        return Err(closed());
    }
    Ok(Json(json!({"code":code})))
}

// The opaque request id reveals only the decision. No credential is issued on approval.
async fn status(State(state): State<AppState>, Path(id): Path<Uuid>) -> AppResult<Json<Value>> {
    let decision: String = sqlx::query_scalar("SELECT COALESCE(decision, 'pending') FROM build_runner_requests WHERE id=$1 AND tenant_id=$2 AND code IS NOT NULL AND expires_at>now()")
        .bind(id).bind(tenant()?).fetch_optional(&state.pool).await?.ok_or_else(closed)?;
    Ok(Json(json!({"status":decision})))
}

async fn browser_admin(state: &AppState, user: &CurrentUser) -> AppResult<()> {
    if user.session_id.is_nil() || !instance_admin(state, user).await? {
        return Err(AppError::ForbiddenBecause(
            "An instance admin must approve this Mac. Ask an admin to open the link.".into(),
        ));
    }
    Ok(())
}

async fn view(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<Json<Value>> {
    browser_admin(&state, &user).await?;
    let row = sqlx::query("SELECT label,platform,public_key,code FROM build_runner_requests WHERE id=$1 AND tenant_id=$2 AND code IS NOT NULL AND decision IS NULL AND expires_at>now()")
        .bind(id).bind(tenant()?).fetch_optional(&state.pool).await?.ok_or_else(closed)?;
    let csrf: String = sqlx::query_scalar(
        "SELECT csrf_token FROM browser_sessions WHERE id=$1 AND user_id=$2 AND expires_at>now()",
    )
    .bind(user.session_id)
    .bind(user.user_id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Unauthorized)?;
    let mut projects = Vec::new();
    let mut allowed = std::collections::HashMap::new();
    for project in sqlx::query(
        "SELECT id,name,org_id FROM projects WHERE archived_at IS NULL ORDER BY name,id",
    )
    .fetch_all(&state.pool)
    .await?
    {
        let org: Uuid = project.get("org_id");
        if let std::collections::hash_map::Entry::Vacant(entry) = allowed.entry(org) {
            match state
                .authz
                .check(user.user_id, org, org, "manage_org")
                .await
            {
                Ok(()) => entry.insert(true),
                Err(AppError::Forbidden) => entry.insert(false),
                Err(e) => return Err(e),
            };
        }
        if allowed[&org] {
            projects.push(
                json!({"id":project.get::<Uuid,_>("id"), "name":project.get::<String,_>("name")}),
            );
        }
    }
    Ok(Json(json!({
        "code":row.get::<String,_>("code"), "label":row.get::<String,_>("label"),
        "platform":row.get::<String,_>("platform"),"csrfToken":csrf,"projects":projects,
        "fingerprint":hex::encode(Sha384::digest(row.get::<Vec<u8>,_>("public_key")))
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Grant {
    project_id: Uuid,
    allow_releases: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    code: String,
    approve: bool,
    projects: Vec<Grant>,
}

async fn decide(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
    Json(mut input): Json<Decision>,
) -> AppResult<Json<Value>> {
    input.projects.sort_by_key(|g| g.project_id);
    if input.approve == input.projects.is_empty()
        || input.projects.len() > 1024
        || input
            .projects
            .windows(2)
            .any(|w| w[0].project_id == w[1].project_id)
    {
        return Err(invalid("Select each project once to approve this Mac."));
    }
    let decision = if input.approve { "approved" } else { "denied" };
    let tenant = tenant()?;
    use crate::auth::identity::{
        Administrator, AdministratorCheck, IdentityConfig, installation_admin_on,
    };
    let mut tx = state.pool.begin().await?;
    let config = IdentityConfig::from_env()?.ok_or(AppError::Forbidden)?;
    if user.session_id.is_nil()
        || !installation_admin_on(
            &mut tx,
            user.user_id,
            Administrator::Browser(user.session_id),
            &config.issuer,
            AdministratorCheck::Write,
        )
        .await?
    {
        return Err(AppError::Forbidden);
    }
    let row = sqlx::query("UPDATE build_runner_requests SET decision=$4 WHERE id=$1 AND tenant_id=$2 AND code=$3 AND decision IS NULL AND expires_at>now() RETURNING public_key,label,platform")
        .bind(id).bind(&tenant).bind(input.code).bind(decision).fetch_optional(&mut *tx).await?.ok_or_else(closed)?;
    if input.approve {
        let inserted = sqlx::query("INSERT INTO build_runners(id,tenant_id,public_key,label,platform,approved_by) VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT DO NOTHING")
            .bind(id).bind(tenant).bind(row.get::<Vec<u8>,_>("public_key")).bind(row.get::<String,_>("label")).bind(row.get::<String,_>("platform")).bind(user.user_id)
            .execute(&mut *tx).await?;
        if inserted.rows_affected() != 1 {
            return Err(AppError::Conflict(
                "This key is already registered. Start again with a new key.".into(),
            ));
        }
        for grant in input.projects {
            let org: Uuid = sqlx::query_scalar(
                "SELECT org_id FROM projects WHERE id=$1 AND archived_at IS NULL FOR SHARE",
            )
            .bind(grant.project_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(AppError::Forbidden)?;
            state
                .authz
                .check_in_tx(&mut tx, user.user_id, org, org, "manage_org")
                .await?;
            sqlx::query("INSERT INTO build_runner_projects(runner_id,project_id,allow_releases) VALUES ($1,$2,$3)")
                .bind(id).bind(grant.project_id).bind(grant.allow_releases).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    Ok(Json(json!({"status":decision})))
}

#[cfg(test)]
mod tests;
