//! Fresh Foundry authority for the private sandbox access proxy.
use crate::{
    AppState,
    error::{AppError, AppResult},
};
use axum::{Json, Router, extract::State, http::HeaderMap, routing::post};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::Row;
use subtle::ConstantTimeEq;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthorizationRequest {
    tenant_id: String,
    actor_id: Uuid,
    organization_id: Uuid,
    conversation_id: Uuid,
    operation_id: Uuid,
    backend_project: Option<String>,
    action: String,
    sandbox_ref: String,
    external_grant_id: Option<Uuid>,
}

pub(super) fn router() -> Router<AppState> {
    Router::new().route("/internal/sandbox/authorize", post(authorize))
}

async fn authorize(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<AuthorizationRequest>,
) -> AppResult<Json<Value>> {
    let tenant =
        std::env::var("FOUNDRY_SANDBOX_ACCESS_TENANT").map_err(|_| AppError::Unauthorized)?;
    let secret =
        std::env::var("FOUNDRY_SANDBOX_ACCESS_TOKEN").map_err(|_| AppError::Unauthorized)?;
    verify_service(&headers, &secret)?;
    authorize_request(&state.pool, &state.authz, &tenant, input)
        .await
        .map(Json)
}

fn verify_service(headers: &HeaderMap, secret: &str) -> AppResult<()> {
    if secret.len() < 32 || headers.get_all("authorization").iter().count() != 1 {
        return Err(AppError::Unauthorized);
    }
    let supplied = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|v| v.len() <= 256)
        .ok_or(AppError::Unauthorized)?;
    if !bool::from(Sha256::digest(secret.as_bytes()).ct_eq(&Sha256::digest(supplied.as_bytes()))) {
        return Err(AppError::Unauthorized);
    }
    Ok(())
}

