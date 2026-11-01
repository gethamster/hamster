//! Upgrade the actual hosted history without changing its historical receipts.
use std::borrow::Cow;

use sqlx::migrate::Migrator;
use studio_db::test_util::TestSchema;
use uuid::Uuid;

static HOSTED: Migrator = sqlx::migrate!("./hosted_migrations");

async fn shape(schema: &TestSchema) -> anyhow::Result<Vec<String>> {
    let rows: Vec<String> = sqlx::query_scalar(include_str!("schema_shape.sql"))
        .fetch_all(&schema.pool())
        .await?;
    let mut rows: Vec<_> = rows
        .into_iter()
        .map(|row| {
            let row = row.replace(schema.name(), "SCHEMA");
            if [
                "intelligence_organization_outbound_connections_actor_ids_check",
                "intelligence_organization_outbound_connections_audience_check",
                "intelligence_skill_revisions_roles_check",
            ]
            .iter()
            .any(|name| row.contains(name))
            {
                row.replace(['(', ')'], "")
            } else {
                row
            }
        })
        .collect();
    rows.sort();
    Ok(rows)
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn hosted_upgrade_preserves_identity_sessions_and_receipts() -> anyhow::Result<()> {
    let schema = TestSchema::empty("studio_db_hosted", 2).await?;
    let pool = schema.pool();
    let outcome = async {
        Migrator {
            migrations: Cow::Owned(HOSTED.iter().filter(|m| m.version <= 29).cloned().collect()),
            ..Migrator::DEFAULT
        }
        .run(&pool)
        .await?;
        let user = Uuid::new_v4();
        let identity = Uuid::new_v4();
        let session = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Retained hosted member')")
            .bind(user).execute(&pool).await?;
        sqlx::query("INSERT INTO external_identities(id,user_id,issuer,subject) VALUES($1,$2,'https://accounts.google.com','retained-subject')")
            .bind(identity).bind(user).execute(&pool).await?;
        sqlx::query("INSERT INTO browser_sessions(id,user_id,session_hash,csrf_token,login_kind,expires_at,identity_id) VALUES($1,$2,'retained-session','retained-csrf','oidc',now()+interval '1 hour',$3)")
            .bind(session).bind(user).bind(identity).execute(&pool).await?;
        let before: Vec<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT version,checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool).await?;
        studio_db::migrate(&pool).await?;
        studio_db::migrate(&pool).await?;
        studio_db::prepare(&pool, studio_db::MigrateMode::Verify).await?;
        let after: Vec<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT version,checksum FROM _sqlx_migrations WHERE version<=29 ORDER BY version")
            .fetch_all(&pool).await?;
        assert_eq!(before, after);
        let retained: (Uuid, String, Uuid) = sqlx::query_as(
            "SELECT s.user_id,s.login_kind,s.identity_id FROM browser_sessions s WHERE s.id=$1")
            .bind(session).fetch_one(&pool).await?;
        assert_eq!(retained, (user, "oidc".into(), identity));
        let administrators: i64 = sqlx::query_scalar("SELECT count(*) FROM identity_administrators")
            .fetch_one(&pool).await?;
        assert_eq!(administrators, 0, "upgrades cannot invent installation authority");
        let model_table: Option<String> = sqlx::query_scalar("SELECT to_regclass('model_call_permits')::text")
            .fetch_one(&pool).await?;
        assert!(model_table.is_some());
        let fresh = TestSchema::create("studio_db_hosted_fresh", 2).await?;
        let expected = shape(&fresh).await?;
        let actual = shape(&schema).await?;
        fresh.drop().await?;
        let missing: Vec<_> = expected.iter().filter(|row| !actual.contains(row)).collect();
        let extra: Vec<_> = actual.iter().filter(|row| !expected.contains(row)).collect();
        assert!(missing.is_empty() && extra.is_empty(), "missing={missing:#?}\nextra={extra:#?}");
        anyhow::Ok(())
    }.await;
    schema.drop().await?;
    outcome
}
