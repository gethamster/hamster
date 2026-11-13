use super::*;
use system_github_authority::fake::{self, GitHub};

use sqlx::PgPool;

/// Links `login` as if it reached both repositories of installation 1 when it
/// linked, so the live write check is what decides.
async fn link(pool: &PgPool, member: Uuid, login: &str) -> anyhow::Result<()> {
    let id = fake::user_id(login) as i64;
    sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,$3,'{\"1\":[2,3]}') ON CONFLICT(user_id) DO UPDATE SET github_user_id=EXCLUDED.github_user_id,login=EXCLUDED.login,reach=EXCLUDED.reach")
        .bind(member)
        .bind(id)
        .bind(login)
        .execute(pool)
        .await?;
    Ok(())
}

fn pick() -> Vec<Selected> {
    vec![Selected {
        installation_id: 1,
        repository_id: 2,
        base_branch: None,
    }]
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_only_a_member_who_can_push_binds_a_repository() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_bind_guard", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Guard','guard')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')").bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,404,'stale','Organization')").bind(org).execute(&pool).await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        let rows = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM project_repositories WHERE project_id=$1",
            )
            .bind(project)
            .fetch_one(&pool)
            .await
        };

        let unlinked = save_with(&state, &app, actor, org, project, pick()).await;
        assert!(
            matches!(&unlinked, Err(AppError::SourceGitHubReach(message)) if message == "Your GitHub authorization is unavailable."),
            "{unlinked:?}"
        );
        for login in ["reader", "stranger", "imposter", "nobody"] {
            link(&pool, actor, login).await?;
            let refused = save_with(&state, &app, actor, org, project, pick()).await;
            assert!(
                matches!(&refused, Err(AppError::Invalid(message)) if message.contains("write access to acme/two")),
                "{login}: {refused:?}"
            );
        }
        link(&pool, actor, "flaky").await?;
        assert!(matches!(
            save_with(&state, &app, actor, org, project, pick()).await,
            Err(AppError::Unavailable(_))
        ));
        assert_eq!(rows().await?, 0);

        for login in ["writer", "admin"] {
            link(&pool, actor, login).await?;
            sqlx::query("UPDATE member_github_accounts SET reach=reach || '{\"404\":[2]}'::jsonb WHERE user_id=$1")
                .bind(actor).execute(&pool).await?;
            let reached = crate::github::repositories::reachable(&pool, &app, org, actor).await?;
            assert!(reached.all.iter().any(|(_, _, repository)| repository.id == 2));
            assert_eq!(reached.unreachable[0].account, "stale");
            assert_eq!(reached.unreachable[0].reason, "installation_not_connected");
            assert!(!reached.repositories_unavailable(), "A stale installation must not hide the healthy repository picker");
            save_with(&state, &app, actor, org, project, pick()).await?;
            let added_by: Option<Uuid> =
                sqlx::query_scalar("SELECT added_by FROM project_repositories WHERE project_id=$1")
                    .bind(project)
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(added_by, Some(actor), "{login}");
        }
        // Clearing a project's repositories needs no GitHub link.
        sqlx::query("DELETE FROM member_github_accounts WHERE user_id=$1")
            .bind(actor)
            .execute(&pool)
            .await?;
        save_with(&state, &app, actor, org, project, Vec::new()).await?;
        assert_eq!(rows().await?, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_replace_whose_write_fails_changes_nothing() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_replace_atomic", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Atomic','atomic')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')").bind(org).execute(&pool).await?;
        link(&pool, actor, "writer").await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        save_with(&state, &app, actor, org, project, pick()).await?;
        // The second repository's insert fails after the first one's delete ran.
        sqlx::query("CREATE FUNCTION refuse_three() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN IF NEW.repository_id = 3 THEN RAISE EXCEPTION 'refused'; END IF; RETURN NEW; END $$")
            .execute(&pool)
            .await?;
        sqlx::query("CREATE TRIGGER refuse_three BEFORE INSERT ON project_repositories FOR EACH ROW EXECUTE FUNCTION refuse_three()")
            .execute(&pool)
            .await?;
        let both = vec![
            Selected {
                installation_id: 1,
                repository_id: 2,
                base_branch: None,
            },
            Selected {
                installation_id: 1,
                repository_id: 3,
                base_branch: None,
            },
        ];
        assert!(save_with(&state, &app, actor, org, project, both).await.is_err());
        let rows: Vec<(i64, Option<Uuid>)> = sqlx::query_as(
            "SELECT repository_id,added_by FROM project_repositories WHERE project_id=$1",
        )
        .bind(project)
        .fetch_all(&pool)
        .await?;
        assert_eq!(rows, vec![(2, Some(actor))]);
        let audited: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM audit_events WHERE resource_id=$1 AND action='project.repositories'",
        )
        .bind(project)
        .fetch_one(&pool)
        .await?;
        assert_eq!(audited, 1);
        Ok(())
    })
    .await
}

