//! The overlap check against real Pg (decision 144ffc24), replaying 30 November 2026: Max's
//! thread "Every knowledge document links to the thread it came from" had a local session and
//! a decision on it when Edwin's session joined "Slack decision cards and Knowledge show the
//! decision's thread…". The join names Max's thread, both threads record the overlap once for
//! both people, and the on-demand search finds it from Edwin's title alone.
use crate::{AppState, agent_access::Grant, integrations::external_agents};
use serde_json::{Value, json};
use uuid::Uuid;

const OURS: &str = "Every knowledge document links to the thread it came from";
const EDWINS: &str = "Slack decision cards and Knowledge show the decision's thread and link to the decision in thread context";
const OTHERS: [&str; 6] = [
    "Studio UI on shadcn: Threads list and Knowledge",
    "Knowledge a local session contributes shows on its thread",
    "The OpenShell gateway never refuses work with 'database is locked'",
    "Studio UX follow-up for continued local review of Threads, Knowledge and Chief",
    "Thread timeline collapses runs of revisions",
    "Delivery sandboxes fetch knowledge on demand",
];

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real policy and projections"]
async fn postgres_tonights_two_threads_overlap_on_join_and_both_owners_hear() -> anyhow::Result<()>
{
    let scratch = studio_db::test_util::TestSchema::create("thread_overlap", 8).await?;
    let pool = scratch.pool();
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(90), exercise(pool.clone())).await?;
    scratch.drop().await?;
    result
}

async fn thread(
    state: &AppState,
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    (org, project, owner): (Uuid, Uuid, Uuid),
    title: &str,
    private: bool,
) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',$4,$5)").bind(id).bind(org).bind(project).bind(private).bind(owner).execute(&mut **tx).await?;
    state.authz.grant_owner_in_tx(tx, org, id, owner).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,$2)")
        .bind(id)
        .bind(title)
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')",
    )
    .bind(id)
    .bind(owner)
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

