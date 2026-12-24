//! PostgreSQL contract: the access check of a repository a conversation has read stays on the
//! connection that holds the organization's row. Foundry, 24 December 2026: it asked for a
//! second one while every other connection waited for that row.
use super::{connected, *};
use crate::authz::Authorization;
use crate::intelligence::projects_smoke::{
    add_member_with_role, create_project, grant_project_role, insert_conversation, insert_user,
    make_ctx, test_state,
};
use sqlx::PgPool;
use std::time::Duration;

const CONNECTIONS: u32 = 4;
/// Far below the pool's own patience: a check that waits for a connection ends as an error.
const PATIENCE: Duration = Duration::from_secs(5);

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_repository_check_finishes_while_every_other_connection_waits_for_it()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("repository_check", exercise).await
}

/// Returns once `count` sessions wait for a lock.
async fn waiting(pool: &PgPool, count: i64) -> anyhow::Result<()> {
    for _ in 0..200 {
        let now: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname=current_database() AND wait_event_type='Lock'",
        )
        .fetch_one(pool)
        .await?;
        if now >= count {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    anyhow::bail!("fewer than {count} sessions wait for a lock")
}

async fn exercise(pool: PgPool) -> anyhow::Result<()> {
    // SAFETY: database tests run one per process (scripts/database_tests.py).
    unsafe { std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "repository-check") };
    let seeding = test_state(pool.clone(), Authorization::new(pool.clone()).await?);
    let alice = insert_user(&pool, "Alice").await?;
    let bob = insert_user(&pool, "Bob").await?;
    let org = seeding.authz.bootstrap_org(alice).await?;
    add_member_with_role(&seeding, org, alice, bob, "Read only").await?;
    let home = create_project(&pool, org, alice, "Home", "home", false, false).await?;
    let other = create_project(&pool, org, alice, "Other", "other", false, false).await?;
    for project in [home, other] {
        grant_project_role(&seeding, org, project, alice, alice, "Admin").await?;
    }
    // The repository belongs to the other project, so the check asks which projects the
    // conversation may use, and whether every member may read its code.
    let repository = Uuid::new_v4();
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,state,public_config) VALUES($1,'repository-check','our-git','token','source','organization',$2,$3,'Our Git','source','default','active','{\"remote\":\"http://127.0.0.1:1/fixture.git\"}')")
        .bind(repository)
        .bind(org)
        .bind(alice)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/other','main',true)")
        .bind(repository)
        .bind(other)
        .execute(&pool)
        .await?;
    let conversation = insert_conversation(&pool, org, home, alice, "asked-in-a-channel").await?;
    sqlx::query("INSERT INTO chat_ask_audiences(org_id,actor_id,creation_operation,audience,external,fallback) VALUES($1,$2,'asked-in-a-channel',$3,false,true)")
        .bind(org)
        .bind(alice)
        .bind(vec![alice, bob])
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO intelligence_repository_sources(conversation_id,repository_id,provider,access_project_id) VALUES($1,$2,'our_git',$3)")
        .bind(conversation)
        .bind(repository.to_string())
        .bind(other)
        .execute(&pool)
        .await?;
    let context = |project: Uuid, policy_revision: i64| ExecutionContext {
        policy_revision,
        ..make_ctx(org, alice, project, conversation, vec![alice, bob], None)
    };

    let few = sqlx::postgres::PgPoolOptions::new()
        .max_connections(CONNECTIONS)
        .acquire_timeout(Duration::from_secs(60))
        .connect_with(pool.connect_options().as_ref().clone())
        .await?;
    let state = test_state(few.clone(), Authorization::new(few.clone()).await?);
    let revision = || async {
        sqlx::query_scalar::<_, i64>("SELECT auth_revision FROM organizations WHERE id=$1")
            .bind(org)
            .fetch_one(&pool)
            .await
    };
    let current = revision().await?;

    let mut held = few.begin().await?;
    state
        .authz
        .check_in_tx(&mut held, alice, org, home, "read")
        .await?;
    // Every other connection is taken by a change that waits for the organization's row.
    let mut changes = tokio::task::JoinSet::new();
    for _ in 1..CONNECTIONS {
        let state = state.clone();
        changes.spawn(async move {
            let mut tx = state.pool.begin().await?;
            state
                .authz
                .check_in_tx(&mut tx, alice, org, home, "edit")
                .await?;
            tx.commit().await?;
            Ok::<_, AppError>(())
        });
    }
    waiting(&pool, i64::from(CONNECTIONS) - 1).await?;
    tokio::time::timeout(
        PATIENCE,
        revalidate(&state, &mut held, &context(home, current), conversation),
    )
    .await
    .map_err(|_| anyhow::anyhow!("the check waited for a second connection"))??;
    held.commit().await?;
    // The others get the row right after, and none of them is lost.
    tokio::time::timeout(PATIENCE, async {
        while let Some(changed) = changes.join_next().await {
            changed??;
        }
        anyhow::Ok(())
    })
    .await
    .map_err(|_| anyhow::anyhow!("a waiting change did not get the row"))??;

    // The list takes its own transaction, so one free connection must be enough.
    let mut taken = Vec::new();
    for _ in 1..CONNECTIONS {
        taken.push(few.acquire().await?);
    }
    let listed = tokio::time::timeout(
        PATIENCE,
        connected::list(&state, &context(other, current), true),
    )
    .await
    .map_err(|_| anyhow::anyhow!("the list waited for a second connection"))??;
    anyhow::ensure!(
        listed.len() == 1 && listed[0]["repositoryId"] == repository.to_string(),
        "{listed:?}"
    );
    drop(taken);

    // As strict as before: one member who may not read the code closes it to the channel.
    let carol = insert_user(&pool, "Carol").await?;
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions,builtin) VALUES($1,$2,'No code',ARRAY['read'],false)")
        .bind(Uuid::new_v4())
        .bind(org)
        .execute(&pool)
        .await?;
    add_member_with_role(&seeding, org, alice, carol, "No code").await?;
    let current = revision().await?;
    let mut tx = few.begin().await?;
    let refused = revalidate(&state, &mut tx, &context(home, current), conversation).await;
    anyhow::ensure!(matches!(refused, Err(AppError::Forbidden)), "{refused:?}");
    drop(tx);
    anyhow::ensure!(
        connected::list(&state, &context(other, current), true)
            .await?
            .is_empty()
    );
    few.close().await;
    Ok(())
}
