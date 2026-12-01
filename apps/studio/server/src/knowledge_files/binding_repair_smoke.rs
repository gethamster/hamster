//! The repair of delivery bindings that carry decisions bound only through a topic borrowed from
//! a note the request's words matched (migration
//! `20261201040410_delivery_bindings_drop_borrowed_decisions`), against real Pg.
use serde_json::{Value, json};
use uuid::Uuid;

const REPAIR: &str = include_str!(
    "../../crates/studio-db/migrations/20261201040410_delivery_bindings_drop_borrowed_decisions.sql"
);

fn entry(title: &str, why: Value) -> Value {
    json!({"fileId": Uuid::new_v4(), "title": title, "why": why})
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real schema"]
async fn postgres_a_binding_drops_decisions_bound_only_by_a_borrowed_topic() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("binding_repair", 4).await?;
    let pool = scratch.pool();
    let result = exercise(pool.clone()).await;
    scratch.drop().await?;
    result
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    studio_db::migrate(&pool).await?;
    let seed = |key: &str| json!([{"kind": "appliesTo", "key": key, "matched": "seed"}]);
    let borrowed = entry("Event deliveries are debounced", seed("system-mcp"));
    let own = entry("Docker moves keep the sandbox", seed(" Docker "));
    let termed = entry("Slack cards acknowledge first", seed("slack"));
    let asked = entry(
        "Delivery sandboxes fetch knowledge",
        json!([{"kind": "appliesTo", "key": "delivery", "matched": "request"}]),
    );
    let both = entry(
        "Linked and borrowed",
        json!([seed("threads")[0], {"kind": "link", "path": []}]),
    );
    let borrowed_method = entry("Run Studio tests in a container", seed("studio"));
    let binding = json!({
        "revision": Uuid::new_v4(),
        "scope": {"fileId": Uuid::new_v4(), "appliesTo": ["docker"]},
        "vocabulary": [{"fileId": Uuid::new_v4(), "appliesTo": ["Slack"]}],
        "decisions": [borrowed, own, termed, asked, both],
        "method": [borrowed_method],
        "lessons": [],
        "selection": {"complete": true, "requiredCount": 7},
    });
    let untouched = json!({
        "revision": Uuid::new_v4(),
        "scope": {"fileId": Uuid::new_v4(), "appliesTo": []},
        "decisions": [asked],
        "method": [],
        "selection": {"complete": true, "requiredCount": 1},
    });
    let (repaired, kept) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *tx)
        .await?;
    for (thread, binding) in [(repaired, &binding), (kept, &untouched)] {
        sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,scope_binding) VALUES($1,$2,$2,$2,$2,$2,'start','x','completed',$3)")
            .bind(thread).bind(Uuid::new_v4()).bind(binding).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    for _ in 0..2 {
        sqlx::raw_sql(REPAIR).execute(&pool).await?;
    }
    let read = |thread: Uuid| {
        let pool = pool.clone();
        async move {
            anyhow::Ok(
                sqlx::query_scalar::<_, Value>(
                    "SELECT scope_binding FROM team_work WHERE thread_id=$1",
                )
                .bind(thread)
                .fetch_one(&pool)
                .await?,
            )
        }
    };
    let after = read(repaired).await?;
    let titles = |key: &str| -> Vec<String> {
        after[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["title"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        titles("decisions"),
        [
            "Docker moves keep the sandbox",
            "Slack cards acknowledge first",
            "Delivery sandboxes fetch knowledge",
            "Linked and borrowed"
        ]
    );
    assert!(titles("method").is_empty());
    assert_eq!(after["selection"]["requiredCount"], 5);
    assert_eq!(after["selection"]["complete"], true);
    assert_eq!(after["lessons"], json!([]));
    assert_eq!(read(kept).await?, untouched);
    Ok(())
}