fn choose(installation: i64, repositories: &[i64]) -> Vec<Selected> {
    repositories
        .iter()
        .map(|repository_id| Selected {
            installation_id: installation,
            repository_id: *repository_id,
            base_branch: None,
        })
        .collect()
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_member_lists_and_binds_only_what_they_reach() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_reach", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Reach','reach')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')").bind(org).execute(&pool).await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        // As GitHub listed `two-only` when they linked: acme/two only.
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,'two-only','{\"1\":[2]}')")
            .bind(actor)
            .bind(fake::user_id("two-only") as i64)
            .execute(&pool)
            .await?;
        let listed = app.authority.repositories(&pool, 1, actor).await?;
        assert_eq!(listed.iter().map(|r| r.id).collect::<Vec<_>>(), vec![2]);
        let outside = save_with(&state, &app, actor, org, project, choose(1, &[3])).await;
        assert!(
            matches!(&outside, Err(AppError::SourceGitHubReach(message)) if message == "That repository isn't in your last recorded GitHub push-access snapshot."),
            "{outside:?}"
        );
        // Once they unlink, nothing they reached is listed or bound.
        sqlx::query("DELETE FROM member_github_accounts WHERE user_id=$1")
            .bind(actor)
            .execute(&pool)
            .await?;
        let gone = app.authority.repositories(&pool, 1, actor).await;
        assert!(matches!(&gone, Err(AppError::MustLinkGitHub)), "{gone:?}");
        assert!(save_with(&state, &app, actor, org, project, choose(1, &[2])).await.is_err());
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM project_repositories WHERE project_id=$1")
            .bind(project)
            .fetch_one(&pool)
            .await?;
        assert_eq!(rows, 0);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_in_access_mode_only_a_member_linked_there_who_can_push_binds()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_bind_guard_access", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Access','access')")
            .bind(project)
            .bind(org)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,7,'owner-7','Organization')").bind(org).execute(&pool).await?;
        let (_, api) = GitHub::serve().await?;
        let stand_in = crate::github::access::tests::SandboxAccessStandIn::serve(&api).await?;
        // Another member's link connects 7.
        stand_in.link(Uuid::new_v4());
        let app = stand_in.app(&api);
        let rows = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM project_repositories WHERE project_id=$1",
            )
            .bind(project)
            .fetch_one(&pool)
            .await
        };
        // Linked in Studio, but never where the key is held.
        link(&pool, actor, "two-only").await?;
        let unlinked = save_with(&state, &app, actor, org, project, choose(7, &[2])).await;
        assert!(
            matches!(&unlinked, Err(AppError::SourceGitHubReach(message)) if message == "Your GitHub authorization is unavailable."),
            "{unlinked:?}"
        );
        assert_eq!(rows().await?, 0);
        // Linked there as `two-only`, who reached both when linking but can push to acme/two only now.
        stand_in.link_reaching(actor, "two-only", &[2, 3]);
        let refused = save_with(&state, &app, actor, org, project, choose(7, &[2, 3])).await;
        assert!(
            matches!(&refused, Err(AppError::Invalid(message)) if message.contains("write access to acme/three")),
            "{refused:?}"
        );
        assert_eq!(rows().await?, 0);
        save_with(&state, &app, actor, org, project, choose(7, &[2])).await?;
        assert_eq!(rows().await?, 1);
        Ok(())
    })
    .await
}

