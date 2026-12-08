//! Scope matching against real Pg: narrow recent open changes link within a notification
//! budget; broad, merged and stale matches stay quiet. Access checks and solo results hold.
use super::overlap_smoke::{overlap_entries, thread};
use super::scope;
use crate::{agent_access::Grant, integrations::external_agents};
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; crate, test and skill scope boundaries"]
async fn postgres_scope_containers_keep_unrelated_work_quiet() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("scope_containers", 8).await?;
    let result = container_matches(scratch.pool().clone()).await;
    scratch.drop().await?;
    result
}

async fn container_matches(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = super::join_smoke::state(pool.clone()).await?;
    let owner = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Scope owner')")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    tx.commit().await?;
    let cases = [
        (
            "different crates",
            "apps/studio/server/crates/studio-db/src/lib.rs",
            "apps/studio/server/crates/studio-identity/src/lib.rs",
            false,
        ),
        (
            "different test files",
            "apps/studio/web/tests/chat.test.ts",
            "apps/studio/web/tests/billing.test.ts",
            false,
        ),
        (
            "different skills",
            ".agents/skills/rust-best-practices/SKILL.md",
            ".agents/skills/workspace-cleanup/SKILL.md",
            false,
        ),
        (
            "same crate",
            "apps/studio/server/crates/studio-db/src/lib.rs",
            "apps/studio/server/crates/studio-db/src/test_util.rs",
            true,
        ),
        (
            "same test file",
            "apps/studio/web/tests/chat.test.ts",
            "apps/studio/web/tests/chat.test.ts",
            true,
        ),
    ];
    let mut failures = Vec::new();
    for (index, (name, mine_path, other_path, expected)) in cases.into_iter().enumerate() {
        let repository = Uuid::new_v4();
        let mut tx = pool.begin().await?;
        let project = project_with(
            &mut tx,
            (org, owner),
            &format!("containers-{index}"),
            &[(repository, &format!("scope/repo-{index}"))],
        )
        .await?;
        let mine = thread(&state, &mut tx, (org, project, owner), "First task", false).await?;
        let other = thread(&state, &mut tx, (org, project, owner), "Second task", false).await?;
        tx.commit().await?;
        let raised = change(
            &pool,
            (project, mine, repository, owner),
            "pending",
            &[mine_path],
        )
        .await?;
        change(
            &pool,
            (project, other, repository, owner),
            "pending",
            &[other_path],
        )
        .await?;
        for (action, result) in [
            (
                "raise",
                scope::on_raise(&state, owner, org, project, mine, raised).await,
            ),
            (
                "join",
                scope::on_join(
                    &state,
                    owner,
                    org,
                    mine,
                    Some(&format!("scope/repo-{index}")),
                )
                .await,
            ),
        ] {
            let result = result.expect("shared app roots remain quiet context");
            let actual = result["links"][0]["linked"] == true;
            println!(
                "{name}, {action}: expected linked={expected}, actual linked={actual}; {result}"
            );
            if actual != expected {
                failures.push(format!("{name}, {action}"));
            }
            if !actual {
                assert_eq!(result["links"][0]["quietBecause"], "broad", "{result}");
            } else {
                assert!(result["links"][0].get("quietBecause").is_none(), "{result}");
            }
        }
        if name == "same crate" {
            sqlx::query("UPDATE source_submissions SET head_pushed_at=now()-interval '8 days',state='approved' WHERE thread_id=$1")
                .bind(other).execute(&pool).await?;
            // Approval retries, edits and a same-head write must not refresh old work.
            sqlx::query("UPDATE source_submissions SET updated_at=now(),description='Edited',head_sha=head_sha WHERE thread_id=$1")
                .bind(other).execute(&pool).await?;
            let stale = scope::on_raise(&state, owner, org, project, mine, raised)
                .await
                .unwrap();
            println!("Old approved head after merge retry and same-head write: {stale}");
            assert_eq!(stale["links"][0]["quietBecause"], "stale");
            assert_eq!(stale["links"][0]["linked"], false);
            sqlx::query(
                "UPDATE source_submissions SET head_sha=head_sha||'-new',head_pushed_at=now() WHERE thread_id=$1",
            )
            .bind(other)
            .execute(&pool)
            .await?;
            let fresh = scope::on_raise(&state, owner, org, project, mine, raised)
                .await
                .unwrap();
            println!("New head restores recent work: {fresh}");
            assert_eq!(fresh["links"][0]["linked"], true);
            assert_eq!(fresh["links"][0]["firstLinked"], false);
        }
        if name == "same test file" {
            // The exact file must rank ahead of more than the shortlist's worth of newer
            // unrelated tests; a directory-prefix-only shortlist would drop it.
            for n in 0..14 {
                let mut tx = pool.begin().await?;
                let unrelated = thread(
                    &state,
                    &mut tx,
                    (org, project, owner),
                    &format!("Unrelated test {n}"),
                    false,
                )
                .await?;
                tx.commit().await?;
                change(
                    &pool,
                    (project, unrelated, repository, owner),
                    "pending",
                    &[&format!("apps/studio/web/tests/unrelated-{n}.test.ts")],
                )
                .await?;
            }
            let ranked = scope::on_raise(&state, owner, org, project, mine, raised)
                .await
                .unwrap();
            println!("Same test file ranks ahead of fourteen newer unrelated tests: {ranked}");
            assert_eq!(ranked["links"][0]["threadId"], json!(other));
            assert_eq!(ranked["links"][0]["linked"], true);
        }
    }
    assert!(
        failures.is_empty(),
        "wrong scope links: {}",
        failures.join(", ")
    );
    Ok(())
}

