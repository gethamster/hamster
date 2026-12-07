//! Scope links against real Pg (decision "Agents help each other's threads", phase 2, items 9
//! and 10, and its acceptance check): a change raised on one thread that touches a top-level
//! path another active thread's changes touched links the two threads once, both owners hear
//! once, and the raise result carries the other thread's progress, help, holds and "more
//! coming" line. Nothing is refused, and a thread alone in its scope gets nothing new.
use super::overlap_smoke::{overlap_entries, thread};
use super::scope;
use crate::{agent_access::Grant, integrations::external_agents};
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real policy and projections"]
async fn postgres_a_change_inside_another_threads_scope_links_both_once_and_carries_its_progress()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("thread_scope", 8).await?;
    let pool = scratch.pool();
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(90), exercise(pool.clone())).await?;
    scratch.drop().await?;
    result
}

/// A change on `thread` in `repository` that touches `paths`, as a raise freezes it.
async fn change(
    pool: &sqlx::PgPool,
    (project, thread, repository, by): (Uuid, Uuid, Uuid, Uuid),
    state: &str,
    paths: &[&str],
) -> anyhow::Result<Uuid> {
    let id = Uuid::new_v4();
    let files: Vec<Value> = paths.iter().map(|path| json!({"path": path})).collect();
    sqlx::query("INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,file_stats,created_at,updated_at) VALUES($1,$2,$3,$4,'a',$5,'c',$6,$7,$8,$9,clock_timestamp(),clock_timestamp())")
        .bind(id).bind(project).bind(thread).bind(repository).bind(id.to_string()).bind(state).bind(by)
        .bind(format!("branch/{id}")).bind(json!({"files": files}))
        .execute(pool).await?;
    Ok(id)
}