async fn overlap_entries(
    pool: &sqlx::PgPool,
    thread: Uuid,
) -> anyhow::Result<Vec<(Value, Vec<Uuid>)>> {
    Ok(sqlx::query_as("SELECT data,addressed FROM thread_activity WHERE thread_id=$1 AND kind='overlap' ORDER BY created_at")
        .bind(thread)
        .fetch_all(pool)
        .await?)
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = super::join_smoke::state(pool.clone()).await?;
    let (max, edwin, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Max Tuzzolino'),($2,'Edwin Chow')")
        .bind(max)
        .bind(edwin)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, max).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(edwin)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Contributor'")
        .bind(Uuid::new_v4()).bind(org).bind(edwin).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(project).bind(org).bind(max).execute(&mut *tx).await?;
    let ours = thread(&state, &mut tx, (org, project, max), OURS, false).await?;
    for title in OTHERS {
        thread(&state, &mut tx, (org, project, max), title, false).await?;
    }
    let theirs = thread(&state, &mut tx, (org, project, edwin), EDWINS, false).await?;
    // The decision accepted on Max's thread at 01:24.
    sqlx::query("INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,subject_kind,subject_id,data,operation_id) VALUES($1,$2,$3,$4,'decision','document',$5,$6,$7)")
        .bind(org).bind(project).bind(ours).bind(max).bind(Uuid::new_v4().to_string())
        .bind(json!({"title":"A knowledge document names the threads that contributed it, read from the records that already link them","action":"accept"}))
        .bind(format!("decision:{ours}"))
        .execute(&mut *tx).await?;
    tx.commit().await?;
    let grant = |actor: Uuid| Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "local-session".into(),
    };

    // 01:17: Max's session joins his thread with what it builds.
    external_agents::execute(&state, &grant(max), "threads.join", &json!({"threadId":ours,"operationId":"max-join","repository":"oss-system","branch":"maxtuzz/knowledge-doc-thread","note":"Max's local session builds the document-to-thread links: the MCP document read, decision events, Slack decision cards and the Studio document page."})).await?;

    // 01:24: Edwin's session joins his thread. The join names Max's thread before any code.
    let joined = external_agents::execute(&state, &grant(edwin), "threads.join", &json!({"threadId":theirs,"operationId":"edwin-join","repository":"gethamster/oss-system","branch":"chowed/slack-decision-thread-link","note":"Working on Slack decision cards (showing thread title + link and linking to the decision in thread context across pending and resolved states) and Hamster web UI (deep-linking a decision in thread context + showing the source thread on Knowledge document view)."})).await?;
    let overlaps = joined["overlap"]["overlaps"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(overlaps.len(), 1, "{joined}");
    assert_eq!(overlaps[0]["threadId"], json!(ours), "{joined}");
    assert_eq!(overlaps[0]["owner"]["name"], "Max Tuzzolino");
    assert_eq!(overlaps[0]["state"], "in progress in a local session");
    assert_eq!(
        overlaps[0]["sessions"][0]["branch"],
        "maxtuzz/knowledge-doc-thread"
    );
    assert!(
        joined["overlap"]["notice"]
            .as_str()
            .unwrap()
            .starts_with(&format!("This overlaps “{OURS}” (Max Tuzzolino"))
    );

    // Both threads record it once, for both people.
    for (on, other) in [(theirs, ours), (ours, theirs)] {
        let entries = overlap_entries(&pool, on).await?;
        assert_eq!(entries.len(), 1, "{on}");
        assert_eq!(entries[0].0["threadId"], json!(other));
        let mut told = entries[0].1.clone();
        told.sort();
        let mut both = vec![max, edwin];
        both.sort();
        assert_eq!(told, both);
    }
    // Joining again, from either side, records nothing more.
    external_agents::execute(
        &state,
        &grant(max),
        "threads.join",
        &json!({"threadId":ours,"operationId":"max-join-2"}),
    )
    .await?;
    external_agents::execute(
        &state,
        &grant(edwin),
        "threads.join",
        &json!({"threadId":theirs,"operationId":"edwin-join-2"}),
    )
    .await?;
    assert_eq!(overlap_entries(&pool, ours).await?.len(), 1);
    assert_eq!(overlap_entries(&pool, theirs).await?.len(), 1);

    // The conversation reads the entry in plain words on both threads.
    let read = external_agents::execute(
        &state,
        &grant(max),
        "threads.conversation",
        &json!({"threadId":ours}),
    )
    .await?;
    let lines: Vec<&str> = read["conversation"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["summary"].as_str())
        .collect();
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with(&format!("This thread overlaps “{EDWINS}”"))),
        "{lines:?}"
    );
    // A join shows on the timeline at once, as its own line.
    assert!(
        lines.contains(
            &"Max Tuzzolino joined from a local session on oss-system maxtuzz/knowledge-doc-thread"
        ),
        "{lines:?}"
    );

    // On demand, before any thread: the idea as the kit sends it (its title and what it
    // changes) finds Max's thread, even matched on words alone.
    let searched = external_agents::execute(
        &state,
        &grant(edwin),
        "threads.overlaps",
        &json!({"idea": format!("{EDWINS}\nSlack decision cards link to the decision in its thread, and the Knowledge document view links to the thread it came from.")}),
    )
    .await?;
    let ids: Vec<&Value> = searched["overlaps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| &o["threadId"])
        .collect();
    assert!(ids.contains(&&json!(ours)), "{searched}");
    assert_eq!(
        searched["matchedBy"], "words",
        "no decision model in this test"
    );
    // An unrelated idea overlaps nothing.
    let none = external_agents::execute(
        &state,
        &grant(edwin),
        "threads.overlaps",
        &json!({"idea":"Billing page shows the invoice total in euros"}),
    )
    .await?;
    assert_eq!(none["overlaps"], json!([]));
    assert!(none["notice"].is_null());
    Ok(())
}
