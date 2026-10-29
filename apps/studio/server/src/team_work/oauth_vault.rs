//! Authorizes sandboxes to the OAuth vault their minion owner keeps on the host (ADR 0008).
//!
//! The owner relays a sandbox's binding headers here before running any vault operation. Studio
//! verifies the binding's derived key and returns the vault scope that binding may use: one per
//! team workspace (Chief) or per minion thread. Credentials themselves never reach Studio.
use super::{minion, workspace};
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

pub fn router() -> Router<AppState> {
    Router::new().route("/internal/agent/oauth/authorize", post(authorize))
}

fn presented(headers: &HeaderMap) -> AppResult<&str> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)
}

fn matches(supplied: &str, key: &str) -> bool {
    Sha256::digest(supplied.as_bytes())
        .as_slice()
        .ct_eq(Sha256::digest(key.as_bytes()).as_slice())
        .unwrap_u8()
        == 1
}

/// The vault scope for an authenticated binding.
pub(crate) async fn scope(state: &AppState, headers: &HeaderMap) -> AppResult<String> {
    let id = minion::requested_binding(headers)?.ok_or(AppError::Unauthorized)?;
    let supplied = presented(headers)?;
    if let Ok((binding, key)) = workspace::active(state, id).await {
        return if matches(supplied, &key) {
            Ok(format!("workspace:{}", binding.project))
        } else {
            Err(AppError::Unauthorized)
        };
    }
    let (binding, key) = minion::active(state, id).await?;
    if matches(supplied, &key) {
        Ok(format!("thread:{}", binding.thread))
    } else {
        Err(AppError::Unauthorized)
    }
}

async fn authorize(State(state): State<AppState>, headers: HeaderMap) -> AppResult<Json<Value>> {
    Ok(Json(json!({ "scope": scope(&state, &headers).await? })))
}

#[cfg(test)]
mod smoke {
    use super::*;
    use std::sync::Arc;
    use uuid::Uuid;

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
    async fn postgres_only_an_authenticated_binding_gets_a_vault_scope() -> anyhow::Result<()> {
        // SAFETY: database smokes run one at a time.
        unsafe { std::env::set_var("STUDIO_HARNESS_SERVICE_SECRET", "w".repeat(48)) };
        studio_db::test_util::isolated("oauth_vault", exercise).await
    }

    fn headers(binding: Uuid, bearer: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(minion::BINDING_HEADER, binding.to_string().parse().unwrap());
        if let Some(bearer) = bearer {
            headers.insert(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {bearer}").parse().unwrap(),
            );
        }
        headers
    }

    async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
        let state = AppState {
            pool: pool.clone(),
            authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
            config: Arc::new(crate::config::Config {
                local_auth: Default::default(),
                federation: Default::default(),
                bind: "127.0.0.1:0".parse()?,
                database_url: String::new(),
                public_origin: "http://localhost".into(),
                web_dir: "web/dist".into(),
                google_client_id: None,
                google_client_secret: None,
                bootstrap_subject: None,
                installation: "oauth-vault-smoke".into(),
                smoke_token: None,
                local_container: false,
                agent_mcp_url: None,
                agent_oauth_clients: vec![],
                harness_service_secret: None,
            }),
        };
        let (actor, project, binding) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner')")
            .bind(actor)
            .execute(&mut *tx)
            .await?;
        let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Vault','vault')")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO team_workspaces(project_id,org_id,phase,generation) VALUES($1,$2,'active',1)")
            .bind(project)
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO team_workspace_bindings(id,project_id,generation,sandbox_id,sandbox_name,route_url) VALUES($1,$2,1,'sandbox','workspace','https://workspace.invalid')")
            .bind(binding)
            .bind(project)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        let (_, key) = workspace::active(&state, binding).await?;

        assert_eq!(
            scope(&state, &headers(binding, Some(&key))).await?,
            format!("workspace:{project}")
        );
        for refused in [
            headers(binding, Some("not-the-binding-key")),
            headers(binding, None),
            headers(Uuid::new_v4(), Some(&key)),
        ] {
            assert!(
                matches!(scope(&state, &refused).await, Err(AppError::Unauthorized)),
                "unauthenticated vault access must be refused"
            );
        }
        Ok(())
    }
}
