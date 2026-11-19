//! Real SQLx history upgrades; no migration ledger entries are invented or replaced.

use std::borrow::Cow;

use sqlx::migrate::Migrator;
use studio_db::test_util::TestSchema;
use uuid::Uuid;

static LEGACY: Migrator = sqlx::migrate!("./legacy_migrations");

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops isolated schemas"]
async fn dedicated_identity_extends_released_history_without_replacing_credentials()
-> anyhow::Result<()> {
    let schema = TestSchema::empty("studio_db_legacy_identity", 2).await?;
    let pool = schema.pool();
    let outcome = async {
        through(52).run(&pool).await?;
        let user = Uuid::new_v4();
        let org = Uuid::new_v4();
        let hash = "$argon2id$retained-upgrade-fixture";
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Retained identity')")
            .bind(user).execute(&pool).await?;
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Retained identity org','identity-upgrade')")
            .bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org).bind(user).execute(&pool).await?;
        // Every release writes the organization's own resource row with the organization.
        sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
            .bind(org).bind(user).execute(&pool).await?;
        sqlx::query("INSERT INTO local_credentials(user_id,username,password_hash) VALUES($1,'retained.identity',$2)")
            .bind(user).bind(hash).execute(&pool).await?;
        sqlx::query("INSERT INTO local_auth_grants(user_id,org_id) VALUES($1,$2)")
            .bind(user).bind(org).execute(&pool).await?;
        let before: Vec<(i64, Vec<u8>)> = sqlx::query_as("SELECT version,checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool).await?;
        studio_db::migrate(&pool).await?;
        studio_db::migrate(&pool).await?;
        studio_db::prepare(&pool, studio_db::MigrateMode::Verify).await?;
        let after: Vec<(i64, Vec<u8>)> = sqlx::query_as("SELECT version,checksum FROM _sqlx_migrations WHERE version<=52 ORDER BY version")
            .fetch_all(&pool).await?;
        assert_eq!(before, after, "released SQLx receipts must remain unchanged");
        let retained: (Uuid, String, bool, bool) = sqlx::query_as("SELECT c.user_id,c.password_hash,c.active,g.active FROM local_credentials c JOIN local_auth_grants g USING(user_id) WHERE c.user_id=$1 AND g.org_id=$2")
            .bind(user).bind(org).fetch_one(&pool).await?;
        assert_eq!(retained, (user, hash.into(), true, true));
        let identity_tables: (i64, i64) = sqlx::query_as("SELECT (SELECT count(*) FROM external_identities),(SELECT count(*) FROM identity_administrators)")
            .fetch_one(&pool).await?;
        assert_eq!(identity_tables, (0, 0), "migration must not silently link accounts or grant installation authority");
        let common: i64 = sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE version IN (56,57) AND success")
            .fetch_one(&pool).await?;
        assert_eq!(common, 2, "legacy installations need both common identity migrations");
        let authorized: bool = sqlx::query_scalar("SELECT authz_member_valid($1,$2)")
            .bind(org).bind(user).fetch_one(&pool).await?;
        assert!(authorized, "retained membership and grants must remain valid");
        anyhow::Ok(())
    }.await;
    schema.drop().await?;
    outcome
}

