//! Lesson measurement against real Pg (item L1 of "What Hamster OSS can take from AgentRun").
//! Two lessons: one bound to five deliveries that never open or cite it, and one served to four
//! threads, opened in a sandbox, read there with a shell command, fetched on demand, read by a local session and cited in a
//! comment, on threads whose changes were rejected, reworked, merged, or whose delivery failed
//! and was retried. Both come back worth a look, each for its own reason.
use super::lesson_uses::{self, Served};
use crate::thread_conversation::{Entry, record};
use serde_json::json;
use uuid::Uuid;

const ZOMBIES: &str = "notes/lessons/killed-processes-stay-zombies.md";
const ZOMBIES_TITLE: &str = "Killed background processes stay zombies in a sandbox";
const HOSTS: &str = "notes/lessons/kata-sandbox-has-empty-hosts.md";
const HOSTS_TITLE: &str = "A Docker-capable delivery sandbox has an empty hosts file";

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real schema"]
async fn postgres_lessons_are_measured_per_thread_and_flagged_for_a_person() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("lesson_uses", 8).await?;
    let pool = scratch.pool();
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(90), exercise(pool.clone())).await?;
    scratch.drop().await?;
    result
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = crate::workspace::join_smoke::state(pool.clone()).await?;
    let (max, project, repository) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (zombies, hosts) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Max Tuzzolino')")
        .bind(max)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, max).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(project).bind(org).bind(max).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'lessons','our-git','token','lessons','organization',$2,'lessons','lessons','lessons','active')")
        .bind(repository).bind(org).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'gethamster/oss-system','main',true)")
        .bind(repository).bind(project).execute(&mut *tx).await?;
    let mut threads = Vec::new();
    for n in 0..8 {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)").bind(id).bind(org).bind(project).bind(max).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,$2)")
            .bind(id)
            .bind(format!("Delivery {n}"))
            .execute(&mut *tx)
            .await?;
        threads.push(id);
    }
    tx.commit().await?;
    let zombies_lesson = json!({"fileId": zombies, "path": ZOMBIES, "title": ZOMBIES_TITLE});
    let hosts_lesson = json!({"fileId": hosts, "path": HOSTS, "title": HOSTS_TITLE});

    // Five deliveries are bound to the zombies lesson; none opens or cites it.
    let mut conn = pool.acquire().await?;
    for thread in &threads[..5] {
        lesson_uses::served(
            &mut conn,
            *thread,
            Served::Binding,
            None,
            &json!({"lessons": [zombies_lesson]}),
        )
        .await?;
    }
    // The hosts lesson is bound to threads 0 to 2, twice to thread 0 in one binding, and a
    // local session reads thread 5's guidance twice.
    for thread in &threads[..3] {
        lesson_uses::served(
            &mut conn,
            *thread,
            Served::Binding,
            None,
            &json!({"lessons": [hosts_lesson, hosts_lesson]}),
        )
        .await?;
    }
    for _ in 0..2 {
        lesson_uses::served(
            &mut conn,
            threads[5],
            Served::Guidance,
            Some(max),
            &json!({"lessons": [hosts_lesson]}),
        )
        .await?;
    }
    // Thread 0's sandbox opens the hosts lesson in its copy (and an index and a decision, which
    // are not lessons served to it); thread 1 fetches it on demand; thread 2's session reads it
    // with a shell command, after listing the lessons folder, which opens none.
    lesson_uses::opened_in_copy(
        &state,
        threads[0],
        &[HOSTS, "INDEX.md", "decisions/a.md"],
        &[],
    )
    .await;
    let read_by_command = format!("/bin/bash -lc 'cat /sandbox/knowledge/{HOSTS}'");
    lesson_uses::opened_in_copy(
        &state,
        threads[2],
        &[],
        &["ls /sandbox/knowledge/notes/lessons", &read_by_command],
    )
    .await;
    lesson_uses::opened(&state, threads[1], hosts, HOSTS, HOSTS_TITLE).await;
    // Max's local session on thread 5 reads the lesson over MCP. A read of a lesson that no
    // guidance served to him counts nowhere.
    lesson_uses::read_locally(&state, max, project, hosts).await;
    lesson_uses::read_locally(&state, max, project, zombies).await;
    // A guidance read from long ago: a later read of the lesson is a review, not the session's use.
    lesson_uses::served(
        &mut conn,
        threads[6],
        Served::Guidance,
        Some(max),
        &json!({"lessons": [zombies_lesson]}),
    )
    .await?;
    sqlx::query("UPDATE thread_lesson_uses SET last_at=now()-interval '2 days' WHERE thread_id=$1")
        .bind(threads[6])
        .execute(&pool)
        .await?;
    lesson_uses::read_locally(&state, max, project, zombies).await;
    // Thread 2's delivery cites the hosts lesson by its short id; thread 3's comment names a
    // lesson it was never served.
    let comment = |thread: Uuid, body: &'static str, key: &str| Entry {
        org,
        project: Some(project),
        thread: Some(thread),
        actor: Some(max),
        kind: "comment",
        subject: None,
        addressed: Vec::new(),
        body: Some(body),
        data: json!({}),
        operation: key.into(),
    };
    let cites: &'static str = format!(
        "Applied lesson {}: localhost is 127.0.0.1 here.",
        &hosts.to_string()[..8]
    )
    .leak();
    let mut tx = pool.begin().await?;
    record(&mut tx, comment(threads[2], cites, "c1")).await?;
    record(
        &mut tx,
        comment(
            threads[3],
            "See notes/lessons/kata-sandbox-has-empty-hosts.md.",
            "c2",
        ),
    )
    .await?;
    tx.commit().await?;

    // How the work ended: thread 0's change rejected, thread 1's raised at two heads and
    // merged, thread 2's delivery failed and was retried, thread 5's change rejected and
    // raised again.
    let change = |thread: Uuid, state: &'static str, head: &'static str| {
        let pool = pool.clone();
        async move {
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,rejected_at,created_at,updated_at) VALUES($1,$2,$3,$4,'a',$5,'c',$6,$7,'b',CASE WHEN $6='rejected' THEN clock_timestamp() END,clock_timestamp(),clock_timestamp())")
                .bind(id).bind(project).bind(thread).bind(repository).bind(head).bind(state).bind(max)
                .execute(&pool).await?;
            anyhow::Ok(id)
        }
    };
    change(threads[0], "rejected", "h0").await?;
    let reworked = change(threads[1], "merged", "h2").await?;
    change(threads[5], "rejected", "h5").await?;
    change(threads[5], "pending", "h6").await?;
    for head in ["h1", "h2"] {
        sqlx::query("INSERT INTO thread_activity(org_id,project_id,thread_id,kind,subject_kind,subject_id,data,operation_id) VALUES($1,$2,$3,'change','change',$4,$5,$6)")
            .bind(org).bind(project).bind(threads[1]).bind(format!("submission:{reworked}"))
            .bind(json!({"state":"raised","headSha":head})).bind(format!("change:raised:{head}"))
            .execute(&pool).await?;
    }
    // A failed delivery and its retry, without the agent rows a real one carries.
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *tx)
        .await?;
    let delivery = Uuid::new_v4();
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state) VALUES($1,$2,$3,$4,$5,$4,'start','x','failed')")
        .bind(threads[2]).bind(org).bind(project).bind(Uuid::new_v4()).bind(max).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_deliveries(id,thread_id,text,state,sequence) VALUES($1,$2,'go','exhausted',1)")
        .bind(delivery).bind(threads[2]).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO team_delivery_retries(thread_id,actor_id,operation_id,delivery_id,grant_id) VALUES($1,$2,'retry',$3,$4)")
        .bind(threads[2]).bind(max).bind(delivery).bind(Uuid::new_v4()).execute(&mut *tx).await?;
    tx.commit().await?;

    let measured = lesson_uses::measure(&state, project, zombies).await?;
    assert_eq!(measured["threads"]["served"], 6, "{measured}");
    assert_eq!(measured["threads"]["opened"], 0, "{measured}");
    assert_eq!(
        measured["worthALook"][0]["reason"], "never_used",
        "{measured}"
    );
    assert_eq!(
        measured["worthALook"][0]["text"],
        "Served to 6 threads, and none of them opened or cited it."
    );

    let measured = lesson_uses::measure(&state, project, hosts).await?;
    let expected = json!({
        "threads": {
            "served": 4,
            "servedToDeliveries": 3,
            "servedToLocalSessions": 1,
            "servedByTrigger": 0,
            "servedByTriggerError": 0,
            "servedByTriggerPath": 0,
            "opened": 4,
            "cited": 1,
            "recovered": 0
        },
        "ended": {"merged": 1, "rejected": 2, "reworked": 2, "deliveryFailed": 1, "retried": 1},
    });
    assert_eq!(measured["threads"], expected["threads"], "{measured}");
    assert_eq!(measured["ended"], expected["ended"], "{measured}");
    let flags = measured["worthALook"].as_array().unwrap();
    assert_eq!(flags.len(), 1, "{measured}");
    assert_eq!(flags[0]["reason"], "failures");
    assert_eq!(
        flags[0]["text"],
        "3 of the 4 threads it was served to had a rejected change or a failed delivery."
    );

    // Events are counted, not duplicated: the local guidance read happened twice.
    let times: i64 = sqlx::query_scalar("SELECT times FROM thread_lesson_uses WHERE thread_id=$1 AND document_id=$2 AND kind='served'")
        .bind(threads[5]).bind(hosts).fetch_one(&pool).await?;
    assert_eq!(times, 2);
    // A lesson nobody was served has empty counts and no flag.
    let quiet = lesson_uses::measure(&state, project, Uuid::new_v4()).await?;
    assert_eq!(quiet["threads"]["served"], 0);
    assert!(quiet["worthALook"].as_array().unwrap().is_empty());
    // Triggered serves and recoveries: 5 threads with no opens/citations/recoveries flag
    // `noisy_trigger` and surface in `noisy_trigger_lessons`; a recovery clears the flag.
    let noisy_lesson = Uuid::new_v4();
    let rec = lesson_uses::TriggerRecord::parse_delivery(
        noisy_lesson,
        "served",
        "trigger:error",
        "lessons/noisy.md",
        "Noisy trigger lesson",
    )?;
    for thread in &threads[..5] {
        lesson_uses::record_triggers(&state, *thread, None, std::slice::from_ref(&rec), false)
            .await?;
    }
    let measured_noisy = lesson_uses::measure(&state, project, noisy_lesson).await?;
    assert_eq!(
        measured_noisy["threads"]["servedByTrigger"], 5,
        "{measured_noisy}"
    );
    assert_eq!(
        measured_noisy["threads"]["servedByTriggerError"], 5,
        "{measured_noisy}"
    );
    assert!(
        measured_noisy["worthALook"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["reason"] == "noisy_trigger"),
        "{measured_noisy}"
    );
    let mut conn = pool.acquire().await?;
    let prioritized = lesson_uses::noisy_trigger_lessons(&mut conn, project).await?;
    assert_eq!(prioritized, vec![noisy_lesson]);
    let recovered = lesson_uses::TriggerRecord::parse_delivery(
        noisy_lesson,
        "recovered",
        "delivery",
        "lessons/noisy.md",
        "Noisy trigger lesson",
    )?;
    lesson_uses::record_triggers(&state, threads[0], None, &[recovered], false).await?;
    let after_recovery = lesson_uses::measure(&state, project, noisy_lesson).await?;
    assert_eq!(
        after_recovery["threads"]["recovered"], 1,
        "{after_recovery}"
    );
    assert!(
        lesson_uses::noisy_trigger_lessons(&mut conn, project)
            .await?
            .is_empty(),
        "recovery removes the lesson from noisy_trigger_lessons"
    );
    before_measurement(&pool, project, org, max, threads[7]).await
}

