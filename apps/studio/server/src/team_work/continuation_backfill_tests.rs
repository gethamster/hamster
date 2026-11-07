//! PostgreSQL contract for `studio continuations backfill`: continuations from before
//! migration 0117 are linked to their recovery by the key they were written with.
use super::*;
use sqlx::PgPool;

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL; creates and drops its own schema"]
async fn postgres_continuation_backfill_links_old_continuations_once() -> anyhow::Result<()> {
    let schema = studio_db::test_util::TestSchema::create("continuation_backfill", 4).await?;
    let result = exercise(&schema.pool()).await;
    schema.drop().await?;
    result
}

async fn exercise(pool: &PgPool) -> anyhow::Result<()> {
    let authz = crate::authz::Authorization::new(pool.clone()).await?;
    let (actor, project, grant) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (thread, conversation) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Backfill contract')")
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    let org = authz.bootstrap_org_in_tx(&mut tx, actor).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Backfill','backfill')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$1,$2,'project',$3)")
        .bind(project).bind(org).bind(actor).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO agent_connections(id,actor_id,org_id,project_id,client_id,label,token_hash,expires_at) VALUES($1,$2,$3,$4,'other','Contract',$5,now()+interval '1 hour')")
        .bind(grant).bind(actor).bind(org).bind(project).bind(Uuid::new_v4().to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO resources(id,org_id,project_id,parent_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4),($5,$2,$3,$1,'conversation',$4)")
        .bind(thread).bind(org).bind(project).bind(actor).bind(conversation).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_threads(id,thread_kind,title,brief) VALUES($1,'work','Backfill','Contract')")
        .bind(thread).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO agent_conversations(id,org_id,thread_id,project_id,creator_id,creation_operation) VALUES($1,$2,$3,$4,$5,$6)")
        .bind(conversation).bind(org).bind(thread).bind(project).bind(actor).bind(thread.to_string()).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256) VALUES($1,$2,$3,$4,$5,$6,'start','fixture')")
        .bind(thread).bind(org).bind(project).bind(conversation).bind(actor).bind(grant).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_delivery_environments(thread_id,provider,phase,generation,sandbox_id,sandbox_name) VALUES($1,'openshell','active',3,'sb-3','tm-backfill')")
        .bind(thread).execute(&mut *tx).await?;
    // Generation 1 was lost into sb-2, then generation 2 into sb-3.
    for (generation, sandbox) in [(2_i64, "sb-2"), (3, "sb-3")] {
        sqlx::query("INSERT INTO team_delivery_recoveries(thread_id,generation,lost_generation,lost_sandbox_id,sandbox_id,restarted,lost_at,capture_window_seconds,capture_bound_seconds,within_bound) VALUES($1,$2,$3,'sb-old',$4,false,now(),0,120,true)")
            .bind(thread).bind(generation).bind(generation - 1).bind(sandbox).execute(&mut *tx).await?;
    }
    // Deliveries as Studio wrote them before migration 0117, oldest first.
    let rows: [(&str, Option<&str>, bool, &str); 7] = [
        ("start", None, false, "delivered"),
        ("superseded", Some("replacement:1:sb-2"), false, "withdrawn"),
        ("member", Some("replacement:1:sb-2"), true, "delivered"),
        ("told", Some("replacement:2:sb-3"), false, "delivered"),
        ("copy", Some("replacement:2:sb-3"), false, "queued"),
        ("unrecorded", Some("replacement:9:gone"), false, "queued"),
        ("member-later", Some("follow-up"), true, "queued"),
    ];
    for (text, operation, member, state) in rows {
        sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,operation_id,origin_actor_id,state) VALUES($1,$2,$3,$4,$5,$6)")
            .bind(Uuid::new_v4()).bind(thread).bind(text).bind(operation)
            .bind(member.then_some(actor)).bind(state).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    let links = || async {
        sqlx::query_as::<_, (String, Option<i64>)>(
            "SELECT text,recovery_generation FROM team_deliveries WHERE thread_id=$1 ORDER BY sequence",
        )
        .bind(thread)
        .fetch_all(pool)
        .await
    };
    // A dispatch is sending the queued copy: the backfill skips it instead of waiting.
    let mut dispatch = pool.begin().await?;
    sqlx::query("SELECT 1 FROM team_deliveries WHERE thread_id=$1 AND text='copy' FOR UPDATE")
        .bind(thread)
        .execute(&mut *dispatch)
        .await?;
    assert_eq!(
        backfill_continuations(pool).await?,
        ContinuationBackfill {
            threads: 1,
            linked: 2,
            held: 1,
            unmatched: 1
        }
    );
    dispatch.commit().await?;
    // The next run links it.
    assert_eq!(
        backfill_continuations(pool).await?,
        ContinuationBackfill {
            threads: 1,
            linked: 1,
            held: 0,
            unmatched: 1
        }
    );
    let expected: Vec<(String, Option<i64>)> = [
        ("start", None),
        ("superseded", Some(2)),
        ("member", None),
        ("told", Some(3)),
        ("copy", Some(3)),
        ("unrecorded", None),
        ("member-later", None),
    ]
    .into_iter()
    .map(|(text, generation)| (text.to_owned(), generation))
    .collect();
    assert_eq!(
        links().await?,
        expected,
        "each continuation and its retry copy names its recovery; member messages and unrecorded keys stay unlinked"
    );
    // Another run changes nothing.
    assert_eq!(
        backfill_continuations(pool).await?,
        ContinuationBackfill {
            threads: 0,
            linked: 0,
            held: 0,
            unmatched: 1
        }
    );
    assert_eq!(links().await?, expected);
    Ok(())
}