/// The December 7 notice storm: one app-level match reached many unrelated threads.
#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; app-root regression and bounded recent links"]
async fn postgres_scope_app_roots_are_quiet_and_narrow_links_are_recent_and_bounded()
-> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("quiet_scope", 8).await?;
    let pool = scratch.pool();
    let result = quiet_matches(pool.clone()).await;
    scratch.drop().await?;
    result
}

async fn quiet_matches(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = super::join_smoke::state(pool.clone()).await?;
    let owner = Uuid::new_v4();
    let repository = Uuid::new_v4();
    let mut tx = pool.begin().await?;
    sqlx::query("INSERT INTO users(id,name) VALUES($1,'Scope owner')")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    let org = state.authz.bootstrap_org_in_tx(&mut tx, owner).await?;
    let project = project_with(
        &mut tx,
        (org, owner),
        "quiet",
        &[(repository, "gethamster/oss-dashboard")],
    )
    .await?;
    let mine = thread(&state, &mut tx, (org, project, owner), "Onboarding", false).await?;
    let mut others = Vec::new();
    for n in 0..7 {
        others.push(
            thread(
                &state,
                &mut tx,
                (org, project, owner),
                &format!("Other work {n}"),
                false,
            )
            .await?,
        );
    }
    tx.commit().await?;
    let raised = change(
        &pool,
        (project, mine, repository, owner),
        "pending",
        &["cmd/dashboard/onboarding.go"],
    )
    .await?;
    assert_eq!(
        scope::on_raise(&state, owner, org, project, mine, raised).await,
        None,
        "solo stays unchanged"
    );
    for (n, other) in others.iter().enumerate() {
        change(
            &pool,
            (project, *other, repository, owner),
            "pending",
            &[&format!("cmd/dashboard/feature_{n}.go")],
        )
        .await?;
    }
    for (action, result) in [
        (
            "raise",
            scope::on_raise(&state, owner, org, project, mine, raised).await,
        ),
        (
            "join",
            scope::on_join(&state, owner, org, mine, Some("oss-dashboard")).await,
        ),
    ] {
        let result = result.expect("the caller still sees the other work");
        println!(
            "{action} result: {}",
            serde_json::to_string_pretty(&result)?
        );
        let entries: i64 =
            sqlx::query_scalar("SELECT count(*) FROM thread_activity WHERE kind='overlap'")
                .fetch_one(&pool)
                .await?;
        println!("{action}: {entries} overlap entries");
        assert_eq!(
            entries, 0,
            "scope matches must not record or notify either thread"
        );
        assert!(
            result["links"]
                .as_array()
                .unwrap()
                .iter()
                .all(|link| link["linked"] == false && link["firstLinked"] == false)
        );
        assert!(
            result["notice"]
                .as_str()
                .unwrap()
                .contains("nobody on them was told")
        );
        assert_eq!(result["more"], 2, "the other matches remain a quiet count");
    }
    // Studio's server is itself a whole app. The live chat/integrations neighbours must
    // not link to workspace merely because they all live below server/src.
    sqlx::query("UPDATE source_submissions SET file_stats=$1 WHERE project_id=$2")
        .bind(json!({"files":[{"path":"apps/studio/server/src/chat/prompts.rs"}]}))
        .bind(project)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE source_submissions SET file_stats=$1 WHERE id=$2")
        .bind(json!({"files":[{"path":"apps/studio/server/src/workspace/scope.rs"}]}))
        .bind(raised)
        .execute(&pool)
        .await?;
    let studio = scope::on_raise(&state, owner, org, project, mine, raised)
        .await
        .unwrap();
    println!(
        "Separate Studio modules: {}",
        serde_json::to_string(&studio)?
    );
    assert!(
        studio["links"]
            .as_array()
            .unwrap()
            .iter()
            .all(|link| link["linked"] == false)
    );
    let entries: i64 =
        sqlx::query_scalar("SELECT count(*) FROM thread_activity WHERE kind='overlap'")
            .fetch_one(&pool)
            .await?;
    assert_eq!(entries, 0, "different Studio modules stay quiet");

    // The same seven threads now have real overlap below the app root. Only three notify;
    // two more are described quietly and the final two remain in the quiet count.
    sqlx::query("UPDATE source_submissions SET file_stats=$1 WHERE project_id=$2")
        .bind(json!({"files":[{"path":"cmd/dashboard/billing/prices.go"}]}))
        .bind(project)
        .execute(&pool)
        .await?;
    let narrow = scope::on_raise(&state, owner, org, project, mine, raised)
        .await
        .unwrap();
    println!(
        "Narrow raise result: {}",
        serde_json::to_string_pretty(&narrow)?
    );
    assert_eq!(
        narrow["links"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|link| link["linked"] == true)
            .count(),
        scope::MAX_LINKS_PER_RAISE
    );
    assert_eq!(narrow["links"].as_array().unwrap().len(), 5);
    assert_eq!(narrow["more"], 2);
    let entries: i64 =
        sqlx::query_scalar("SELECT count(*) FROM thread_activity WHERE kind='overlap'")
            .fetch_one(&pool)
            .await?;
    assert_eq!(entries, 2 * scope::MAX_LINKS_PER_RAISE as i64);

    // A recent join and more-coming line must not reactivate merged code for notifications.
    sqlx::query("INSERT INTO thread_closeouts(thread_id,kind,reason) SELECT unnest($1::uuid[]),'more_coming','Another part follows'")
        .bind(&others).execute(&pool).await?;
    sqlx::query("INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,operation_id) SELECT $1,$2,unnest($3::uuid[]),$4,'joined','recent-join-'||gen_random_uuid()::text")
        .bind(org).bind(project).bind(&others).bind(owner).execute(&pool).await?;
    for (state_name, age) in [("merged", 0), ("pending", 8)] {
        sqlx::query("UPDATE source_submissions SET state=$1,head_pushed_at=now()-make_interval(days=>$2),updated_at=now() WHERE thread_id=ANY($3)")
            .bind(state_name).bind(age).bind(&others).execute(&pool).await?;
        let quiet = scope::on_raise(&state, owner, org, project, mine, raised)
            .await
            .unwrap();
        println!(
            "{state_name}, age {age} days: {}",
            serde_json::to_string(&quiet)?
        );
        assert!(
            quiet["links"]
                .as_array()
                .unwrap()
                .iter()
                .all(|link| link["linked"] == false && link["quietBecause"] == "stale")
        );
        let after: i64 =
            sqlx::query_scalar("SELECT count(*) FROM thread_activity WHERE kind='overlap'")
                .fetch_one(&pool)
                .await?;
        assert_eq!(
            after, entries,
            "merged or stale work must not create more entries"
        );
    }
    // An existing pair remains visible even after its notification budget is used.
    let already_linked: Uuid = narrow["links"][0]["threadId"].as_str().unwrap().parse()?;
    // One recent open change qualifies again; older changes on the same thread do not.
    sqlx::query(
        "UPDATE source_submissions SET head_pushed_at=now()-interval '2 days' WHERE thread_id=$1",
    )
    .bind(already_linked)
    .execute(&pool)
    .await?;
    let recent = scope::on_raise(&state, owner, org, project, mine, raised)
        .await
        .unwrap();
    assert_eq!(
        recent["links"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|link| link["linked"] == true)
            .count(),
        1
    );
    assert_eq!(recent["links"][0]["threadId"], json!(already_linked));

    // A newer neighbour cannot make a second raise exceed the raising thread's daily cap.
    let new_neighbour: Uuid = narrow["links"][3]["threadId"].as_str().unwrap().parse()?;
    sqlx::query("UPDATE source_submissions SET head_sha=head_sha||'-new-push',head_pushed_at=now(),updated_at=now() WHERE thread_id=$1")
        .bind(new_neighbour)
        .execute(&pool)
        .await?;
    let repeated = scope::on_raise(&state, owner, org, project, mine, raised)
        .await
        .unwrap();
    let blocked = repeated["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|link| link["threadId"] == json!(new_neighbour))
        .unwrap();
    assert_eq!(blocked["linked"], false);
    assert_eq!(blocked["quietBecause"], "daily-cap");
    assert_eq!(overlap_entries(&pool, mine).await?.len(), 3);

    // Seven independent raises race to notify one target, each in a distinct module.
    // This checks the incoming budget and that its check/write is atomic.
    let mut tx = pool.begin().await?;
    let target = thread(&state, &mut tx, (org, project, owner), "Busy target", false).await?;
    let mut callers = Vec::new();
    for n in 0..7 {
        callers.push(
            thread(
                &state,
                &mut tx,
                (org, project, owner),
                &format!("New caller {n}"),
                false,
            )
            .await?,
        );
    }
    tx.commit().await?;
    let paths: Vec<String> = (0..7)
        .map(|n| format!("cmd/dashboard/budget{n}/file.go"))
        .collect();
    change(
        &pool,
        (project, target, repository, owner),
        "pending",
        &paths.iter().map(String::as_str).collect::<Vec<_>>(),
    )
    .await?;
    let mut submissions = Vec::new();
    for (caller, path) in callers.iter().zip(&paths) {
        submissions.push(
            change(
                &pool,
                (project, *caller, repository, owner),
                "pending",
                &[path],
            )
            .await?,
        );
    }
    let raised = futures::future::join_all(callers.iter().zip(&submissions).map(
        |(caller, submission)| scope::on_raise(&state, owner, org, project, *caller, *submission),
    ))
    .await;
    assert!(raised.iter().all(Option::is_some));
    let received = overlap_entries(&pool, target).await?;
    println!(
        "Seven concurrent incoming raises: {} target links (limit 3)",
        received.len()
    );
    assert_eq!(received.len(), 3);
    for caller in &callers {
        assert!(overlap_entries(&pool, *caller).await?.len() <= 1);
    }
    let unlinked = raised
        .iter()
        .position(|result| {
            result.as_ref().unwrap()["links"]
                .as_array()
                .unwrap()
                .iter()
                .any(|link| link["threadId"] == json!(target) && link["linked"] == false)
        })
        .expect("incoming overflow is described quietly");
    // After the window passes, one new pair can link; existing pairs never notify twice.
    sqlx::query("UPDATE thread_activity SET created_at=now()-interval '25 hours' WHERE kind='overlap' AND (thread_id=$1 OR thread_id=ANY($2))")
        .bind(target).bind(&callers).execute(&pool).await?;
    let later = scope::on_raise(
        &state,
        owner,
        org,
        project,
        callers[unlinked],
        submissions[unlinked],
    )
    .await
    .unwrap();
    assert!(
        later["links"]
            .as_array()
            .unwrap()
            .iter()
            .any(|link| link["threadId"] == json!(target) && link["firstLinked"] == true)
    );
    assert_eq!(overlap_entries(&pool, target).await?.len(), 4);
    Ok(())
}

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; real policy and projections"]
async fn postgres_scope_links_carry_context_and_keep_broad_matches_quiet() -> anyhow::Result<()> {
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

/// A project of `org` with one Our Git repository named `name`.
async fn project_with(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    (org, creator): (Uuid, Uuid),
    slug: &str,
    repositories: &[(Uuid, &str)],
) -> anyhow::Result<Uuid> {
    let project = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,$3,$3)")
        .bind(project)
        .bind(org)
        .bind(slug)
        .execute(&mut **tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(project).bind(org).bind(creator).execute(&mut **tx).await?;
    for (repository, name) in repositories {
        let slot = format!("{slug}-{name}");
        sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,$2,'our-git','token',$2,'organization',$3,$2,$2,$2,'active')")
            .bind(repository).bind(&slot).bind(org).execute(&mut **tx).await?;
        sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,$3,'main',true)")
            .bind(repository).bind(project).bind(name).execute(&mut **tx).await?;
    }
    Ok(project)
}

