//! GitHub answers a renamed repository's old path with a redirect. Studio never follows it:
//! it resolves the repository by its id and asks once more under the current name.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A GitHub that renamed `owner/repo` (id 9), and what it and the decoy saw.
#[derive(Clone)]
struct Renamed {
    github: Arc<Mutex<AdoptFixture>>,
    /// What `GET /repositories/9` answers.
    resolved: Arc<Mutex<Value>>,
    status: StatusCode,
    location: String,
    calls: Arc<Mutex<Vec<String>>>,
}

async fn respond_renamed(
    State(renamed): State<Renamed>,
    Path(path): Path<String>,
    query: axum::extract::RawQuery,
    method: axum::http::Method,
    body: Bytes,
) -> Response {
    let call = format!("{method} {path}");
    renamed.calls.lock().unwrap().push(call);
    if path.starts_with("repos/owner/repo/pulls") || path.starts_with("repos/loop/") {
        return (
            renamed.status,
            [("location", renamed.location.clone())],
            axum::Json(json!({"message": "Moved Permanently"})),
        )
            .into_response();
    }
    if path == "repositories/9" {
        return axum::Json(renamed.resolved.lock().unwrap().clone()).into_response();
    }
    respond_adopt(State(renamed.github), Path(path), query, method, body).await
}

/// The test App is the process's, so one test serves it at a time.
static APP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Served {
    renamed: Renamed,
    decoy_hits: Arc<AtomicUsize>,
    // Dropped in this order: the App goes before another test may install its own.
    _guard: crate::github::app::TestAppGuard,
    _serial: tokio::sync::MutexGuard<'static, ()>,
}

impl Served {
    fn calls(&self, call: &str) -> usize {
        let calls = self.renamed.calls.lock().unwrap();
        calls.iter().filter(|seen| *seen == call).count()
    }
}

