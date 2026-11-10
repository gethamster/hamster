//! Read-only registration evidence for conditional platform adoption.
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use std::collections::BTreeMap;
use uuid::Uuid;

pub(super) async fn registration(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> AppResult<Response> {
    super::super::handoff::platform(&state, &headers)?;
    if !super::super::config::identifier(&id) {
        return Err(AppError::Invalid(
            "Studio cannot confirm this sign-in. Start sign-in again.".into(),
        ));
    }
    let Some(row) = sqlx::query("SELECT tenant_id,org_id,origin,active,token_hash FROM federation_tenants WHERE tenant_id=$1")
        .bind(&id).fetch_optional(&state.pool).await? else {
        return Ok((StatusCode::NOT_FOUND, Json(json!({"error":{"code":"registration_not_found","message":"registration_not_found"}}))).into_response());
    };
    let tenant_id: String = row.try_get("tenant_id")?;
    let organization_id: Uuid = row.try_get("org_id")?;
    let origin: String = row.try_get("origin")?;
    let active: bool = row.try_get("active")?;
    let token_sha256: String = row.try_get("token_hash")?;
    if tenant_id != id
        || organization_id.is_nil()
        || token_sha256.len() != 64
        || !token_sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || super::super::config::origin(&origin, state.config.federation.allow_loopback).is_err()
    {
        return Err(AppError::Unavailable(
            "Registration evidence is unavailable.".into(),
        ));
    }
    let mut data = BTreeMap::from([
        ("schema_version", json!(1)),
        ("tenant_id", json!(tenant_id)),
        ("organization_id", json!(organization_id)),
        ("origin", json!(origin)),
        ("active", json!(active)),
        ("token_sha256", json!(token_sha256)),
    ]);
    let bytes = serde_json::to_vec(&data).map_err(anyhow::Error::from)?;
    data.insert("registration_sha256", Value::String(hex_digest(&bytes)));
    Ok(Json(data).into_response())
}
fn hex_digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
