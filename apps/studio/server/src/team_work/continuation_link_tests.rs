//! PostgreSQL contract for linking continuations from before migration 0117, as Studio
//! does after it starts: they, and `team.retry` copies of them, are linked to their
//! recovery by the key they were written with.
use super::recovery::{ContinuationLinks, link_pass};
use super::*;
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_old_continuations_are_linked_after_start_once() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("continuation_links", 4).await?;
    let result = exercise(&schema.pool()).await;
    schema.drop().await?;
    result
}

/// Inserts deliveries as Studio wrote them before migration 0117: text, operation ID,
/// whether a member sent it, and state.
async fn insert_old(
    pool: &PgPool,
    thread: Uuid,
    member: Uuid,
    rows: &[(&str, Option<&str>, bool, &str)],
) -> sqlx::Result<()> {
    for &(text, operation, by_member, state) in rows {
        sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,operation_id,origin_actor_id,state) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(Uuid::new_v4()).bind(thread).bind(text).bind(operation)
            .bind(by_member.then_some(member)).bind(state).execute(pool).await?;
    }
    Ok(())
}

async fn exercise(pool: &PgPool) -> anyhow::Result<()> {
    let state = AppState {
        pool: pool.clone(),
        config: Arc::new(crate::config::Config {
            local_auth: Default::default(),
            federation: Default::default(),
            bind: "127.0.0.1:0".parse()?,
            database_url: "fixture-only".into(),
            public_origin: "http://localhost".into(),
            web_dir: "web/dist".into(),
            google_client_id: None,
            google_client_secret: None,
            bootstrap_subject: None,
            installation: "continuation-links".into(),
            smoke_token: None,
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
            design_index_organizations: vec![],
        }),
        authz: Arc::new(crate::authz::Authorization::new(pool.clone()).await?),
    };
    let (actor, project) = (Uuid::new_v4(), Uuid::new_v4());
    let (thread, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Continuation links contract')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Links','links')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "other".into(),
    };
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant.id).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Links','Contract')")
        .bind(thread).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant.id).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',3,'sb-3','tm-links')")
        .bind(thread).execute(&mut *tx).await?;
    // Generation 1 was lost into sb-2, then generation 2 into sb-3.
    for (generation, sandbox) in [(2_i64, "sb-2"), (3, "sb-3")] {
        sqlx::query("INSERT INTO team_delivery_recoveries(thread_id,generation,lost_generation,lost_sandbox_id,sandbox_id,restarted,lost_at,capture_window_seconds,capture_bound_seconds,within_bound) VALUES($1,$2,$3,'sb-old',$4,false,now(),0,120,true)")
            .bind(thread).bind(generation).bind(generation - 1).bind(sandbox).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    insert_old(
        pool,
        thread,
        actor,
        &[
            ("start", None, false, "delivered"),
            ("superseded", Some("replacement:1:sb-2"), false, "withdrawn"),
            ("member", Some("replacement:1:sb-2"), true, "delivered"),
            ("told", Some("replacement:2:sb-3"), false, "delivered"),
        ],
    )
    .await?;
    // The work then failed, and a member retried its latest delivery, the delivered
    // continuation. The copy keeps the continuation's key, so Studio links it too.
    sqlx::query("UPDATE team_work SET state='failed' WHERE thread_id=$1")
        .bind(thread)
        .execute(pool)
        .await?;
    let told: Uuid =
        sqlx::query_scalar("SELECT id FROM team_deliveries WHERE thread_id=$1 AND text='told'")
            .bind(thread)
            .fetch_one(pool)
            .await?;
    external(
        &state,
        &grant,
        "team.retry",
        &json!({"threadId":thread,"deliveryId":told,"operationId":"retry-told"}),
    )
    .await?;
    let (copy, copied_key): (Uuid, Option<String>) = sqlx::query_as(
        "SELECT id,operation_id FROM team_deliveries WHERE thread_id=$1 ORDER BY sequence DESC LIMIT 1",
    )
    .bind(thread)
    .fetch_one(pool)
    .await?;
    assert_ne!(copy, told);
    assert_eq!(
        copied_key.as_deref(),
        Some("replacement:2:sb-3"),
        "a retry copy of a continuation from before migration 0117 keeps its key"
    );
    insert_old(
        pool,
        thread,
        actor,
        &[
            ("unrecorded", Some("replacement:9:gone"), false, "queued"),
            ("member-later", Some("follow-up"), true, "queued"),
        ],
    )
    .await?;
    let links = || async {
        sqlx::query_as::<_, (Uuid, String, Option<i64>)>(
            "SELECT id,text,recovery_generation FROM team_deliveries WHERE thread_id=$1 ORDER BY sequence",
        )
        .bind(thread)
        .fetch_all(pool)
        .await
    };
    // A dispatch is sending the queued copy: the pass skips it instead of waiting.
    let mut dispatch = pool.begin().await?;
    sqlx::query("SELECT 1 FROM team_deliveries WHERE id=$1 FOR UPDATE")
        .bind(copy)
        .execute(&mut *dispatch)
        .await?;
    assert_eq!(
        link_pass(pool).await?,
        ContinuationLinks {
            threads: 1,
            linked: 2,
            held: 1
        }
    );
    dispatch.commit().await?;
    // The task Studio starts links the copy on its first pass, then stops.
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        link_continuations(state.clone()),
    )
    .await?;
    let expected: Vec<(String, Option<i64>)> = [
        ("start", None),
        ("superseded", Some(2)),
        ("member", None),
        ("told", Some(3)),
        ("told", Some(3)),
        ("unrecorded", None),
        ("member-later", None),
    ]
    .into_iter()
    .map(|(text, generation)| (text.to_owned(), generation))
    .collect();
    let linked = links().await?;
    assert_eq!(
        linked
            .iter()
            .map(|(_, text, generation)| (text.clone(), *generation))
            .collect::<Vec<_>>(),
        expected,
        "each continuation and its retry copy names its recovery; member messages and unrecorded keys stay unlinked"
    );
    assert_eq!(linked[4].0, copy);
    // Another pass changes nothing, and finds no thread to lock.
    assert_eq!(link_pass(pool).await?, ContinuationLinks::default());
    assert_eq!(links().await?, linked);
    Ok(())
}
