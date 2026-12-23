//! Isolated, migrated PostgreSQL schemas for database tests.
//!
//! Each schema gets a unique name on the server in `TEST_DATABASE_URL`, its own `search_path`
//! and its own `_sqlx_migrations`, so tests run concurrently and leave nothing behind.

use std::future::Future;
use std::str::FromStr;
use std::time::Duration;

use anyhow::Context;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// A migrated schema that exists until [`TestSchema::drop`].
pub struct TestSchema {
    admin: PgPool,
    pool: PgPool,
    name: String,
    options: PgConnectOptions,
}

impl TestSchema {
    /// Creates and migrates `<prefix>_<uuid>` on `TEST_DATABASE_URL`.
    pub async fn create(prefix: &str, max_connections: u32) -> anyhow::Result<Self> {
        let schema = Self::empty(prefix, max_connections).await?;
        Self::migrated(schema).await
    }

    /// Creates and migrates an isolated schema on an explicit test server.
    pub async fn create_at(prefix: &str, max_connections: u32, url: &str) -> anyhow::Result<Self> {
        let schema = Self::empty_at(prefix, max_connections, url).await?;
        Self::migrated(schema).await
    }

    async fn migrated(schema: Self) -> anyhow::Result<Self> {
        if let Err(error) = crate::migrate(&schema.pool).await {
            schema.drop().await?;
            return Err(error.into());
        }
        Ok(schema)
    }

    /// Creates an isolated empty schema for testing historical installations.
    pub async fn empty(prefix: &str, max_connections: u32) -> anyhow::Result<Self> {
        let url = std::env::var("TEST_DATABASE_URL").context("TEST_DATABASE_URL is not set")?;
        Self::empty_at(prefix, max_connections, &url).await
    }

    /// Creates an isolated schema on the explicitly supplied test server.
    pub async fn empty_at(prefix: &str, max_connections: u32, url: &str) -> anyhow::Result<Self> {
        let admin = PgPool::connect(url).await?;
        let name = format!("{prefix}_{}", Uuid::new_v4().simple());
        sqlx::query(&format!("CREATE SCHEMA {name}"))
            .execute(&admin)
            .await?;
        let options = PgConnectOptions::from_str(url)?.options([("search_path", name.as_str())]);
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .connect_with(options.clone())
            .await?;
        Ok(Self {
            admin,
            pool,
            name,
            options,
        })
    }

    pub fn pool(&self) -> PgPool {
        self.pool.clone()
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Connection options bound to this schema, for tests that open their own pools.
    pub fn options(&self) -> PgConnectOptions {
        self.options.clone()
    }

    pub async fn drop(self) -> anyhow::Result<()> {
        self.pool.close().await;
        sqlx::query(&format!("DROP SCHEMA {} CASCADE", self.name))
            .execute(&self.admin)
            .await?;
        self.admin.close().await;
        Ok(())
    }
}

/// Runs `exercise` against a fresh migrated schema, then drops it whatever the outcome.
///
/// The exercise is bounded by `TEST_SCHEMA_TIMEOUT_SECS` (default 120s) so a deadlocked
/// test fails instead of hanging the suite.
pub async fn isolated<F, Fut>(prefix: &str, exercise: F) -> anyhow::Result<()>
where
    F: FnOnce(PgPool) -> Fut,
    Fut: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    let schema = TestSchema::create(prefix, 10).await?;
    let timeout = std::env::var("TEST_SCHEMA_TIMEOUT_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .map_or(DEFAULT_TIMEOUT, Duration::from_secs);
    let mut task = tokio::spawn(exercise(schema.pool()));
    let result = match tokio::time::timeout(timeout, &mut task).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Err(anyhow::anyhow!("{prefix} exercise failed: {error}")),
        Err(_) => {
            task.abort();
            let _ = task.await;
            Err(anyhow::anyhow!("{prefix} exceeded its {timeout:?} timeout"))
        }
    };
    let cleanup = schema.drop().await;
    result.and(cleanup)
}

/// The organization's access-rule revision and how many invalidations were written with it.
/// An access change moves both by one; anything else leaves them.
pub async fn access_rules(pool: &PgPool, org: Uuid) -> anyhow::Result<(i64, i64)> {
    let rules = "SELECT auth_revision,(SELECT count(*) FROM authz_invalidation_outbox \
        WHERE org_id=o.id) FROM organizations o WHERE id=$1";
    Ok(sqlx::query_as(rules).bind(org).fetch_one(pool).await?)
}