/// Serve the renamed GitHub as this process's App. With no `location`, its redirects point
/// at a decoy that counts every request it gets.
async fn serve(status: StatusCode, location: Option<&str>) -> anyhow::Result<Served> {
    let serial = APP.lock().await;
    let decoy_hits = Arc::new(AtomicUsize::new(0));
    let hits = decoy_hits.clone();
    let decoy = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let steal = format!("http://{}/steal", decoy.local_addr()?);
    let trap = Router::new().fallback(move || {
        hits.fetch_add(1, Ordering::SeqCst);
        async { axum::Json(json!([])) }
    });
    tokio::spawn(async move { axum::serve(decoy, trap).await });
    let renamed = Renamed {
        github: Arc::new(Mutex::new(AdoptFixture::open(&"a".repeat(40), "feat/one"))),
        resolved: Arc::new(Mutex::new(
            json!({"id": 9, "full_name": "new-owner/renamed", "default_branch": "main"}),
        )),
        status,
        location: location.map_or(steal, str::to_owned),
        calls: Arc::default(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let app = GitHubApp::fixture(&format!("http://{}", listener.local_addr()?));
    let router = Router::new()
        .route("/{*path}", any(respond_renamed))
        .with_state(renamed.clone());
    tokio::spawn(async move { axum::serve(listener, router).await });
    Ok(Served {
        renamed,
        decoy_hits,
        _guard: crate::github::app::install_test_app(Arc::new(app)),
        _serial: serial,
    })
}

async fn linked_project(pool: &sqlx::PgPool) -> anyhow::Result<(AppState, Uuid, Uuid, Uuid)> {
    let seeded = github_project(pool, OWNER_REPO).await?;
    sqlx::query(
        "INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,42,'binder')",
    )
    .bind(seeded.1)
    .execute(pool)
    .await?;
    Ok(seeded)
}

async fn stored(pool: &sqlx::PgPool, project: Uuid) -> anyhow::Result<String> {
    Ok(
        sqlx::query_scalar("SELECT full_name FROM project_repositories WHERE project_id=$1")
            .bind(project)
            .fetch_one(pool)
            .await?,
    )
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_renamed_repository_lists_on_the_first_call_and_never_follows_location()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_redirect_heal", |pool| async move {
        let (state, _, org, project) = linked_project(&pool).await?;
        for location in [None, Some("https://evil.example/steal")] {
            sqlx::query("UPDATE project_repositories SET full_name='owner/repo'")
                .execute(&pool)
                .await?;
            let served = serve(StatusCode::MOVED_PERMANENTLY, location).await?;
            let (listed, errors) = super::list(&state, org, project, None).await?;
            assert!(errors.is_empty(), "{errors:?}");
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].id, "github:9:7");
            assert_eq!(stored(&pool, project).await?, "new-owner/renamed");
            assert_eq!(served.calls("GET repos/new-owner/renamed/pulls"), 1);
            assert_eq!(served.calls("GET repositories/9"), 1);
            assert_eq!(served.decoy_hits.load(Ordering::SeqCst), 0);
            // The next read starts from the current name.
            let (_, errors) = super::list(&state, org, project, None).await?;
            assert!(errors.is_empty(), "{errors:?}");
            assert_eq!(served.calls("GET repos/owner/repo/pulls"), 1);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_redirect_heals_only_to_the_same_repository_and_a_safe_name()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_redirect_refused", |pool| async move {
        let (state, _, org, project) = linked_project(&pool).await?;
        let served = serve(StatusCode::MOVED_PERMANENTLY, None).await?;
        for resolved in [
            json!({"id": 10, "full_name": "new-owner/renamed", "default_branch": "main"}),
            json!({"full_name": "new-owner/renamed"}),
            json!({"id": 9}),
            json!({"id": 9, "full_name": "new-owner/.."}),
            json!({"id": 9, "full_name": "new-owner/renamed/../../../user"}),
            // Not renamed: the redirect says nothing Studio can act on.
            json!({"id": 9, "full_name": "owner/repo"}),
        ] {
            *served.renamed.resolved.lock().unwrap() = resolved.clone();
            served.renamed.calls.lock().unwrap().clear();
            let (listed, errors) = super::list(&state, org, project, None).await?;
            assert!(listed.is_empty(), "{resolved}");
            assert_eq!(errors.len(), 1, "{resolved}");
            assert_eq!(stored(&pool, project).await?, "owner/repo", "{resolved}");
            let calls = served.renamed.calls.lock().unwrap().clone();
            let pulls = calls.iter().filter(|call| call.contains("/pulls")).count();
            assert_eq!(pulls, 1, "no retry: {calls:?}");
        }
        assert_eq!(served.decoy_hits.load(Ordering::SeqCst), 0);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_redirected_write_is_sent_once_under_the_new_name() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_redirect_write", |pool| async move {
        let (_, _, org, project) = linked_project(&pool).await?;
        let repository = Repository::load(&pool, org, project, None)
            .await?
            .pop()
            .expect("owner/repo");
        for status in [
            StatusCode::TEMPORARY_REDIRECT,
            StatusCode::PERMANENT_REDIRECT,
        ] {
            let served = serve(status, None).await?;
            let app = GitHubApp::configured().await?;
            let head = json!({"sha": "a".repeat(40), "merge_method": "squash"});
            let merge = |body| {
                let (pool, app, repository) = (&pool, &app, &repository);
                async move {
                    let path = "/pulls/7/merge";
                    request(pool, app, repository, Method::PUT, path, "t", Some(body)).await
                }
            };
            // The fixture merges only the head the body names.
            assert_eq!(merge(&head).await?["merged"], true);
            assert_eq!(served.renamed.github.lock().unwrap().merges, 1);
            assert_eq!(served.calls("PUT repos/owner/repo/pulls/7/merge"), 1);
            assert_eq!(served.calls("PUT repos/new-owner/renamed/pulls/7/merge"), 1);

            // The head filter names the new owner, and a pull request would open there.
            let token = "t";
            list_open_pulls_for_head(&pool, &app, &repository, token, "feat/one", None).await?;
            let query = served
                .renamed
                .github
                .lock()
                .unwrap()
                .last_pulls_query
                .clone();
            assert!(
                query
                    .as_deref()
                    .is_some_and(|query| query.contains("head=new-owner%3Afeat%2Fone")),
                "{query:?}"
            );
            assert_eq!(current_name(&pool, &repository).await, "new-owner/renamed");

            // GitHub redirecting the new name too is an error, not a second retry.
            *served.renamed.resolved.lock().unwrap() = json!({"id": 9, "full_name": "loop/repo"});
            served.renamed.calls.lock().unwrap().clear();
            assert!(merge(&head).await.is_err());
            assert_eq!(served.calls("PUT repos/loop/repo/pulls/7/merge"), 1);
            assert_eq!(served.renamed.calls.lock().unwrap().len(), 3);
            assert_eq!(served.renamed.github.lock().unwrap().merges, 1);
            assert_eq!(served.decoy_hits.load(Ordering::SeqCst), 0);
        }
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_a_rename_invalidates_the_projects_cached_changes() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_rename_epoch", |pool| async move {
        use crate::github::repositories::sync_renamed_repository;
        let (_, _, _, project) = linked_project(&pool).await?;
        let epoch = || super::super::super::cache::project_epoch(project);
        let before = epoch();
        let sync = |name: &'static str| sync_renamed_repository(&pool, 1, 9, name, None);
        assert!(sync("owner/repo").await?.is_empty());
        assert!(sync("owner/..").await?.is_empty());
        assert_eq!(epoch(), before, "nothing changed");
        assert_eq!(sync("owner/renamed").await?, vec![project]);
        assert!(epoch() > before);
        Ok(())
    })
    .await
}
