//! A thread keeps its checkouts when GitHub renames or transfers a repository.
use super::*;
use crate::source::{github::guard_tests::running_thread, providers::providers_in};

fn binding(provider: Provider, id: &str, name: &str) -> RepositoryBinding {
    RepositoryBinding {
        provider,
        repository_id: id.into(),
        full_name: name.into(),
        base_branch: "main".into(),
        remote: None,
    }
}

#[test]
fn a_github_repository_is_its_id_and_an_our_git_one_also_its_name() {
    let old = binding(Provider::Github, "2", "old-owner/old-repo");
    let new = binding(Provider::Github, "2", "new-owner/new-repo");
    assert!(same_repository(&old, &new));
    // A name reused by another repository is another repository.
    assert!(!same_repository(
        &old,
        &binding(Provider::Github, "3", "old-owner/old-repo")
    ));
    let moved = RepositoryBinding {
        remote: Some("https://git.example.test/new.git".into()),
        ..new.clone()
    };
    assert!(!same_repository(&old, &moved));
    let ours = binding(Provider::OurGit, "2", "team/app");
    assert!(same_repository(&ours, &ours.clone()));
    assert!(!same_repository(
        &ours,
        &binding(Provider::OurGit, "2", "team/renamed")
    ));
    assert!(!same_repository(
        &ours,
        &binding(Provider::Github, "2", "team/app")
    ));
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real PostgreSQL"]
async fn postgres_an_active_thread_keeps_its_checkout_across_a_github_rename() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("github_rename_thread", |pool| async move {
        let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
        let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
        let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Rename','rename')")
            .bind(project).bind(org).execute(&pool).await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
            .bind(project).bind(org).bind(actor).execute(&pool).await?;
        sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,1,'fixture','Organization')")
            .bind(org).execute(&pool).await?;
        for (id, name) in [(2_i64, "old-owner/old-repo"), (3, "old-owner/never-checked-out")] {
            sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch,added_by) VALUES($1,$2,1,$3,$4,'main',$5)")
                .bind(project).bind(org).bind(id).bind(name).bind(actor).execute(&pool).await?;
        }
        let (thread, context) = running_thread(&pool, org, project, actor).await?;
        // No recorded path, as before `checkout_paths`: the directory is the recorded short name.
        sqlx::query("INSERT INTO thread_source_bindings(thread_id,project_id,repositories) VALUES($1,$2,$3)")
            .bind(thread).bind(project)
            .bind(json!([{"provider":"github","repositoryId":"2","fullName":"old-owner/old-repo","defaultBranch":"main"}]))
            .execute(&pool).await?;
        let authorize = |path: &'static str| {
            let (state, context) = (&state, &context);
            async move { authorize_remote(state, context, 1, thread, &json!({"path": path})).await }
        };
        let rename = |id: i64, name: &'static str| {
            sqlx::query("UPDATE project_repositories SET full_name=$2 WHERE repository_id=$1")
                .bind(id).bind(name).execute(&pool)
        };
        assert!(authorize("old-owner/old-repo.git").await.is_ok());
        let before = providers_in(&pool, thread, actor).await?;

        rename(2, "new-owner/new-repo").await?;

        for path in ["old-owner/old-repo.git", "new-owner/new-repo.git", "New-Owner/New-Repo.git"] {
            let answer = authorize(path).await;
            assert!(answer.is_ok(), "{path}: {answer:?}");
        }
        for path in [
            "old-owner/never-checked-out.git",
            "old-owner/new-repo.git",
            "new-owner/old-repo.git",
            "new-owner/new-repo",
        ] {
            assert!(matches!(authorize(path).await, Err(AppError::Forbidden)), "{path}");
        }
        assert_eq!(providers_in(&pool, thread, actor).await?, before);
        let mut tx = pool.begin().await?;
        let restored = restore_sources(&mut tx, thread, project, org, actor).await?;
        tx.commit().await?;
        assert_eq!(restored.as_array().map(Vec::len), Some(1), "{restored}");
        assert_eq!(restored[0]["repository"]["fullName"], "new-owner/new-repo");
        assert_eq!(restored[0]["repository"]["repositoryId"], "2");
        assert_eq!(restored[0]["directory"], "old-repo", "the checkout does not move");

        // Another selected repository takes the old name: that name is now the other one,
        // which this thread never checked out.
        rename(3, "old-owner/old-repo").await?;
        assert!(matches!(authorize("old-owner/old-repo.git").await, Err(AppError::Forbidden)));
        assert!(authorize("new-owner/new-repo.git").await.is_ok());

        // The repository leaves the project: neither name works.
        sqlx::query("DELETE FROM project_repositories WHERE repository_id=2").execute(&pool).await?;
        for path in ["old-owner/old-repo.git", "new-owner/new-repo.git"] {
            assert!(matches!(authorize(path).await, Err(AppError::Forbidden)), "{path}");
        }
        Ok(())
    })
    .await
}
