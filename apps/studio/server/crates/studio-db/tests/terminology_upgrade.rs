//! Source terminology can advance without losing applied receipts or guard behavior.

use std::borrow::Cow;

use sqlx::migrate::Migrator;
use studio_db::test_util::TestSchema;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn previous_source_receipt_upgrades_and_renames_the_existing_guard() -> anyhow::Result<()> {
    let schema = TestSchema::empty("studio_db_terminology", 2).await?;
    let pool = schema.pool();
    let result = async {
        Migrator {
            migrations: Cow::Owned(studio_db::MIGRATOR.iter().filter(|m| m.version < 64).cloned().collect()),
            ..Migrator::DEFAULT
        }.run(&pool).await?;
        let record = include_str!("../migration_revisions.csv").lines()
            .find(|line| line.starts_with("migrations/0001_baseline.sql,")).unwrap();
        let checksum: Vec<u8> = record.split(',').nth(1).unwrap().as_bytes().as_chunks::<2>().0.iter()
            .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(),16).unwrap()).collect();
        sqlx::query("UPDATE _sqlx_migrations SET checksum=$1 WHERE version=1")
            .bind(&checksum).execute(&pool).await?;
        let body: String = sqlx::query_scalar("SELECT prosrc FROM pg_proc WHERE pronamespace=current_schema()::regnamespace AND proname='studio_security_parent_guard'")
            .fetch_one(&pool).await?;
        sqlx::query("ALTER FUNCTION studio_security_parent_guard() RENAME TO previous_parent_guard")
            .execute(&pool).await?;
        studio_db::migrate(&pool).await?;
        studio_db::migrate(&pool).await?;
        studio_db::prepare(&pool,studio_db::MigrateMode::Verify).await?;
        let after: Vec<u8> = sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version=1")
            .fetch_one(&pool).await?;
        assert_eq!(after,checksum,"applied source receipt must not be replaced");
        let active: Vec<(String,String)> = sqlx::query_as("SELECT p.proname,p.prosrc FROM pg_trigger t JOIN pg_class c ON c.oid=t.tgrelid JOIN pg_proc p ON p.oid=t.tgfoid WHERE c.relnamespace=current_schema()::regnamespace AND t.tgname IN ('resources_security_parent_guard','business_units_security_parent_guard') ORDER BY t.tgname")
            .fetch_all(&pool).await?;
        assert_eq!(active,vec![("studio_security_parent_guard".into(),body.clone()),("studio_security_parent_guard".into(),body)]);
        anyhow::Ok(())
    }.await;
    schema.drop().await?;
    result
}