async fn authorize_request(
    pool: &sqlx::PgPool,
    authz: &crate::authz::Authorization,
    tenant: &str,
    input: AuthorizationRequest,
) -> AppResult<Value> {
    if input.tenant_id != tenant
        || input.actor_id.is_nil()
        || input.operation_id.is_nil()
        || input.sandbox_ref.is_empty()
        || input.sandbox_ref.len() > 128
        || !input
            .sandbox_ref
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(AppError::Forbidden);
    }
    let action = match input.action.as_str() {
        "read" => "read",
        "create" | "execute" | "delete" => "execute",
        _ => return Err(AppError::Forbidden),
    };
    let mut tx = pool.begin().await?;
    let scoped;
    let authz = if let Some(grant) = input.external_grant_id {
        let row=sqlx::query("SELECT actor_id,org_id,project_id FROM agent_connections WHERE id=$1 AND revoked_at IS NULL AND expires_at>now() AND token_hash IS NOT NULL")
            .bind(grant).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
        if row.get::<Uuid, _>("actor_id") != input.actor_id
            || row.get::<Uuid, _>("org_id") != input.organization_id
        {
            return Err(AppError::Forbidden);
        }
        scoped = authz.within_project(input.organization_id, row.get("project_id"), grant);
        &scoped
    } else {
        authz
    };
    // This shared lock serializes against membership/policy revocation.
    authz
        .check_in_tx(
            &mut tx,
            input.actor_id,
            input.organization_id,
            input.conversation_id,
            action,
        )
        .await?;
    let conversation=sqlx::query("SELECT c.project_id,c.execution_tenant,c.execution_project,p.backend_tenant_id,p.backend_project_id FROM agent_conversations c LEFT JOIN projects p ON p.id=c.project_id AND p.org_id=c.org_id WHERE c.id=$1 AND c.org_id=$2")
        .bind(input.conversation_id).bind(input.organization_id).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
    let project: Option<Uuid> = conversation.get("project_id");
    let assigned_tenant: Option<String> = conversation
        .get::<Option<String>, _>("execution_tenant")
        .or_else(|| conversation.get("backend_tenant_id"));
    let backend: Option<String> = conversation
        .get::<Option<String>, _>("execution_project")
        .or_else(|| conversation.get("backend_project_id"));
    if assigned_tenant.as_deref() != Some(tenant)
        || input
            .backend_project
            .as_ref()
            .is_some_and(|v| Some(v) != backend.as_ref())
    {
        return Err(AppError::Forbidden);
    }
    if let Some(project) = project {
        authz
            .check_in_tx(
                &mut tx,
                input.actor_id,
                input.organization_id,
                project,
                action,
            )
            .await?;
    }
    if input.action == "create" {
        let resource = Uuid::new_v4();
        // Keep reservation and its resource in one transaction; conflicts are never reassigned.
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,private,creator_id) VALUES($1,$2,$3,$4,'sandbox',false,$5)")
            .bind(resource).bind(input.organization_id).bind(project).bind(input.conversation_id).bind(input.actor_id).execute(&mut *tx).await?;
        let inserted=sqlx::query("INSERT INTO sandbox_access_bindings(tenant_id,sandbox_ref,org_id,project_id,conversation_id,resource_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT(tenant_id,sandbox_ref) DO NOTHING")
            .bind(tenant).bind(&input.sandbox_ref).bind(input.organization_id).bind(project).bind(input.conversation_id).bind(resource).bind(input.operation_id).execute(&mut *tx).await?;
        if inserted.rows_affected() == 0 {
            sqlx::query("DELETE FROM resources WHERE org_id=$1 AND id=$2")
                .bind(input.organization_id)
                .bind(resource)
                .execute(&mut *tx)
                .await?;
        }
    }
    let binding=sqlx::query("SELECT resource_id,project_id,conversation_id FROM sandbox_access_bindings WHERE tenant_id=$1 AND sandbox_ref=$2 AND org_id=$3")
        .bind(tenant).bind(&input.sandbox_ref).bind(input.organization_id).fetch_optional(&mut *tx).await?.ok_or(AppError::Forbidden)?;
    if binding.get::<Option<Uuid>, _>("project_id") != project
        || binding.get::<Uuid, _>("conversation_id") != input.conversation_id
    {
        return Err(AppError::Forbidden);
    }
    let resource: Uuid = binding.get("resource_id");
    authz
        .check_in_tx(
            &mut tx,
            input.actor_id,
            input.organization_id,
            resource,
            action,
        )
        .await?;
    let revision: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
        .bind(input.organization_id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(json!({"authorized":true,"resource_id":resource,"auth_revision":revision}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn service_credentials_are_required_and_cannot_be_duplicated() {
        let secret = "a".repeat(64);
        let mut headers = HeaderMap::new();
        assert!(verify_service(&headers, &secret).is_err());
        headers.insert("authorization", format!("Bearer {secret}").parse().unwrap());
        assert!(verify_service(&headers, &secret).is_ok());
        headers.append("authorization", "Bearer other".parse().unwrap());
        assert!(verify_service(&headers, &secret).is_err());
    }

    #[tokio::test]
    #[ignore = "requires TEST_DATABASE_URL; uses an isolated PostgreSQL schema"]
    async fn postgres_authority_binds_names_and_observes_revocation() -> anyhow::Result<()> {
        let database = std::env::var("TEST_DATABASE_URL")?;
        let admin = sqlx::PgPool::connect(&database).await?;
        let schema = format!("sandbox_access_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&admin)
            .await?;
        let search = format!("SET search_path TO {schema}");
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(5)
            .after_connect(move |connection, _| {
                let search = search.clone();
                Box::pin(async move {
                    sqlx::query(&search).execute(connection).await?;
                    Ok(())
                })
            })
            .connect(&database)
            .await?;
        let result = exercise(pool.clone()).await;
        pool.close().await;
        sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
            .execute(&admin)
            .await?;
        result
    }
    async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
        sqlx::migrate!().run(&pool).await?;
        let actor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Sandbox owner')")
            .bind(actor)
            .execute(&pool)
            .await?;
        let authz = std::sync::Arc::new(crate::authz::Authorization::new(pool.clone()).await?);
        let org = authz.bootstrap_org(actor).await?;
        let project = Uuid::new_v4();
        let conversation = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id) VALUES($1,$2,'Sandbox project','sandbox','tenant-a','backend-route')").bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3),($4,$2,$1,$1,'conversation',$3)").bind(project).bind(org).bind(actor).bind(conversation).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,project_id,creator_id,creation_operation,execution_tenant,execution_project) VALUES($1,$2,$3,$4,'test-create','tenant-a','backend-route')").bind(conversation).bind(org).bind(project).bind(actor).execute(&pool).await?;
        let secret = "f".repeat(64);
        let bound_secret = secret.clone();
        let bound_pool = pool.clone();
        let bound_authz = authz.clone();
        let app = Router::new().route(
            "/internal/sandbox/authorize",
            post(
                move |headers: HeaderMap, Json(input): Json<AuthorizationRequest>| {
                    let secret = bound_secret.clone();
                    let pool = bound_pool.clone();
                    let authz = bound_authz.clone();
                    async move {
                        verify_service(&headers, &secret)?;
                        authorize_request(&pool, &authz, "tenant-a", input)
                            .await
                            .map(Json)
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let server = tokio::spawn(async move { axum::serve(listener, app).await });
        let url = format!("http://{address}/internal/sandbox/authorize");
        let http = reqwest::Client::new();
        let mut request = json!({"tenant_id":"tenant-a","actor_id":actor,"organization_id":org,"conversation_id":conversation,"operation_id":Uuid::new_v4(),"backend_project":"backend-route","action":"create","sandbox_ref":"job"});
        assert_eq!(
            http.post(&url).json(&request).send().await?.status(),
            reqwest::StatusCode::UNAUTHORIZED
        );
        let response = http
            .post(&url)
            .bearer_auth(&secret)
            .json(&request)
            .send()
            .await?;
        assert_eq!(
            response.status(),
            reqwest::StatusCode::OK,
            "{}",
            response.text().await?
        );
        request["action"] = json!("execute");
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::OK
        );
        request["sandbox_ref"] = json!("unbound");
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN
        );
        request["sandbox_ref"] = json!("job");
        request["actor_id"] = json!(Uuid::new_v4());
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN,
            "a valid workload credential must not authorize another actor"
        );
        request["actor_id"] = json!(actor);
        request["tenant_id"] = json!("tenant-b");
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN
        );
        request["tenant_id"] = json!("tenant-a");
        request["backend_project"] = json!("forged");
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN
        );
        request["backend_project"] = json!("backend-route");
        sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
            .bind(org)
            .bind(actor)
            .execute(&pool)
            .await?;
        assert_eq!(
            http.post(&url)
                .bearer_auth(&secret)
                .json(&request)
                .send()
                .await?
                .status(),
            reqwest::StatusCode::FORBIDDEN,
            "membership revocation must affect next operation"
        );
        server.abort();
        Ok(())
    }
}
