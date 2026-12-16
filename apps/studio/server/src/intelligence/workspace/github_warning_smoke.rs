//! `workspace.create_thread` non-blocking GitHub connection warning; isolated schema.
use super::*;
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_create_thread_warns_when_github_member_unlinked() -> anyhow::Result<()> {
    studio_db::test_util::isolated("create_thread_github_warning", exercise).await
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: String::new(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "github-warning-smoke".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let admin = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Instance admin')")
        .bind(admin)
        .execute(&pool)
        .await?;
    let org = state.authz.bootstrap_org(admin).await?;

    // 1. GitHub-backed project
    let gh_project = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'GitHub App','github-app')",
    )
    .bind(gh_project)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)",
    )
    .bind(gh_project)
    .bind(org)
    .bind(admin)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO github_installations(org_id,installation_id,account_login,account_type) VALUES($1,42,'acme','Organization')",
    )
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO project_repositories(project_id,org_id,installation_id,repository_id,full_name,default_branch) VALUES($1,$2,42,9001,'acme/web','main')",
    )
    .bind(gh_project)
    .bind(org)
    .execute(&pool)
    .await?;

    // 2. Our Git project
    let our_git_project = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Our Git App','our-git-app')",
    )
    .bind(our_git_project)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)",
    )
    .bind(our_git_project)
    .bind(org)
    .bind(admin)
    .execute(&pool)
    .await?;
    let repo_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'ghwarn','our-git','token','ghwarn','organization',$2,'ghwarn','ghwarn','ghwarn','active')",
    )
    .bind(repo_id)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query(
        "INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'acme/internal','main',true)",
    )
    .bind(repo_id)
    .bind(our_git_project)
    .execute(&pool)
    .await?;

    let mut context = crate::intelligence::browser_context(&state, admin, org, None).await?;
    context.project_id = Some(gh_project);

    // Case A: GitHub-backed project + unlinked member -> non-blocking thread creation WITH warning.
    let unlinked = execute(
        &state,
        &context,
        "workspace.create_thread",
        json!({
            "idea": "Add status endpoint on GitHub project",
            "projectId": gh_project,
            "operationId": "gh-unlinked-thread"
        }),
    )
    .await?;
    assert!(
        unlinked["id"].as_str().is_some(),
        "thread should be created"
    );
    assert_eq!(unlinked["mustConnectGitHub"], json!(true));
    assert_eq!(unlinked["warning"], json!(UNLINKED_GITHUB_WARNING));

    // Case B: Our Git project + unlinked member -> NO warning.
    context.project_id = Some(our_git_project);
    let our_git = execute(
        &state,
        &context,
        "workspace.create_thread",
        json!({
            "idea": "Add status endpoint on Our Git project",
            "projectId": our_git_project,
            "operationId": "our-git-unlinked-thread"
        }),
    )
    .await?;
    assert!(our_git["id"].as_str().is_some(), "thread should be created");
    assert!(our_git.get("mustConnectGitHub").is_none());
    assert!(our_git.get("warning").is_none());

    // Case C: GitHub-backed project + linked member (reach present) -> NO warning.
    sqlx::query(
        "INSERT INTO member_github_accounts(user_id,github_user_id,login,reach) VALUES($1,1001,'octocat','{\"42\":[9001]}')",
    )
    .bind(admin)
    .execute(&pool)
    .await?;
    context.project_id = Some(gh_project);
    let linked = execute(
        &state,
        &context,
        "workspace.create_thread",
        json!({
            "idea": "Add status endpoint after linking GitHub",
            "projectId": gh_project,
            "operationId": "gh-linked-thread"
        }),
    )
    .await?;
    assert!(linked["id"].as_str().is_some(), "thread should be created");
    assert!(linked.get("mustConnectGitHub").is_none());
    assert!(linked.get("warning").is_none());

    println!(
        "LIVE_EVIDENCE_UNLINKED={}",
        serde_json::to_string(&json!({
            "id": unlinked["id"],
            "title": unlinked["title"],
            "projectId": unlinked["projectId"],
            "mustConnectGitHub": unlinked["mustConnectGitHub"],
            "warning": unlinked["warning"],
        }))?
    );
    println!(
        "LIVE_EVIDENCE_LINKED={}",
        serde_json::to_string(&json!({
            "id": linked["id"],
            "title": linked["title"],
            "projectId": linked["projectId"],
            "mustConnectGitHub": linked.get("mustConnectGitHub"),
            "warning": linked.get("warning"),
        }))?
    );
    println!(
        "LIVE_EVIDENCE_OUR_GIT={}",
        serde_json::to_string(&json!({
            "id": our_git["id"],
            "title": our_git["title"],
            "projectId": our_git["projectId"],
            "mustConnectGitHub": our_git.get("mustConnectGitHub"),
            "warning": our_git.get("warning"),
        }))?
    );
    Ok(())
}