fn linked(scope: &Option<Value>) -> Vec<String> {
    scope
        .iter()
        .flat_map(|scope| scope["links"].as_array().cloned().unwrap_or_default())
        .filter_map(|link| link["threadId"].as_str().map(str::to_owned))
        .collect()
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = super::join_smoke::state(pool.clone()).await?;
    let (max, edwin, project, system, sre) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
    );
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
    for (repository, name) in [
        (system, "gethamster/oss-system"),
        (sre, "gethamster/oss-sre"),
    ] {
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,$2,'our-git','token',$2,'organization',$3,$2,$2,$2,'active')")
            .bind(repository).bind(name).bind(org).execute(&mut *tx).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,$3,'main',true)")
            .bind(repository).bind(project).bind(name).execute(&mut *tx).await?;
    }
    let owned = (org, project, max);
    let keys = thread(&state, &mut tx, owned, "Migrate key types", false).await?;
    let signals = thread(&state, &mut tx, owned, "Signals page loads faster", false).await?;
    let finished = thread(&state, &mut tx, owned, "Billing page totals", false).await?;
    let theirs = (org, project, edwin);
    let checks = thread(&state, &mut tx, theirs, "Release check for installs", false).await?;
    let alone = thread(&state, &mut tx, theirs, "Dashboard copy", false).await?;
    let late = thread(&state, &mut tx, theirs, "Agent retries", false).await?;
    tx.commit().await?;

    // Max's key-type thread: an open change in apps and contracts, his last progress comment,
    // a "more coming" line, and help from Edwin that still waits.
    change(
        &pool,
        (project, keys, system, max),
        "pending",
        &[
            "apps/studio/server/src/keys.rs",
            "contracts/interfaces.json",
        ],
    )
    .await?;
    // A rejected change claims nothing.
    change(
        &pool,
        (project, keys, system, max),
        "rejected",
        &["docs/keys.md"],
    )
    .await?;
    for (actor, body, data, operation) in [
        (
            max,
            "First cut of the key change is raised.",
            json!({}),
            "progress-1",
        ),
        (
            max,
            "The stronger key type is now mandatory on new installs; hosted follows tomorrow.",
            json!({}),
            "progress-2",
        ),
        (
            edwin,
            "Native installs still write the old key type: set it in the installer too.",
            json!({"kind": "help"}),
            "help-1",
        ),
    ] {
        let mut conn = pool.acquire().await?;
        crate::thread_conversation::record(
            &mut conn,
            crate::thread_conversation::Entry {
                org,
                project: Some(project),
                thread: Some(keys),
                actor: Some(actor),
                kind: "comment",
                subject: None,
                addressed: Vec::new(),
                body: Some(body),
                data,
                operation: operation.into(),
            },
        )
        .await?;
        sqlx::query("UPDATE thread_activity SET created_at=clock_timestamp() WHERE org_id=$1 AND operation_id=$2")
            .bind(org).bind(operation).execute(&pool).await?;
    }
    sqlx::query("INSERT INTO thread_closeouts(thread_id,kind,reason) VALUES($1,'more_coming','Hosted tenants move to the new key type next.')")
        .bind(keys).execute(&pool).await?;
    // Another active thread of Max's works elsewhere in the same repository.
    change(
        &pool,
        (project, signals, system, max),
        "pending",
        &["signals/src/browse.rs"],
    )
    .await?;
    // A finished thread touched apps too: its change merged and it was closed out Done.
    change(
        &pool,
        (project, finished, system, max),
        "merged",
        &["apps/studio/web/src/Billing.tsx"],
    )
    .await?;
    sqlx::query(
        "INSERT INTO thread_closeouts(thread_id,kind,set_at) VALUES($1,'done',clock_timestamp())",
    )
    .bind(finished)
    .execute(&pool)
    .await?;

    // Edwin raises a change on his thread that touches apps and docs.
    let raised = change(
        &pool,
        (project, checks, system, edwin),
        "pending",
        &["apps/agent/src/check.rs", "docs/release-check.md"],
    )
    .await?;
    let scope = scope::on_raise(&state, edwin, org, project, checks, raised).await;
    assert_eq!(
        linked(&scope),
        [keys.to_string()],
        "only the active thread whose changes touched apps: {scope:?}"
    );
    let scope = scope.unwrap();
    let link = &scope["links"][0];
    assert_eq!(link["title"], "Migrate key types");
    assert_eq!(link["owner"]["name"], "Max Tuzzolino");
    assert_eq!(link["where"], "oss-system: apps");
    assert_eq!(
        link["shared"],
        json!([{"repository": "oss-system", "path": "apps"}])
    );
    assert_eq!(link["linked"], true);
    assert_eq!(link["firstLinked"], true);
    assert_eq!(
        link["studioUrl"],
        format!("http://localhost/threads/{keys}")
    );
    assert_eq!(
        link["latestProgress"]["body"],
        "The stronger key type is now mandatory on new installs; hosted follows tomorrow."
    );
    assert_eq!(link["latestProgress"]["by"], "Max Tuzzolino");
    assert_eq!(link["help"]["waiting"], 1, "{link}");
    assert_eq!(
        link["help"]["entries"][0]["body"],
        "Native installs still write the old key type: set it in the installer too."
    );
    assert_eq!(link["holds"], json!([]));
    assert_eq!(
        link["moreComing"],
        "Hosted tenants move to the new key type next."
    );
    assert_eq!(scope["more"], 0);
    let notice = scope["notice"].as_str().unwrap();
    assert!(
        notice.starts_with("This change touches code that other active threads work on: “Migrate key types” (Max Tuzzolino, "),
        "{notice}"
    );
    assert!(notice.contains("Nothing is refused"), "{notice}");

    // Both threads record the link once, with the overlap entry, for both owners.
    for (on, other, title) in [
        (checks, keys, "Migrate key types"),
        (keys, checks, "Release check for installs"),
    ] {
        let entries = overlap_entries(&pool, on).await?;
        assert_eq!(entries.len(), 1, "{on}: {entries:?}");
        let (data, addressed) = &entries[0];
        assert_eq!(data["threadId"], json!(other));
        assert_eq!(data["title"], title);
        assert_eq!(data["matchedBy"], "scope");
        assert_eq!(data["why"], "Both threads work in oss-system: apps.");
        let mut addressed = addressed.clone();
        addressed.sort_unstable();
        let mut both = vec![max, edwin];
        both.sort_unstable();
        assert_eq!(addressed, both, "both owners hear");
    }
    let mut conn = pool.acquire().await?;
    let told = crate::thread_conversation::thread_entries(&mut conn, keys, None, 50).await?;
    let line = told
        .iter()
        .find(|entry| entry["kind"] == "overlap")
        .and_then(|entry| entry["summary"].as_str())
        .unwrap_or_default()
        .to_owned();
    drop(conn);
    assert_eq!(
        line,
        "This thread and “Release check for installs” work in the same code (oss-system: apps): the people on both threads were told, so each can see the other's progress"
    );

    // A second change in the same scope carries the context again and tells nobody again.
    let again = change(
        &pool,
        (project, checks, system, edwin),
        "pending",
        &["apps/agent/src/retry.rs"],
    )
    .await?;
    let scope = scope::on_raise(&state, edwin, org, project, checks, again)
        .await
        .expect("still inside the scope");
    assert_eq!(scope["links"][0]["threadId"], json!(keys));
    assert_eq!(scope["links"][0]["firstLinked"], false);
    for on in [checks, keys] {
        assert_eq!(overlap_entries(&pool, on).await?.len(), 1, "{on}");
    }
    // The raise changed nothing about either change: nothing is refused or held.
    let states: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT state FROM source_submissions WHERE thread_id=ANY($1)")
            .bind(&[checks, keys][..])
            .fetch_all(&pool)
            .await?;
    assert!(
        states.iter().all(|state| state != "held"),
        "nothing is held: {states:?}"
    );

    // Alone in its scope: a change where no other thread works, and a session in a
    // repository nobody else is in, add nothing to the result and record nothing.
    let solo = change(
        &pool,
        (project, alone, sre, edwin),
        "pending",
        &["dashboard/copy.md"],
    )
    .await?;
    assert_eq!(
        scope::on_raise(&state, edwin, org, project, alone, solo).await,
        None
    );
    let grant = |actor: Uuid| Grant {
        id: Uuid::new_v4(),
        actor_id: actor,
        org_id: org,
        project_id: project,
        client_id: "local-session".into(),
    };
    let joined = external_agents::execute(&state, &grant(edwin), "threads.join", &json!({"threadId":alone,"operationId":"alone-join","repository":"oss-sre","branch":"edwin/copy"})).await?;
    assert!(joined.get("scope").is_none(), "{joined}");
    assert!(overlap_entries(&pool, alone).await?.is_empty());

    // A session that joins in a repository other active threads' changes touch reads the same
    // context. A whole repository is too wide to alert on: nothing is recorded and nobody is
    // told. The finished thread is not among them.
    let joined = external_agents::execute(&state, &grant(edwin), "threads.join", &json!({"threadId":late,"operationId":"late-join","repository":"gethamster/oss-system","branch":"edwin/retries"})).await?;
    let mut links = linked(&joined.get("scope").cloned());
    links.sort();
    let mut expected = vec![keys.to_string(), signals.to_string(), checks.to_string()];
    expected.sort();
    assert_eq!(links, expected, "{joined}");
    assert!(
        joined["scope"]["links"]
            .as_array()
            .unwrap()
            .iter()
            .all(|link| link["where"] == "oss-system"
                && link["linked"] == false
                && link["firstLinked"] == false),
        "{joined}"
    );
    assert!(
        joined["scope"]["notice"]
            .as_str()
            .unwrap()
            .starts_with("This session works in code that other active threads work on"),
        "{joined}"
    );
    assert_eq!(overlap_entries(&pool, finished).await?.len(), 0);
    assert!(
        joined["scope"]["notice"]
            .as_str()
            .unwrap()
            .contains("nobody on them was told"),
        "{joined}"
    );
    assert_eq!(overlap_entries(&pool, late).await?.len(), 0);
    for on in [checks, keys] {
        assert_eq!(overlap_entries(&pool, on).await?.len(), 1, "{on}");
    }
    assert_eq!(overlap_entries(&pool, signals).await?.len(), 0);

    // Once that thread raises a change in apps, the path is shared: now the threads are
    // linked and their people told, once.
    let raised = change(
        &pool,
        (project, late, system, edwin),
        "pending",
        &["apps/agent/src/turn.rs"],
    )
    .await?;
    let scope = scope::on_raise(&state, edwin, org, project, late, raised)
        .await
        .expect("inside the scope of the threads in apps");
    let mut links = linked(&Some(scope.clone()));
    links.sort();
    let mut expected = vec![keys.to_string(), checks.to_string()];
    expected.sort();
    assert_eq!(links, expected, "{scope}");
    assert!(
        scope["links"]
            .as_array()
            .unwrap()
            .iter()
            .all(|link| link["linked"] == true && link["firstLinked"] == true),
        "{scope}"
    );
    assert_eq!(overlap_entries(&pool, late).await?.len(), 2);
    Ok(())
}