/// An organization's project with installation 1, the seeded manager, and
/// another member; answers (state, manager, other, org, project).
async fn two_members(
    pool: &PgPool,
    name: &str,
) -> anyhow::Result<(crate::AppState, Uuid, Uuid, Uuid, Uuid)> {
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let manager: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (other, project) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Other member')")
        .bind(other)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
        .bind(project)
        .bind(org)
        .bind(name)
        .execute(pool)
        .await?;
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')").bind(org).execute(pool).await?;
    Ok((state, manager, other, org, project))
}

async fn bind(
    pool: &PgPool,
    org: Uuid,
    project: Uuid,
    repository: i64,
    binder: Option<Uuid>,
    base: Option<&str>,
) -> anyhow::Result<()> {
    let name = if repository == 2 {
        "acme/two"
    } else {
        "acme/three"
    };
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by,base_branch) VALUES($1,$2,1,$3,$4,'main',$5,$6)")
        .bind(project)
        .bind(org)
        .bind(repository)
        .bind(name)
        .bind(binder)
        .bind(base)
        .execute(pool)
        .await?;
    Ok(())
}

async fn binders(
    pool: &PgPool,
    project: Uuid,
) -> anyhow::Result<Vec<(i64, Option<Uuid>, Option<String>)>> {
    Ok(sqlx::query_as(
        "SELECT repository_id,added_by,base_branch FROM project_repositories WHERE project_id=$1 ORDER BY repository_id",
    )
    .bind(project)
    .fetch_all(pool)
    .await?)
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_save_changes_only_what_the_manager_changed() -> anyhow::Result<()> {
    studio_db::test_util::isolated("github_save_keeps_binders", |pool| async move {
        let (state, manager, other, org, project) = two_members(&pool, "keeps").await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        // The manager reaches only acme/two; acme/three is the other member's.
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,'two-only','{\"1\":[2]}')")
            .bind(manager)
            .bind(fake::user_id("two-only") as i64)
            .execute(&pool)
            .await?;
        bind(&pool, org, project, 2, Some(manager), Some("develop")).await?;
        bind(&pool, org, project, 3, Some(other), None).await?;
        // A base-branch change on acme/two, with acme/three submitted as it was.
        let mut picks = choose(1, &[2, 3]);
        picks[0].base_branch = Some("main".into());
        save_with(&state, &app, manager, org, project, picks).await?;
        assert_eq!(
            binders(&pool, project).await?,
            vec![
                (2, Some(manager), Some("main".into())),
                (3, Some(other), None),
            ]
        );
        // Leaving acme/three out removes it; managing the project is enough.
        save_with(&state, &app, manager, org, project, choose(1, &[2])).await?;
        assert_eq!(binders(&pool, project).await?.len(), 1);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_kept_repository_moves_only_to_a_connected_installation_the_manager_reaches()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_kept_installation", |pool| async move {
        let (state, manager, other, org, project) = two_members(&pool, "oneaccount").await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        bind(&pool, org, project, 2, Some(other), None).await?;
        // acme/two is stored under installation 1; naming it under 7, which this
        // organization did not connect, is refused.
        let refused = save_with(&state, &app, manager, org, project, choose(7, &[2])).await;
        assert!(matches!(&refused, Err(AppError::NotFound)), "{refused:?}");
        assert_eq!(binders(&pool, project).await?, vec![(2, Some(other), None)]);
        // The App was installed again on the account: GitHub gave it installation 7.
        // The manager, who can push there, names the repository and it moves to 7.
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,7,'fixture','Organization')").bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,$2,'two-only','{\"7\":[2]}')")
            .bind(manager)
            .bind(fake::user_id("two-only") as i64)
            .execute(&pool)
            .await?;
        // A repository that stays under 1 cannot share the project with one under 7.
        bind(&pool, org, project, 3, Some(other), None).await?;
        let mixed = choose(7, &[2]).into_iter().chain(choose(1, &[3])).collect();
        let refused = save_with(&state, &app, manager, org, project, mixed).await;
        assert!(
            matches!(&refused, Err(AppError::Invalid(message)) if message.contains("one GitHub account per project")),
            "{refused:?}"
        );
        save_with(&state, &app, manager, org, project, choose(7, &[2])).await?;
        let moved: Vec<(i64, i64, Option<Uuid>)> = sqlx::query_as(
            "SELECT installation_id,repository_id,added_by FROM project_repositories WHERE project_id=$1",
        )
        .bind(project)
        .fetch_all(&pool)
        .await?;
        assert_eq!(moved, vec![(7, 2, Some(manager))]);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_deleted_binder_is_replaced_by_naming_the_selected_repository()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_take_over", |pool| async move {
        let (state, manager, deleted, org, project) = two_members(&pool, "takeover").await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        bind(&pool, org, project, 3, Some(deleted), Some("develop")).await?;
        sqlx::query("DELETE FROM users WHERE id=$1")
            .bind(deleted).execute(&pool).await?;
        let waiting = crate::github::repositories::selected(&pool, Some(&app), org, Some(project)).await?;
        assert_eq!(waiting.repositories.len(), 1);
        assert_eq!(waiting.repositories[0].waiting.map(|why| why.code()), Some("binder_gone"));
        assert_eq!(binders(&pool, project).await?, vec![(3, None, Some("develop".into()))]);

        // One save names the only selected repository, without discarding its branch.
        link(&pool, manager, "writer").await?;
        save_with(&state, &app, manager, org, project, choose(1, &[3])).await?;
        assert_eq!(binders(&pool, project).await?, vec![(3, Some(manager), Some("develop".into()))]);
        let ready = crate::github::repositories::selected(&pool, Some(&app), org, Some(project)).await?;
        assert!(!ready.unavailable);
        assert_eq!(ready.repositories.len(), 1);
        assert!(ready.repositories[0].waiting.is_none());

        // A manager without push access cannot claim even an already-selected row.
        sqlx::query("UPDATE project_repositories SET added_by=NULL WHERE project_id=$1")
            .bind(project).execute(&pool).await?;
        link(&pool, manager, "two-only").await?;
        let mut picks = choose(1, &[3]);
        picks[0].base_branch = Some("main".into());
        let refused = save_with(&state, &app, manager, org, project, picks).await;
        assert!(
            matches!(&refused, Err(AppError::Invalid(message)) if message.contains("write access to acme/three")),
            "{refused:?}"
        );
        assert_eq!(binders(&pool, project).await?, vec![(3, None, Some("develop".into()))]);

        // Naming a repository never replaces a living binder, even without actor push access.
        let survivor = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Existing binder')")
            .bind(survivor).execute(&pool).await?;
        sqlx::query("UPDATE project_repositories SET added_by=$2 WHERE project_id=$1")
            .bind(project).bind(survivor).execute(&pool).await?;
        save_with(&state, &app, manager, org, project, choose(1, &[3])).await?;
        assert_eq!(binders(&pool, project).await?, vec![(3, Some(survivor), Some("develop".into()))]);
        Ok(())
    })
    .await
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_a_member_linked_before_reach_was_recorded_reconnects_to_list_and_still_mints()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("github_null_reach", |pool| async move {
        let (state, manager, _, org, project) = two_members(&pool, "nullreach").await?;
        let (_, api) = GitHub::serve().await?;
        let app = GitHubApp::fixture(&api);
        // Linked as `writer` by an earlier build: no reach recorded.
        sqlx::query("INSERT INTO member_github_accounts(user_id,github_user_id,login) VALUES($1,$2,'writer')")
            .bind(manager)
            .bind(fake::USER_ID as i64)
            .execute(&pool)
            .await?;
        bind(&pool, org, project, 2, Some(manager), None).await?;
        // Without recorded authorization, nothing new is listed or chosen.
        let listed = app.authority.repositories(&pool, 1, manager).await;
        assert!(matches!(&listed, Err(AppError::MustLinkGitHub)), "{listed:?}");
        let refused = save_with(&state, &app, manager, org, project, choose(1, &[2, 3])).await;
        assert!(
            matches!(&refused, Err(AppError::SourceGitHubReach(message)) if message == "Your GitHub authorization is unavailable."),
            "{refused:?}"
        );
        // What they already chose keeps minting.
        assert!(matches!(
            crate::github::tokens::rotate(&pool, &app, org, project).await?,
            crate::github::tokens::Rotation::Token { .. }
        ));
        Ok(())
    })
    .await
}