fn through(version: i64) -> Migrator {
    Migrator {
        migrations: Cow::Owned(
            LEGACY
                .iter()
                .filter(|m| m.version <= version)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops isolated schemas"]
async fn legacy_upgrade_retains_rows_checksums_and_is_repeatable() -> anyhow::Result<()> {
    let schema = TestSchema::empty("studio_db_legacy", 2).await?;
    let pool = schema.pool();
    let outcome = async {
        through(33).run(&pool).await?;
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Retained operator')")
            .bind(id).execute(&pool).await?;
        let org = Uuid::new_v4();
        let conversation = Uuid::new_v4();
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Retained organization','retained')")
            .bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
            .bind(org).bind(id).execute(&pool).await?;
        // Every release writes the organization's own resource row with the organization.
        sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$1,'organization',$2)")
            .bind(org).bind(id).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$2,'conversation',$3)")
            .bind(conversation).bind(org).bind(id).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation,adam_session_id,runtime_url,application_id,application_revision) VALUES($1,$2,$3,'retained','retained-harness-session','http://127.0.0.1:17316/','system-agent','retained-revision')")
            .bind(conversation).bind(org).bind(id).execute(&pool).await?;
        let before: Vec<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT version,checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool).await?;
        studio_db::migrate(&pool).await?;
        studio_db::migrate(&pool).await?;
        studio_db::prepare(&pool, studio_db::MigrateMode::Verify).await?;
        let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id=$1")
            .bind(id).fetch_one(&pool).await?;
        assert_eq!(name, "Retained operator");
        let after: Vec<(i64, Vec<u8>)> = sqlx::query_as(
            "SELECT version,checksum FROM _sqlx_migrations WHERE version<=33 ORDER BY version")
            .fetch_all(&pool).await?;
        assert_eq!(before, after, "historical migration receipts must remain byte-identical");
        let retained: (String,String,String,String) = sqlx::query_as(
            "SELECT c.harness_session_id,c.runtime_url,c.application_revision,s.harness_session_id FROM agent_conversations c JOIN conversation_sessions s ON s.conversation_id=c.id AND s.generation=1 WHERE c.id=$1")
            .bind(conversation).fetch_one(&pool).await?;
        assert_eq!(retained, ("retained-harness-session".into(),"http://127.0.0.1:17316/".into(),"retained-revision".into(),"retained-harness-session".into()));
        let member: bool = sqlx::query_scalar("SELECT active FROM memberships WHERE org_id=$1 AND user_id=$2")
            .bind(org).bind(id).fetch_one(&pool).await?;
        assert!(member, "the upgrade must preserve existing membership");
        anyhow::Ok(())
    }.await;
    schema.drop().await?;
    outcome
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops isolated schemas"]
async fn failed_transaction_can_resume_after_fixture_repair() -> anyhow::Result<()> {
    let schema = TestSchema::empty("studio_db_failed_upgrade", 2).await?;
    let pool = schema.pool();
    let outcome = async {
        through(46).run(&pool).await?;
        // The backfill fails after CREATE TABLE. Its DDL and receipt must roll back.
        let actor = Uuid::new_v4();
        let org = Uuid::new_v4();
        let conversation = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Retained user')")
            .bind(actor).execute(&pool).await?;
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Retained org','retained')")
            .bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,kind,creator_id) VALUES($1,$2,'conversation',$3)")
            .bind(conversation).bind(org).bind(actor).execute(&pool).await?;
        sqlx::query("INSERT INTO agent_conversations(id,org_id,creator_id,creation_operation,harness_session_id) VALUES($1,$2,$3,'retained',$4)")
            .bind(conversation).bind(org).bind(actor).bind("x".repeat(257)).execute(&pool).await?;
        assert!(studio_db::migrate(&pool).await.is_err());
        let table: Option<String> = sqlx::query_scalar("SELECT to_regclass('conversation_sessions')::text")
            .fetch_one(&pool).await?;
        assert_eq!(table,None,"failed migration DDL must roll back atomically");
        let receipt: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version=47)")
            .fetch_one(&pool).await?;
        assert!(!receipt,"failed migration cannot acquire a success receipt");
        sqlx::query("UPDATE agent_conversations SET harness_session_id='repaired-fixture' WHERE id=$1")
            .bind(conversation).execute(&pool).await?;
        studio_db::migrate(&pool).await?;
        studio_db::prepare(&pool,studio_db::MigrateMode::Verify).await?;
        anyhow::Ok(())
    }.await;
    schema.drop().await?;
    outcome
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops isolated schemas"]
async fn checksum_and_dirty_history_are_not_baselined() -> anyhow::Result<()> {
    use sqlx::migrate::MigrateError;
    let schema = TestSchema::empty("studio_db_bad_history", 2).await?;
    let pool = schema.pool();
    let outcome = async {
        through(33).run(&pool).await?;
        sqlx::query("UPDATE _sqlx_migrations SET success=false WHERE version=33")
            .execute(&pool)
            .await?;
        assert!(matches!(
            studio_db::migrate(&pool).await,
            Err(studio_db::Error::Migrate(MigrateError::Dirty(33)))
        ));
        sqlx::query(
            "UPDATE _sqlx_migrations SET success=true,checksum='\\x00'::bytea WHERE version=33",
        )
        .execute(&pool)
        .await?;
        assert!(matches!(
            studio_db::migrate(&pool).await,
            Err(studio_db::Error::Migrate(MigrateError::VersionMismatch(33)))
        ));
        let latest: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
            .fetch_one(&pool)
            .await?;
        assert_eq!(
            latest, 33,
            "invalid history must fail before any upgrade effect"
        );
        anyhow::Ok(())
    }
    .await;
    schema.drop().await?;
    outcome
}

