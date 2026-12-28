//! The thread list's permission filter against the per-row policy it replaced, for each kind of
//! viewer, on a project of 300 threads plus an archived project; and what the list costs.
use crate::{AppState, agent_access::Grant, authz::GrantInput, integrations::external_agents};
use anyhow::Context;
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Threads in the main project, about Foundry's count (2026-12-04).
const THREADS: i32 = 300;

/// Visible thread ids, newest first, as the page query selected them before the set-based
/// filter: `authz_permission_valid` per candidate row. The parity oracle.
const PER_ROW: &str = "SELECT r.id FROM resources r JOIN workspace_threads t ON t.id=r.id WHERE r.org_id=$2 AND ($3::uuid IS NULL OR r.project_id=$3) AND r.kind='thread' AND authz_permission_valid(r.org_id,$1,r.id,'read',false,ARRAY[]::uuid[]) ORDER BY r.updated_at DESC,r.id";

struct Viewers {
    founder: Uuid,
    admin: Uuid,
    contributor: Uuid,
    reader: Uuid,
    guest: Uuid,
    denied: Uuid,
    restricted: Uuid,
    expired: Uuid,
    outsider: Uuid,
}

impl Viewers {
    fn all(&self) -> [(&'static str, Uuid); 9] {
        [
            ("founder (bootstrap admin)", self.founder),
            ("admin (granted by an admin)", self.admin),
            ("contributor", self.contributor),
            ("read only", self.reader),
            ("guest", self.guest),
            ("contributor with denials", self.denied),
            ("restricted-thread owner", self.restricted),
            ("expired grants only", self.expired),
            ("outsider", self.outsider),
        ]
    }
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real policy; prints the list's cost"]
async fn postgres_the_thread_list_filter_matches_the_per_row_policy() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("thread_list_parity", 8).await?;
    // Studio's own pool settings, so the times are those of its connections.
    let pool = crate::db_watch::pool_options(8)
        .connect_with(scratch.options())
        .await?;
    let result = tokio::time::timeout(Duration::from_secs(600), exercise(pool.clone())).await?;
    pool.close().await;
    scratch.drop().await?;
    result
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = super::state(pool.clone()).await?;
    let (org, project, viewers) = seed(&state).await?;

    let mut report = Vec::new();
    for (name, viewer) in viewers.all() {
        for scope in [Some(project), None] {
            let expected: Vec<Uuid> = sqlx::query_scalar(PER_ROW)
                .bind(viewer)
                .bind(org)
                .bind(scope)
                .fetch_all(&pool)
                .await?;
            // The whole list, and pages of 7 walked by cursor, list exactly those threads in
            // that order. The first page's pinned extras come after its rows.
            let whole = super::super::list_threads(&state, viewer, Some(org), scope).await?;
            assert_eq!(ids(&whole), expected, "{name} {scope:?}: whole list");
            let mut paged = Vec::new();
            let mut cursor: Option<String> = None;
            loop {
                let (page, next) = super::super::list_thread_page(
                    &state,
                    viewer,
                    Some(org),
                    scope,
                    cursor.as_deref(),
                    7,
                )
                .await?;
                paged.extend(ids(&json!(page)).into_iter().take(7));
                let Some(next) = next else { break };
                cursor = Some(next);
            }
            assert_eq!(paged, expected, "{name} {scope:?}: pages of 7");
            if scope.is_some() {
                report.push((name, viewer, expected.len()));
            }
        }
    }
    let count = |name: &str| report.iter().find(|(n, ..)| *n == name).unwrap().2;
    // The comparison is not vacuous: each case gives the answer it exists for.
    let open = (THREADS - THREADS / 10) as usize;
    assert_eq!(count("outsider"), 0);
    assert_eq!(count("expired grants only"), 0);
    // The share on the private thread was issued by a Contributor, who cannot delegate: void.
    assert_eq!(
        count("guest"),
        9,
        "a guest reads only what was validly shared"
    );
    assert_eq!(
        count("contributor"),
        open,
        "private threads block org grants"
    );
    assert_eq!(count("read only"), open);
    assert_eq!(count("admin (granted by an admin)"), open);
    assert_eq!(count("restricted-thread owner"), open + 30);
    assert!(count("contributor with denials") < open - open / 4);
    // A pin beyond the first page arrives with it.
    let (first, _) =
        super::super::list_thread_page(&state, viewers.founder, Some(org), Some(project), None, 7)
            .await?;
    assert_eq!(first.len(), 8, "seven rows and the pinned thread");

    print_costs(&state, org, project, &viewers).await
}

fn ids(list: &Value) -> Vec<Uuid> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|row| serde_json::from_value(row["id"].clone()).unwrap())
        .collect()
}

