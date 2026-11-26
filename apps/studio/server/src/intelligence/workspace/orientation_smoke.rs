//! The orientation's thread list across permission windows; isolated schema.
use super::*;
use std::sync::Arc;

#[tokio::test]
#[ignore = "requires isolated TEST_DATABASE_URL"]
async fn postgres_orientation_lists_the_newest_readable_threads_across_windows()
-> anyhow::Result<()> {
    studio_db::test_util::isolated("orientation_windows", exercise).await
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
            installation: "orientation-smoke".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let (owner, reader) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query(
        "INSERT INTO users(id,name) VALUES($1,'Orientation owner'),($2,'Orientation reader')",
    )
    .bind(owner)
    .bind(reader)
    .execute(&pool)
    .await?;
    let org = state.authz.bootstrap_org(owner).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(reader)
        .execute(&pool)
        .await?;
    let project = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Orientation','orientation')",
    )
    .bind(project)
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(owner).execute(&pool).await?;
    // 1,200 threads, newest first by number, and a resource of another kind newer than all of
    // them. The reader holds a read grant on every fifth thread from the 300th on, so their 100
    // newest span the first two windows of 500.
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id,updated_at) SELECT md5($1||':'||i)::uuid,$2,$3,$3,'thread',$4,now()-i*interval '1 second' FROM generate_series(1,1200) i").bind(org.to_string()).bind(org).bind(project).bind(owner).execute(&pool).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) SELECT md5($1||':'||i)::uuid,'T','B' FROM generate_series(1,1200) i").bind(org.to_string()).execute(&pool).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'document',$4)").bind(Uuid::new_v4()).bind(org).bind(project).bind(owner).execute(&pool).await?;
    sqlx::query(
        "INSERT INTO authz_roles(id,org_id,name,actions) VALUES($1,$2,'Viewer',ARRAY['read'])",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .execute(&pool)
    .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT gen_random_uuid(),$1,md5($1::text||':'||i)::uuid,'user',$2,r.id,'allow' FROM generate_series(300,1200,5) i JOIN authz_roles r ON r.org_id=$1 AND r.name='Viewer'").bind(org).bind(reader).execute(&pool).await?;
    let threads = |from: i32, to: i32, step: i32| {
        sqlx::query_scalar::<_, Uuid>(
            "SELECT md5($1||':'||i)::uuid FROM generate_series($2,$3,$4) i ORDER BY i",
        )
        .bind(org.to_string())
        .bind(from)
        .bind(to)
        .bind(step)
        .fetch_all(&pool)
    };

    let owner_context = crate::intelligence::browser_context(&state, owner, org, None).await?;
    let listed = orientation_threads(&state, &owner_context).await?;
    assert_eq!(
        listed,
        threads(1, 100, 1).await?,
        "the owner's 100 newest, newest first"
    );

    let reader_context = crate::intelligence::browser_context(&state, reader, org, None).await?;
    let listed = orientation_threads(&state, &reader_context).await?;
    assert_eq!(
        listed,
        threads(300, 795, 5).await?,
        "the reader's 100 newest, newest first"
    );
    // A reader who holds fewer than 100 threads gets every one of them.
    sqlx::query("DELETE FROM authz_grants WHERE org_id=$1 AND subject_id=$2 AND resource_id IN (SELECT md5($1::text||':'||i)::uuid FROM generate_series(300,1150,5) i)").bind(org).bind(reader).execute(&pool).await?;
    let listed = orientation_threads(&state, &reader_context).await?;
    assert_eq!(listed, threads(1155, 1200, 5).await?);
    Ok(())
}
