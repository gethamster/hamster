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

pub fn router() -> Router<AppState> {
    Router::new().route("/internal/agent/oauth/authorize", post(authorize))
}

/// The vault scope is derived from an authenticated, live sandbox binding.
pub(crate) async fn scope(state: &AppState, headers: &HeaderMap) -> AppResult<String> {
    let (id, _) = minion::authorize_binding(state, headers).await?;
    match workspace::active(state, id).await {
        Ok((binding, _)) => Ok(format!("workspace:{}", binding.project)),
        Err(AppError::Unauthorized) => {
            let (binding, _) = minion::active(state, id).await?;
            Ok(format!("thread:{}", binding.thread))
        }
        Err(error) => Err(error),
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
        let identity = crate::identity_fixture::Fixture::start().await?;
        let bearer = identity.token("vault-agent");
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
                agent_oauth_clients: vec![],
                harness_service_secret: None,
                design_index_organizations: vec![],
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
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
        let principal = Uuid::new_v4();
        sqlx::query("INSERT INTO agent_principals(id,org_id,project_id,resource_id,kind,issuer,subject,state) VALUES($1,$2,$3,$3,'discovery',$4,'vault-agent','active')").bind(principal).bind(org).bind(project).bind(identity.issuer()).execute(&mut *tx).await?;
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
        sqlx::query("UPDATE team_workspaces SET agent_principal_id=$2 WHERE project_id=$1")
            .bind(project)
            .bind(principal)
            .execute(&pool)
            .await?;

        crate::identity_fixture::bind_token(&pool, &bearer, binding).await?;
        assert_eq!(
            scope(&state, &headers(binding, Some(&bearer))).await?,
            format!("workspace:{project}")
        );
        for refused in [
            headers(binding, Some("not-the-binding-key")),
            headers(binding, None),
            headers(Uuid::new_v4(), Some(&bearer)),
        ] {
            assert!(
                matches!(
                    scope(&state, &refused).await,
                    Err(AppError::Unauthorized | AppError::Forbidden)
                ),
                "unauthenticated vault access must be refused"
            );
        }
        Ok(())
    }
}