async fn seed(state: &AppState) -> anyhow::Result<(Uuid, Uuid, Viewers)> {
    let v = Viewers {
        founder: Uuid::new_v4(),
        admin: Uuid::new_v4(),
        contributor: Uuid::new_v4(),
        reader: Uuid::new_v4(),
        guest: Uuid::new_v4(),
        denied: Uuid::new_v4(),
        restricted: Uuid::new_v4(),
        expired: Uuid::new_v4(),
        outsider: Uuid::new_v4(),
    };
    let (project, archived) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = state.pool.begin().await?;
    for (_, who) in v.all() {
        sqlx::query("INSERT INTO users(id,name) VALUES($1,'Viewer')")
            .bind(who)
            .execute(&mut *tx)
            .await?;
    }
    let org = state.authz.bootstrap_org_in_tx(&mut tx, v.founder).await?;
    for (who, kind) in [
        (v.admin, "member"),
        (v.contributor, "member"),
        (v.reader, "member"),
        (v.guest, "guest"),
        (v.denied, "member"),
        (v.restricted, "member"),
        (v.expired, "member"),
    ] {
        sqlx::query("INSERT INTO memberships(org_id,user_id,kind) VALUES($1,$2,$3)")
            .bind(org)
            .bind(who)
            .bind(kind)
            .execute(&mut *tx)
            .await?;
    }
    for (id, name, archived_at) in [
        (project, "Main", None),
        (archived, "Archived", Some(chrono::Utc::now())),
    ] {
        sqlx::query("INSERT INTO projects(id,org_id,name,slug,archived_at) VALUES($1,$2,$3,$4,$5)")
            .bind(id)
            .bind(org)
            .bind(name)
            .bind(format!("p-{id}"))
            .bind(archived_at)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(id).bind(org).bind(v.founder).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, id, v.founder)
            .await?;
    }
    tx.commit().await?;
    // Tiers as Settings > Access grants them, so each carries lineage to the founder.
    for (who, tier) in [
        (v.admin, 3),
        (v.contributor, 2),
        (v.denied, 2),
        (v.restricted, 2),
        (v.reader, 1),
    ] {
        let role: Uuid =
            sqlx::query_scalar("SELECT id FROM authz_roles WHERE org_id=$1 AND tier=$2")
                .bind(org)
                .bind(tier as i16)
                .fetch_one(&state.pool)
                .await?;
        crate::authz::create_grant_as(
            state,
            v.founder,
            org,
            GrantInput {
                resource_id: org,
                subject_type: "user".into(),
                subject_id: who,
                role_id: role,
                effect: "allow".into(),
                delegable: false,
                expires_at: None,
            },
        )
        .await
        .with_context(|| format!("tier {tier} grant"))?;
    }
    let mut tx = state.pool.begin().await?;
    // Every tenth thread is private to the restricted member; the rest are the founder's. Each
    // has a brief, a message and every fifth a discussion, as Foundry's threads do.
    let brief = "Make the checkout page show the order total, taxes and shipping before payment, so people see what they will pay. ".repeat(5);
    let mut threads = Vec::new();
    for i in 0..THREADS + 5 {
        let (thread, in_archived) = (Uuid::new_v4(), i >= THREADS);
        let (owner, private) = if !in_archived && i % 10 == 0 {
            (v.restricted, true)
        } else {
            (v.founder, false)
        };
        let parent = if in_archived { archived } else { project };
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id,updated_at) VALUES($1,$2,$3,$3,'thread',$4,$5,now()-$6*interval '1 minute')").bind(thread).bind(org).bind(parent).bind(private).bind(owner).bind(i as f64).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, owner)
            .await
            .with_context(|| format!("owner grant {i}"))?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,$3)")
            .bind(thread)
            .bind(format!("Thread {i}: checkout totals"))
            .bind(&brief)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO workspace_messages(id,thread_id,author_id,text,operation_id,provenance) VALUES($1,$2,$3,$4,$5,'{}')")
            .bind(Uuid::new_v4()).bind(thread).bind(owner).bind(brief.chars().take(300).collect::<String>()).bind(format!("op-{i}"))
            .execute(&mut *tx).await?;
        if i % 5 == 1 {
            let discussion = Uuid::new_v4();
            sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$4,'conversation',$5)").bind(discussion).bind(org).bind(thread).bind(parent).bind(owner).execute(&mut *tx).await?;
            sqlx::query("INSERT INTO workspace_discussions(id,thread_id,title,handoff) VALUES($1,$2,'Copy','Settle the button copy')").bind(discussion).bind(thread).execute(&mut *tx).await?;
        }
        threads.push((thread, private));
    }
    // The guest's ten shares, one on a private thread; the denied member's denials on every
    // third thread; the expired member's lapsed grants; the founder's pin on the oldest thread.
    // As `grant_participant_role_in_tx` records a share: a Participant grant with lineage to the
    // thread's owner.
    for (thread, private) in threads.iter().skip(1).step_by(9).take(10) {
        let issuer = if *private { v.restricted } else { v.founder };
        let grant = Uuid::new_v4();
        sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,source) SELECT $1,$2,$3,'user',$4,id,'allow','participant' FROM authz_roles WHERE org_id=$2 AND tier=$5").bind(grant).bind(org).bind(thread).bind(v.guest).bind(2_i16).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO authz_grant_lineage(grant_id,org_id,issuer_id,authority_resource_id,required_actions) VALUES($1,$2,$3,$4,ARRAY['read','comment','edit','create','delegate'])").bind(grant).bind(org).bind(issuer).bind(thread).execute(&mut *tx).await?;
    }
    let all: Vec<Uuid> = threads.iter().map(|(id, _)| *id).collect();
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT gen_random_uuid(),$1,t.id,'user',$2,r.id,'deny' FROM unnest($3::uuid[]) WITH ORDINALITY t(id,n) JOIN authz_roles r ON r.org_id=$1 AND r.tier=1 WHERE n%3=0").bind(org).bind(v.denied).bind(&all).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect,expires_at) SELECT gen_random_uuid(),$1,t.id,'user',$2,r.id,'allow',now()-interval '1 day' FROM unnest($3::uuid[]) t(id) JOIN authz_roles r ON r.org_id=$1 AND r.tier=2").bind(org).bind(v.expired).bind(&all[..30]).execute(&mut *tx).await?;
    let oldest = all[THREADS as usize - 1];
    sqlx::query("INSERT INTO workspace_pins(user_id,resource_id,thread_id) VALUES($1,$2,$2)")
        .bind(v.founder)
        .bind(oldest)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    sqlx::query("ANALYZE").execute(&state.pool).await?;
    Ok((org, project, v))
}