async fn shape(schema: &TestSchema) -> anyhow::Result<Vec<String>> {
    let rows: Vec<String> = sqlx::query_scalar(include_str!("schema_shape.sql"))
        .fetch_all(&schema.pool())
        .await?;
    let mut rows: Vec<_> = rows
        .into_iter()
        .map(|row| {
            let row = row.replace(schema.name(), "SCHEMA");
            // The squash flattened these three conjunctions, changing only parentheses
            // around AND terms. Compare their exact non-parenthesis tokens; retain exact
            // PostgreSQL deparsing for every other constraint and executable definition.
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
#[ignore = "requires TEST_DATABASE_URL; creates and drops isolated schemas"]
async fn fresh_and_upgraded_required_schemas_are_equivalent() -> anyhow::Result<()> {
    let fresh = TestSchema::create("studio_db_fresh_shape", 2).await?;
    let legacy = TestSchema::empty("studio_db_legacy_shape", 2).await?;
    let outcome = async {
        through(33).run(&legacy.pool()).await?;
        studio_db::migrate(&legacy.pool()).await?;
        let expected = shape(&fresh).await?;
        let actual = shape(&legacy).await?;
        let missing: Vec<_> = expected
            .iter()
            .filter(|row| !actual.contains(row))
            .collect();
        let extra: Vec<_> = actual
            .iter()
            .filter(|row| !expected.contains(row))
            .collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "missing={missing:#?}\nextra={extra:#?}"
        );
        anyhow::Ok(())
    }
    .await;
    fresh.drop().await?;
    legacy.drop().await?;
    outcome
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops isolated schemas"]
async fn interrupted_upgrade_resumes_without_a_stale_lock_or_partial_migration()
-> anyhow::Result<()> {
    use std::time::Duration;
    let schema = TestSchema::empty("studio_db_interrupted", 4).await?;
    let pool = schema.pool();
    let outcome = async {
        through(45).run(&pool).await?;
        let mut blocker = pool.begin().await?;
        sqlx::query("LOCK TABLE agent_conversations IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *blocker).await?;
        let task_pool = pool.clone();
        let task = tokio::spawn(async move { studio_db::migrate(&task_pool).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        task.abort();
        assert!(task.await.expect_err("the blocked migration should be cancelled").is_cancelled());
        blocker.rollback().await?;
        tokio::time::timeout(Duration::from_secs(5),studio_db::migrate(&pool)).await??;
        studio_db::prepare(&pool,studio_db::MigrateMode::Verify).await?;
        let renamed: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM information_schema.columns WHERE table_schema=current_schema() AND table_name='agent_conversations' AND column_name='harness_session_id')")
            .fetch_one(&pool).await?;
        assert!(renamed);
        anyhow::Ok(())
    }.await;
    schema.drop().await?;
    outcome
}
