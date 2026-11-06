//! A thread's Before / After screenshots become the first two items of its walkthrough.

use std::borrow::Cow;

use sqlx::migrate::Migrator;
use studio_db::test_util::TestSchema;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops an isolated schema"]
async fn before_and_after_screenshots_become_walkthrough_items() -> anyhow::Result<()> {
    let schema = TestSchema::empty("studio_db_walkthrough", 2).await?;
    let pool = schema.pool();
    // Every migration before this one, found by name so a renumbering can't skew it.
    let walkthrough = studio_db::MIGRATOR
        .iter()
        .find(|m| m.description == "thread walkthrough items")
        .expect("the walkthrough migration")
        .version;
    let result = async {
        Migrator {
            migrations: Cow::Owned(
                studio_db::MIGRATOR
                    .iter()
                    .filter(|m| m.version < walkthrough)
                    .cloned()
                    .collect(),
            ),
            ..Migrator::DEFAULT
        }
        .run(&pool)
        .await?;
        let org = uuid::Uuid::new_v4();
        sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,'Acme','acme')")
            .bind(org)
            .execute(&pool)
            .await?;
        for (action, data) in [
            (
                "thread.screenshot",
                r#"{"id":"b","label":"before","generation":1,"object":{"key":"k","version":"v"}}"#,
            ),
            (
                "thread.screenshot",
                r#"{"id":"a","label":"after","generation":1,"object":{"key":"k","version":"v"}}"#,
            ),
            ("thread.start_image", r#"{"label":"before"}"#),
        ] {
            sqlx::query("INSERT INTO audit_events(org_id,action,data) VALUES($1,$2,$3::jsonb)")
                .bind(org)
                .bind(action)
                .bind(data)
                .execute(&pool)
                .await?;
        }
        studio_db::migrate(&pool).await?;
        let rows: Vec<String> = sqlx::query_scalar("SELECT data::text FROM audit_events ORDER BY id")
            .fetch_all(&pool)
            .await?;
        let expected: Vec<String> = sqlx::query_scalar(
            "SELECT data::text FROM (VALUES (1,$1::jsonb),(2,$2::jsonb),(3,$3::jsonb)) rows(n,data) ORDER BY n",
        )
        // Shown with its side first ("Before · …"), a caption never repeats the side.
        .bind(r#"{"id":"b","index":0,"kind":"image","caption":"The base commit","side":"before","generation":1,"object":{"key":"k","version":"v"}}"#)
        .bind(r#"{"id":"a","index":1,"kind":"image","caption":"The final commit","side":"after","generation":1,"object":{"key":"k","version":"v"}}"#)
        .bind(r#"{"label":"before"}"#)
        .fetch_all(&pool)
        .await?;
        assert_eq!(rows, expected);
        anyhow::Ok(())
    }
    .await;
    schema.drop().await?;
    result
}
