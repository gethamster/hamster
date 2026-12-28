//! Chief's thread list and the `read threads?q=` overlap check on an organization the size of
//! Foundry's on 2026-11-27 (738 threads, about 33,000 grants): the rows are the ones the
//! detail-built list gave, and their cost no longer grows with every thread's detail.
use super::*;
use crate::{agent_access::Grant, integrations::external_agents};
use std::sync::Arc;
use std::time::{Duration, Instant};

const THREADS: i32 = 738;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; Foundry-sized fixture"]
async fn postgres_thread_lists_answer_quickly_at_foundry_size() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("thread_list_scale", 10).await?;
    // Studio's own pool settings, so the times are those of its connections.
    let pool = crate::db_watch::pool_options(10)
        .connect_with(scratch.options())
        .await?;
    let result = exercise(pool.clone()).await;
    pool.close().await;
    scratch.drop().await?;
    result
}

/// Chief's rows as they were built before: each thread's full detail, cut to a row.
async fn rows_from_details(
    state: &AppState,
    context: &ExecutionContext,
    ids: Vec<Uuid>,
) -> AppResult<Value> {
    let mut visible = Vec::new();
    for thread in ids {
        match projected_thread(state, context, thread).await {
            Ok(value) => {
                let mut summary = thread_summary(&value);
                summary["studioUrl"] = json!(crate::team_work::actions::thread_link(state, thread));
                visible.push(summary);
            }
            Err(AppError::Forbidden | AppError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(json!(visible))
}

/// `read threads?q=` as it was before: every thread of the project summarized, then selected
/// by its words (`matches_words`).
async fn search_by_summarizing_all(
    state: &AppState,
    grant: &Grant,
    args: &Value,
) -> AppResult<Value> {
    let (mut threads, mut next) = crate::workspace::list_thread_page(
        state,
        grant.actor_id,
        Some(grant.org_id),
        Some(grant.project_id),
        None,
        crate::workspace::MAX_PAGE,
    )
    .await?;
    while let Some(cursor) = next.take() {
        let (page, after) = crate::workspace::list_thread_page(
            state,
            grant.actor_id,
            Some(grant.org_id),
            Some(grant.project_id),
            Some(&cursor),
            crate::workspace::MAX_PAGE,
        )
        .await?;
        threads.extend(page);
        next = after;
    }
    let words: Vec<String> = args["q"]
        .as_str()
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    let selected: Vec<Value> = threads
        .into_iter()
        .filter(|t| {
            let text = format!(
                "{} {}",
                t["title"].as_str().unwrap_or_default(),
                t["brief"].as_str().unwrap_or_default()
            )
            .to_lowercase();
            words.iter().all(|w| text.contains(w.as_str()))
        })
        .collect();
    Ok(json!(selected))
}

async fn timed<F, T>(work: F) -> (T, Duration)
where
    F: std::future::Future<Output = T>,
{
    let start = Instant::now();
    let value = work.await;
    (value, start.elapsed())
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    let state = AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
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
            installation: "thread-list-scale".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    };
    let (owner, reader) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Scale owner'),($2,'Scale reader')")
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
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Scale','scale')")
        .bind(project)
        .bind(org)
        .execute(&pool)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)").bind(project).bind(org).bind(owner).execute(&pool).await?;
    // Three threads through the real create path; the reader reads every thread through a
    // Read only grant on the project.
    let mut made = Vec::new();
    for (n, idea) in [
        "Checkout retries for failed cards",
        "Search index for products",
        "Slack digest of waiting work",
    ]
    .iter()
    .enumerate()
    {
        let work = crate::workspace::create_thread_as(
            &state,
            owner,
            crate::workspace::CreateThread {
                org_id: org,
                project_id: Some(project),
                idea: (*idea).into(),
                operation_id: format!("scale-create-{n}"),
                attachment_ids: vec![],
            },
        )
        .await?;
        made.push(Uuid::parse_str(work["id"].as_str().unwrap())?);
    }
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT gen_random_uuid(),$1,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$1 AND name='Read only'")
        .bind(org).bind(project).bind(reader).execute(&mut *tx).await?;
    sqlx::query("SET LOCAL session_replication_role=replica")
        .execute(&mut *tx)
        .await?;
    // The rest copy the first thread's records: 738 threads, newest first by number, with a
    // message each, a document under every fifth, and team work on every third (some with an
    // open question).
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id,updated_at) SELECT md5($1||':'||i)::uuid,$2,$3,$3,'thread',$4,now()-i*interval '1 minute' FROM generate_series(4,$5) i").bind(org.to_string()).bind(org).bind(project).bind(owner).bind(THREADS).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) SELECT md5($1||':'||i)::uuid,'Thread '||i||CASE WHEN i%100=7 THEN ' checkout' ELSE '' END,'Brief of thread '||i FROM generate_series(4,$2) i").bind(org.to_string()).bind(THREADS).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) SELECT md5($1||':'||i)::uuid,$2,'owner' FROM generate_series(4,$3) i").bind(org.to_string()).bind(owner).bind(THREADS).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id) SELECT gen_random_uuid(),md5($1||':'||i)::uuid,$2,'Opening message '||i,'scale-'||i FROM generate_series(4,$3) i").bind(org.to_string()).bind(owner).bind(THREADS).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) SELECT gen_random_uuid(),$2,md5($1||':'||i)::uuid,$3,'document',$4 FROM generate_series(5,$5,5) i").bind(org.to_string()).bind(org).bind(project).bind(owner).bind(THREADS).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,progress) SELECT md5($1||':'||i)::uuid,$2,$3,gen_random_uuid(),$4,gen_random_uuid(),'scale-start-'||i,repeat('a',64),CASE WHEN i%2=0 THEN 'running' ELSE 'completed' END,repeat('Progress of thread '||i||'. ',30) FROM generate_series(6,$5,3) i").bind(org.to_string()).bind(org).bind(project).bind(owner).bind(THREADS).execute(&mut *tx).await?;
    // Grants the size of Foundry's: 45 members, each with one Viewer grant on every thread.
    sqlx::query("INSERT INTO authz_roles(id,org_id,name,actions) VALUES(gen_random_uuid(),$1,'Viewer',ARRAY['read']) ON CONFLICT DO NOTHING").bind(org).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO users(id,name) SELECT md5($1||':member:'||n)::uuid,'Scale member' FROM generate_series(1,45) n").bind(org.to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) SELECT $1,md5($2||':member:'||n)::uuid FROM generate_series(1,45) n").bind(org).bind(org.to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT gen_random_uuid(),$1,t.id,'user',md5($2||':member:'||n)::uuid,r.id,'allow' FROM resources t CROSS JOIN generate_series(1,45) n JOIN authz_roles r ON r.org_id=$1 AND r.name='Viewer' WHERE t.org_id=$1 AND t.kind='thread'").bind(org).bind(org.to_string()).execute(&mut *tx).await?;
    sqlx::query("SET LOCAL session_replication_role=origin")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    sqlx::query("ANALYZE").execute(&pool).await?;
    let grants: i64 = sqlx::query_scalar("SELECT count(*) FROM authz_grants WHERE org_id=$1")
        .bind(org)
        .fetch_one(&pool)
        .await?;
    assert!(grants > 33_000, "{grants} grants");

    for (name, actor) in [("owner", owner), ("reader", reader)] {
        let context = crate::intelligence::browser_context(&state, actor, org, None).await?;
        // Chief's list: the newest 100, then a search.
        for q in [None, Some("checkout")] {
            let ids = thread_ids(&state, &context, q).await?;
            let (before, before_time) =
                timed(rows_from_details(&state, &context, ids.clone())).await;
            let (after, after_time) = timed(list_threads(&state, &context, ids.clone())).await;
            let (before, after) = (before?, after?);
            println!(
                "{name} Chief threads q={q:?}: {} rows; from details {before_time:?}, batched {after_time:?}",
                after.as_array().unwrap().len()
            );
            assert_eq!(
                after, before,
                "{name} q={q:?}: the rows are the ones the details gave"
            );
            if q.is_none() {
                assert_eq!(after.as_array().unwrap().len(), 100);
                assert!(
                    after_time * 5 < before_time,
                    "{after_time:?} against {before_time:?}"
                );
            }
        }
        // `read threads?q=` over MCP.
        let grant = Grant {
            id: Uuid::new_v4(),
            actor_id: actor,
            org_id: org,
            project_id: project,
            client_id: "local-session".into(),
        };
        let args = json!({"q":"CHECKOUT"});
        let (before, before_time) = timed(search_by_summarizing_all(&state, &grant, &args)).await;
        let (after, after_time) = timed(external_agents::execute(
            &state,
            &grant,
            "threads.list",
            &args,
        ))
        .await;
        let (before, after) = (before?, after?);
        let ids = |rows: &Value| -> Vec<Value> {
            rows.as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].clone())
                .collect()
        };
        println!(
            "{name} read threads?q=checkout: {} rows; summarizing all {before_time:?}, narrowed {after_time:?}",
            after.as_array().unwrap().len()
        );
        assert_eq!(
            ids(&after),
            ids(&before),
            "{name}: the same threads, in the same order"
        );
        // Eight copied threads and the one made through the create path.
        assert_eq!(after.as_array().unwrap().len(), 9);
        assert!(
            after_time * 5 < before_time,
            "{after_time:?} against {before_time:?}"
        );
    }
    let _ = made;
    Ok(())
}
