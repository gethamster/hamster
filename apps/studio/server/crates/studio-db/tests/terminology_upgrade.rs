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

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn snapshot_history_upgrade_preserves_project_thread_sources_and_evidence()
-> anyhow::Result<()> {
    let schema = TestSchema::empty("studio_db_snapshot_history", 2).await?;
    let pool = schema.pool();
    let outcome = async {
        // Model the immediately preceding installed schema, with real SQLx receipts.
        Migrator {
            migrations: Cow::Owned(studio_db::MIGRATOR.iter().filter(|m| m.version < 114).cloned().collect()),
            ..Migrator::DEFAULT
        }.run(&pool).await?;
        // Fixed identities belong only to this isolated schema. Nothing is copied
        // from a running installation or allowed to dispatch a historical build.
        sqlx::raw_sql(r#"
            INSERT INTO users(id,name) VALUES('00000000-0000-4000-8000-000000000001','Retained member');
            INSERT INTO organizations(id,name,slug) VALUES('00000000-0000-4000-8000-000000000002','Retained org','snapshot-upgrade');
            INSERT INTO memberships(org_id,user_id) VALUES('00000000-0000-4000-8000-000000000002','00000000-0000-4000-8000-000000000001');
            INSERT INTO projects(id,org_id,name,slug,backend_tenant_id,backend_project_id)
              VALUES('00000000-0000-4000-8000-000000000003','00000000-0000-4000-8000-000000000002','Retained project','retained','retained-tenant','retained-project');
            INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES
              ('00000000-0000-4000-8000-000000000002','00000000-0000-4000-8000-000000000002',NULL,NULL,'organization','00000000-0000-4000-8000-000000000001'),
              ('00000000-0000-4000-8000-000000000003','00000000-0000-4000-8000-000000000002','00000000-0000-4000-8000-000000000003','00000000-0000-4000-8000-000000000002','project','00000000-0000-4000-8000-000000000001'),
              ('00000000-0000-4000-8000-000000000004','00000000-0000-4000-8000-000000000002','00000000-0000-4000-8000-000000000003','00000000-0000-4000-8000-000000000003','thread','00000000-0000-4000-8000-000000000001'),
              ('00000000-0000-4000-8000-000000000005','00000000-0000-4000-8000-000000000002','00000000-0000-4000-8000-000000000003','00000000-0000-4000-8000-000000000004','conversation','00000000-0000-4000-8000-000000000001');
            INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES('00000000-0000-4000-8000-000000000004','work','Retained Delivery','Keep the existing work');
            INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,expires_at)
              VALUES('00000000-0000-4000-8000-000000000006','00000000-0000-4000-8000-000000000001','00000000-0000-4000-8000-000000000002','00000000-0000-4000-8000-000000000003','fixture','Retained grant',now()+interval '1 hour');
            INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation)
              VALUES('00000000-0000-4000-8000-000000000005','00000000-0000-4000-8000-000000000002','00000000-0000-4000-8000-000000000004','00000000-0000-4000-8000-000000000003','00000000-0000-4000-8000-000000000001','retained-conversation');
            INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256)
              VALUES('00000000-0000-4000-8000-000000000004','00000000-0000-4000-8000-000000000002','00000000-0000-4000-8000-000000000003','00000000-0000-4000-8000-000000000005','00000000-0000-4000-8000-000000000001','00000000-0000-4000-8000-000000000006','retained-start','retained-request');
            INSERT INTO github_installations(org_id,installation_id,account_login,account_type,connected_by)
              VALUES('00000000-0000-4000-8000-000000000002',42,'retained','Organization','00000000-0000-4000-8000-000000000001');
            INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by)
              VALUES('00000000-0000-4000-8000-000000000003','00000000-0000-4000-8000-000000000002',42,43,'retained/source','main','00000000-0000-4000-8000-000000000001');
            INSERT INTO project_snapshots(project_id,runtime,current_image,current_base_image,current_fingerprint,current_source_commit,current_ready_at,build_status,build_trigger,current_sources)
              SELECT '00000000-0000-4000-8000-000000000003',runtime,'registry.invalid/old-snapshot@sha256:'||repeat('a',64),'registry.invalid/old-base@sha256:'||repeat('b',64),repeat('c',64),repeat('d',40),now(),status,'source','[{"repositoryId":"43","fullName":"retained/source","provider":"github"}]'::jsonb
              FROM (VALUES ('standard','ready'),('docker','building')) AS previous(runtime,status);
            INSERT INTO project_snapshot_trials(id,project_id,runtime,repository_id,source_commit,recipe_source,recipe_sha256,recipe,status,requested_by,thread_id,log_tail)
              VALUES('00000000-0000-4000-8000-000000000007','00000000-0000-4000-8000-000000000003','docker','43',repeat('d',40),'upload',repeat('e',64),convert_to('FROM retained-history','UTF8'),'requested','00000000-0000-4000-8000-000000000001','00000000-0000-4000-8000-000000000004','Historical trial log');
            INSERT INTO conversation_sessions(conversation_id,generation,harness_session_id,state)
              VALUES('00000000-0000-4000-8000-000000000005',1,'retained-session','active');
            INSERT INTO conversation_events(conversation_id,generation,harness_index,event)
              VALUES('00000000-0000-4000-8000-000000000005',1,0,'{"type":"message","text":"Retained thread transcript"}');
            INSERT INTO audit_events(org_id,actor_id,resource_id,action,data)
              VALUES('00000000-0000-4000-8000-000000000002','00000000-0000-4000-8000-000000000001','00000000-0000-4000-8000-000000000004','thread.start_image',jsonb_build_object('source','snapshot','image','registry.invalid/old-snapshot@sha256:'||repeat('a',64)));
        "#).execute(&pool).await?;
        let columns = previous_columns(&pool).await?;
        let before = retained_snapshot_records(&pool, &columns).await?;
        let receipts: Vec<(i64, Vec<u8>)> = sqlx::query_as("SELECT version,checksum FROM _sqlx_migrations ORDER BY version").fetch_all(&pool).await?;
        studio_db::migrate(&pool).await?;
        studio_db::migrate(&pool).await?;
        studio_db::prepare(&pool, studio_db::MigrateMode::Verify).await?;
        assert_eq!(retained_snapshot_records(&pool, &columns).await?, before, "upgrade preserves identities, source bindings, historical images, trials and transcript/audit evidence");
        let archived: i64 = sqlx::query_scalar("SELECT count(*) FROM projects WHERE archived_at IS NOT NULL").fetch_one(&pool).await?;
        assert_eq!(archived, 0, "the upgrade archives no retained project");
        let suspended: i64 = sqlx::query_scalar("SELECT count(*) FROM memberships WHERE suspended_at IS NOT NULL").fetch_one(&pool).await?;
        assert_eq!(suspended, 0, "the upgrade suspends no active member");
        let revision: i64 = sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id='00000000-0000-4000-8000-000000000002'").fetch_one(&pool).await?;
        assert_eq!(revision, 2, "0162 gives the roleless member access back once");
        let after_receipts: Vec<(i64, Vec<u8>)> = sqlx::query_as("SELECT version,checksum FROM _sqlx_migrations WHERE version<114 ORDER BY version").fetch_all(&pool).await?;
        assert_eq!(receipts, after_receipts, "historical migration receipts remain unchanged");
        let requests: i64 = sqlx::query_scalar("SELECT count(*) FROM project_dependency_preparations").fetch_one(&pool).await?;
        assert_eq!(requests, 0, "historical pending snapshot attempts cannot become executable preparation requests");
        sqlx::query("INSERT INTO project_dependency_preparations(project_id,repository_id,platform,workspace,ecosystem,fingerprint,source_commit,request,build_id) VALUES('00000000-0000-4000-8000-000000000003','43','linux/arm64','.','rust',repeat('f',64),repeat('d',40),'{}','new-preparation')").execute(&pool).await?;
        assert_eq!(retained_snapshot_records(&pool, &columns).await?, before, "new preparation uses existing project/repository identities without replacing historical evidence");
        anyhow::Ok(())
    }.await;
    schema.drop().await?;
    outcome
}

