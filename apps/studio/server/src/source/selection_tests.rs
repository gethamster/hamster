use super::*;
use crate::source::{providers_in, thread_repositories};

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL; run alone"]
async fn postgres_our_git_selection_preserves_thread_source_and_scopes_credentials()
-> anyhow::Result<()> {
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
    }
    sqlx::query("INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,91,'fixture','Organization')").bind(org).execute(&pool).await?;
    sqlx::query("INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,91,92,'team/github','main')").bind(project).bind(org).execute(&pool).await?;
    let before = Uuid::new_v4();
    let after = Uuid::new_v4();
    let unrelated = Uuid::new_v4();
    for (id, project) in [(before, project), (after, project), (unrelated, other)] {
        sqlx::query("INSERT INTO resources(id,org_id,project_id,kind,creator_id) VALUES($1,$2,$3,'thread',$4)").bind(id).bind(org).bind(project).bind(actor).execute(&pool).await?;
    }
    let mut tx = pool.begin().await?;
    assert_eq!(
        thread_repositories(&mut tx, before, actor).await?.0[0]["provider"],
        "github"
    );
    tx.commit().await?;
    let id = Uuid::new_v4();
    let name = system_provider_library::connection_name(&id.simple().to_string());
    let remote = "https://source.example.test/team/our-git.git";
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'source-selection-test','our-git','token',$2,'organization',$3,$4,'Our Git',$5,$6,$7,'active')")
        .bind(id).bind(format!("source-{id}")).bind(org).bind(actor).bind(&name).bind(system_provider_library::profile_name(&id.simple().to_string())).bind(json!({"remote":remote})).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch) VALUES($1,$2,'team/our-git','main')").bind(id).bind(project).execute(&pool).await?;
    let user = CurrentUser {
        user_id: actor,
        session_id: Uuid::new_v4(),
    };
    assert_eq!(
        crate::source::status::get(State(state.clone()), user, Path((org, project)))
            .await?
            .0["provider"],
        "github"
    );
    assert!(matches!(
        select(
            State(state.clone()),
            user,
            Path((org, other)),
            Json(Selection { repository_id: id })
        )
        .await,
        Err(AppError::NotFound)
    ));
    let selected = select(
        State(state.clone()),
        user,
        Path((org, project)),
        Json(Selection { repository_id: id }),
    )
    .await?
    .0;
    let replay = select(
        State(state.clone()),
        user,
        Path((org, project)),
        Json(Selection { repository_id: id }),
    )
    .await?
    .0;
    assert_eq!(selected, replay);
    let source_status =
        crate::source::status::get(State(state.clone()), user, Path((org, project)))
            .await?
            .0;
    assert_eq!(source_status["provider"], "our_git");
    assert_eq!(source_status["connection"]["id"], json!(id));
    assert!(!source_status.to_string().contains(&name));
    assert!(
        crate::source::status::get(State(state.clone()), user, Path((org, other)))
            .await?
            .0["repositories"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let mut tx = pool.begin().await?;
    let binding = thread_repositories(&mut tx, after, actor).await?.0;
    assert_eq!(binding[0]["provider"], "our_git");
    assert_eq!(binding[0]["remote"], remote);
    assert_eq!(
        thread_repositories(&mut tx, before, actor).await?.0[0]["provider"],
        "github"
    );
    assert_eq!(
        thread_repositories(&mut tx, unrelated, actor).await?.0,
        json!([])
    );
    tx.commit().await?;
    assert_eq!(
        providers_in(&pool, after, actor).await?.as_slice(),
        std::slice::from_ref(&name)
    );
    assert_eq!(
        providers_in(&pool, before, actor).await?,
        [crate::github::tokens::repo_provider(project)]
    );
    assert!(providers_in(&pool, unrelated, actor).await?.is_empty());
    sqlx::query("UPDATE our_git_repositories SET selected=false WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await?;
    assert_eq!(providers_in(&pool, after, actor).await?, [name]);
    sqlx::query("UPDATE provider_connections SET state='revoked' WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await?;
    assert!(providers_in(&pool, after, actor).await?.is_empty());
    sqlx::query("UPDATE our_git_repositories SET selected=true WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await?;
    assert_eq!(
        crate::source::status::get(State(state.clone()), user, Path((org, project)))
            .await?
            .0["connection"]["state"],
        "revoked"
    );
    let blocked = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO resources(id,org_id,project_id,kind,creator_id) VALUES($1,$2,$3,'thread',$4)",
    )
    .bind(blocked)
    .bind(org)
    .bind(project)
    .bind(actor)
    .execute(&pool)
    .await?;
    assert!(providers_in(&pool, blocked, actor).await?.is_empty());
    let mut tx = pool.begin().await?;
    assert!(matches!(
        thread_repositories(&mut tx, blocked, actor).await,
        Err(AppError::Unavailable(_))
    ));
    tx.rollback().await?;
    assert_eq!(
        providers_in(&pool, before, actor).await?,
        [crate::github::tokens::repo_provider(project)]
    );
    Ok(())
}
