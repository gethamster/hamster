use super::*;
use crate::source::{Provider, project_sources};

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_our_git_selection_retains_multiple_current_repositories() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("source_selection", 6).await?;
    let result = exercise(scratch.pool()).await;
    scratch.drop().await?;
    result
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    unsafe {
        std::env::set_var("STUDIO_SANDBOX_ACCESS_TENANT", "source-selection-test");
    }
    let (state, _app, _cookie, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let project = Uuid::new_v4();
    let other = Uuid::new_v4();
    for (id, slug) in [(project, "source-one"), (other, "source-two")] {
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
            .bind(id)
            .bind(org)
            .bind(slug)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) SELECT $1,$2,$1,$2,'project',user_id FROM memberships WHERE org_id=$2 LIMIT 1 ON CONFLICT DO NOTHING").bind(id).bind(org).execute(&pool).await?;
    }
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,91,'fixture','Organization')").bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,91,92,'team/github','main')").bind(project).bind(org).execute(&pool).await?;
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let other_id = Uuid::new_v4();
    for (id, owner, name, branch) in [
        (first, project, "team/first", "main"),
        (second, project, "team/second", "release/2026"),
        (other_id, other, "team/other", "main"),
    ] {
        let provider = system_provider_library::connection_name(&id.simple().to_string());
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'source-selection-test','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')")
            .bind(id)
            .bind(format!("source-{id}"))
            .bind(org)
            .bind(actor)
            .bind(provider)
            .bind(system_provider_library::profile_name(&id.simple().to_string()))
            .bind(json!({"remote":format!("https://source.example.test/{name}.git")}))
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch) VALUES($1,$2,$3,$4)")
            .bind(id)
            .bind(owner)
            .bind(name)
            .bind(branch)
            .execute(&pool)
            .await?;
    }
    assert_eq!(
        project_sources(&pool, project).await?[0].binding.provider,
        Provider::Github
    );
    for repository_id in [first, second] {
        let response = select(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(Selection::Add(AddSelection { repository_id })),
        )
        .await?;
        assert_eq!(response.0["repositoryId"], json!(repository_id));
    }
    let source_status =
        crate::source::status::get(State(state.clone()), user, Path((org, project)))
            .await?
            .0;
    assert_eq!(source_status["provider"], "our_git");
    assert_eq!(
        source_status["repositories"][0]["repositoryId"],
        json!(first)
    );
    assert_eq!(
        source_status["repositories"][1]["repositoryId"],
        json!(second)
    );
    assert_eq!(
        source_status["repositories"][1]["defaultBranch"],
        "release/2026"
    );
    assert_eq!(source_status["connections"].as_array().unwrap().len(), 2);

    let replace = |repository_ids| {
        select(
            State(state.clone()),
            user,
            Path((org, project)),
            Json(Selection::Replace(ReplaceSelection { repository_ids })),
        )
    };
    assert!(matches!(
        replace(vec![first, other_id]).await,
        Err(AppError::NotFound)
    ));
    assert_eq!(project_sources(&pool, project).await?.len(), 2);
    let selected = replace(vec![second]).await?.0;
    assert_eq!(selected, replace(vec![second]).await?.0);
    assert_eq!(
        project_sources(&pool, project).await?[0]
            .binding
            .repository_id,
        second.to_string()
    );

    sqlx::query("UPDATE provider_connections SET state='revoked' WHERE id=$1")
        .bind(second)
        .execute(&pool)
        .await?;
    // A revoked Our Git connection does not activate the dormant GitHub selection.
    assert!(project_sources(&pool, project).await?.is_empty());
    assert_eq!(replace(vec![]).await?.0["repositoryIds"], json!([]));
    let github = &project_sources(&pool, project).await?[0];
    assert_eq!(github.binding.provider, Provider::Github);
    // Its binder never linked GitHub: the repository waits, and nothing reads it.
    assert_eq!(github.tip().await?, None);

    sqlx::query("UPDATE projects SET archived_at=now() WHERE id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    // An archived project is refused: its Git permission no longer applies.
    assert!(matches!(
        replace(vec![first]).await,
        Err(AppError::NotFound | AppError::Forbidden)
    ));
    assert!(project_sources(&pool, project).await?.is_empty());
    Ok(())
}
