//! Organization API keys live only in scoped OpenShell providers.
use super::*;
use sqlx::Row;
use studio_identity::sandbox_access::SandboxAccess;

pub(crate) const PROVIDERS: [&str; 2] = ["openrouter.chat", "tuara.chat"];

// Provider RPCs call back into this Studio pool. Admit one mutation before
// acquiring a connection, leaving capacity for that independent authorization.
static MUTATIONS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

pub(super) async fn mutation_guard() -> AppResult<tokio::sync::SemaphorePermit<'static>> {
    MUTATIONS
        .acquire()
        .await
        .map_err(|_| AppError::Unavailable("Model connections are unavailable.".into()))
}

fn profile(provider: &str) -> AppResult<(&'static str, &'static str)> {
    match provider {
        "openrouter.chat" => Ok(("openrouter", "OPENROUTER_API_KEY")),
        "tuara.chat" => Ok(("tuara", "TUARA_API_KEY")),
        _ => Err(AppError::Forbidden),
    }
}

pub(crate) fn provider_name(provider: &str, id: Uuid) -> AppResult<String> {
    let (profile, _) = profile(provider)?;
    Ok(format!("{profile}-{}", id.simple()))
}

fn access() -> AppResult<SandboxAccess> {
    SandboxAccess::from_env()
        .ok_or_else(|| AppError::Unavailable("Model connections are unavailable.".into()))
}

pub(super) async fn create(
    state: &AppState,
    actor: Uuid,
    org: Uuid,
    args: &Value,
) -> AppResult<Value> {
    let provider = text(args, "provider", 128)?;
    let (profile, credential) = profile(provider)?;
    let key = text(args, "apiKey", 4096)?;
    if key
        .bytes()
        .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err(AppError::Invalid("Enter a valid API key.".into()));
    }
    let label = text(args, "label", 120)?.trim();
    if label.is_empty() {
        return Err(AppError::Invalid("Enter a connection name.".into()));
    }
    let id = id(args, "operationId")?;
    let name = provider_name(provider, id)?;
    let tenant =
        studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT").map_err(|_| AppError::Forbidden)?;
    let access = access()?;
    let _mutation = mutation_guard().await?;
    let mut tx = state.pool.begin().await?;
    connections::admin(state, &mut tx, actor, org).await?;
    // Commit the intent so sandbox access can independently authorize the callback.
    sqlx::query("INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,authorized_by,provider_binding) VALUES($1,$2,$3,$4,'customer',$5,$6,$7) ON CONFLICT(id) DO NOTHING")
        .bind(id).bind(org).bind(&tenant).bind(provider).bind(label).bind(actor)
        .bind(json!({"kind":"openshell","providerName":name})).execute(&mut *tx).await?;
    tx.commit().await?;
    let mut tx = state.pool.begin().await?;
    // Hold only the connection row across the RPC. The independent callback
    // rechecks the administrator under the organization's authorization lock.
    let row = sqlx::query("SELECT * FROM model_connections WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    if row.get::<Uuid, _>("org_id") != org
        || row.get::<String, _>("tenant_id") != tenant
        || row.get::<String, _>("provider") != provider
        || row.get::<String, _>("label") != label
        || row.get::<Option<Uuid>, _>("authorized_by") != Some(actor)
        || row.get::<String, _>("state") == "revoked"
    {
        return Err(AppError::Conflict(
            "Connection operation identity was reused.".into(),
        ));
    }
    if row.get::<String, _>("state") == "pending" {
        access
            .save(&name, profile, credential, key, actor, org)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "OpenShell model provider save failed");
                AppError::Unavailable("Could not save the provider. Retry this connection.".into())
            })?;
        sqlx::query("UPDATE model_connections SET state='active',updated_at=now() WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    let row = sqlx::query("SELECT * FROM model_connections WHERE id=$1")
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(connections::projection(&row))
}

pub(super) async fn revoke(
    state: &AppState,
    provider: &str,
    id: Uuid,
    actor: Uuid,
    org: Uuid,
    revision: i64,
) -> AppResult<Value> {
    let mut tx = state.pool.begin().await?;
    let row = sqlx::query("SELECT * FROM model_connections WHERE id=$1 AND org_id=$2 FOR UPDATE")
        .bind(id)
        .bind(org)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(AppError::NotFound)?;
    if row.get::<i64, _>("revision") != revision || row.get::<String, _>("provider") != provider {
        return Err(AppError::Conflict("Reload the changed connection.".into()));
    }
    access()?
        .delete(&provider_name(provider, id)?, actor, org)
        .await
        .map_err(|error| {
            tracing::warn!(%error, "OpenShell model provider revocation failed");
            AppError::Unavailable("Could not revoke the provider. Retry revocation.".into())
        })?;
    let row = sqlx::query("UPDATE model_connections SET state='revoked',is_default=false,revision=revision+CASE WHEN state='revoked' THEN 0 ELSE 1 END,updated_at=now() WHERE id=$1 RETURNING *")
        .bind(id).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(connections::projection(&row))
}