/// A delivery bound before measurement started is counted by the backfill: its lesson as
/// served, and as opened when its sandbox named the file in a command. Running it twice adds
/// nothing.
async fn before_measurement(
    pool: &sqlx::PgPool,
    project: Uuid,
    org: Uuid,
    max: Uuid,
    thread: Uuid,
) -> anyhow::Result<()> {
    const BACKFILL: &str = include_str!(
        "../../crates/studio-db/migrations/20261201034000_lesson_uses_before_measurement.sql"
    );
    let (lesson, quiet) = (Uuid::new_v4(), Uuid::new_v4());
    let binding = json!({"lessons": [
        {"fileId": lesson, "path": "lessons/old-delivery.md", "title": "An old delivery's lesson"},
        {"fileId": quiet, "path": "lessons/never-read.md", "title": "A lesson it never read"},
        {"fileId": "not-an-id", "path": "lessons/x.md"},
    ]});
    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO team_work(thread_id,org_id,project_id,conversation_id,actor_id,grant_id,start_operation,request_sha256,state,scope_binding) VALUES($1,$2,$3,$4,$5,$4,'start','x','completed',$6)")
        .bind(thread).bind(org).bind(project).bind(Uuid::new_v4()).bind(max).bind(&binding)
        .execute(&mut *tx).await?;
    for (kind, target) in [
        (
            "searched",
            "/bin/bash -lc 'cat /sandbox/knowledge/lessons/old-delivery.md'",
        ),
        ("opened", "INDEX.md"),
    ] {
        sqlx::query("INSERT INTO thread_knowledge_fetches(thread_id,generation,kind,target) VALUES($1,1,$2,$3)")
            .bind(thread).bind(kind).bind(target).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    for _ in 0..2 {
        sqlx::raw_sql(BACKFILL).execute(pool).await?;
    }
    let rows: Vec<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT document_id,kind,times FROM thread_lesson_uses WHERE thread_id=$1 ORDER BY kind,path",
    )
    .bind(thread)
    .fetch_all(pool)
    .await?;
    assert_eq!(
        rows,
        vec![
            (lesson, "opened".to_owned(), 1),
            (quiet, "served".to_owned(), 1),
            (lesson, "served".to_owned(), 1),
        ]
    );
    Ok(())
}
