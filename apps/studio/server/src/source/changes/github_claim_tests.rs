//! An approval claims its change in the database, then calls GitHub with no transaction
//! open: a concurrent approval loses at once, and no pool connection waits on GitHub.
use super::integration_tests::{Fixture, OWNER_REPO, github_project, respond};
use super::*;
use axum::{Router, routing::any};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;

struct Held {
    fixture: Arc<Mutex<Fixture>>,
    started: Arc<Notify>,
    release: Arc<Notify>,
    app: GitHubApp,
    server: tokio::task::JoinHandle<()>,
}

/// A GitHub fixture for pull request 7 whose merge call waits until released.
async fn held_github() -> anyhow::Result<Held> {
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let fixture = Arc::new(Mutex::new(Fixture {
        head: "a".repeat(40),
        marker: None,
        reviews: 0,
        merges: 0,
        merged: false,
        lose_review: false,
        lose_merge: false,
        checks_passed: true,
        checks_forbidden: false,
        pulls: Vec::new(),
        head_ref: "fix-login".into(),
        hold_merge: Some((started.clone(), release.clone())),
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let app = GitHubApp::fixture(&format!("http://{}", listener.local_addr()?));
    let router = Router::new()
        .route("/{*path}", any(respond))
        .with_state(fixture.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    Ok(Held {
        fixture,
        started,
        release,
        app,
        server,
    })
}

fn input(operation: Uuid) -> ApprovalInput {
    ApprovalInput {
        operation_id: operation,
        head_sha: "a".repeat(40),
        base_sha: Some("b".repeat(40)),
        merge_method: None,
    }
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_concurrent_second_approval_loses_without_waiting_and_merges_nothing()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_double_approve", double_approve).await
}

async fn double_approve(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, actor, org, project) = github_project(&pool, OWNER_REPO).await?;
    let github = held_github().await?;
    let repo = Repository::load(&pool, org, project, None)
        .await?
        .pop()
        .expect("owner/repo");
    let review = || Review {
        state: &state,
        actor,
        org,
        project_id: project,
        repository: &repo,
        number: 7,
        app: &github.app,
        token: "fixture-token",
    };
    let first = Uuid::new_v4();
    let winner = approve_with(review(), input(first));
    tokio::pin!(winner);
    tokio::select! {
        result = &mut winner => anyhow::bail!("the merge is held, yet approval ended: {result:?}"),
        () = github.started.notified() => {}
    }
    // The winner's merge is in flight on GitHub. Another person's approval, and a retry of
    // the same operation, each lose at once instead of queueing behind it.
    for operation in [Uuid::new_v4(), first] {
        let loser = tokio::time::timeout(
            Duration::from_secs(3),
            approve_with(review(), input(operation)),
        )
        .await
        .map_err(|_| anyhow::anyhow!("a second approval waited behind the first"))?;
        assert!(matches!(loser, Err(AppError::Conflict(_))), "{loser:?}");
    }
    github.release.notify_one();
    assert_eq!(winner.await?.state, "merged");
    assert_eq!(github.fixture.lock().unwrap().merges, 1);
    // Once the winner recorded the merge, the other approval reads it as merged.
    github.fixture.lock().unwrap().hold_merge = None;
    assert_eq!(
        approve_with(review(), input(Uuid::new_v4())).await?.state,
        "merged"
    );
    assert_eq!(github.fixture.lock().unwrap().merges, 1);
    let claims: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM source_review_operations WHERE project_id=$1 AND claim IS NOT NULL",
    )
    .bind(project)
    .fetch_one(&pool)
    .await?;
    assert_eq!(claims, 0, "a finished approval leaves no claim");
    github.server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_an_approval_holds_no_connection_while_github_merges() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_approve_pool", approve_pool).await
}

async fn approve_pool(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let (state, actor, org, project) = github_project(&pool, OWNER_REPO).await?;
    let small = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(2))
        .connect_with((*pool.connect_options()).clone())
        .await?;
    let state = AppState {
        pool: small.clone(),
        ..state
    };
    let github = held_github().await?;
    let repo = Repository::load(&pool, org, project, None)
        .await?
        .pop()
        .expect("owner/repo");
    let review = Review {
        state: &state,
        actor,
        org,
        project_id: project,
        repository: &repo,
        number: 7,
        app: &github.app,
        token: "fixture-token",
    };
    let approval = approve_with(review, input(Uuid::new_v4()));
    tokio::pin!(approval);
    tokio::select! {
        result = &mut approval => anyhow::bail!("the merge is held, yet approval ended: {result:?}"),
        () = github.started.notified() => {}
    }
    // GitHub is merging. The pool's only connection is free for other requests.
    let free = small.acquire().await;
    assert!(
        free.is_ok(),
        "the approval holds the only connection: {free:?}"
    );
    drop(free);
    github.release.notify_one();
    assert_eq!(approval.await?.state, "merged");
    assert_eq!(github.fixture.lock().unwrap().merges, 1);
    github.server.abort();
    Ok(())
}