fn described(scope: &Option<Value>) -> Vec<String> {
    let mut ids: Vec<String> = scope
        .iter()
        .flat_map(|scope| scope["links"].as_array().cloned().unwrap_or_default())
        .filter_map(|link| link["threadId"].as_str().map(str::to_owned))
        .collect();
    ids.sort();
    ids
}

fn sorted(ids: &[Uuid]) -> Vec<String> {
    let mut ids: Vec<String> = ids.iter().map(Uuid::to_string).collect();
    ids.sort();
    ids
}

async fn exercise(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = super::join_smoke::state(pool.clone()).await?;
    let (max, edwin, system, sre, elsewhere) = (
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
    let project = project_with(
        &mut tx,
        (org, max),
        "system",
        &[
            (system, "gethamster/oss-system"),
            (sre, "gethamster/oss-sre"),
        ],
    )
    .await?;
    // Another project keeps a repository of the same name.
    let other_project = project_with(
        &mut tx,
        (org, max),
        "other",
        &[(elsewhere, "gethamster/oss-system")],
    )
    .await?;
    let owned = (org, project, max);
    let keys = thread(&state, &mut tx, owned, "Migrate key types", false).await?;
    let signals = thread(&state, &mut tx, owned, "Signals page loads faster", false).await?;
    let agent = thread(
        &state,
        &mut tx,
        owned,
        "Agent keeps its journal small",
        false,
    )
    .await?;
    let finished = thread(&state, &mut tx, owned, "Billing page totals", false).await?;
    let private = thread(&state, &mut tx, owned, "Rotate the signing secret", true).await?;
    let foreign = thread(
        &state,
        &mut tx,
        (org, other_project, max),
        "Studio pages in the other project",
        false,
    )
    .await?;
    let theirs = (org, project, edwin);
    let checks = thread(&state, &mut tx, theirs, "Release check for installs", false).await?;
    let alone = thread(&state, &mut tx, theirs, "Dashboard copy", false).await?;
    let late = thread(&state, &mut tx, theirs, "Studio retries", false).await?;
    let both = thread(&state, &mut tx, theirs, "Hosts and Studio together", false).await?;
    let sample = thread(&state, &mut tx, theirs, "Assorted paths", false).await?;
    tx.commit().await?;
    assert!(
        state
            .authz
            .check(edwin, org, private, "read")
            .await
            .is_err(),
        "the fixture's private thread is one Edwin cannot read"
    );

    // Max's key-type thread: an open change in Studio and the contracts that also rewrote the
    // lockfile, his last progress comment, a "more coming" line, and help from Edwin that waits.
    change(
        &pool,
        (project, keys, system, max),
        "pending",
        &[
            "apps/studio/server/src/workspace/keys.rs",
            "contracts/interfaces.json",
            "Cargo.lock",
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
    // Other active threads of Max's: one elsewhere in the repository, and one in another
    // project under apps/ whose change rewrote the lockfile too.
    change(
        &pool,
        (project, signals, system, max),
        "pending",
        &["signals/src/browse.rs"],
    )
    .await?;
    change(
        &pool,
        (project, agent, system, max),
        "pending",
        &["apps/agent/src/journal.rs", "Cargo.lock"],
    )
    .await?;
    // A finished thread touched Studio too: its change merged and it was closed out Done.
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
    // A private thread Edwin cannot read, and a thread in another project, both in Studio.
    change(
        &pool,
        (project, private, system, max),
        "pending",
        &["apps/studio/server/src/workspace/signing.rs"],
    )
    .await?;
    change(
        &pool,
        (other_project, foreign, elsewhere, max),
        "pending",
        &["apps/studio/web/src/Pages.tsx"],
    )
    .await?;

    // Edwin raises a change on his thread in Studio and the docs, with the lockfile.
    let raised = change(
        &pool,
        (project, checks, system, edwin),
        "pending",
        &[
            "apps/studio/server/src/workspace/check.rs",
            "docs/release-check.md",
            "Cargo.lock",
        ],
    )
    .await?;
    let scope = scope::on_raise(&state, edwin, org, project, checks, raised).await;
    // The key thread shares Studio. The agent thread shares only the lockfile: apps/agent is
    // not apps/studio. The finished thread, the thread Edwin cannot read and the other
    // project's thread are not shown at all.
    assert_eq!(described(&scope), sorted(&[keys, agent]), "{scope:?}");
    let scope = scope.unwrap();
    let link = &scope["links"][0];
    assert_eq!(link["threadId"], json!(keys), "the linked thread is first");
    assert_eq!(link["title"], "Migrate key types");
    assert_eq!(link["owner"]["name"], "Max Tuzzolino");
    assert_eq!(
        link["where"],
        "oss-system: apps/studio/server/src/workspace"
    );
    assert_eq!(
        link["shared"],
        json!([
            {"repository": "gethamster/oss-system", "path": "Cargo.lock", "links": false},
            {"repository": "gethamster/oss-system", "path": "apps/studio/server/src/workspace", "links": true},
        ])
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
    assert!(link.get("detailsUnavailable").is_none(), "{link}");
    // A shared lockfile is described and links nothing.
    let quiet = &scope["links"][1];
    assert_eq!(quiet["threadId"], json!(agent));
    assert_eq!(quiet["where"], "oss-system: Cargo.lock");
    assert_eq!(quiet["linked"], false);
    assert_eq!(quiet["firstLinked"], false);
    assert_eq!(scope["more"], 0);
    let notice = scope["notice"].as_str().unwrap();
    assert!(
        notice.starts_with("This change touches code that other active threads work on: “Migrate key types” (Max Tuzzolino, "),
        "{notice}"
    );
    assert!(notice.contains("Nothing is refused"), "{notice}");
    let text = scope.to_string();
    for hidden in [
        "Rotate the signing secret",
        "Studio pages in the other project",
        "Billing page totals",
    ] {
        assert!(!text.contains(hidden), "{hidden} must not be shown: {text}");
    }

    // Both linked threads record the link once, with the overlap entry, for both owners.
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
        assert_eq!(
            data["why"],
            "Both threads work in oss-system: apps/studio/server/src/workspace."
        );
        let mut addressed = addressed.clone();
        addressed.sort_unstable();
        let mut both = vec![max, edwin];
        both.sort_unstable();
        assert_eq!(addressed, both, "both owners hear");
    }
    // Nothing is recorded on any thread that was only described or never shown.
    for quiet in [agent, signals, finished, private, foreign] {
        assert!(overlap_entries(&pool, quiet).await?.is_empty(), "{quiet}");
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
        "This thread and “Release check for installs” work in the same code (oss-system: apps/studio/server/src/workspace): the people on both threads were told, so each can see the other's progress"
    );

    // A second change in the same scope carries the context again and tells nobody again.
    let again = change(
        &pool,
        (project, checks, system, edwin),
        "pending",
        &["apps/studio/server/src/workspace/retry.rs"],
    )
    .await?;
    let scope = scope::on_raise(&state, edwin, org, project, checks, again)
        .await
        .expect("still inside the scope");
    assert_eq!(scope["links"][0]["threadId"], json!(keys));
    assert_eq!(scope["links"][0]["linked"], true);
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

    // Max can read his private thread: the same change, raised by him, is linked with it.
    // So what hid it from Edwin was the read check, not the paths.
    let own = change(
        &pool,
        (project, signals, system, max),
        "pending",
        &["apps/studio/server/src/workspace/browse.rs"],
    )
    .await?;
    let scope = scope::on_raise(&state, max, org, project, signals, own).await;
    assert!(
        described(&scope).contains(&private.to_string()),
        "{scope:?}"
    );
    assert!(
        !described(&scope).contains(&foreign.to_string()),
        "another project's thread is never shown, even to its owner: {scope:?}"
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
    let join = |thread: Uuid, key: &str, repository: Option<&str>| {
        let args = json!({"threadId":thread,"operationId":key,"repository":repository,"branch":"edwin/work"});
        let (state, grant) = (state.clone(), grant(edwin));
        async move { external_agents::execute(&state, &grant, "threads.join", &args).await }
    };
    let joined = join(alone, "alone-join", Some("oss-sre")).await?;
    assert!(joined.get("scope").is_none(), "{joined}");
    assert!(overlap_entries(&pool, alone).await?.is_empty());

    // A session that joins in a repository other active threads' changes touch reads the same
    // context. A whole repository is too wide to alert on: nothing is recorded and nobody is
    // told. The finished thread, the private one and the other project's are not among them.
    let before = overlap_entries(&pool, signals).await?.len();
    let joined = join(late, "late-join", Some("gethamster/oss-system")).await?;
    assert_eq!(
        described(&joined.get("scope").cloned()),
        sorted(&[keys, signals, agent, checks]),
        "{joined}"
    );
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
    let notice = joined["scope"]["notice"].as_str().unwrap();
    assert!(
        notice.starts_with("This session works in code that other active threads work on"),
        "{notice}"
    );
    assert!(notice.contains("nobody on them was told"), "{notice}");
    assert_eq!(overlap_entries(&pool, late).await?.len(), 0);
    assert_eq!(overlap_entries(&pool, signals).await?.len(), before);
    assert_eq!(overlap_entries(&pool, agent).await?.len(), 0);

    // Once that thread raises a change in Studio, the area is shared: now the threads are
    // linked and their people told, once.
    let raised = change(
        &pool,
        (project, late, system, edwin),
        "pending",
        &["apps/studio/server/src/workspace/turn.rs"],
    )
    .await?;
    let scope = scope::on_raise(&state, edwin, org, project, late, raised)
        .await
        .expect("inside the scope of the threads in Studio");
    assert_eq!(
        described(&Some(scope.clone())),
        sorted(&[keys, checks, signals]),
        "{scope}"
    );
    assert!(
        scope["links"].as_array().unwrap().iter().all(|link| {
            let allowed = link["threadId"] != json!(signals);
            link["linked"] == allowed && link["firstLinked"] == allowed
        }),
        "the target already linked three times stays quiet: {scope}"
    );
    assert_eq!(overlap_entries(&pool, late).await?.len(), 2);

    // A member who joined from two repositories works in both: the later join does not hide
    // the earlier one, and neither does a join that names no repository.
    join(both, "both-system", Some("oss-system")).await?;
    join(both, "both-sre", Some("gethamster/oss-sre")).await?;
    join(both, "both-none", None).await?;
    let scopes = scope::scopes(&pool, org, &[both]).await?;
    let repositories: Vec<&str> = scopes[&both]
        .keys()
        .map(|place| place.repository.as_str())
        .collect();
    assert_eq!(
        repositories,
        ["gethamster/oss-sre", "oss-system"],
        "{scopes:?}"
    );

    // The areas SQL works out are the areas the rule gives for each path.
    let paths = [
        "apps/studio/server/src/lib.rs",
        "apps/studio/server/crates/studio-db/src/lib.rs",
        "apps/studio/web/tests/chat.test.ts",
        "apps/studio/web/tests/chat/render.test.ts",
        "apps/studio/web/tests",
        ".agents/skills/rust-best-practices/SKILL.md",
        "apps/studio/web/package-lock.json",
        "apps/agent/Cargo.lock",
        "apps/agent/src/main.rs",
        "apps/agent/src/sandbox_owner/workspace/mod.rs",
        "cmd/dashboard/internal/pkg/billing/prices.go",
        "apps/README.md",
        "packages/identity/src/lib.rs",
        "packages/sdk/dist/sdk.js",
        "crates/db/target/debug/out.rs",
        "contracts/v1/run.schema.json",
        "docs/site.min.js",
        "docs/guide.md",
        "services/api/go.sum",
        "apps/web/src/__generated__/types.ts",
        "apps/web/src/routes.generated.ts",
        "apps/web/src/Locking.tsx",
        "Cargo.lock",
        "README.md",
        "tests/run.rs",
    ];
    change(&pool, (project, sample, system, edwin), "pending", &paths).await?;
    let scopes = scope::scopes(&pool, org, &[sample]).await?;
    assert_eq!(
        scopes[&sample],
        scope::change_places("gethamster/oss-system", paths),
        "SQL and the rule agree"
    );

    // Closed threads never crowd an active one out of the nearest. Fourteen threads changed
    // the CLI lately and were then closed; one thread changed it two days ago, merged, and
    // says more is coming. A change in the CLI is told of that one thread. Failed while the
    // nearest were limited before closed threads were dropped: the closed ones, newer, took
    // every place.
    let mut tx = pool.begin().await?;
    let steady = thread(&state, &mut tx, owned, "CLI prints its version", false).await?;
    let mut closed = Vec::new();
    for n in 0..14 {
        let title = format!("CLI flag number {n}");
        closed.push(thread(&state, &mut tx, owned, &title, false).await?);
    }
    tx.commit().await?;
    let settled = change(
        &pool,
        (project, steady, system, max),
        "merged",
        &["apps/cli/src/version.rs"],
    )
    .await?;
    sqlx::query("UPDATE source_submissions SET updated_at=now()-interval '2 days',created_at=now()-interval '2 days' WHERE id=$1")
        .bind(settled).execute(&pool).await?;
    sqlx::query("INSERT INTO thread_closeouts(thread_id,kind,reason) VALUES($1,'more_coming','The help text follows.')")
        .bind(steady).execute(&pool).await?;
    for thread in &closed {
        change(
            &pool,
            (project, *thread, system, max),
            "merged",
            &["apps/cli/src/flags.rs"],
        )
        .await?;
        sqlx::query("INSERT INTO thread_closures(thread_id,state,reason,set_by) VALUES($1,'closed','finished',$2)")
            .bind(thread).bind(max).execute(&pool).await?;
    }
    let raised = change(
        &pool,
        (project, alone, system, edwin),
        "pending",
        &["apps/cli/src/main.rs"],
    )
    .await?;
    let scope = scope::on_raise(&state, edwin, org, project, alone, raised).await;
    let shown = described(&scope);
    assert!(
        shown.contains(&steady.to_string()),
        "the active thread is shown: {scope:?}"
    );
    assert!(
        closed.iter().all(|id| !shown.contains(&id.to_string())),
        "none of the closed threads is: {scope:?}"
    );
    let first = &scope.unwrap()["links"][0];
    assert_eq!(first["threadId"], json!(steady));
    assert_eq!(first["linked"], false);
    assert_eq!(first["moreComing"], "The help text follows.");

    // Shortlisting must still favor real overlap over fourteen newer neighbours in other
    // modules. A cheap path-prefix check is enough; computing all fine areas is not needed.
    sqlx::query("UPDATE thread_closures SET state='reopened',reason=NULL WHERE thread_id=ANY($1)")
        .bind(&closed)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE source_submissions SET state='pending',updated_at=now(),file_stats=$1 WHERE thread_id=ANY($2)")
        .bind(json!({"files":[{"path":"apps/cli/src/unrelated/flags.rs"}]}))
        .bind(&closed).execute(&pool).await?;
    sqlx::query("UPDATE source_submissions SET state='pending',file_stats=$1 WHERE id=$2")
        .bind(json!({"files":[{"path":"apps/cli/src/version/render.rs"}]}))
        .bind(settled)
        .execute(&pool)
        .await?;
    sqlx::query("UPDATE source_submissions SET file_stats=$1 WHERE id=$2")
        .bind(json!({"files":[{"path":"apps/cli/src/version/main.rs"}]}))
        .bind(raised)
        .execute(&pool)
        .await?;
    let prioritized = scope::on_raise(&state, edwin, org, project, alone, raised)
        .await
        .unwrap();
    assert_eq!(prioritized["links"][0]["threadId"], json!(steady));
    assert_eq!(prioritized["links"][0]["linked"], true);
    assert!(
        prioritized["links"]
            .as_array()
            .unwrap()
            .iter()
            .skip(1)
            .all(|link| link["linked"] == false)
    );
    println!("An older true overlap stays first among fourteen newer unrelated modules");
    Ok(())
}

/// Threads and changes for the speed check: Foundry's System project had about 1,600 changes
/// and 200 active threads in December 2026.
const SIZE_THREADS: i32 = 400;
const SIZE_CHANGES: i32 = 1600;
const SIZE_FILES: i32 = 14;

#[tokio::test]
#[ignore = "isolated TEST_DATABASE_URL; measures scope links at Foundry size"]
async fn postgres_scope_links_answer_quickly_at_foundry_size() -> anyhow::Result<()> {
    let scratch = studio_db::test_util::TestSchema::create("thread_scope_size", 8).await?;
    let pool = scratch.pool();
    let result =
        tokio::time::timeout(std::time::Duration::from_secs(240), at_size(pool.clone())).await?;
    scratch.drop().await?;
    result
}

fn median(mut times: Vec<f64>) -> f64 {
    times.sort_by(f64::total_cmp);
    times[times.len() / 2]
}

async fn at_size(pool: sqlx::PgPool) -> anyhow::Result<()> {
    let _identity = crate::identity_fixture::Fixture::start().await?;
    studio_db::migrate(&pool).await?;
    let state = super::join_smoke::state(pool.clone()).await?;
    let (max, edwin, project, system) = (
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
    sqlx::query("INSERT INTO projects(id,org_id,name,slug) VALUES($1,$2,'System','system')")
        .bind(project)
        .bind(org)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,creator_id) VALUES($1,$2,$2,$1,'project',$3)").bind(project).bind(org).bind(max).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO provider_connections(id,tenant_id,library_id,method,slot,scope,org_id,label,provider_name,profile_name,state) VALUES($1,'size','our-git','token','size','organization',$2,'size','size','size','active')")
        .bind(system).bind(org).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO our_git_repositories(id,project_id,full_name,base_branch,selected) VALUES($1,$2,'gethamster/oss-system','main',true)")
        .bind(system).bind(project).execute(&mut *tx).await?;
    // Threads: half Edwin's, half Max's, each with its owner listed.
    sqlx::query(
        "CREATE TEMP TABLE size_threads ON COMMIT DROP AS \
         SELECT gen_random_uuid() AS id,n,CASE WHEN n%2=0 THEN $1::uuid ELSE $2::uuid END AS owner \
         FROM generate_series(1,$3) n",
    )
    .bind(max)
    .bind(edwin)
    .bind(SIZE_THREADS)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO resources(id,org_id,parent_id,project_id,kind,private,creator_id) SELECT id,$1,$2,$2,'thread',false,owner FROM size_threads")
        .bind(org).bind(project).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_threads(id,title,brief) SELECT id,'Thread number '||n,'Work item '||n FROM size_threads")
        .execute(&mut *tx).await?;
    sqlx::query("INSERT INTO workspace_thread_members(thread_id,user_id,role) SELECT id,owner,'owner' FROM size_threads")
        .execute(&mut *tx).await?;
    // Changes: four per thread on average, each with its file list across ten top-level paths.
    // Nine in ten are merged; the rest wait for review, so their threads are active.
    sqlx::query(
        "INSERT INTO source_submissions(id,project_id,thread_id,repository_id,base_sha,head_sha,tree_sha,state,requested_by,source_branch,file_stats,created_at,updated_at) \
         SELECT gen_random_uuid(),$1,t.id,$2,'a',md5(c::text),'c', \
           CASE WHEN c%10=0 THEN 'pending' ELSE 'merged' END,t.owner,'branch/'||c, \
           jsonb_build_object('files',(SELECT jsonb_agg(jsonb_build_object('path', \
             (ARRAY['apps','contracts','docs','signals','packages','delivery','discovery','releases','sandboxes','tests'])[1+((c+f)%10)] \
             ||'/area'||(c%7)||'/module'||f||'/file'||c||'.rs','additions',f,'deletions',1)) FROM generate_series(1,$4) f)), \
           now()-make_interval(hours=>c%600),now()-make_interval(hours=>c%600) \
         FROM generate_series(1,$3) c JOIN size_threads t ON t.n=1+(c%$5)",
    )
    .bind(project)
    .bind(system)
    .bind(SIZE_CHANGES)
    .bind(SIZE_FILES)
    .bind(SIZE_THREADS)
    .execute(&mut *tx)
    .await?;
    // A joined session on every second thread, and a progress comment on every thread.
    sqlx::query("INSERT INTO audit_events(org_id,actor_id,resource_id,action,data) SELECT $1,owner,id,'local_session',jsonb_build_object('repository','oss-system','branch','b/'||n,'note','Working on item '||n) FROM size_threads WHERE n%2=0")
        .bind(org).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO thread_activity(org_id,project_id,thread_id,actor_id,kind,body,data,operation_id) SELECT $1,$2,id,owner,'comment','Progress on item '||n,'{}'::jsonb,'size-progress-'||n FROM size_threads")
        .bind(org).bind(project).execute(&mut *tx).await?;
    let mine: Uuid = sqlx::query_scalar("SELECT id FROM size_threads WHERE n=1")
        .fetch_one(&mut *tx)
        .await?;
    let joiner: Uuid = sqlx::query_scalar("SELECT id FROM size_threads WHERE n=3")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    sqlx::query("ANALYZE").execute(&pool).await?;

    // A raise: the change is recorded, then its scope is read.
    let mut raises = Vec::new();
    let mut found = None;
    for round in 0..15 {
        let raised = change(
            &pool,
            (project, mine, system, edwin),
            "pending",
            &["apps/area1/module10/lib.rs", "contracts/interfaces.json"],
        )
        .await?;
        let started = std::time::Instant::now();
        let scope = scope::on_raise(&state, max, org, project, mine, raised).await;
        if round > 0 {
            raises.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        found = scope;
    }
    let found = found.expect("other active threads touch apps and contracts");
    assert_eq!(
        found["links"].as_array().map(Vec::len),
        Some(super::overlap::SCOPE_LINKS),
        "{found}"
    );
    // A join: the whole call, and the scope read alone.
    let grant = Grant {
        id: Uuid::new_v4(),
        actor_id: max,
        org_id: org,
        project_id: project,
        client_id: "local-session".into(),
    };
    let (mut joins, mut parts) = (Vec::new(), Vec::new());
    for round in 0..8 {
        let started = std::time::Instant::now();
        external_agents::execute(&state, &grant, "threads.join", &json!({"threadId":joiner,"operationId":format!("size-join-{round}"),"repository":"oss-system","branch":"max/size"})).await?;
        let whole = started.elapsed().as_secs_f64() * 1000.0;
        let started = std::time::Instant::now();
        scope::on_join(&state, max, org, joiner, Some("oss-system")).await;
        if round > 0 {
            joins.push(whole);
            parts.push(started.elapsed().as_secs_f64() * 1000.0);
        }
    }
    // A first join: the thread has no change yet, so no file list is read at all.
    let mut tx = pool.begin().await?;
    let fresh = thread(&state, &mut tx, (org, project, max), "A new idea", false).await?;
    tx.commit().await?;
    let mut firsts = Vec::new();
    for _ in 0..8 {
        let started = std::time::Instant::now();
        let scope = scope::on_join(&state, max, org, fresh, Some("oss-system")).await;
        firsts.push(started.elapsed().as_secs_f64() * 1000.0);
        assert!(
            scope.is_some(),
            "other threads have changes in the repository"
        );
    }
    let first = median(firsts);
    let (raise, join, part) = (median(raises), median(joins), median(parts));
    println!(
        "scope links at {SIZE_THREADS} threads and {SIZE_CHANGES} changes of {SIZE_FILES} files: \
         a raise's scope read {raise:.1} ms; a join on a thread with changes {join:.1} ms in all, of which \
         its scope read {part:.1} ms (so {:.1} ms without it); a first join's scope read {first:.1} ms",
        join - part
    );
    assert!(
        first < 150.0,
        "a first join's scope read took {first:.1} ms"
    );
    assert!(raise < 150.0, "a raise's scope read took {raise:.1} ms");
    assert!(part < 150.0, "a join's scope read took {part:.1} ms");
    Ok(())
}
