//! Joining a thread record from a local session, against real Pg: a reader joins as a
//! `member` and gains no authority, a retry applies once, and a thread the member can't read
//! can't be joined. `read threads?q=` finds the thread by its words.
use crate::{AppState, agent_access::Grant, error::AppError, integrations::external_agents};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real policy and projections"]
async fn postgres_a_reader_joins_a_thread_record_and_gains_nothing() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("thread_join", 8).await?;
    let pool = scratch.pool();
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(60), exercise(pool.clone())).await?;
    scratch.drop().await?;
    result
}

pub(crate) async fn state(pool: sqlx::PgPool) -> anyhow::Result<AppState> {
    Ok(AppState {
        pool: pool.clone(),
        authz: Arc::new(crate::authz::Authorization::new(pool).await?),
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
            installation: "thread-join-smoke".into(),
            smoke_token: Some("synthetic-isolated-token".into()),
            local_container: false,
            agent_oauth_clients: vec![],
            harness_service_secret: None,
        }),
    })
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = state(pool.clone()).await?;
    let (owner, reader, project) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let [open, other, hidden, bare] = [(); 4].map(|_| Uuid::new_v4());
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Owner'),($2,'Reader')")
        .bind(owner)
        .bind(reader)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    sqlx::query("INSERT INTO memberships(org_id,user_id) VALUES($1,$2)")
        .bind(org)
        .bind(reader)
        .execute(&mut *tx)
        .await?;
    // The reader holds only Read only across the organization.
    sqlx::query("INSERT INTO authz_grants(id,org_id,resource_id,subject_type,subject_id,role_id,effect) SELECT $1,$2,$2,'user',$3,id,'allow' FROM authz_roles WHERE org_id=$2 AND name='Read only'")
        .bind(Uuid::new_v4()).bind(org).bind(reader).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'Join project','join-project')",
    )
    .bind(project)
    .bind(org)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(project).bind(org).bind(owner).execute(&mut *tx).await?;
    for (thread, private, title, brief) in [
        (
            open,
            false,
            "Checkout retries",
            "Retry a failed card payment.",
        ),
        (other, false, "Search", "Index the products."),
        (hidden, true, "Checkout secrets", "Not for readers."),
    ] {
        sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) VALUES($1,$2,$3,$3,'thread',$4,$5)").bind(thread).bind(org).bind(project).bind(private).bind(owner).execute(&mut *tx).await?;
        state
            .authz
            .grant_owner_in_tx(&mut tx, org, thread, owner)
            .await?;
        sqlx::query("INSERT INTO workspace_threads(id,title,brief) VALUES($1,$2,$3)")
            .bind(thread)
            .bind(title)
            .bind(brief)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspace_thread_members(thread_id,user_id,role) VALUES($1,$2,'owner')",
        )
        .bind(thread)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    }
    // A thread resource made by hand, with no thread record.
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$3,$3,'thread',$4)").bind(bare).bind(org).bind(project).bind(owner).execute(&mut *tx).await?;
    state
        .authz
        .grant_owner_in_tx(&mut tx, org, bare, owner)
        .await?;
    tx.commit().await?;
    let grant = |actor: Uuid| Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "local-session".into(),
    };
    let (reader_grant, owner_grant) = (grant(reader), grant(owner));

    // Finding the thread by its words: every word, title or brief, any case.
    let found = external_agents::execute(
        &state,
        &reader_grant,
        "threads.list",
        &json!({"q":"CHECKOUT card"}),
    )
    .await?;
    let ids: Vec<&Value> = found.as_array().unwrap().iter().map(|t| &t["id"]).collect();
    assert_eq!(
        ids,
        [&json!(open)],
        "the reader finds only the readable match"
    );
    let long = json!({"q":"x".repeat(201)});
    assert!(matches!(
        external_agents::execute(&state, &reader_grant, "threads.list", &long).await,
        Err(AppError::Invalid(_))
    ));

    // Foundry, 24 November 2026: a record thread (phase discovery, no delivery) with nothing
    // waiting read "Needs you · Shape the idea". Before anyone works on it, it is open.
    let states = |filter: Value| {
        let state = &state;
        let grant = &owner_grant;
        async move {
            let listed = external_agents::execute(state, grant, "threads.list", &filter).await?;
            anyhow::Ok(
                listed
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|t| (t["id"].clone(), t["stage"].clone(), t["state"].clone()))
                    .collect::<Vec<_>>(),
            )
        }
    };
    let quiet = states(json!({"state":"open"})).await?;
    assert!(
        quiet.contains(&(json!(open), json!("Shape the idea"), json!("Open"))),
        "{quiet:?}"
    );
    assert!(states(json!({"state":"needsYou"})).await?.is_empty());

    let join = json!({"threadId":open,"operationId":"join-1","repository":"oss-system","branch":"reader/fix-retry","note":"Fixing the retry copy."});
    let joined = external_agents::execute(&state, &reader_grant, "threads.join", &join).await?;
    assert_eq!(joined["role"], "member");
    assert_eq!(
        joined["record"],
        "Reader is working on this from a local session on oss-system reader/fix-retry."
    );
    let members = joined["involved"]["members"].as_array().unwrap();
    assert_eq!(
        members
            .iter()
            .map(|m| (&m["name"], &m["role"]))
            .collect::<Vec<_>>(),
        [
            (&json!("Owner"), &json!("owner")),
            (&json!("Reader"), &json!("member"))
        ]
    );
    assert_eq!(
        joined["involved"]["localSessions"][0]["note"],
        "Fixing the retry copy."
    );

    // Joining grants nothing: the reader still can't edit (a participant grant could), and no
    // grant names them.
    assert!(state.authz.check(reader, org, open, "edit").await.is_err());
    let grants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM authz_grants WHERE subject_id=$1 AND resource_id=$2",
    )
    .bind(reader)
    .bind(open)
    .fetch_one(&pool)
    .await?;
    assert_eq!(grants, 0);

    // A retry with the same key applies once; the same key with other words is a conflict.
    external_agents::execute(&state, &reader_grant, "threads.join", &join).await?;
    let sessions = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM audit_events WHERE resource_id=$1 AND action='local_session'",
        )
        .bind(open)
        .fetch_one(&pool)
        .await
    };
    assert_eq!(sessions().await?, 1);
    let changed = json!({"threadId":open,"operationId":"join-1","branch":"reader/other"});
    assert!(matches!(
        external_agents::execute(&state, &reader_grant, "threads.join", &changed).await,
        Err(AppError::Conflict(_))
    ));
    // Joining again with a new key records the newest session; the listing shows one per member.
    let again = json!({"threadId":open,"operationId":"join-2","branch":"reader/next"});
    let joined = external_agents::execute(&state, &reader_grant, "threads.join", &again).await?;
    assert_eq!(sessions().await?, 2);
    assert_eq!(
        joined["record"],
        "Reader is working on this from a local session on reader/next."
    );
    assert_eq!(
        joined["involved"]["localSessions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // A thread the member can't read can't be joined, and nothing is recorded on it.
    let refused = external_agents::execute(
        &state,
        &reader_grant,
        "threads.join",
        &json!({"threadId":hidden,"operationId":"join-hidden"}),
    )
    .await;
    assert!(
        matches!(refused, Err(AppError::Forbidden | AppError::NotFound)),
        "{refused:?}"
    );
    let members: i64 =
        sqlx::query_scalar("SELECT count(*) FROM workspace_thread_members WHERE thread_id=$1")
            .bind(hidden)
            .fetch_one(&pool)
            .await?;
    assert_eq!(members, 1);

    // A thread with no thread record says why it can't be joined, rather than failing.
    let bare_join = external_agents::execute(
        &state,
        &reader_grant,
        "threads.join",
        &json!({"threadId":bare,"operationId":"join-bare"}),
    )
    .await;
    assert!(
        matches!(&bare_join, Err(AppError::Invalid(text)) if text.contains("Ask Chief")),
        "{bare_join:?}"
    );

    // The owner keeps their role when they join from a local session.
    let owned = external_agents::execute(
        &state,
        &owner_grant,
        "threads.join",
        &json!({"threadId":open,"operationId":"join-owner"}),
    )
    .await?;
    assert_eq!(owned["role"], "owner");
    assert_eq!(
        owned["record"],
        "Owner is working on this from a local session."
    );

    // The thread's detail lists both sessions, newest first.
    let detail = super::project_thread(&state, reader, open).await?;
    let sessions: Vec<&Value> = detail["localSessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| &s["name"])
        .collect();
    assert_eq!(sessions, [&json!("Owner"), &json!("Reader")]);

    // With local sessions on it and nothing waiting, the thread is in progress and asks nobody;
    // the list, its filters and the thread's detail agree. The quiet thread stays open.
    let attention = &detail["teamWork"]["attention"];
    assert_eq!(
        (&detail["stage"], &detail["state"], &attention["waitingFor"]),
        (&json!("In progress"), &json!("Working"), &Value::Null),
        "{detail}"
    );
    assert_eq!(detail["phase"], "discovery");
    let working = states(json!({"state":"working"})).await?;
    assert_eq!(
        working,
        [(json!(open), json!("In progress"), json!("Working"))]
    );
    let quiet = states(json!({"state":"open"})).await?;
    assert!(
        quiet.contains(&(json!(other), json!("Shape the idea"), json!("Open"))),
        "{quiet:?}"
    );
    assert!(!quiet.iter().any(|(id, _, _)| id == &json!(open)));
    assert!(states(json!({"state":"needsYou"})).await?.is_empty());

    // A join with an external repository name (`owner/repo`) shows in `involved.localSessions`.
    let external = external_agents::execute(
        &state,
        &reader_grant,
        "threads.join",
        &json!({
            "threadId": other,
            "operationId": "join-external-repo",
            "repository": "owner/repo",
            "branch": "reader/fix",
            "body": "Adopting an external pull request."
        }),
    )
    .await?;
    let sessions = external["involved"]["localSessions"].as_array().unwrap();
    assert!(
        sessions
            .iter()
            .any(|s| { s["repository"] == "owner/repo" && s["branch"] == "reader/fix" }),
        "{external}"
    );
    Ok(())
}
