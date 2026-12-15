//! Real PostgreSQL test for `projects.search` thread and change hits: ranked by topic words,
//! one word is enough, `since` bounds them by their last change or merge, and private work
//! the reader may not open never crowds out what they may.

use super::{
    ExecutionContext,
    projects::search_with_storage,
    projects_smoke::{
        add_member_with_role, create_project, grant_project_role, insert_conversation,
        insert_thread, insert_user, make_ctx, test_state,
    },
};
use crate::AppState;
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

/// Days ago a change was opened, approved and merged.
struct Days {
    opened: i32,
    approved: i32,
    merged: i32,
}

async fn merged_change(
    pool: &PgPool,
    project: Uuid,
    thread: Uuid,
    repository: Uuid,
    requester: Uuid,
    days: Days,
) -> anyhow::Result<()> {
    // As a merge leaves it: the merge stamps `updated_at`, the approval keeps its own time.
    sqlx::query(
        "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,description,approved_at,created_at,updated_at) \
         VALUES($1,$2,$3,$4,'aaa','bbb','ccc','merged',$5,'feat/x','Merged work', \
                now()-make_interval(days=>$7),now()-make_interval(days=>$6),now()-make_interval(days=>$8))",
    )
    .bind(Uuid::new_v4())
    .bind(project)
    .bind(thread)
    .bind(repository)
    .bind(requester)
    .bind(days.opened)
    .bind(days.approved)
    .bind(days.merged)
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
    let invites = insert_thread(
        &pool,
        org,
        system,
        alice,
        "Invite emails",
        "Sends the invite",
    )
    .await?;
    sqlx::query("UPDATE resources SET updated_at = now() - interval '10 days' WHERE id = $1")
        .bind(invites)
        .execute(&pool)
        .await?;
    let days = |opened, approved, merged| Days {
        opened,
        approved,
        merged,
    };
    merged_change(&pool, system, guide, repository, alice, days(3, 2, 2)).await?;
    merged_change(&pool, system, kit, repository, alice, days(12, 11, 10)).await?;
    // Opened ten days ago, approved six days ago, merged three days ago: shipped this week.
    merged_change(&pool, system, invites, repository, alice, days(10, 6, 3)).await?;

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
    assert_eq!(
        titles(&shipped),
        ["Studio first-run guide", "Invite emails"]
    );
    for hit in shipped["results"].as_array().unwrap() {
        assert_eq!(hit["state"], "merged");
        assert!(hit["createdAt"].is_string(), "{hit}");
        // The merge, not the approval: both merged within the five days.
        let merged: chrono::DateTime<chrono::Utc> =
            serde_json::from_value(hit["mergedAt"].clone()).expect("mergedAt");
        assert!(
            merged > chrono::Utc::now() - chrono::Duration::days(5),
            "{hit}"
        );
    }
    let opened: chrono::DateTime<chrono::Utc> =
        serde_json::from_value(shipped["results"][1]["createdAt"].clone()).expect("createdAt");
    assert!(opened < chrono::Utc::now() - chrono::Duration::days(9));

    // Threads matching a broad word never crowd out the changes: each kind keeps its share.
    let mixed = search(json!({
        "query": "guide kit invite", "kinds": ["thread", "change"], "limit": 2,
        "since": (chrono::Utc::now() - chrono::Duration::days(15)).to_rfc3339()
    }))
    .await?;
    let kinds: Vec<&str> = mixed["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["kind"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(kinds, ["thread", "change"], "{mixed}");
    assert_eq!(mixed["truncated"], true);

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

    private_work_does_not_crowd_out(&state, &pool, org, alice, system, &storage).await
}

/// A reader who may open neither a busy private project nor the private threads in a project
/// they read still gets the threads they may open, even when the hidden ones rank higher and
/// outnumber a whole page of candidates.
async fn private_work_does_not_crowd_out(
    state: &AppState,
    pool: &PgPool,
    org: Uuid,
    alice: Uuid,
    system: Uuid,
    storage: &Storage,
) -> anyhow::Result<()> {
    let carol = insert_user(pool, "Carol").await?;
    add_member_with_role(state, org, alice, carol, "Read only").await?;
    let hidden = create_project(pool, org, alice, "Hidden", "hidden", true, false).await?;
    grant_project_role(state, org, hidden, alice, alice, "Admin").await?;
    grant_project_role(state, org, system, alice, carol, "Read only").await?;

    // A search with limit 2 checks 8 candidates a page; 12 hidden threads in each place
    // hold both words and outrank the one Carol may open.
    for n in 0..12 {
        insert_thread(
            pool,
            org,
            hidden,
            alice,
            &format!("Billing ledger {n}"),
            "Ledger billing",
        )
        .await?;
        let private = insert_thread(
            pool,
            org,
            system,
            alice,
            &format!("Billing ledger draft {n}"),
            "Ledger billing",
        )
        .await?;
        sqlx::query("UPDATE resources SET private = true WHERE id = $1")
            .bind(private)
            .execute(pool)
            .await?;
        let mut tx = pool.begin().await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, private, alice)
            .await?;
        tx.commit().await?;
    }
    let open = insert_thread(pool, org, system, alice, "Billing export", "CSV").await?;
    sqlx::query("UPDATE resources SET updated_at = now() - interval '30 days' WHERE id = $1")
        .bind(open)
        .execute(pool)
        .await?;
    sqlx::query("UPDATE organizations SET auth_revision = auth_revision + 1 WHERE id = $1")
        .bind(org)
        .execute(pool)
        .await?;

    let conversation = insert_conversation(pool, org, system, carol, "web-carol").await?;
    let ctx = ExecutionContext {
        policy_revision: sqlx::query_scalar("SELECT auth_revision FROM organizations WHERE id=$1")
            .bind(org)
            .fetch_one(pool)
            .await?,
        ..make_ctx(org, carol, system, conversation, vec![carol], None)
    };
    let found = search_with_storage(
        state,
        &ctx,
        json!({ "query": "billing ledger", "kinds": ["thread"], "limit": 2 }),
        storage,
        Duration::from_secs(3),
    )
    .await?;
    assert_eq!(titles(&found), ["Billing export"], "{found}");
    Ok(())
}