/// Columns the upgrade changes or removes on purpose, left out of the row JSON; a changed one
/// is asserted separately. 0183 drops the thread type: a thread is a thread.
const CHANGED_BY_UPGRADE: &[(&str, &str)] = &[
    ("organizations", "auth_revision"),
    ("workspace_threads", "thread_kind"),
];

/// Each table's columns in the modeled previous schema. Later migrations add columns; the
/// comparison reads only these, so an added column never counts as a change to retained data.
async fn previous_columns(
    pool: &sqlx::PgPool,
) -> anyhow::Result<std::collections::HashMap<String, Vec<String>>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text FROM information_schema.columns WHERE table_schema=current_schema()",
    )
    .fetch_all(pool)
    .await?;
    let mut columns = std::collections::HashMap::<String, Vec<String>>::new();
    for (table, column) in rows {
        columns.entry(table).or_default().push(column);
    }
    Ok(columns)
}

async fn retained_snapshot_records(
    pool: &sqlx::PgPool,
    previous: &std::collections::HashMap<String, Vec<String>>,
) -> anyhow::Result<Vec<(String, String)>> {
    let mut records = Vec::new();
    for table in [
        "users",
        "organizations",
        "memberships",
        "projects",
        "resources",
        "workspace_threads",
        "agent_connections",
        "agent_conversations",
        "team_work",
        "github_installations",
        "project_repositories",
        "project_snapshots",
        "project_snapshot_trials",
        "conversation_sessions",
        "conversation_events",
        "audit_events",
    ] {
        // The identifiers are a fixed allowlist; row JSON compares every field the previous
        // schema stored, except the ones the upgrade changes on purpose.
        let changed: Vec<&str> = CHANGED_BY_UPGRADE
            .iter()
            .filter(|(owner, _)| *owner == table)
            .map(|(_, column)| *column)
            .collect();
        let compared: Vec<&str> = previous
            .get(table)
            .into_iter()
            .flatten()
            .map(String::as_str)
            .filter(|column| !changed.contains(column))
            .collect();
        let row = "(SELECT jsonb_object_agg(key,value) FROM jsonb_each(to_jsonb(record)) WHERE key = ANY($1))::text";
        let rows: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT {row} FROM {table} AS record ORDER BY {row}"
        ))
        .bind(compared)
        .fetch_all(pool)
        .await?;
        records.extend(rows.into_iter().map(|row| (table.to_owned(), row)));
    }
    Ok(records)
}
