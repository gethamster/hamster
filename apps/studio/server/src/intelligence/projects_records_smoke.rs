//! Real PostgreSQL test for `projects.search` thread and change hits: ranked by topic words,
//! one word is enough, and `since` bounds them by their last change.

use super::{
    projects::search_with_storage,
    projects_smoke::{
        create_project, grant_project_role, insert_conversation, insert_thread, insert_user,
        make_ctx, test_state,
    },
};
use crate::knowledge_files::Storage;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_records_search_ranks_topic_words_and_bounds_by_time() -> anyhow::Result<()> {
    studio_db::test_util::isolated("records_search", exercise).await
}

fn titles(result: &Value) -> Vec<String> {
    result["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|hit| hit["title"].as_str().unwrap_or_default().to_owned())
        .collect()
}

async fn merged_change(
    pool: &PgPool,
    project: Uuid,
    thread: Uuid,
    repository: Uuid,
    requester: Uuid,
    days_ago: i32,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,description,approved_at,created_at,updated_at) \
         VALUES($1,$2,$3,$4,'aaa','bbb','ccc','merged',$5,'feat/x','Merged work', \
                now()-make_interval(days=>$6),now()-make_interval(days=>$6+1),now()-make_interval(days=>$6))",
    )
    .bind(Uuid::new_v4())
    .bind(project)
    .bind(thread)
    .bind(repository)
    .bind(requester)
    .bind(days_ago)
    .execute(pool)
    .await?;
    Ok(())
}

async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    let authz = crate::authz::Authorization::new(pool.clone()).await?;
    let state = test_state(pool.clone(), authz);
    let alice = insert_user(&pool, "Alice").await?;
    let org = state.authz.bootstrap_org(alice).await?;
    let system = create_project(&pool, org, alice, "System", "system", false, false).await?;
    let platform = create_project(&pool, org, alice, "Platform", "platform", false, false).await?;
    grant_project_role(&state, org, system, alice, alice, "Admin").await?;
    grant_project_role(&state, org, platform, alice, alice, "Admin").await?;

    let guide = insert_thread(
        &pool,
        org,
        system,
        alice,
        "Studio first-run guide",
        "Onboarding guide for people who set up through the hosted dashboard",
    )
    .await?;
    let kit = insert_thread(
        &pool,
        org,
        system,
        alice,
        "Agent kit supports Capy",
        "Adds a client to the kit",
    )
    .await?;
    insert_thread(
        &pool,
        org,
        system,
        alice,
        "Release alerts",
        "Build pipeline",
    )
    .await?;
    insert_thread(
        &pool,
        org,
        platform,
        alice,
        "Onboarding copy",
        "Invite wording",
    )
    .await?;
    sqlx::query("UPDATE resources SET updated_at = now() - interval '10 days' WHERE id = $1")
        .bind(kit)
        .execute(&pool)
        .await?;

    let repository = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,state) \
         VALUES($1,'','our-git','service','source','organization',$2,$3,'system-git','our-git','default','active')",
    )
    .bind(repository)
    .bind(org)
    .bind(alice)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) \
         VALUES($1,$2,'team/system','main',true)",
    )
    .bind(repository)
    .bind(system)
    .execute(&pool)
    .await?;
    merged_change(&pool, system, guide, repository, alice, 2).await?;
    merged_change(&pool, system, kit, repository, alice, 10).await?;

    let conversation = insert_conversation(&pool, org, system, alice, "web-alice").await?;
    let ctx = make_ctx(org, alice, system, conversation, vec![alice], None);
    let storage = Storage::in_memory("records-search");
    let search = |args: Value| {
        let (state, ctx, storage) = (&state, &ctx, &storage);
        async move { search_with_storage(state, ctx, args, storage, Duration::from_secs(3)).await }
    };

    // No thread holds every word; before, this returned nothing. Most words first, then the
    // home project; a thread with none of the words is left out.
    let threads = search(json!({
        "query": "the onboarding first run guide agent kit", "kinds": ["thread"]
    }))
    .await?;
    assert_eq!(
        titles(&threads),
        [
            "Studio first-run guide",
            "Agent kit supports Capy",
            "Onboarding copy"
        ]
    );

    // `since` leaves out what has not changed since.
    let recent = search(json!({
        "query": "onboarding first run guide agent kit", "kinds": ["thread"], "since": (chrono::Utc::now() - chrono::Duration::days(5)).to_rfc3339()
    }))
    .await?;
    assert_eq!(
        titles(&recent),
        ["Studio first-run guide", "Onboarding copy"]
    );

    // Changes carry their merge time; a day bound with no words lists what merged since.
    let five_days_ago = (chrono::Utc::now() - chrono::Duration::days(5))
        .format("%Y-%m-%d")
        .to_string();
    let shipped = search(json!({ "since": five_days_ago, "kinds": ["change"] })).await?;
    assert_eq!(titles(&shipped), ["Studio first-run guide"]);
    let hit = &shipped["results"][0];
    assert_eq!(hit["state"], "merged");
    assert!(hit["mergedAt"].is_string(), "{hit}");
    assert!(hit["createdAt"].is_string(), "{hit}");

    // Knowledge is found by words, so a search by time alone does not touch it.
    let all_kinds = search(json!({ "since": five_days_ago })).await?;
    assert!(
        all_kinds["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|hit| hit["kind"] != "knowledge")
    );

    // A search needs words or a time bound, and a bound it can read.
    assert!(search(json!({ "query": "  " })).await.is_err());
    assert!(search(json!({ "since": "last week" })).await.is_err());
    Ok(())
}