/// The fastest of three runs after one warm-up.
async fn fastest<F, Fut, T>(mut run: F) -> anyhow::Result<(Duration, T)>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<T>>,
{
    let mut best: Option<(Duration, T)> = None;
    for attempt in 0..4 {
        let start = Instant::now();
        let value = run().await?;
        let took = start.elapsed();
        if attempt > 0 && best.as_ref().is_none_or(|(b, _)| took < *b) {
            best = Some((took, value));
        }
    }
    Ok(best.unwrap())
}

/// Prints, per viewer, the page query's `EXPLAIN ANALYZE` time and policy function calls, and the
/// wall time and bytes of the HTTP list (a 50-row page and the whole list) and MCP `read threads`.
async fn print_costs(
    state: &AppState,
    org: Uuid,
    project: Uuid,
    v: &Viewers,
) -> anyhow::Result<()> {
    println!(
        "COSTS viewer | page50 explain ms | permission_valid calls | permitted_resources calls | page50 ms | page50 bytes | whole ms | whole bytes | mcp ms | mcp bytes | mcp limit=20 ms | mcp limit=20 bytes"
    );
    for (name, viewer) in [
        ("founder (bootstrap admin)", v.founder),
        ("admin (granted by an admin)", v.admin),
        ("contributor", v.contributor),
        ("guest", v.guest),
        ("restricted-thread owner", v.restricted),
    ] {
        let mut tx = state.pool.begin().await?;
        sqlx::query("SET LOCAL track_functions='all'")
            .execute(&mut *tx)
            .await?;
        let plan: Value = sqlx::query_scalar(&format!(
            "EXPLAIN (ANALYZE, FORMAT JSON) {}",
            super::super::list::PAGE_SQL
        ))
        .bind(viewer)
        .bind(Some(org))
        .bind(Some(project))
        .bind(None::<chrono::DateTime<chrono::Utc>>)
        .bind(None::<Uuid>)
        .bind(51_i64)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(Vec::<Uuid>::new())
        .bind(Vec::<i64>::new())
        .bind(crate::authz::RESOURCE_KINDS)
        .bind(None::<Vec<String>>)
        .fetch_one(&mut *tx)
        .await?;
        let calls = |function: &'static str| {
            sqlx::query_scalar::<_, i64>("SELECT COALESCE(sum(calls),0)::bigint FROM pg_stat_xact_user_functions WHERE funcname=$1").bind(function)
        };
        let per_row = calls("authz_permission_valid").fetch_one(&mut *tx).await?;
        let set = calls("authz_permitted_resources")
            .fetch_one(&mut *tx)
            .await?;
        tx.rollback().await?;
        let explain_ms = plan[0]["Execution Time"].as_f64().unwrap_or_default();
        let (page_time, page) = fastest(|| async {
            let (page, _) =
                super::super::list_thread_page(state, viewer, Some(org), Some(project), None, 50)
                    .await?;
            Ok(serde_json::to_vec(&json!({"threads":page}))?.len())
        })
        .await?;
        let (whole_time, whole) = fastest(|| async {
            let list = super::super::list_threads(state, viewer, Some(org), Some(project)).await?;
            Ok(serde_json::to_vec(&list)?.len())
        })
        .await?;
        let grant = Grant {
            id: Uuid::new_v4(),
            actor_id: viewer,
            org_id: org,
            project_id: project,
            client_id: "local-session".into(),
        };
        let mcp = |args: Value| {
            let grant = &grant;
            async move {
                let listed = external_agents::execute(state, grant, "threads.list", &args).await?;
                Ok(serde_json::to_vec(&listed)?.len())
            }
        };
        let (mcp_time, mcp_bytes) = fastest(|| mcp(json!({}))).await?;
        let (paged_time, paged_bytes) = fastest(|| mcp(json!({"limit":20}))).await?;
        println!(
            "COSTS {name} | {explain_ms:.1} | {per_row} | {set} | {} | {page} | {} | {whole} | {} | {mcp_bytes} | {} | {paged_bytes}",
            page_time.as_millis(),
            whole_time.as_millis(),
            mcp_time.as_millis(),
            paged_time.as_millis(),
        );
    }
    Ok(())
}
