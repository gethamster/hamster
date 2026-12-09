//! Real PostgreSQL and HTTP coverage of the watch's backend resolution.
use super::*;
use axum::{Json, Router, routing::get};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; run alone"]
async fn postgres_release_watch_resolves_repository_scope_before_project_binding()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("release_watch_scope", exercise).await
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _environment = crate::integrations::conversations::fake_harness::Environment::keys(&[
        "STUDIO_MANAGED_RELEASES_URL",
        "STUDIO_BACKEND_CREDENTIALS_JSON",
        "STUDIO_MANAGED_RELEASES_ORGANIZATIONS",
        "STUDIO_MANAGED_RELEASES_TOKEN",
    ]);
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let (state, _, _, session) = crate::model_access::smoke::seed(pool.clone()).await?;
    let actor: Uuid = serde_json::from_value(session["user"]["id"].clone())?;
    let org: Uuid = serde_json::from_value(session["organizations"][0]["id"].clone())?;
    let (project, thread, repository) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Watch','watch')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    for (id, parent, kind) in [(project, org, "project"), (thread, project, "thread")] {
        sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id,data) VALUES($1,$2,$3,$4,$5,$6,'{\"title\":\"Watch releases\"}')")
            .bind(id).bind(org).bind(project).bind(parent).bind(kind).bind(actor).execute(&pool).await?;
    }
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,created_by,label,provider_name,profile_name,public_config,state) VALUES($1,'fixture','our-git','token','watch-source','organization',$2,$3,'Our Git','watch-source','watch-source','{}','active')")
        .bind(repository).bind(org).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'fixture/watch','main',true)")
        .bind(repository).bind(project).execute(&pool).await?;
    let commit = "b".repeat(40);
    let tree = "c".repeat(40);
    let submission = Uuid::new_v4();
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,approved_by,approved_at,merge_sha) VALUES($1,$2,$3,$4,$5,$5,$6,'merged',$7,$7,now(),$5)")
        .bind(submission).bind(project).bind(thread).bind(repository).bind(&commit).bind(&tree).bind(actor).execute(&pool).await?;
    sqlx::query("INSERT INTO source_merged_revisions(project_id,provider,repository_id,branch_ref,commit_sha,tree_sha,approval_reference,merged_at) VALUES($1,'our_git',$2,'refs/heads/main',$3,$4,$5,now())")
        .bind(project).bind(repository.to_string()).bind(&commit).bind(&tree).bind(format!("our_git:{submission}")).execute(&pool).await?;

    let mut publish = super::super::tests::build_detail("publish");
    publish["build"]["source"]["repository_id"] = json!(repository);
    publish["publications"] = json!([{
        "tenant_id":"tenant", "project_id":"project", "build_id":publish["build"]["id"],
        "destination_id":"target", "state":"succeeded",
        "artifacts":[{"destination_id":"target", "sha256":"d".repeat(64), "size":12}]
    }]);
    let mut deploy = publish.clone();
    deploy["build"]["id"] = json!("e".repeat(64));
    deploy["build"]["configuration"]["mode"] = json!("deploy");
    deploy["build"]["check_results"] =
        json!([{"deployment_target":"linux", "status":"passed", "runs":1}]);
    deploy["actions"] = json!([{
        "build_id":deploy["build"]["id"], "phase":"deployment", "state":"succeeded",
        "artifacts":deploy["result"]["outcome"]["artifacts"]
    }]);
    let builds = json!([deploy["build"], publish["build"]]);
    let lists = Arc::new(AtomicUsize::new(0));
    let counted = lists.clone();
    let app = Router::new()
        .route(
            "/v1/managed/tenant/project/builds",
            get(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                let builds = builds.clone();
                async move { Json(builds) }
            }),
        )
        .route(
            &format!("/v1/managed/tenant/project/builds/{}", "a".repeat(64)),
            get(move || {
                let detail = publish.clone();
                async move { Json(detail) }
            }),
        )
        .route(
            &format!("/v1/managed/tenant/project/builds/{}", "e".repeat(64)),
            get(move || {
                let detail = deploy.clone();
                async move { Json(detail) }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    // SAFETY: this ignored database test runs alone in its own process.
    unsafe {
        std::env::set_var("STUDIO_MANAGED_RELEASES_URL", endpoint);
        std::env::set_var("STUDIO_BACKEND_CREDENTIALS_JSON", json!({"project":{"organizationId":org,"tenantId":"tenant","releasesToken":"watch-fixture"}}).to_string());
        std::env::set_var(
            "STUDIO_MANAGED_RELEASES_ORGANIZATIONS",
            json!([org]).to_string(),
        );
        std::env::set_var(
            "STUDIO_MANAGED_RELEASES_TOKEN",
            "isolated-watch-fixture-token-at-least-32",
        );
    }
    let waiting = waiting(&state).await?;
    assert_eq!(waiting.len(), 1);
    let error = watch_project(&state, &waiting).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Managed Releases is unavailable. Try again later."
    );
    assert_eq!(lists.load(Ordering::SeqCst), 0, "no repository scope yet");

    sqlx::query("INSERT INTO source_release_scopes(project_id,provider,repository_id,backend_tenant_id,backend_project_id,credentials_project_id) VALUES($1,'our_git',$2,'tenant','project',$1)")
        .bind(project).bind(repository.to_string()).execute(&pool).await?;
    // An unrelated repository has no watched changes; its mismatched credential must never
    // be consulted and it must not add a Releases read to this pass.
    sqlx::query("INSERT INTO source_release_scopes(project_id,provider,repository_id,backend_tenant_id,backend_project_id,credentials_project_id) VALUES($1,'our_git','unused','wrong','project',$1)")
        .bind(project).execute(&pool).await?;
    watch_project(&state, &waiting).await?;
    let states: Vec<String> = sqlx::query_scalar("SELECT data->>'state' FROM thread_activity WHERE thread_id=$1 AND kind='change' ORDER BY data->>'state'")
        .bind(thread).fetch_all(&pool).await?;
    assert_eq!(states, ["checked", "deployed", "published"]);
    assert_eq!(
        lists.load(Ordering::SeqCst),
        1,
        "one build list per scope per pass"
    );

    // A repository mapping wins over even a conflicting project-row binding.
    sqlx::query(
        "UPDATE projects SET backend_tenant_id='wrong',backend_project_id='wrong' WHERE id=$1",
    )
    .bind(project)
    .execute(&pool)
    .await?;
    watch_project(&state, &waiting).await?;
    // With no mapping, the existing project-row fallback still works.
    sqlx::query("DELETE FROM source_release_scopes WHERE project_id=$1")
        .bind(project)
        .execute(&pool)
        .await?;
    sqlx::query(
        "UPDATE projects SET backend_tenant_id='tenant',backend_project_id='project' WHERE id=$1",
    )
    .bind(project)
    .execute(&pool)
    .await?;
    watch_project(&state, &waiting).await?;
    assert_eq!(lists.load(Ordering::SeqCst), 3);
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM thread_activity WHERE thread_id=$1 AND kind='change'",
    )
    .bind(thread)
    .fetch_one(&pool)
    .await?;
    assert_eq!(count, 3, "later passes do not duplicate thread outcomes");
    server.abort();
    Ok(())
}
