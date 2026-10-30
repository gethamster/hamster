//! Startup modes against a real server. Requires TEST_DATABASE_URL.

use std::str::FromStr;

use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use studio_db::{Error, MIGRATOR, MigrateMode, test_util::TestSchema};
use uuid::Uuid;

/// An empty schema, unlike [`TestSchema`], which is already migrated.
async fn empty_schema() -> anyhow::Result<(PgPool, PgPool, String)> {
    let url = std::env::var("TEST_DATABASE_URL")?;
    let admin = PgPool::connect(&url).await?;
    let name = format!("studio_db_modes_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE SCHEMA {name}"))
        .execute(&admin)
        .await?;
    let pool = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(PgConnectOptions::from_str(&url)?.options([("search_path", name.as_str())]))
        .await?;
    Ok((admin, pool, name))
}

async fn drop_schema(admin: PgPool, pool: PgPool, name: String) -> anyhow::Result<()> {
    pool.close().await;
    sqlx::query(&format!("DROP SCHEMA {name} CASCADE"))
        .execute(&admin)
        .await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops isolated schemas"]
async fn verify_refuses_pending_then_accepts_after_migrate() -> anyhow::Result<()> {
    let (admin, pool, name) = empty_schema().await?;
    let all: Vec<i64> = MIGRATOR.iter().map(|migration| migration.version).collect();
    let outcome = async {
        assert_eq!(
            studio_db::pending(&pool).await?,
            all,
            "empty schema should be fully pending"
        );
        let refused = studio_db::prepare(&pool, MigrateMode::Verify).await;
        assert!(
            matches!(&refused, Err(Error::Pending(versions)) if *versions == all),
            "verify must refuse pending migrations, got {refused:?}"
        );
        studio_db::prepare(&pool, MigrateMode::Auto).await?;
        assert!(studio_db::pending(&pool).await?.is_empty());
        studio_db::prepare(&pool, MigrateMode::Verify).await?;
        anyhow::Ok(())
    }
    .await;
    drop_schema(admin, pool, name).await?;
    outcome
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops isolated schemas"]
async fn rejects_unrecognized_migration_history() -> anyhow::Result<()> {
    let schema = TestSchema::create("studio_db_predating", 2).await?;
    let pool = schema.pool();
    let outcome = async {
        // An invented row is not evidence of a recognized historical installation.
        sqlx::query(
            "INSERT INTO _sqlx_migrations(version,description,success,checksum,execution_time) \
             VALUES (44,'team workspace idle',true,'\\x00'::bytea,0)",
        )
        .execute(&pool)
        .await?;
        for result in [
            studio_db::migrate(&pool).await,
            studio_db::prepare(&pool, MigrateMode::Verify).await,
        ] {
            assert!(
                matches!(
                    &result,
                    Err(Error::Migrate(sqlx::migrate::MigrateError::VersionMissing(
                        44
                    )))
                ),
                "expected an unsupported history error, got {result:?}"
            );
        }
        anyhow::Ok(())
    }
    .await;
    schema.drop().await?;
    outcome
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops isolated schemas"]
async fn isolated_schemas_do_not_share_state() -> anyhow::Result<()> {
    let first = TestSchema::create("studio_db_isolation", 2).await?;
    let second = TestSchema::create("studio_db_isolation", 2).await?;
    let outcome = async {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Only in first')")
            .bind(Uuid::new_v4())
            .execute(&first.pool())
            .await?;
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
            .fetch_one(&second.pool())
            .await?;
        assert_eq!(count, 0, "{} leaked into {}", first.name(), second.name());
        anyhow::Ok(())
    }
    .await;
    first.drop().await?;
    second.drop().await?;
    outcome
}
