//! Organization API keys live only in scoped OpenShell providers.
use super::*;
use sqlx::Row;

pub(crate) const PROVIDERS: [&str; 2] = ["openrouter.chat", "tuara.chat"];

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

/// Recheck the administrator behind each selected connection before placement.
#[cfg(test)]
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
