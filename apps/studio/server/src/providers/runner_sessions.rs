//! Outbound runner sessions. Only Studio's clock establishes liveness.
//! Registration, rotation, heartbeat, job access and revoke serialize on the
//! runner row. A previous process cannot renew its session after a reconnect.
use super::*;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use ring::signature::{ECDSA_P384_SHA384_ASN1, UnparsedPublicKey};
use serde::Deserialize;
use sha2::{Digest, Sha384};
use sqlx::{PgPool, Postgres, Transaction};

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/api/v1/build-runners/{id}/challenge", post(challenge))
        .route("/api/v1/build-runners/{id}/session", post(connect))
        .route_layer(axum::middleware::from_fn(crate::auth::registration_limit))
        .route("/api/v1/build-runners/heartbeat", post(heartbeat))
        .route("/api/v1/build-runners", get(list))
        .route("/api/v1/build-runners/{id}/revoke", post(revoke))
        .route(
            "/internal/managed-releases/{tenant}/{project}/runner-health",
            get(health),
        )
        .layer(DefaultBodyLimit::max(4096))
}

fn random() -> AppResult<String> {
    let mut bytes = [0u8; 48];
    getrandom::fill(&mut bytes).map_err(|_| {
        AppError::Unavailable("The Mac could not connect. Try again shortly.".into())
    })?;
    Ok(hex::encode(bytes))
}

async fn registration(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> AppResult<Option<Vec<u8>>> {
    let (state, key): (String, Vec<u8>) = sqlx::query_as(
        "SELECT state,public_key FROM build_runners WHERE id=$1 AND tenant_id=$2 FOR UPDATE",
    )
    .bind(id)
    .bind(tenant()?)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AppError::Unauthorized)?;
    Ok((state == "active").then_some(key))
}

