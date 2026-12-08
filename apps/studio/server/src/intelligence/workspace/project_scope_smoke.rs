//! Chief's thread listing within an agent connection's project; isolated schema.
//!
//! Foundry, 2026-12-02: an ask over a member's MCP connection runs within that connection's
//! project. The listing named threads of every project, and the check of what the result
//! cites (`sources::capture`) refused the whole call with 403 for the other projects' threads.
use super::*;
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_a_connection_scoped_listing_names_only_threads_it_may_cite() -> anyhow::Result<()>
{
    studio_db::test_util::isolated("listing_project_scope", exercise).await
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
            installation: "listing-scope-smoke".into(),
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
    let mut threads = Vec::new();
    for (name, slug) in [("System", "system"), ("OpenShell", "openshell")] {
        let project = Uuid::new_v4();
        sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$4)")
            .bind(project)
            .bind(org)
            .bind(name)
            .bind(slug)
            .execute(&pool)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(admin).execute(&pool).await?;
        let thread = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)").bind(thread).bind(org).bind(project).bind(admin).execute(&pool).await?;
        sqlx::query(
            "INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,'OpenShell release version')",
        )
        .bind(thread)
        .bind(format!("{name} versioning"))
        .execute(&pool)
        .await?;
        threads.push((project, thread));
    }
    let (home, home_thread) = threads[0];
    let (_other_project, other_thread) = threads[1];

    // A project-scoped Studio Chief conversation (without an external grant) must not close or
    // reopen threads in another project of the same organization.
    let mut project_chief = crate::intelligence::browser_context(&state, admin, org, None).await?;
    project_chief.project_id = Some(home);
    assert!(matches!(
        close_thread(
            &state,
            &project_chief,
            json!({"threadId": other_thread, "operationId": "cross-close", "reason": "dropped"}),
        )
        .await,
        Err(AppError::NotFound)
    ));
    assert!(matches!(
        close_thread(
            &state,
            &project_chief,
            json!({
                "threadId": home_thread,
                "operationId": "cross-replace",
                "reason": "replaced",
                "replacedBy": other_thread
            }),
        )
        .await,
        Err(AppError::NotFound)
    ));
    assert!(matches!(
        reopen_thread(
            &state,
            &project_chief,
            json!({"threadId": other_thread, "operationId": "cross-reopen", "reason": "retry"}),
        )
        .await,
        Err(AppError::NotFound)
    ));

    // Unscoped, the admin lists both projects' threads.
    let context = crate::intelligence::browser_context(&state, admin, org, None).await?;
    for q in [None, Some("openshell")] {
        assert_eq!(listed(&state, &context, q).await?.len(), 2, "q={q:?}");
    }

    // Within the connection's project, both the newest-threads listing and a title search name
    // only that project's thread, and every thread they name may be cited under that scope.
    let scoped = AppState {
        authz: Arc::new(state.authz.within_project(org, home, Uuid::new_v4())),
        ..state.clone()
    };
    let context = crate::intelligence::browser_context(&scoped, admin, org, None).await?;
    for q in [None, Some("openshell")] {
        let ids = listed(&scoped, &context, q).await?;
        let mut conn = pool.acquire().await?;
        assert!(
            crate::intelligence::knowledge::all_accessible(&scoped, &mut conn, &context, &ids)
                .await?,
            "every listed thread passes the citation check, q={q:?}"
        );
        assert_eq!(ids, vec![home_thread], "listing with q={q:?}");
    }
    Ok(())
}

async fn listed(
    state: &AppState,
    context: &ExecutionContext,
    q: Option<&str>,
) -> anyhow::Result<Vec<Uuid>> {
    let mut args = json!({"kind": "threads"});
    if let Some(q) = q {
        args["q"] = json!(q);
    }
    let rows = execute(state, context, "workspace.context", args).await?;
    Ok(rows
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row["id"].as_str()?.parse().ok())
        .collect())
}
