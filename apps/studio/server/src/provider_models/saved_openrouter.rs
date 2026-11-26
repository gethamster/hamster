//! The OpenRouter key a team saved in Settings > Providers, for Jev decisions. Studio sends it
//! to the model broker as the team's own key (`x-openrouter-key`), so the broker calls
//! OpenRouter with it and does not check or charge credits. The key stays in the OpenShell
//! provider registry; Studio exports it through the credential relay for each decision and
//! never stores it.
use system_sandbox_credential_relay::{Config, Primary, Source};
use uuid::Uuid;
use zeroize::Zeroizing;

const KEY: &str = "OPENROUTER_API_KEY";
const EXPORT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// The registry name of the connection a decision for `org` uses: the organization's own
/// active OpenRouter connection, else the instance's. A selected connection comes first, then
/// the most recently changed one.
pub(crate) async fn connection_name(
    pool: &sqlx::PgPool,
    tenant: &str,
    org: Uuid,
) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT provider_name FROM provider_connections
         WHERE tenant_id=$1 AND library_id='openrouter' AND state='active'
           AND ((scope='organization' AND org_id=$2) OR scope='instance')
         ORDER BY scope='organization' DESC, selected DESC, updated_at DESC, id
         LIMIT 1",
    )
    .bind(tenant)
    .bind(org)
    .fetch_optional(pool)
    .await
}

/// The saved key for `org`'s decisions. `Ok(None)` when no connection is saved or this Studio
/// has no credential relay (local dev); an error when a saved connection cannot be exported.
pub(crate) async fn key(
    pool: &sqlx::PgPool,
    org: Uuid,
) -> anyhow::Result<Option<Zeroizing<String>>> {
    let Ok(tenant) = studio_core::env::var("STUDIO_SANDBOX_ACCESS_TENANT") else {
        return Ok(None);
    };
    let Some(name) = connection_name(pool, &tenant, org).await? else {
        return Ok(None);
    };
    if studio_core::env::var("STUDIO_PROVIDER_CREDENTIALS_CONFIG").is_err() {
        return Ok(None);
    }
    export_named(&tenant, &name).await.map(Some)
}

/// The key of the connection the Decisions job chose, by its registry name. Unlike `key`, a
/// missing relay is an error: a team that chose its own key must never be billed on the
/// platform key instead.
pub(crate) async fn export_named(tenant: &str, name: &str) -> anyhow::Result<Zeroizing<String>> {
    let path = studio_core::env::var("STUDIO_PROVIDER_CREDENTIALS_CONFIG")
        .map_err(|_| anyhow::anyhow!("this Studio has no credential relay"))?;
    let config: Config = serde_json::from_slice(&tokio::fs::read(path).await?)?;
    let primary = tokio::time::timeout(EXPORT_TIMEOUT, Primary::connect(&config)).await??;
    export(
        &primary,
        tenant,
        name,
        config.minimum_remaining_lifetime_seconds,
    )
    .await
}

/// Exports one connection's key, bounded in time and size. Errors never carry the key.
async fn export(
    source: &dyn Source,
    tenant: &str,
    name: &str,
    lifetime: u64,
) -> anyhow::Result<Zeroizing<String>> {
    let mut values = tokio::time::timeout(
        EXPORT_TIMEOUT,
        source.resolve(tenant, name, &[KEY.to_owned()], lifetime),
    )
    .await
    .map_err(|_| anyhow::anyhow!("the credential relay did not answer in time"))?
    .map_err(|status| anyhow::anyhow!("the credential relay refused: {}", status.code()))?;
    let value = values
        .remove(KEY)
        .ok_or_else(|| anyhow::anyhow!("the connection has no OpenRouter key"))?;
    anyhow::ensure!(
        !value.value.is_empty() && value.value.len() <= 8192,
        "the connection's OpenRouter key is not usable"
    );
    Ok(Zeroizing::new(value.value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use system_sandbox_credential_relay::proto::openshell::v1::ProviderCredentialValue;

    struct Fixed(Option<&'static str>);
    #[async_trait::async_trait]
    impl Source for Fixed {
        async fn resolve(
            &self,
            workspace: &str,
            provider: &str,
            keys: &[String],
            _: u64,
        ) -> Result<std::collections::HashMap<String, ProviderCredentialValue>, tonic::Status>
        {
            assert_eq!((workspace, provider), ("tenant-a", "openrouter-1"));
            assert_eq!(keys, &[KEY]);
            Ok(self
                .0
                .map(|v| {
                    (
                        KEY.to_owned(),
                        ProviderCredentialValue {
                            value: v.into(),
                            expiration_time: None,
                        },
                    )
                })
                .into_iter()
                .collect())
        }
    }

    #[tokio::test]
    async fn the_saved_key_is_exported_and_an_empty_or_missing_one_is_refused() {
        let key = export(&Fixed(Some("sk-or-saved")), "tenant-a", "openrouter-1", 300)
            .await
            .unwrap();
        assert_eq!(key.as_str(), "sk-or-saved");
        for missing in [Fixed(Some("")), Fixed(None)] {
            let error = export(&missing, "tenant-a", "openrouter-1", 300)
                .await
                .unwrap_err()
                .to_string();
            assert!(!error.contains("sk-or"), "{error}");
        }
    }

    #[tokio::test]
    #[ignore = "requires isolated TEST_DATABASE_URL"]
    async fn postgres_the_organizations_own_connection_comes_before_the_instances()
    -> anyhow::Result<()> {
        let scratch = studio_db::test_util::TestSchema::create("saved_openrouter", 4).await?;
        let result = pick(&scratch.pool()).await;
        scratch.drop().await?;
        result
    }

    async fn pick(pool: &sqlx::PgPool) -> anyhow::Result<()> {
        studio_db::migrate(pool).await?;
        let (org, other, user) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Member')")
            .bind(user)
            .execute(pool)
            .await?;
        for id in [org, other] {
            sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Team',$2)")
                .bind(id)
                .bind(format!("team-{}", id.simple()))
                .execute(pool)
                .await?;
        }
        let add = async |scope: &str,
                         owner: Option<Uuid>,
                         org: Option<Uuid>,
                         state: &str,
                         name: &str| {
            sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,owner_user_id,org_id,label,provider_name,profile_name,state) VALUES($1,'tenant-a','openrouter','api-key','openrouter',$2,$3,$4,'OpenRouter',$5,$5,$6)")
                .bind(Uuid::new_v4()).bind(scope).bind(owner).bind(org).bind(name).bind(state)
                .execute(pool).await
        };
        assert_eq!(connection_name(pool, "tenant-a", org).await?, None);
        // A member's personal key is never used for the organization's decisions.
        add("personal", Some(user), None, "active", "personal").await?;
        assert_eq!(connection_name(pool, "tenant-a", org).await?, None);
        add("instance", None, None, "active", "instance").await?;
        assert_eq!(
            connection_name(pool, "tenant-a", org).await?.as_deref(),
            Some("instance")
        );
        add("organization", None, Some(other), "active", "other-org").await?;
        add("organization", None, Some(org), "revoked", "revoked").await?;
        assert_eq!(
            connection_name(pool, "tenant-a", org).await?.as_deref(),
            Some("instance")
        );
        add("organization", None, Some(org), "active", "own").await?;
        assert_eq!(
            connection_name(pool, "tenant-a", org).await?.as_deref(),
            Some("own")
        );
        assert_eq!(connection_name(pool, "tenant-b", org).await?, None);
        Ok(())
    }
}