/// Recheck the administrator behind each selected connection before placement.
pub(crate) async fn selected(pool: &sqlx::PgPool, org: Uuid) -> AppResult<Vec<String>> {
    let rows = sqlx::query("SELECT id,provider,authorized_by FROM model_connections WHERE org_id=$1 AND provider IN ('openrouter.chat','tuara.chat') AND state='active' AND is_default ORDER BY provider")
        .bind(org).fetch_all(pool).await?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let authz = crate::authz::Authorization::new(pool.clone()).await?;
    let mut names = Vec::new();
    for row in rows {
        let Some(actor) = row.get::<Option<Uuid>, _>("authorized_by") else {
            continue;
        };
        let mut tx = pool.begin().await?;
        match authz
            .check_in_tx(&mut tx, actor, org, org, "manage_org")
            .await
        {
            Ok(()) => names.push(provider_name(
                &row.get::<String, _>("provider"),
                row.get("id"),
            )?),
            Err(AppError::Forbidden) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(names)
}

pub(crate) async fn authorize_credential(
    pool: &sqlx::PgPool,
    tenant: &str,
    actor: Uuid,
    org: Uuid,
    name: &str,
) -> AppResult<()> {
    let rows = sqlx::query("SELECT id,provider FROM model_connections WHERE org_id=$1 AND tenant_id=$2 AND provider IN ('openrouter.chat','tuara.chat')")
        .bind(org).bind(tenant).fetch_all(pool).await?;
    if !rows.iter().any(|row| {
        provider_name(&row.get::<String, _>("provider"), row.get("id"))
            .is_ok_and(|expected| expected == name)
    }) {
        return Err(AppError::Forbidden);
    }
    let authz = crate::authz::Authorization::new(pool.clone()).await?;
    let mut tx = pool.begin().await?;
    authz
        .for_callback_reads()
        .check_in_tx(&mut tx, actor, org, org, "manage_org")
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_connections_bind_provider_names_and_current_admin_authority()
    -> anyhow::Result<()> {
        let scratch = studio_db::test_util::TestSchema::create("router_providers", 6).await?;
        let pool = scratch.pool();
        let result = exercise(&pool).await;
        scratch.drop().await?;
        result
    }

    async fn exercise(pool: &sqlx::PgPool) -> anyhow::Result<()> {
        studio_db::migrate(pool).await?;
        let actor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Provider administrator')")
            .bind(actor)
            .execute(pool)
            .await?;
        let authz = crate::authz::Authorization::new(pool.clone()).await?;
        let org = authz.bootstrap_org(actor).await?;
        for provider in PROVIDERS {
            let id = Uuid::new_v4();
            let name = provider_name(provider, id)?;
            sqlx::query("INSERT INTO model_connections(id,org_id,tenant_id,provider,ownership,label,authorized_by,provider_binding,state,is_default) VALUES($1,$2,'tenant-fixture',$3,'customer','Router',$4,$5,'active',true)")
                .bind(id).bind(org).bind(provider).bind(actor)
                .bind(json!({"kind":"openshell","providerName":name})).execute(pool).await?;
            assert!(selected(pool, org).await?.contains(&name));
            authorize_credential(pool, "tenant-fixture", actor, org, &name).await?;
            assert!(
                authorize_credential(pool, "other-tenant", actor, org, &name)
                    .await
                    .is_err()
            );
            assert!(
                authorize_credential(pool, "tenant-fixture", actor, Uuid::new_v4(), &name)
                    .await
                    .is_err()
            );
            for binding in [
                json!({}),
                json!({"kind":"openshell","providerName":"another-connection"}),
            ] {
                assert!(
                    sqlx::query("UPDATE model_connections SET provider_binding=$2 WHERE id=$1")
                        .bind(id)
                        .bind(binding)
                        .execute(pool)
                        .await
                        .is_err()
                );
            }
            sqlx::query(
                "UPDATE model_connections SET state='revoked',is_default=false WHERE id=$1",
            )
            .bind(id)
            .execute(pool)
            .await?;
            assert!(!selected(pool, org).await?.contains(&name));
            sqlx::query("UPDATE model_connections SET state='active',is_default=true WHERE id=$1")
                .bind(id)
                .execute(pool)
                .await?;
        }
        assert_eq!(selected(pool, org).await?.len(), 2);
        sqlx::query("UPDATE memberships SET active=false WHERE org_id=$1 AND user_id=$2")
            .bind(org)
            .bind(actor)
            .execute(pool)
            .await?;
        assert!(selected(pool, org).await?.is_empty());
        Ok(())
    }
}
