//! `repository` events, and missed ones, keep `project_repositories` at GitHub's current name.
use super::*;

const SECRET: &str = "rename-secret";

/// The stored name and default branch of `project`'s repository.
async fn stored(pool: &PgPool, project: Uuid) -> anyhow::Result<(String, String)> {
    Ok(sqlx::query_as(
        "SELECT full_name,default_branch FROM project_repositories WHERE project_id=$1",
    )
    .bind(project)
    .fetch_one(pool)
    .await?)
}

async fn signed(router: &axum::Router, event: &str, body: Value) -> StatusCode {
    let body = serde_json::to_vec(&body).unwrap();
    let signature = sign_payload(SECRET.as_bytes(), &body);
    send_webhook(router, event, Some(&signature), body).await
}

fn repository_event(action: &str, installation: i64, repository: i64, name: &str) -> Value {
    json!({
        "action": action,
        "installation": {"id": installation},
        "repository": {"id": repository, "full_name": name, "default_branch": "main"},
    })
}

/// Another project selecting `repository` through `installation`, in `org`.
async fn select(
    pool: &PgPool,
    org: Uuid,
    installation: i64,
    repository: i64,
    slug: &str,
) -> anyhow::Result<Uuid> {
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO organizations(id,name,slug) VALUES($1,$2,$2) ON CONFLICT DO NOTHING")
        .bind(org)
        .bind(format!("org-{slug}"))
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,$2,'owner','Organization') ON CONFLICT DO NOTHING")
        .bind(org)
        .bind(installation)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
        .bind(project)
        .bind(org)
        .bind(slug)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,$3,$4,'owner/repo','main')")
        .bind(project)
        .bind(org)
        .bind(installation)
        .bind(repository)
        .execute(pool)
        .await?;
    Ok(project)
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_repository_renamed_webhook_updates_the_selected_repository()
-> anyhow::Result<()> {
    let _serial = WEBHOOK_TEST_LOCK.lock().await;
    studio_db::test_util::isolated("github_webhook_renamed", |pool| async move {
        let state = test_state(&pool).await?;
        let (_, org, project, _) =
            seed_github_project_and_adopted_pr(&pool, &state, 42, 9, 7, "renamed").await?;
        // Every organization that connected the installation has the same repository.
        let shared = select(&pool, Uuid::new_v4(), 42, 9, "shared").await?;
        // The same repository id under another installation, and another id under this one.
        let elsewhere = select(&pool, Uuid::new_v4(), 43, 9, "elsewhere").await?;
        let sibling = select(&pool, org, 42, 10, "sibling").await?;
        let router = crate::router(state.clone());
        let _guard = install_test_webhook_secret(Some(SECRET.into()));
        let name = |name: &str| (name.to_owned(), "main".to_owned());

        let renamed = repository_event("renamed", 42, 9, "owner/renamed");
        assert_eq!(
            signed(&router, "repository", renamed.clone()).await,
            StatusCode::OK
        );
        assert_eq!(stored(&pool, project).await?, name("owner/renamed"));
        assert_eq!(stored(&pool, shared).await?, name("owner/renamed"));
        for other in [elsewhere, sibling] {
            assert_eq!(stored(&pool, other).await?, name("owner/repo"));
        }

        let transferred = repository_event("transferred", 42, 9, "new-owner/renamed");
        assert_eq!(
            signed(&router, "repository", transferred).await,
            StatusCode::OK
        );
        assert_eq!(stored(&pool, project).await?, name("new-owner/renamed"));

        // `edited` brings a new default branch; one the database refuses is left out.
        let mut edited = repository_event("edited", 42, 9, "new-owner/renamed");
        edited["repository"]["default_branch"] = json!("trunk");
        assert_eq!(
            signed(&router, "repository", edited.clone()).await,
            StatusCode::OK
        );
        let trunk = ("new-owner/renamed".to_owned(), "trunk".to_owned());
        assert_eq!(stored(&pool, project).await?, trunk);
        for branch in [String::new(), "b".repeat(256)] {
            edited["repository"]["default_branch"] = json!(branch);
            assert_eq!(
                signed(&router, "repository", edited.clone()).await,
                StatusCode::OK
            );
            assert_eq!(stored(&pool, project).await?, trunk);
        }

        // Nothing here names a repository to change.
        let mut no_installation = repository_event("renamed", 42, 9, "owner/other");
        no_installation
            .as_object_mut()
            .unwrap()
            .remove("installation");
        let mut no_name = repository_event("renamed", 42, 9, "owner/other");
        no_name["repository"]
            .as_object_mut()
            .unwrap()
            .remove("full_name");
        let mut ignored = vec![
            no_installation,
            no_name,
            repository_event("deleted", 42, 9, "owner/other"),
            repository_event("renamed", 999, 9, "owner/other"),
            repository_event("renamed", 42, 999, "owner/other"),
        ];
        for bad in [
            "",
            "owner",
            "owner/",
            "/repo",
            "owner/repo/pulls",
            "owner/..",
            "../repo",
            "./repo",
            "owner/.",
            "owner/re po",
            "owner/repo?x=1",
            "owner/repo#1",
            "owner/%2e%2e",
        ] {
            ignored.push(repository_event("renamed", 42, 9, bad));
        }
        for event in ignored {
            assert_eq!(
                signed(&router, "repository", event.clone()).await,
                StatusCode::OK,
                "{event}"
            );
            assert_eq!(stored(&pool, project).await?, trunk, "{event}");
        }

        // A body that is no repository event, and one GitHub did not sign.
        assert_eq!(
            signed(&router, "repository", json!({"action": "renamed"})).await,
            StatusCode::BAD_REQUEST
        );
        let body = serde_json::to_vec(&renamed)?;
        let forged = sign_payload(b"another-secret", &body);
        assert_eq!(
            send_webhook(&router, "repository", Some(&forged), body).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(stored(&pool, project).await?, trunk);

        // GitHub hears that a name was not stored, so it can deliver the event again.
        sqlx::query("ALTER TABLE project_repositories RENAME TO away")
            .execute(&pool)
            .await?;
        assert_eq!(
            signed(&router, "repository", renamed).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_missed_rename_heals_on_the_next_push_or_pull_request() -> anyhow::Result<()> {
    let _serial = WEBHOOK_TEST_LOCK.lock().await;
    studio_db::test_util::isolated("github_webhook_missed", |pool| async move {
        let state = test_state(&pool).await?;
        let (_, _, project, _) =
            seed_github_project_and_adopted_pr(&pool, &state, 42, 9, 7, "missed").await?;
        let router = crate::router(state.clone());
        let _guard = install_test_webhook_secret(Some(SECRET.into()));
        let push = |name: &str| json!({"installation": {"id": 42}, "repository": {"id": 9, "full_name": name}});
        let pull = |name: &str, head: i64| {
            json!({
                "action": "edited",
                "installation": {"id": 42},
                "repository": {"id": 9, "full_name": name},
                "pull_request": {
                    "number": 7,
                    "head": {"sha": "a".repeat(40), "repo": {"id": head, "full_name": "fork/repo"}},
                    "base": {"repo": {"id": 9, "full_name": name}},
                },
            })
        };

        assert_eq!(signed(&router, "push", push("owner/pushed")).await, StatusCode::OK);
        assert_eq!(stored(&pool, project).await?.0, "owner/pushed");
        assert_eq!(signed(&router, "pull_request", pull("owner/pulled", 9)).await, StatusCode::OK);
        assert_eq!(stored(&pool, project).await?.0, "owner/pulled");
        // A fork's pull request names this repository too, never the fork as it.
        assert_eq!(signed(&router, "pull_request", pull("owner/forked", 77)).await, StatusCode::OK);
        assert_eq!(stored(&pool, project).await?.0, "owner/forked");

        for (event, body) in [("push", push("owner/..")), ("pull_request", pull("../repo", 9))] {
            assert_eq!(signed(&router, event, body).await, StatusCode::OK);
            assert_eq!(stored(&pool, project).await?.0, "owner/forked");
        }
        Ok(())
    })
    .await
}