async fn challenge(State(state): State<AppState>, Path(id): Path<Uuid>) -> AppResult<Response> {
    let mut tx = state.pool.begin().await?;
    if registration(&mut tx, id).await?.is_none() {
        return Ok(StatusCode::GONE.into_response());
    }
    // A second unauthenticated request cannot invalidate a proof in flight.
    let nonce: String = sqlx::query_scalar(
        "INSERT INTO build_runner_challenges AS c (runner_id,nonce,expires_at)
         VALUES ($1,$2,clock_timestamp()+interval '60 seconds')
         ON CONFLICT (runner_id) DO UPDATE SET
            nonce=CASE WHEN c.expires_at>now() THEN c.nonce ELSE excluded.nonce END,
            expires_at=CASE WHEN c.expires_at>now() THEN c.expires_at ELSE excluded.expires_at END
         RETURNING nonce",
    )
    .bind(id)
    .bind(random()?)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(routes::response(json!({"nonce":nonce})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    nonce: String,
    signature: String,
}

async fn connect(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(proof): Json<Proof>,
) -> AppResult<Response> {
    let mut tx = state.pool.begin().await?;
    let Some(key) = registration(&mut tx, id).await? else {
        return Ok(StatusCode::GONE.into_response());
    };
    let message = format!("hamster-runner-session-v1\n{id}\n{}", proof.nonce);
    let signature = hex::decode(proof.signature).map_err(|_| AppError::Unauthorized)?;
    UnparsedPublicKey::new(&ECDSA_P384_SHA384_ASN1, key)
        .verify(message.as_bytes(), &signature)
        .map_err(|_| AppError::Unauthorized)?;
    let consumed = sqlx::query(
        "DELETE FROM build_runner_challenges
        WHERE runner_id=$1 AND nonce=$2 AND expires_at>clock_timestamp()",
    )
    .bind(id)
    .bind(proof.nonce)
    .execute(&mut *tx)
    .await?;
    if consumed.rows_affected() != 1 {
        return Err(AppError::Unauthorized);
    }
    let token = random()?;
    sqlx::query("INSERT INTO build_runner_sessions(runner_id,session_id,token_hash,expires_at)
        VALUES ($1,$2,$3,clock_timestamp()+interval '10 minutes')
        ON CONFLICT (runner_id) DO UPDATE SET session_id=excluded.session_id,
        token_hash=excluded.token_hash, expires_at=excluded.expires_at, reported=false, free_slots=0")
        .bind(id).bind(Uuid::new_v4()).bind(Sha384::digest(token.as_bytes()).to_vec()).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(routes::response(json!({"token":token})))
}

// Lock in the same order as reconnect and revoke. Recheck the hash after taking
// the lock so a queued request with the previous bearer cannot cross the fence.
async fn session(
    tx: &mut Transaction<'_, Postgres>,
    headers: &HeaderMap,
    first_beat: bool,
) -> AppResult<(Uuid, Uuid)> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|s| s.len() == 96)
        .ok_or(AppError::Unauthorized)?;
    let hash = Sha384::digest(token.as_bytes()).to_vec();
    let id: Uuid = sqlx::query_scalar(
        "SELECT r.id FROM build_runners r
        JOIN build_runner_sessions s ON s.runner_id=r.id
        WHERE r.tenant_id=$1 AND r.state='active' AND s.token_hash=$2 FOR UPDATE OF r",
    )
    .bind(tenant()?)
    .bind(&hash)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(AppError::Unauthorized)?;
    let sid: Uuid = sqlx::query_scalar("SELECT session_id FROM build_runner_sessions
        WHERE runner_id=$1 AND token_hash=$2 AND expires_at>clock_timestamp()
          AND ((reported AND last_seen>clock_timestamp()-interval '90 seconds') OR
              ($3 AND NOT reported AND expires_at>clock_timestamp()+interval '9 minutes')) FOR UPDATE")
        .bind(id).bind(hash).bind(first_beat).fetch_optional(&mut **tx).await?.ok_or(AppError::Unauthorized)?;
    Ok((id, sid))
}

pub(crate) async fn authorize(
    tx: &mut Transaction<'_, Postgres>,
    headers: &HeaderMap,
) -> AppResult<(Uuid, Uuid)> {
    session(tx, headers, false).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resources {
    capabilities: Vec<String>,
    slots: i32,
    free_slots: i32,
    free_cpu: f64,
    free_memory_bytes: i64,
    free_disk_bytes: i64,
}

async fn heartbeat(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(beat): Json<Resources>,
) -> AppResult<StatusCode> {
    if beat.capabilities != ["native"]
        || beat.slots != 1
        || !(0..=beat.slots).contains(&beat.free_slots)
        || !beat.free_cpu.is_finite()
        || beat.free_cpu < 0.
        || beat.free_memory_bytes < 0
        || beat.free_disk_bytes < 0
    {
        return Err(invalid(
            "The Mac reported invalid capacity. Update the runner and reconnect.",
        ));
    }
    let mut tx = state.pool.begin().await?;
    let (id, _) = session(&mut tx, &headers, true).await?;
    sqlx::query("UPDATE build_runner_sessions SET reported=true, last_seen=clock_timestamp(),
        capabilities=$2, slots=$3, free_slots=$4, free_cpu=$5, free_memory_bytes=$6, free_disk_bytes=$7
        WHERE runner_id=$1")
        .bind(id).bind(json!(beat.capabilities)).bind(beat.slots).bind(beat.free_slots)
        .bind(beat.free_cpu).bind(beat.free_memory_bytes).bind(beat.free_disk_bytes).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn health(
    State(state): State<AppState>,
    Path((tenant, backend)): Path<(String, String)>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let scope = crate::managed_releases::source_credentials::authorize_source_service(
        &state, &tenant, &backend, &headers, false,
    )
    .await?;
    Ok(routes::response(
        project_health(&state.pool, scope.project).await?,
    ))
}

async fn project_health(pool: &PgPool, project: Uuid) -> AppResult<Value> {
    let runners: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',r.id, 'last_seen',s.last_seen,
            'online',coalesce(s.last_seen>now()-interval '90 seconds' AND s.expires_at>now(),false),
            'free_slots',CASE WHEN s.last_seen>now()-interval '90 seconds' AND s.expires_at>now() THEN s.free_slots ELSE 0 END)
         FROM build_runner_projects p JOIN build_runners r ON r.id=p.runner_id
         LEFT JOIN build_runner_sessions s ON s.runner_id=r.id
         WHERE r.tenant_id=$1 AND p.project_id=$2 AND p.allow_releases AND r.state='active'
            AND r.platform IN ('darwin/arm64','darwin/amd64') ORDER BY r.id")
        .bind(tenant()?).bind(project).fetch_all(pool).await?;
    let state = if runners.is_empty() {
        "unconfigured"
    } else if runners.iter().any(|r| r["online"] == true) {
        "online"
    } else {
        "offline"
    };
    Ok(json!({"state":state,"runners":runners}))
}

async fn list(State(state): State<AppState>, user: CurrentUser) -> AppResult<Response> {
    if !instance_admin(&state, &user).await? {
        return Err(AppError::Forbidden);
    }
    let runners: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',r.id,'label',r.label,'platform',r.platform,'state',r.state,
          'revokedAt',r.revoked_at,'lastSeen',s.last_seen,
          'online',coalesce(r.state='active' AND s.last_seen>now()-interval '90 seconds' AND s.expires_at>now(),false),
          'capabilities',s.capabilities,'slots',s.slots,'freeSlots',s.free_slots,'freeCpu',s.free_cpu,
          'freeMemoryBytes',s.free_memory_bytes,'freeDiskBytes',s.free_disk_bytes)
         FROM build_runners r LEFT JOIN build_runner_sessions s ON s.runner_id=r.id
         WHERE r.tenant_id=$1 ORDER BY r.state,r.label,r.id")
        .bind(tenant()?).fetch_all(&state.pool).await?;
    Ok(routes::response(json!({"runners":runners})))
}

async fn revoke(
    State(state): State<AppState>,
    user: CurrentUser,
    Path(id): Path<Uuid>,
) -> AppResult<StatusCode> {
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
    revoke_runner(&mut tx, id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn revoke_runner(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> AppResult<()> {
    let changed = sqlx::query(
        "UPDATE build_runners SET state='revoked', revoked_at=coalesce(revoked_at,now())
        WHERE id=$1 AND tenant_id=$2",
    )
    .bind(id)
    .bind(tenant()?)
    .execute(&mut **tx)
    .await?;
    if changed.rows_affected() != 1 {
        return Err(AppError::NotFound);
    }
    sqlx::query("UPDATE build_runner_jobs SET cancelled=true WHERE runner_id=$1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM build_runner_challenges WHERE runner_id=$1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("UPDATE build_runner_sessions SET token_hash=NULL, expires_at=now(), free_slots=0 WHERE runner_id=$1")
        .bind(id).execute(&mut **tx).await?;
    Ok(())
}

#[cfg(test)]
mod tests;
